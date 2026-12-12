/**
 * 实例详情：一个实例一个舞台，四区（概览 / 内容包 / 存档 / 日志）平铺。
 *
 * 只认 `instanceId`；所有动作回宿主命令，前端不拼路径。
 */
import { useCallback, useEffect, useState } from 'react';
import type { CSSProperties } from 'react';
import { library as libraryApi, process as processApi, tasks as taskApi } from '../api/client';
import type { BaseVersion, DiskUsage, Inspection, VerifyResult } from '../api/types';
import { useAsk } from '../components/Ask';
import Loading from '../components/Loading';
import TaskBar, { percentOf } from '../components/TaskBar';
import { copy, exitReasonText, f, stateText, taskLine } from '../copy';
import { detailCopy, isolationText, overlayModeText } from '../copy/detail';
import { launch } from '../effects/sakuga';
import { formatBytes, formatDate, shortHash } from '../lib/format';
import { toneOf } from '../lib/tone';
import { usePlatformCaps } from '../lib/caps';
import { notify } from '../store/notice';
import {
  refreshLibrary,
  refreshProcesses,
  refreshTasks,
  reportFrom,
  upsertTask,
  useLibrary,
  useProcess,
  useTaskFor,
  useTasks,
} from '../store/launcher';
import ContentPanel from './instance/ContentPanel';
import LogsPanel from './instance/LogsPanel';
import SavesPanel from './instance/SavesPanel';

type Tab = 'overview' | 'content' | 'saves' | 'logs';

const TABS: Tab[] = ['overview', 'content', 'saves', 'logs'];

export default function InstanceView({
  instanceId,
  onBack,
}: {
  instanceId: string;
  onBack: () => void;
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
  const [bases, setBases] = useState<BaseVersion[] | null>(null);
  const [usage, setUsage] = useState<DiskUsage | null>(null);
  const [busy, setBusy] = useState(false);
  /** 哪个长操作在跑：按钮上要写清楚，别让界面看起来像卡死。 */
  const [pending, setPending] = useState<'restore' | 'duplicate' | null>(null);
  const ask = useAsk();

  // 面板重取的信号：任务结束（任务中心是唯一进度源）+ 实例清单被改。
  // 只用任务不行——启停不是任务，退出后存档/日志变了却不重取，玩家看到的是启动前的读数。
  const revision = `${item?.updatedAt ?? ''}|${all.find((task) => task.instanceId === instanceId)?.endedAt ?? ''}`;
  const state = status?.state ?? item?.state ?? 'idle';
  const running = state === 'running' || state === 'starting' || state === 'stopping';
  /** 该实例身上正在跑的任务：复制 / 修复 / 移除都用它画进度，不再各自埋一颗灰按钮。 */
  const activeTask = useTaskFor(instanceId);
  const removing = activeTask?.kind === 'instance-remove';

  // 实例没了（自己被移除，或别的窗口把它移了）：详情页没有可站的地方，立刻退回库。
  // 不这样做，玩家会看到一张「实例不存在」的黄纸，而下面每个按钮仍然可点。
  useEffect(() => {
    if (loaded && !item) onBack();
  }, [loaded, item, onBack]);

  /** 实例已经不在了就别再发请求：那只会刷出一屏「实例不存在」。 */
  const gone = loaded && !item;

  const load = useCallback(async () => {
    // 实例已经从库里消失了就别再问：那只会刷出一条「实例不存在」的错误面，
    // 而页面马上就要退回库，玩家看到的是一句莫名其妙的红字。
    if (gone) return;
    try {
      setInspection(await libraryApi.get(instanceId));
    } catch (raw) {
      reportFrom(raw);
    }
  }, [instanceId, gone]);

  useEffect(() => {
    void load();
  }, [load, revision]);

  // 占用单独取：它要遍历实例目录，不该把详情页首帧一起拖住。
  useEffect(() => {
    if (gone) return;
    let alive = true;
    setUsage(null);
    void libraryApi
      .usage(instanceId)
      .then((value) => {
        if (alive) setUsage(value);
      })
      .catch(() => {
        if (alive) setUsage(null);
      });
    return () => {
      alive = false;
    };
  }, [instanceId, revision, gone]);

  // 换实例就把上一台的校验结论摘掉：那是别人的文件。
  useEffect(() => {
    setVerify(null);
    setVerifyMs(null);
  }, [instanceId]);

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
    setBusy(true);
    setVerifyBusy(deep ? 'deep' : 'quick');
    const startedAt = performance.now();
    try {
      setVerify(await libraryApi.verify(instanceId, deep));
      setVerifyMs(performance.now() - startedAt);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
      setVerifyBusy(null);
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
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const restore = async () => {
    if (!(await ask.confirm(copy.confirm.restore))) return;
    setBusy(true);
    setPending('restore');
    try {
      const points = await libraryApi.restorePoints(instanceId);
      if (points.length === 0) {
        reportFrom({ message: copy.errors.noRestorePoint });
        return;
      }
      await libraryApi.restoreLast(instanceId);
      await Promise.all([refreshLibrary(), refreshTasks()]);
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
      await libraryApi.duplicate(instanceId);
      await Promise.all([refreshLibrary(), refreshTasks()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
      setPending(null);
    }
  };

  const rename = async () => {
    if (!item) return;
    const next = await ask.prompt(detailCopy.renamePrompt, item.name);
    if (next === null) return;
    const name = next.trim();
    if (!name || name === item.name) return;
    setBusy(true);
    try {
      await libraryApi.update(instanceId, { name });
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

  const remove = async () => {
    if (!item) return;
    if (!(await ask.confirm(f(detailCopy.removeConfirm, { name: item.name })))) return;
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
    }
  };

  if (!item) {
    return (
      <div className="view">
        <Loading variant="detail" />
      </div>
    );
  }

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
              disabled={busy || removing}
            >
              {busy ? detailCopy.repairing : detailCopy.repair}
            </button>
          ) : (
            <button
              className={running ? 'button' : 'button primary launch'}
              onClick={(event) => void toggle(event.currentTarget)}
              disabled={busy || removing || (item.state !== 'ready' && !running)}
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

      <nav className="tabs" role="tablist">
        {TABS.map((entry) => (
          <button
            key={entry}
            role="tab"
            aria-selected={tab === entry}
            className={tab === entry ? 'tab is-active' : 'tab'}
            onClick={() => setTab(entry)}
          >
            {detailCopy.tabs[entry]}
          </button>
        ))}
      </nav>

      <div className="tab-body">
        {tab === 'overview' && (
          <div className="stack">
            {item.state === 'incomplete' && (
              <ul className="warns">
                <li>{detailCopy.incompleteHint}</li>
              </ul>
            )}

            {inspection && inspection.warnings.length > 0 && (
              <ul className="warns">
                {inspection.warnings.map((warning) => (
                  <li key={warning}>{warning}</li>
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
                  {item.lastLaunchedAt ? formatDate(item.lastLaunchedAt) : '—'}
                </span>
              </div>
              <div className="tile">
                <span className="tile-label">{detailCopy.section.lastExit}</span>
                <span className="tile-value">
                  {item.lastExit ? exitReasonText(item.lastExit.reason) : '—'}
                </span>
                {item.lastExit && (
                  <span className="tile-hint">{formatDate(item.lastExit.endedAt)}</span>
                )}
              </div>
            </div>

            {/* 校验：结论、问题清单、两个入口放同一块，别让结论和按钮隔半屏。 */}
            <section className="panel">
              <div className="panel-head">
                <h2 className="panel-title">{detailCopy.section.verify}</h2>
                <div className="panel-actions">
                  <button
                    className="button compact"
                    onClick={() => void runVerify(false)}
                    disabled={busy}
                  >
                    {verifyBusy === 'quick' ? detailCopy.verifying : copy.actions.verify}
                  </button>
                  <button
                    className="button compact ghost"
                    onClick={() => void runVerify(true)}
                    disabled={busy}
                  >
                    {verifyBusy === 'deep' ? detailCopy.verifying : copy.actions.verifyDeep}
                  </button>
                </div>
              </div>
              <div className="panel-body">
                {verify ? (
                  verify.ok ? (
                    <>
                      <span className="ok">{detailCopy.verifyOk}</span>
                      {verifyMs !== null && (
                        <span className="muted"> · {(verifyMs / 1000).toFixed(1)} s</span>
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
              </div>

              {verify && verify.findings.length > 0 && (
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
                  <span className="mono">{item.executable.relativePath}</span>
                  {inspection?.executable.sha256 && (
                    <span className="mono muted">{shortHash(inspection.executable.sha256, 12)}</span>
                  )}
                </div>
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

            {/* 维护：会动实例内容或版本的动作挪到一起，删除留在最后一位。 */}
            <section className="panel">
              <div className="panel-head">
                <h2 className="panel-title">{detailCopy.section.maintenance}</h2>
              </div>
              <div className="panel-body panel-row">
                <button className="button compact" onClick={() => void openBases()} disabled={busy || running || removing}>
                  {copy.actions.versions}
                </button>
                <button className="button compact" onClick={() => void restore()} disabled={busy || running || removing}>
                  {pending === 'restore' ? copy.actions.restoring : copy.actions.restore}
                </button>
                <button
                  className="button compact ghost"
                  onClick={() => void duplicate()}
                  disabled={busy || removing}
                >
                  {pending === 'duplicate' ? copy.actions.duplicating : copy.actions.duplicate}
                </button>
                <button
                  className="button compact danger"
                  onClick={() => void remove()}
                  disabled={busy || removing}
                >
                  {removing
                    ? f(copy.actions.removing, { percent: percentOf(activeTask) ?? 0 })
                    : copy.actions.remove}
                </button>
              </div>
            </section>
          </div>
        )}

        {tab === 'content' && <ContentPanel instanceId={instanceId} revision={revision} running={running} />}
        {tab === 'saves' && <SavesPanel instanceId={instanceId} revision={revision} running={running} />}
        {tab === 'logs' && <LogsPanel instanceId={instanceId} revision={revision} />}
      </div>

      {bases && (
        <div className="overlay" role="dialog" aria-modal="true">
          <div className="dialog">
            <h2>{copy.dialog.baseVersion}</h2>
            <div className="options">
              {bases.length === 0 && <div className="muted">{copy.errors.noRestorePoint}</div>}
              {bases.map((base) => (
                <button
                  key={base.id}
                  className="option"
                  disabled={base.current}
                  onClick={() => void switchBase(base.id)}
                >
                  <span>{f(copy.misc.version, { version: base.version })}</span>
                  <small>
                    <span>{formatDate(base.createdAt)}</span>
                    {base.current && <span>{copy.dialog.currentVersion}</span>}
                    {base.usedBy > 1 && (
                      <span>{f(copy.dialog.usedBy, { count: base.usedBy })}</span>
                    )}
                  </small>
                </button>
              ))}
            </div>
            <button className="button ghost" onClick={() => setBases(null)}>
              {copy.actions.cancel}
            </button>
          </div>
        </div>
      )}
      {ask.node}
    </div>
  );
}
