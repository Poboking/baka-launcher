/**
 * 实例详情：一个实例一个舞台，四区（概览 / 内容包 / 存档 / 日志）平铺。
 *
 * 只认 `instanceId`；所有动作回宿主命令，前端不拼路径。
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import type { CSSProperties } from 'react';
import { library as libraryApi, catalog as catalogApi, changelog as changelogApi, process as processApi, tasks as taskApi } from '../api/client';
import type {
  BaseVersion,
  DiskUsage,
  DisplayDto,
  Inspection,
  UpdateCheckDto,
  VerifyResult,
} from '../api/types';
import { useAsk } from '../components/Ask';
import Loading from '../components/Loading';
import Modal from '../components/Modal';
import TaskBar, { percentOf } from '../components/TaskBar';
import { copy, exitReasonText, f, stateText, taskLine } from '../copy';
import { detailCopy, isolationText, overlayModeText } from '../copy/detail';
import { launch } from '../effects/sakuga';
import { formatBytes, formatDate, formatExitCode, shortHash } from '../lib/format';
import { toneOf } from '../lib/tone';
import { usePlatformCaps } from '../lib/caps';
import { notify } from '../store/notice';
import {
  refreshCatalog,
  refreshLibrary,
  refreshProcesses,
  refreshTasks,
  reportError,
  reportFrom,
  upsertTask,
  useLibrary,
  useProcess,
  useTaskFor,
  useTasks,
} from '../store/launcher';
import { applySingleCheck, initInstanceUpdates } from '../store/instanceUpdates';
import ContentPanel from './instance/ContentPanel';
import ChangelogDialog from './library/ChangelogDialog';
import LogsPanel from './instance/LogsPanel';
import SavesPanel from './instance/SavesPanel';

type Tab = 'overview' | 'content' | 'saves' | 'logs';

const TABS: Tab[] = ['overview', 'content', 'saves', 'logs'];

/** 字符画字体的文件名：玩家要在 `font/` 里认出它，所以显示的是文件名本身（非文案）。 */
const AA_FONT_NAME = 'Saitamaar.ttf';

/**
 * 删除任务收尾与库清单刷新是两条事件，存在竞态：任务先结束时，`revision` 会触发最后一次
 * `instance_get`，而后端已删实例。此时 NOT_FOUND 是预期终态，退回库由 `gone` 副作用接管，
 * 不能再弹全局错误面——玩家刚看到「已移除」，不该再被一句「实例不存在」拦住。
 */
function isInstanceNotFound(raw: unknown): boolean {
  return (
    typeof raw === 'object' &&
    raw !== null &&
    (raw as { code?: string }).code === 'LAUNCHER_INSTANCE_NOT_FOUND'
  );
}

export default function InstanceView({
  instanceId,
  onBack,
  onOpen,
}: {
  instanceId: string;
  onBack: () => void;
  onOpen: (id: string) => void;
}) {
  const { items, loaded } = useLibrary();
  // 平台能力位：只用来决定入口出不出现，不参与任何业务判断。
  const caps = usePlatformCaps();
  const item = items.find((entry) => entry.id === instanceId);
  const status = useProcess(instanceId);
  const { all } = useTasks();

  const [tab, setTab] = useState<Tab>(() => {
    // 开发期直开某一页签：四个面板各有各的排版，改版时要一屏一屏看。
    if (!import.meta.env.DEV) return 'overview';
    const target = new URLSearchParams(location.search).get('tab');
    return target && (TABS as string[]).includes(target) ? (target as Tab) : 'overview';
  });
  const [inspection, setInspection] = useState<Inspection | null>(null);
  const [verify, setVerify] = useState<VerifyResult | null>(null);
  const [verifyBusy, setVerifyBusy] = useState<'quick' | 'deep' | null>(null);
  const [verifyMs, setVerifyMs] = useState<number | null>(null);
  /** 校验进行中的秒数：几千个文件要跑好一阵，按钮转不动字就等于卡死。 */
  const [verifyTick, setVerifyTick] = useState(0);
  const [bases, setBases] = useState<BaseVersion[] | null>(null);
  const [usage, setUsage] = useState<DiskUsage | null>(null);
  /**
   * 显示设置：这些键改坏了不报错，只表现为字全是方块、或窗口开到屏幕外。
   * 所以概览区直接给读数，别让玩家自己去翻 `emuera.config`。
   */
  const [display, setDisplay] = useState<DisplayDto | null>(null);
  const [displayFixing, setDisplayFixing] = useState(false);
  /** 上一次修复动了哪几样：空数组 = 修了但没有可改的项。 */
  const [displayFixed, setDisplayFixed] = useState<string[] | null>(null);
  /** 正在保存的窗口模式；`null` = 没有保存请求在飞。 */
  const [displayWindowBusy, setDisplayWindowBusy] = useState<
    'adaptive' | 'fullscreen' | null
  >(null);
  const [displayWindowSaved, setDisplayWindowSaved] = useState(false);
  /** 检查更新的结论：`null` = 还没查过。 */
  const [updateCheck, setUpdateCheck] = useState<UpdateCheckDto | null>(null);
  const [updateChecking, setUpdateChecking] = useState(false);
  /** 指定来源内联表单：输入、保存中。 */
  const [sourceEditing, setSourceEditing] = useState(false);
  const [sourceDraft, setSourceDraft] = useState('');
  const [sourceBusy, setSourceBusy] = useState(false);
  /** 刷新清单动作进行中（refresh-catalog）。 */
  const [catalogBusy, setCatalogBusy] = useState(false);
  /** 更新汇报面板：只对有登记来源的条目出现（蛇版），其余条目不给死入口。 */
  const [reportOpen, setReportOpen] = useState(false);
  const [reportSources, setReportSources] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  /** 哪个长操作在跑：按钮上要写清楚，别让界面看起来像卡死。 */
  const [pending, setPending] = useState<'restore' | 'duplicate' | null>(null);
  /** 详情请求的代次：旧的 `get` 回包晚到不能覆盖新结果。 */
  const loadSeq = useRef(0);
  /** 校验的代次：校验期间实例变了（任务结束/退出），旧结论直接丢弃。 */
  const verifyToken = useRef(0);
  const ask = useAsk();

  // 面板重取的信号：任务结束（任务中心是唯一进度源）+ 实例清单被改。
  // 只用任务不行——启停不是任务，退出后存档/日志变了却不重取，玩家看到的是启动前的读数。
  const revision = `${item?.updatedAt ?? ''}|${status?.state ?? ''}|${status?.startedAt ?? ''}|${all.find((task) => task.instanceId === instanceId)?.endedAt ?? ''}`;
  const state = status?.state ?? item?.state ?? 'idle';
  const running = state === 'running' || state === 'starting' || state === 'stopping';
  /** 该实例身上正在跑的任务：复制 / 修复 / 移除都用它画进度，不再各自埋一颗灰按钮。 */
  const activeTask = useTaskFor(instanceId);
  const removing = activeTask?.kind === 'instance-remove';
  // 校验在读整棵树：这时候另有任务在写同一批文件，读出来的"缺失"全是假的。
  const fileBusy = activeTask !== undefined;
  /**
   * 宿主的 warnings 里混着「实例当前状态：x」——状态在上面的药丸里已经有了，再列一遍
   * 是噪声，而且带的是英文枚举。其余每一条都是真事实（程序不在、运行时不可用），照留。
   */
  const warnings = (inspection?.warnings ?? []).filter(
    (warning) => !warning.startsWith('实例当前状态'),
  );

  // 实例没了（自己被移除，或别的窗口把它移了）：详情页没有可站的地方，立刻退回库。
  // 不这样做，玩家会看到一张「实例不存在」的黄纸，而下面每个按钮仍然可点。
  useEffect(() => {
    if (loaded && !item) onBack();
  }, [loaded, item, onBack]);

  /** 实例已经不在了就别再发请求：那只会刷出一屏「实例不存在」。 */
  const gone = loaded && !item;

  // unknown 的稳定码映射成玩家话；映射不到就照原样显示码，不吞信息。
  const originReasonText = updateCheck?.reason
    ? detailCopy.origin.reason[updateCheck.reason as keyof typeof detailCopy.origin.reason] ??
      updateCheck.reason
    : null;
  const originActionCode = updateCheck?.state === 'unknown' ? updateCheck.action : null;
  const originActionText = originActionCode
    ? detailCopy.origin.action[originActionCode as keyof typeof detailCopy.origin.action] ??
      originActionCode
    : null;

  const load = useCallback(async () => {
    // 实例已经从库里消失了就别再问：那只会刷出一条「实例不存在」的错误面，
    // 而页面马上就要退回库，玩家看到的是一句莫名其妙的红字。
    if (gone) return;
    const seq = ++loadSeq.current;
    try {
      const next = await libraryApi.get(instanceId);
      if (seq === loadSeq.current) setInspection(next);
    } catch (raw) {
      if (seq !== loadSeq.current) return;
      // 竞态下实例已被删除：不弹错误面，`gone` 副作用会把详情页退回库。
      if (isInstanceNotFound(raw)) return;
      reportFrom(raw);
    }
  }, [instanceId, gone]);

  useEffect(() => {
    void load();
  }, [load, revision]);

  // 直开详情页（开发期路由）时库页未挂载，这里也确保批量事件监听已挂上；幂等。
  useEffect(() => {
    initInstanceUpdates();
  }, []);

  // 哪些条目有更新汇报是静态事实（一次 IPC），失败就当没有：这是可选入口，
  // 拿不到来源列表不该在详情页上炸一条错误。
  useEffect(() => {
    let alive = true;
    void changelogApi
      .sources()
      .then((ids) => {
        if (alive) setReportSources(ids);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  // 占用单独取：它要遍历实例目录，不该把详情页首帧一起拖住。
  // 再晚一拍（空闲时）才发：进页面那一帧只留「详情」这一件必须的事，
  // 扫描目录的 IPC 与它的回包解析别和首帧抢主线程。
  useEffect(() => {
    if (gone) return;
    let alive = true;
    setUsage(null);
    const run = () => {
      if (!alive) return;
      void libraryApi
        .usage(instanceId)
        .then((value) => {
          if (alive) setUsage(value);
        })
        .catch(() => {
          if (alive) setUsage(null);
        });
    };
    const idle: (cb: () => void) => number =
      typeof window.requestIdleCallback === 'function'
        ? (cb) => window.requestIdleCallback(cb, { timeout: 800 })
        : (cb) => window.setTimeout(cb, 120);
    const handle = idle(run);
    return () => {
      alive = false;
      if (typeof window.cancelIdleCallback === 'function') window.cancelIdleCallback(handle);
      else window.clearTimeout(handle);
    };
  }, [instanceId, revision, gone]);

  // 显示设置跟着实例与任务走：修复、装包、换版本都会改 `emuera.config`。
  // 与占用同理：它读一次配置文件就够，不该在首帧上和「详情」并肩排队。
  useEffect(() => {
    if (gone) return;
    let alive = true;
    const run = () => {
      if (!alive) return;
      void libraryApi
        .display(instanceId)
        .then((value) => {
          if (alive) setDisplay(value);
        })
        .catch(() => {
          // 读不到就不亮面板：显示设置不是必须项，不能因此把概览页变成错误面。
          if (alive) setDisplay(null);
        });
    };
    const idle: (cb: () => void) => number =
      typeof window.requestIdleCallback === 'function'
        ? (cb) => window.requestIdleCallback(cb, { timeout: 800 })
        : (cb) => window.setTimeout(cb, 120);
    const handle = idle(run);
    return () => {
      alive = false;
      if (typeof window.cancelIdleCallback === 'function') window.cancelIdleCallback(handle);
      else window.clearTimeout(handle);
    };
  }, [instanceId, revision, gone]);

  // 修复回执只在当前这一版显示配置上成立：任务结束 / 进程退出 / 换实例后都不再可信。
  useEffect(() => {
    setDisplayFixed(null);
    setDisplayWindowSaved(false);
  }, [instanceId, revision]);

  // 校验结论只对校验那一刻的文件树成立：换实例、任务结束、退出后都作废，
  // 否则修好了还挂着旧的「有 N 处不一致」和一颗修不完的按钮。
  useEffect(() => {
    verifyToken.current += 1;
    setVerify(null);
    setVerifyMs(null);
  }, [instanceId, revision]);

  useEffect(() => {
    if (!verifyBusy) return;
    setVerifyTick(0);
    const started = performance.now();
    const timer = window.setInterval(() => setVerifyTick(performance.now() - started), 250);
    return () => window.clearInterval(timer);
  }, [verifyBusy]);

  // 按下「启动」那一拍散几片樱瓣、落一声拟声字。效果只装饰，`toggle` 不依赖它。
  // 按压手感由样式负责（纸片落平），这里不挂弹簧。
  const toggle = async (button: HTMLButtonElement) => {
    setBusy(true);
    try {
      if (running) await processApi.stop(instanceId);
      else {
        launch(button, copy.fx.start);
        await processApi.start(instanceId);
      }
      await Promise.all([refreshProcesses(), refreshLibrary(), refreshTasks()]);
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const runVerify = async (deep: boolean) => {
    const token = ++verifyToken.current;
    setBusy(true);
    setVerify(null);
    setVerifyMs(null);
    setVerifyBusy(deep ? 'deep' : 'quick');
    const startedAt = performance.now();
    try {
      const result = await libraryApi.verify(instanceId, deep);
      // 校验期间任务结束或游戏退出：这棵树的现状已经变了，旧结论不落屏。
      if (verifyToken.current === token) {
        setVerify(result);
        setVerifyMs(performance.now() - startedAt);
      }
    } catch (raw) {
      if (verifyToken.current === token) reportFrom(raw);
    } finally {
      setBusy(false);
      setVerifyBusy(null);
    }
  };

  const checkUpdate = async () => {
    setUpdateChecking(true);
    try {
      // 显式入口就该联网那一侧：玩家点「检查更新」是要真结论，不是再读一遍本地缓存。
      const result = await catalogApi.checkUpdate(instanceId, true);
      setUpdateCheck(result);
      // 新的结论没有可看的条目时，旧汇报面板不能留在屏上等下次弹出来。
      if (!result.entryId) setReportOpen(false);
      // 同步进库页列表投影：返回列表时这一行的更新点不必等下一次批量检查。
      applySingleCheck(instanceId, result);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setUpdateChecking(false);
    }
  };

  /** 手动指定来源（清单条目 id 或链接）：成功后立刻重跑本实例检查，结论当场刷新。 */
  const submitOrigin = async () => {
    if (sourceBusy || updateChecking) return;
    const source = sourceDraft.trim();
    if (!source) return;
    setSourceBusy(true);
    try {
      await catalogApi.setOrigin(instanceId, source);
      setSourceEditing(false);
      setSourceDraft('');
      await checkUpdate();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setSourceBusy(false);
    }
  };

  /** 刷新清单后重查：`refresh-catalog` 动作的落地。 */
  const refreshCatalogAndCheck = async () => {
    setCatalogBusy(true);
    try {
      await catalogApi.touhou(true);
      // 详情页自己拉的新表也要投影回 store，否则库页/工坊仍拿着旧清单。
      await refreshCatalog(false);
      await checkUpdate();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setCatalogBusy(false);
    }
  };

  const fixDisplay = async () => {
    if (running || fileBusy || displayFixing || displayWindowBusy) return;
    setDisplayFixing(true);
    setDisplayFixed(null);
    try {
      const result = await libraryApi.displayFix(instanceId);
      setDisplay(result.display);
      // 播报只认 `fixed`：点了修复却什么都没变时说"已修复"，等于骗人。
      setDisplayFixed(result.fixed);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setDisplayFixing(false);
    }
  };

  /** 切换窗口模式：写对应引擎的配置，返回值就是写盘后的新读数。 */
  const changeWindowMode = async (mode: 'adaptive' | 'fullscreen') => {
    if (!display || display.windowMode === mode) return;
    if (busy || running || fileBusy || displayFixing || displayWindowBusy) return;
    setDisplayWindowBusy(mode);
    setDisplayWindowSaved(false);
    setDisplayFixed(null);
    try {
      const next = await libraryApi.windowSet(instanceId, mode);
      setDisplay(next);
      setDisplayWindowSaved(true);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setDisplayWindowBusy(null);
    }
  };

  const openFolder = async (which: 'game' | 'logs' | 'backups') => {
    try {
      await libraryApi.openFolder(instanceId, which);
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const openBases = async () => {
    setBusy(true);
    try {
      setBases(await libraryApi.bases(instanceId));
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const switchBase = async (baseId: string) => {
    setBases(null);
    try {
      await libraryApi.switchBase(instanceId, baseId);
      notify('info', detailCopy.baseSwitching);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const restore = async () => {
    setBusy(true);
    setPending('restore');
    try {
      // 先看有没有备份，再问"要不要恢复"：顺序反了就是让玩家白点一次确定。
      const points = await libraryApi.restorePoints(instanceId);
      if (points.length === 0) {
        reportError({ code: 'noRestorePoint' });
        return;
      }
      if (!(await ask.confirm(copy.confirm.restore))) return;
      await libraryApi.restoreLast(instanceId);
      await Promise.all([refreshLibrary(), refreshTasks(), load()]);
      // 恢复不是任务，没有终态事件替它报信：这里自己说一声，否则玩家只看到按钮恢复原样。
      notify('ok', copy.notice.restored);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
      setPending(null);
    }
  };

  const duplicate = async () => {
    setBusy(true);
    setPending('duplicate');
    try {
      const created = await libraryApi.duplicate(instanceId);
      await Promise.all([refreshLibrary(), refreshTasks()]);
      notify('ok', f(detailCopy.duplicated, { name: created.instance.name }));
      // 副本就是玩家这一下做出来的东西：直接带他过去，别让他在库里逐行找。
      onOpen(created.instance.id);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
      setPending(null);
    }
  };

  const rename = async () => {
    if (!item) return;
    const next = await ask.prompt(detailCopy.renamePrompt, item.name, {
      maxLength: 30,
      required: true,
    });
    if (next === null) return;
    if (!next || next === item.name) return;
    setBusy(true);
    try {
      await libraryApi.update(instanceId, { name: next });
      await refreshLibrary();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  // 上次准备被打断的实例：唯一出路是按基座重建。重建会丢手工塞进 overlay 的文件，
  // 所以先问一句，再交给任务中心（可能要搬一两万个文件）。
  const repair = async () => {
    if (!item) return;
    if (!(await ask.confirm(f(detailCopy.repairConfirm, { name: item.name })))) return;
    setBusy(true);
    try {
      await libraryApi.repair(instanceId);
      await refreshTasks();
      await refreshLibrary();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  // 校验异常面板里的主动作：ready 的隔离实例走定向恢复（只动实例目录），
  // 与 hero 里 incomplete 的整实例重建共用同一个 repair 命令，后端按状态分派。
  const repairFromVerify = async () => {
    if (!item) return;
    if (!(await ask.confirm(f(detailCopy.verifyRepairConfirm, { name: item.name })))) return;
    setBusy(true);
    try {
      await libraryApi.repair(instanceId);
      await refreshTasks();
      await refreshLibrary();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    if (!item) return;
    if (!(await ask.confirm(f(detailCopy.removeConfirm, { name: item.name }), { danger: true })))
      return;
    // 命令返回前任务还没落进 store：本地的 busy 挡住这一小段时间里的重复点击。
    setBusy(true);
    try {
      // 跑着的任务先掐掉：它可能正握着这个实例的目录（复制/修复）。
      const active = all.find(
        (task) =>
          task.instanceId === instanceId &&
          (task.state === 'queued' || task.state === 'running') &&
          task.cancellable,
      );
      if (active) await taskApi.cancel(active.id);
      // 移除本身也是一条任务：它有 done/total，界面靠 `activeTask` 画进度，
      // 结束后由事件桥弹一条回执，实例从库里消失时上面的副作用会把页面退回库。
      const task = await libraryApi.remove(instanceId, true);
      // 命令已经带回了任务快照，先落进 store：事件可能比这一次返回晚到，
      // 中间那几十毫秒里没有 activeTask，玩家点完还是看不到任何变化。
      upsertTask(task);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  if (!item) {
    return (
      <div className="view">
        <Loading variant="detail" />
      </div>
    );
  }

  const windowWritable = item.isolation === 'overlay' || item.isolation === 'copy';
  const windowControlsDisabled =
    busy ||
    running ||
    fileBusy ||
    displayFixing ||
    displayWindowBusy !== null ||
    !windowWritable;
  const windowLocked =
    display !== null &&
    (display.windowLocks.width || display.windowLocks.height || display.windowLocks.maximize);
  const adaptiveDisabled =
    windowControlsDisabled ||
    !display ||
    !display.adaptiveWindow ||
    display.windowLocks.width ||
    display.windowLocks.height ||
    (display.windowLocks.maximize && display.maximized);
  const fullscreenDisabled =
    windowControlsDisabled || !display || display.windowLocks.maximize;
  const windowModeHint = (() => {
    if (!display) return null;
    if (display.windowMode === 'fullscreen') return detailCopy.display.fullscreenHint;
    if (display.windowMode === 'adaptive' && display.adaptiveWindow) {
      return f(detailCopy.display.adaptiveActive, {
        width: display.adaptiveWindow.width,
        height: display.adaptiveWindow.height,
      });
    }
    if (display.adaptiveWindow) {
      return f(detailCopy.display.adaptivePreview, {
        width: display.adaptiveWindow.width,
        height: display.adaptiveWindow.height,
      });
    }
    return detailCopy.display.adaptiveUnavailable;
  })();

  return (
    <div className="view">
      {/* 头像卡：实例自己是谁、跑没跑、能不能开——三件事一屏给全，下面是分区的细节。 */}
      <header className="hero" style={{ '--tone': toneOf(item) } as CSSProperties}>
        <span className="hero-mark" aria-hidden="true">
          {Array.from(item.name)[0] ?? 'ば'}
        </span>
        <div className="hero-main">
          <div className="hero-line">
            <h1 className="hero-name">{item.name}</h1>
            <button
              className="button ghost tiny name-edit"
              onClick={() => void rename()}
              disabled={busy}
              aria-label={detailCopy.rename}
              data-tip={detailCopy.rename}
            >
              ✎
            </button>
            {state !== 'ready' && (
              <span className={`pill state-${state}`}>{stateText(state)}</span>
            )}
          </div>
          <div className="hero-meta">
            <span>{isolationText(item.isolation)}</span>
            <span>{overlayModeText(item.overlayMode)}</span>
          </div>
          {/* 移除是唯一会把这个页面本身拆掉的动作：进度必须在这里，不能只留在任务页。 */}
          {removing && (
            <div className="hero-task">
              <span className="hero-task-label">{taskLine(activeTask)}</span>
              <TaskBar task={activeTask} />
              <span className="hero-task-pct">{percentOf(activeTask) ?? 0}%</span>
            </div>
          )}
        </div>
        <div className="hero-actions">
          {item.state === 'incomplete' && !running ? (
            <button
              className="button primary launch"
              onClick={() => void repair()}
              disabled={busy || removing || fileBusy}
            >
              {busy || activeTask?.kind === 'instance-repair'
                ? detailCopy.repairing
                : detailCopy.repair}
            </button>
          ) : (
            <button
              className={running ? 'button' : 'button primary launch'}
              onClick={(event) => void toggle(event.currentTarget)}
              disabled={busy || removing || fileBusy || (item.state !== 'ready' && !running)}
            >
              {/* 起进程本身要几百毫秒（映像扫描 + CLR 初始化），按钮不发话就跟点了没反应一样。 */}
              {running
                ? busy
                  ? copy.state.stopping
                  : copy.actions.stop
                : busy
                  ? copy.state.starting
                  : copy.actions.start}
            </button>
          )}
        </div>
      </header>

      <nav className="tabs" role="tablist" aria-label={detailCopy.tabsLabel}>
        {TABS.map((entry) => (
          <button
            key={entry}
            role="tab"
            id={`instance-tab-${entry}`}
            aria-controls={`instance-panel-${entry}`}
            aria-selected={tab === entry}
            tabIndex={tab === entry ? 0 : -1}
            className={tab === entry ? 'tab is-active' : 'tab'}
            onClick={() => setTab(entry)}
            onKeyDown={(event) => {
              // 页签是一组单选：方向键在四个格子里走，Tab 只停在当前那一格。
              const index = TABS.indexOf(entry);
              const next =
                event.key === 'ArrowRight'
                  ? (index + 1) % TABS.length
                  : event.key === 'ArrowLeft'
                    ? (index - 1 + TABS.length) % TABS.length
                    : event.key === 'Home'
                      ? 0
                      : event.key === 'End'
                        ? TABS.length - 1
                        : null;
              if (next === null) return;
              event.preventDefault();
              const target = TABS[next];
              setTab(target);
              document.getElementById(`instance-tab-${target}`)?.focus();
            }}
          >
            {detailCopy.tabs[entry]}
          </button>
        ))}
      </nav>

      <div
        className="tab-body"
        id={`instance-panel-${tab}`}
        role="tabpanel"
        aria-labelledby={`instance-tab-${tab}`}
      >
        {tab === 'overview' && (
          <div className="stack">
            {item.state === 'incomplete' && (
              <ul className="warns">
                <li>{detailCopy.incompleteHint}</li>
              </ul>
            )}
            {status?.state === 'crashed' && status.lastError && (
              <ul className="warns">
                <li>{status.lastError.message}</li>
              </ul>
            )}

            {warnings.length > 0 && (
              <ul className="warns">
                {warnings.map((warning, index) => (
                  <li key={`${index}:${warning}`}>{warning}</li>
                ))}
              </ul>
            )}

            {/* 数字先于文字：占用、启动次数、上次启动/退出，一眼看完，不用读句子。 */}
            <div className="stats">
              <div className="tile">
                <span className="tile-label">{detailCopy.section.disk}</span>
                <span className="tile-value">{usage ? formatBytes(usage.bytes) : '—'}</span>
                <span className="tile-hint">{detailCopy.section.diskHint}</span>
              </div>
              <div className="tile">
                <span className="tile-label">{detailCopy.section.launches}</span>
                <span className="tile-value">{item.launchCount}</span>
              </div>
              <div className="tile">
                <span className="tile-label">{detailCopy.section.lastLaunch}</span>
                <span className="tile-value">
                  {/* 启动 0 次却报一个「上次启动」= 两格数字互相打脸；次数是唯一的真话。 */}
                  {item.launchCount > 0 && item.lastLaunchedAt
                    ? formatDate(item.lastLaunchedAt)
                    : '—'}
                </span>
              </div>
              <div className="tile">
                <span className="tile-label">{detailCopy.section.lastExit}</span>
                <span className="tile-value">
                  {item.lastExit ? exitReasonText(item.lastExit.reason) : '—'}
                </span>
                {item.lastExit && (
                  <span className="tile-hint">
                    {formatDate(item.lastExit.endedAt)}
                    {item.lastExit.exitCode !== null && item.lastExit.exitCode !== 0
                      ? ` · ${f(detailCopy.exitCode, {
                          code: formatExitCode(item.lastExit.exitCode),
                        })}`
                      : ''}
                  </span>
                )}
              </div>
            </div>

            {/* 显示：字体/字号/行高与窗口读数、按引擎区分的窗口模式，
                都是"看着不对但不会报错"的一类故障，所以判定和动作都摆进面板。 */}
            {display && (
              <section className="panel">
                <div className="panel-head">
                  <h2 className="panel-title">{detailCopy.display.title}</h2>
                  {/* 修复只针对 Emuera 的 `emuera.config`；别的引擎没有这些项，也不该出现这个按钮。 */}
                  {display.engine === 'emuera' && display.configPresent && (
                    <div className="panel-actions">
                      <button
                        className="button compact"
                        onClick={() => void fixDisplay()}
                        disabled={
                          busy ||
                          running ||
                          fileBusy ||
                          displayFixing ||
                          displayWindowBusy !== null ||
                          !windowWritable
                        }
                      >
                        {displayFixing ? detailCopy.display.fixing : detailCopy.display.fix}
                      </button>
                    </div>
                  )}
                </div>
                <div className="panel-body">
                  {/* 跑着的时候不能改：游戏退出会把它内存里的设置写回文件，我们的改动白做。 */}
                  {running && display.configPresent && (
                    <div className="row">
                      <span className="muted">{detailCopy.stopFirst}</span>
                    </div>
                  )}
                  {!running && fileBusy && display.configPresent && (
                    <div className="row">
                      <span className="muted">{detailCopy.busyWait}</span>
                    </div>
                  )}
                  {display.engine === 'unsupported' ? (
                    <span className="muted">{detailCopy.display.engineUnsupported}</span>
                  ) : !display.configPresent ? (
                    <span className="muted">
                      {display.engine === 'era-electron'
                        ? detailCopy.display.noConfigAfterLaunch
                        : detailCopy.display.noConfig}
                    </span>
                  ) : (
                    <>
                      {display.engine === 'emuera' && (
                        <>
                          <div className="fact-line">
                            <span className="muted">{detailCopy.display.font}</span>
                            <span className={display.fontInstalled === false ? 'bad' : undefined}>
                              {display.font ?? '—'}
                            </span>
                            {display.fontInstalled === false && (
                              <span className="muted">
                                {display.fontFallback
                                  ? f(detailCopy.display.fontMissing, {
                                      fallback: display.fontFallback,
                                    })
                                  : detailCopy.display.fontMissingNoFallback}
                              </span>
                            )}
                          </div>
                          <div className="fact-line">
                            <span className="muted">{detailCopy.display.size}</span>
                            <span>{display.fontSize ?? '—'}</span>
                            <span className="muted">{detailCopy.display.lineHeight}</span>
                            <span>{display.lineHeight ?? '—'}</span>
                          </div>
                          <div className="fact-line">
                            <span className="muted">{detailCopy.display.aaFont}</span>
                            {display.aaFont ? (
                              <span className="mono">{AA_FONT_NAME}</span>
                            ) : (
                              <span className="bad">{detailCopy.display.aaMissing}</span>
                            )}
                          </div>
                        </>
                      )}
                      <div className="fact-line">
                        <span className="muted">{detailCopy.display.window}</span>
                        <span>
                          {display.window
                            ? `${display.window.width} × ${display.window.height}`
                            : '—'}
                        </span>
                        {display.fittedWindow && (
                          <span className="bad">
                            {f(detailCopy.display.windowOverflow, {
                              width: display.fittedWindow.width,
                              height: display.fittedWindow.height,
                            })}
                          </span>
                        )}
                      </div>
                      <div className="window-mode">
                        <div className="fact-line">
                          <span className="muted">{detailCopy.display.windowMode}</span>
                          <div
                            className="segmented"
                            role="group"
                            aria-label={detailCopy.display.windowMode}
                          >
                            <button
                              type="button"
                              className={`seg${display.windowMode === 'adaptive' ? ' is-active' : ''}${
                                displayWindowBusy === 'adaptive' ? ' is-busy' : ''
                              }`}
                              aria-pressed={display.windowMode === 'adaptive'}
                              disabled={adaptiveDisabled}
                              data-tip={
                                display.adaptiveWindow
                                  ? f(detailCopy.display.adaptivePreview, {
                                      width: display.adaptiveWindow.width,
                                      height: display.adaptiveWindow.height,
                                    })
                                  : detailCopy.display.adaptiveUnavailable
                              }
                              onClick={() => void changeWindowMode('adaptive')}
                            >
                              {displayWindowBusy === 'adaptive'
                                ? detailCopy.display.saving
                                : detailCopy.display.adaptive}
                            </button>
                            <button
                              type="button"
                              className={`seg${
                                display.windowMode === 'fullscreen' ? ' is-active' : ''
                              }${displayWindowBusy === 'fullscreen' ? ' is-busy' : ''}`}
                              aria-pressed={display.windowMode === 'fullscreen'}
                              disabled={fullscreenDisabled}
                              data-tip={detailCopy.display.fullscreenHint}
                              onClick={() => void changeWindowMode('fullscreen')}
                            >
                              {displayWindowBusy === 'fullscreen'
                                ? detailCopy.display.saving
                                : detailCopy.display.fullscreen}
                            </button>
                          </div>
                        </div>
                        <div className="window-mode-hints">
                          {windowModeHint && <span className="muted">{windowModeHint}</span>}
                          {windowLocked && (
                            <span className="muted">{detailCopy.display.windowLocked}</span>
                          )}
                          {!windowWritable && (
                            <span className="muted">{detailCopy.display.windowReadOnly}</span>
                          )}
                          {displayWindowSaved && (
                            <span className="ok">{detailCopy.display.windowSaved}</span>
                          )}
                        </div>
                      </div>
                    </>
                  )}
                  {displayFixed && (
                    <div className="row">
                      {displayFixed.length === 0 ? (
                        <span className="muted">{detailCopy.display.fixedNothing}</span>
                      ) : (
                        <span className="ok">
                          {f(detailCopy.display.fixed, {
                            items: displayFixed
                              .map(
                                (kind) =>
                                  detailCopy.display.fixedItem[
                                    kind as keyof typeof detailCopy.display.fixedItem
                                  ] ?? kind,
                              )
                              .join('、'),
                          })}
                        </span>
                      )}
                    </div>
                  )}
                </div>
              </section>
            )}

            {/* 校验：结论、问题清单、两个入口放同一块，别让结论和按钮隔半屏。 */}
            <section className="panel">
              <div className="panel-head">
                <h2 className="panel-title">{detailCopy.section.verify}</h2>
                <div className="panel-actions">
                  <button
                    className="button compact"
                    onClick={() => void runVerify(false)}
                    disabled={busy || running || fileBusy}
                  >
                    {verifyBusy === 'quick'
                      ? f(detailCopy.verifyingSeconds, { seconds: Math.floor(verifyTick / 1000) })
                      : copy.actions.verify}
                  </button>
                  <button
                    className="button compact ghost"
                    onClick={() => void runVerify(true)}
                    disabled={busy || running || fileBusy}
                    data-tip={detailCopy.verifyDeepHint}
                  >
                    {verifyBusy === 'deep'
                      ? f(detailCopy.verifyingSeconds, { seconds: Math.floor(verifyTick / 1000) })
                      : copy.actions.verifyDeep}
                  </button>
                </div>
              </div>
              <div className="panel-body">
                <div className="row">
                  {running ? (
                    <span className="muted">{detailCopy.stopFirst}</span>
                  ) : fileBusy ? (
                    <span className="muted">{detailCopy.busyTask}</span>
                  ) : verify ? (
                    !verify.identityMatches ? (
                      <span className="bad">{detailCopy.verifyIdentity}</span>
                    ) : verify.ok ? (
                      <>
                        <span className="ok">{detailCopy.verifyOk}</span>
                        {verifyMs !== null && (
                          <span className="muted">{(verifyMs / 1000).toFixed(1)} s</span>
                        )}
                      </>
                    ) : (
                      <span className="bad">
                        {f(detailCopy.verifyBad, { count: verify.findings.length })}
                      </span>
                    )
                  ) : (
                    <span className="muted">{detailCopy.unverified}</span>
                  )}
                  {verify && <span className="muted">{formatDate(verify.checkedAt)}</span>}
                </div>
                {verify && !verify.ok && !running && !fileBusy && (
                  <div className="row verify-actions">
                    {item.isolation === 'overlay' &&
                    item.state === 'ready' &&
                    verify.identityMatches &&
                    verify.findings.length > 0 ? (
                      <button
                        className="button compact primary"
                        onClick={() => void repairFromVerify()}
                        disabled={busy}
                      >
                        {busy ? detailCopy.repairing : detailCopy.verifyRepair}
                      </button>
                    ) : (
                      <button
                        className="button compact ghost"
                        onClick={() => void openFolder('game')}
                      >
                        {detailCopy.section.openFolder}
                      </button>
                    )}
                  </div>
                )}
              </div>

              {verify && verify.findings.length > 0 && (
                <details className="findings-details">
                  <summary className="muted">
                    {f(detailCopy.verifyTechnical, { count: verify.findings.length })}
                  </summary>
                  <ul className="findings">
                    {verify.findings.slice(0, 20).map((finding) => (
                      <li key={`${finding.kind}:${finding.path}`}>
                        <span className="mono">{finding.path}</span>
                        <span className="muted">
                          {' · '}
                          {detailCopy.finding[finding.kind as keyof typeof detailCopy.finding] ??
                            finding.kind}
                        </span>
                      </li>
                    ))}
                    {verify.findings.length > 20 && (
                      <li className="muted">
                        {f(detailCopy.findingsMore, {
                          shown: 20,
                          total: verify.findings.length,
                        })}
                      </li>
                    )}
                  </ul>
                </details>
              )}
            </section>

            {/* 位置：路径与程序哈希是排障用的，堆在这里比塞进四行表格好读。 */}
            <section className="panel">
              <div className="panel-head">
                <h2 className="panel-title">{detailCopy.section.paths}</h2>
                <div className="panel-actions">
                  {caps.revealInFolder && (
                    <button
                      className="button compact ghost"
                      onClick={() => void openFolder('game')}
                    >
                      {detailCopy.section.openFolder}
                    </button>
                  )}
                  {caps.revealInFolder && (
                    <button className="button compact ghost" onClick={() => void openFolder('logs')}>
                      {copy.actions.openLogs}
                    </button>
                  )}
                </div>
              </div>
              <div className="panel-body">
                <div className="path-line">{inspection?.paths.gameRoot ?? item.gameRoot}</div>
                <div className="fact-line">
                  <span className="mono">{item.executableRelativePath}</span>
                  {inspection?.executable.sha256 && (
                    <span className="mono muted">{shortHash(inspection.executable.sha256, 12)}</span>
                  )}
                </div>
                {/* 程序身份是这一页最该被看见的安全事实：变了要说，没登记也要说。
                    以前只有宿主在 warnings 里提一句，而 warnings 里还混着状态复述。 */}
                {inspection && (
                  <div className="fact-line">
                    <span className="muted">{detailCopy.section.executable}</span>
                    {inspection.executable.changedSinceTrust ? (
                      <span className="bad">{detailCopy.trustChanged}</span>
                    ) : inspection.executable.trusted ? (
                      <span className="ok">{detailCopy.trusted}</span>
                    ) : (
                      <span className="muted">{detailCopy.untrusted}</span>
                    )}
                  </div>
                )}
                <div className="fact-line">
                  <span className="muted">{detailCopy.section.runtime}</span>
                  <span>
                    {item.runtime
                      ? inspection?.runtime.capabilities
                        ? `${detailCopy.runtimeEmuera} · ${item.runtime.id}`
                        : detailCopy.runtimeBundled
                      : detailCopy.runtimeDirect}
                  </span>
                </div>
              </div>
            </section>

            {/* 来源：只在玩家点「检查更新」时联网 —— 后台静默拉清单是另一种轮询。 */}
            <section className="panel">
              <div className="panel-head">
                <h2 className="panel-title">{detailCopy.origin.title}</h2>
                <div className="panel-actions">
                  <button
                    className="button compact ghost"
                    onClick={() => void checkUpdate()}
                    disabled={updateChecking || sourceBusy || catalogBusy}
                  >
                    {updateChecking ? detailCopy.origin.checking : detailCopy.origin.check}
                  </button>
                </div>
              </div>
              <div className="panel-body">
                {updateCheck ? (
                  <>
                    {updateCheck.entryName && (
                      <div className="fact-line">
                        <span className="muted">{detailCopy.origin.entry}</span>
                        <span>{updateCheck.entryName}</span>
                        {updateCheck.installedAt && (
                          <span className="muted">
                            {f(detailCopy.origin.installedAt, {
                              date: formatDate(updateCheck.installedAt),
                            })}
                          </span>
                        )}
                      </div>
                    )}
                    {updateCheck.state === 'update_available' && updateCheck.latestUpdatedAt && (
                      <div className="fact-line">
                        <span className="muted">
                          {f(detailCopy.origin.latestUpdatedAt, {
                            date: formatDate(updateCheck.latestUpdatedAt),
                          })}
                        </span>
                      </div>
                    )}
                    <div className="row">
                      {updateCheck.state === 'latest' && (
                        <span className="ok">{detailCopy.origin.latest}</span>
                      )}
                      {updateCheck.state === 'update_available' && (
                        <span className="bad">{detailCopy.origin.outdated}</span>
                      )}
                      {updateCheck.state === 'unknown' && (
                        <span className="muted">{originReasonText ?? detailCopy.origin.unknown}</span>
                      )}
                      {/* 推断出来的来源要标出来，不能让玩家把它当确定结论。 */}
                      {updateCheck.inferred && (
                        <span className="muted">{detailCopy.origin.inferred}</span>
                      )}
                    </div>
                    {updateCheck.inferred && (
                      <div className="row">
                        <span className="muted">{detailCopy.origin.inferredHint}</span>
                      </div>
                    )}
                    {/* 更新汇报只在有登记来源的条目上出现：一份读不到日志的入口，
                        点下去只会得到一句「没有更新汇报」，不如不给。 */}
                    {updateCheck.entryId && reportSources.includes(updateCheck.entryId) && (
                      <div className="row panel-row">
                        <button className="button compact ghost" onClick={() => setReportOpen(true)}>
                          {detailCopy.origin.changelog}
                        </button>
                        <span className="muted">{detailCopy.origin.changelogHint}</span>
                      </div>
                    )}
                    {updateCheck.state === 'unknown' && (
                      <div className="row panel-row">
                        {originActionCode === 'specify-source' && !sourceEditing && (
                          <button
                            className="button compact"
                            onClick={() => {
                              setSourceDraft('');
                              setSourceEditing(true);
                            }}
                            disabled={updateChecking || sourceBusy || catalogBusy}
                          >
                            {originActionText ?? detailCopy.origin.specifySource}
                          </button>
                        )}
                        {originActionCode === 'refresh-catalog' && (
                          <button
                            className="button compact"
                            onClick={() => void refreshCatalogAndCheck()}
                            disabled={updateChecking || sourceBusy || catalogBusy}
                          >
                            {catalogBusy
                              ? detailCopy.origin.refreshing
                              : (originActionText ?? detailCopy.origin.refreshCatalog)}
                          </button>
                        )}
                        {(originActionCode === 'retry-check' || originActionCode === null) && (
                          <button
                            className="button compact"
                            onClick={() => void checkUpdate()}
                            disabled={updateChecking || sourceBusy || catalogBusy}
                          >
                            {updateChecking
                              ? detailCopy.origin.checking
                              : (originActionText ?? detailCopy.origin.retryCheck)}
                          </button>
                        )}
                        {originActionCode === 'specify-source' && sourceEditing && (
                          <div className="origin-source-form">
                            <input
                              className="ask-input"
                              type="text"
                              value={sourceDraft}
                              autoFocus
                              maxLength={200}
                              placeholder={detailCopy.origin.sourcePlaceholder}
                              aria-label={detailCopy.origin.sourcePlaceholder}
                              onChange={(event) => setSourceDraft(event.target.value)}
                              onKeyDown={(event) => {
                                if (event.key === 'Enter') {
                                  event.preventDefault();
                                  if (!sourceBusy) void submitOrigin();
                                } else if (event.key === 'Escape') {
                                  event.preventDefault();
                                  if (sourceBusy) return;
                                  setSourceEditing(false);
                                  setSourceDraft('');
                                }
                              }}
                            />
                            <button
                              className="button compact primary"
                              onClick={() => void submitOrigin()}
                              disabled={sourceBusy || updateChecking || sourceDraft.trim().length === 0}
                            >
                              {sourceBusy ? detailCopy.origin.sourceSaving : copy.dialog.ok}
                            </button>
                            <button
                              className="button compact ghost"
                              onClick={() => {
                                setSourceEditing(false);
                                setSourceDraft('');
                              }}
                              disabled={sourceBusy}
                            >
                              {copy.actions.cancel}
                            </button>
                          </div>
                        )}
                      </div>
                    )}
                  </>
                ) : (
                  <div className="row">
                    <span className="muted">{detailCopy.origin.hint}</span>
                  </div>
                )}
              </div>
            </section>

            {/* 维护：会动实例内容或版本的动作挪到一起，删除留在最后一位。 */}
            <section className="panel">
              <div className="panel-head">
                <h2 className="panel-title">{detailCopy.section.maintenance}</h2>
              </div>
              <div className="panel-body panel-row">
                {/* 跑着的时候这一排都按不动：切版本 / 恢复 / 复制 / 移除都要在静态文件上做事。
                    灰一排而不说为什么，就是死路——一句话解释放在按钮上方。 */}
                {running && <span className="panel-note">{detailCopy.stopFirst}</span>}
                {!running && fileBusy && <span className="panel-note">{detailCopy.busyWait}</span>}
                <button
                  className="button compact"
                  onClick={() => void openBases()}
                  disabled={busy || running || fileBusy || removing}
                >
                  {copy.actions.versions}
                </button>
                <button
                  className="button compact"
                  onClick={() => void restore()}
                  disabled={busy || running || fileBusy || removing}
                >
                  {pending === 'restore' ? copy.actions.restoring : copy.actions.restore}
                </button>
                <button
                  className="button compact ghost"
                  onClick={() => void duplicate()}
                  disabled={busy || running || fileBusy || removing}
                >
                  {pending === 'duplicate' ? copy.actions.duplicating : copy.actions.duplicate}
                </button>
                <button
                  className="button compact danger"
                  onClick={() => void remove()}
                  disabled={busy || running || removing}
                >
                  {removing
                    ? f(copy.actions.removing, { percent: percentOf(activeTask) ?? 0 })
                    : copy.actions.remove}
                </button>
              </div>
            </section>
          </div>
        )}

        {tab === 'content' && (
          <ContentPanel
            instanceId={instanceId}
            revision={revision}
            running={running}
            fileBusy={fileBusy}
            koujouSupported={inspection?.instance.supportsKoujou ?? item?.supportsKoujou ?? false}
            onOpenLibrary={onBack}
          />
        )}
        {tab === 'saves' && (
          <SavesPanel
            instanceId={instanceId}
            revision={revision}
            running={running}
            canReveal={caps.revealInFolder}
          />
        )}
        {tab === 'logs' && <LogsPanel instanceId={instanceId} revision={revision} />}
      </div>

      {bases && (
        <Modal label={copy.dialog.baseVersion} onClose={() => setBases(null)}>
          <h2>{copy.dialog.baseVersion}</h2>
          {bases.length === 0 ? (
            <p className="muted">{detailCopy.basesEmpty}</p>
          ) : (
            <div className="options">
              {bases.map((base) => (
                <button
                  key={base.id}
                  className="option"
                  disabled={base.current}
                  onClick={() => void switchBase(base.id)}
                >
                  <span>{f(copy.misc.version, { version: base.version })}</span>
                  <small>
                    {/* 渠道 + commit：玩家从「版本」里挑回来的时候，靠这两格认出
                        哪一份是抢先体验版 —— 只写日期分不出稳定版和开发版。 */}
                    {base.channel === 'dev' && (
                      <span className="channel-pill is-dev">{copy.install.channel.dev}</span>
                    )}
                    {base.sha && <span className="mono">{base.sha.slice(0, 8)}</span>}
                    <span>{formatDate(base.createdAt)}</span>
                    {base.current && <span>{copy.dialog.currentVersion}</span>}
                    {base.usedBy > 1 && (
                      <span>{f(copy.dialog.usedBy, { count: base.usedBy })}</span>
                    )}
                  </small>
                </button>
              ))}
            </div>
          )}
          <button className="button ghost" onClick={() => setBases(null)}>
            {copy.actions.cancel}
          </button>
        </Modal>
      )}
      {reportOpen && updateCheck?.entryId && (
        <ChangelogDialog
          entryId={updateCheck.entryId}
          entryName={updateCheck.entryName ?? undefined}
          instanceId={instanceId}
          onClose={() => setReportOpen(false)}
        />
      )}
      {ask.node}
    </div>
  );
}
