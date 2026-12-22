/**
 * 壳：图标栏 + 标题栏 + 一个舞台 + 一条错误面。
 *
 * 窗口没有系统边框（`decorations:false`）：标题栏是我们画的，所以拖动、
 * 双击最大化、三个按钮、F11 全屏都得自己接。窗口形态只信宿主回的
 * `{maximized, fullscreen}`，CSS 按这两个布尔值收边——样式仍然只有一份。
 *
 */
import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { MouseEvent as ReactMouseEvent } from 'react';
import { copy, errorHeadline, f } from './copy';
import { useLocale } from './copy/locale';
import { process as processApi, runtime as runtimeApi } from './api/client';
import {
  bootstrap,
  reportError,
  reportFrom,
  useErrorNotice,
  useActiveTaskCount,
  useInstanceName,
} from './store/launcher';
import { useAsk } from './components/Ask';
import Loading from './components/Loading';
import Notices from './components/Notices';
import {
  checkWorkshopUpdates,
  useWorkshopUpdateDot,
  useWorkshopUpdates,
  workshopUpdateCount,
} from './store/workshopUpdates';
import TooltipLayer from './components/Tooltip';
import ContextMenuLayer from './components/ContextMenu';
import HelperDownloadDialog from './components/HelperDownloadDialog';
import HelperRequiredDialog from './components/HelperRequiredDialog';
import { useActiveHelperDownloadCount } from './lib/helperDownload';
import { useTheme } from './theme/ThemeProvider';
import {
  IconBack,
  IconFullscreen,
  IconFullscreenExit,
  IconGear,
  IconLibrary,
  IconTasks,
  IconUpdate,
  IconWinClose,
  IconWinMaximize,
  IconWinMinimize,
  IconWinRestore,
  IconWorkshop,
} from './components/icons';
import ThemeMenu from './components/ThemeMenu';
import type { ThemeId } from './theme/themes';
import {
  checkInBackground,
  markUpdateSeen,
  refreshUpdateState,
  selectUpdateDot,
  selectUpdateVersion,
  SILENT_CHECK_DELAY_MS,
  updateSupported,
  useUpdateStore,
} from './lib/updater';
import { frameSupported, primeMinimize, useWindowState } from './lib/window';
import { motionOn } from './lib/motion';
import { markStartup } from './lib/startup-perf';
import brand from './assets/brand.png';
import type { WorkshopIntent } from './views/WorkshopView';

const LibraryView = lazy(() => import('./views/LibraryView'));
const InstanceView = lazy(() => import('./views/InstanceView'));
const TasksView = lazy(() => import('./views/TasksView'));
const WorkshopView = lazy(() => import('./views/WorkshopView'));
const SettingsView = lazy(() => import('./views/SettingsView'));
const UpdateDialog = lazy(() => import('./components/UpdateDialog'));

export type Route =
  | { kind: 'library' }
  | { kind: 'workshop' }
  | { kind: 'instance'; id: string }
  | { kind: 'tasks' }
  | { kind: 'settings' };

export function ErrorNotice({
  routeKind,
  instanceId,
  onOpenWorkshop,
  onRecheckWorkshop,
}: {
  routeKind: Route['kind'];
  instanceId?: string;
  onOpenWorkshop: (instanceId?: string) => void;
  onRecheckWorkshop: () => void;
}) {
  const error = useErrorNotice();
  if (!error) return null;
  // 缺 .NET 是玩家自己能解决的一件事：给一句能照做的话，再给一个能点的动作。
  // 依赖/冲突类：工坊页内给「重新检查」（重跑当前源同步）；其余页面给「打开工坊」
  // （跳工坊并预选实例，去补装依赖或处理冲突包）。其余错误码不挂动作——不知道该让
  // 玩家干什么时，挂一个"重试"只是安慰。
  const dotnet = error.code === 'LAUNCHER_DOTNET_MISSING';
  const dotnetMessage = error.message ?? '';
  const framework35 = dotnet && dotnetMessage.includes('3.5');
  const framework4 = dotnet && !framework35 && dotnetMessage.includes('Framework');
  const dotnetHeadline = framework35
    ? copy.errors.dotnetFramework35Missing
    : framework4
      ? copy.errors.dotnetFrameworkMissing
      : errorHeadline(error);
  const dotnetAction = framework35
    ? copy.actions.installDotnet35
    : framework4
      ? copy.actions.installDotnetFramework
      : copy.actions.installDotnet;
  const dotnetTarget = framework35
    ? 'dotnet-framework35'
    : framework4
      ? 'dotnet-framework4'
      : 'dotnet-desktop';
  const dependency =
    error.code === 'LAUNCHER_PLUGIN_DEPENDENCY' || error.code === 'LAUNCHER_CONTENT_CONFLICT';
  const onWorkshop = routeKind === 'workshop';
  return (
    <div className="notice" role="alert">
      <div className="notice-line">
        {/* 主行只认错误码对应的本地文案；宿主 message 是原始排障串，只能进技术详情。 */}
        <span className="notice-text">{dotnet ? dotnetHeadline : errorHeadline(error)}</span>
        {dotnet && (
          <button
            className="ghost tiny"
            onClick={() => {
              void runtimeApi.download(dotnetTarget).catch((raw) => reportFrom(raw));
            }}
          >
            {dotnetAction}
          </button>
        )}
        {dependency && (
          <button
            className="ghost tiny"
            onClick={() => {
              if (onWorkshop) onRecheckWorkshop();
              else onOpenWorkshop(instanceId);
            }}
          >
            {onWorkshop ? copy.actions.recheck : copy.actions.openWorkshop}
          </button>
        )}
        <button className="ghost tiny" onClick={() => reportError(null)}>
          {copy.actions.close}
        </button>
      </div>
      {(error.detail || error.message) && (
        <details className="detail">
          <summary>{copy.misc.details}</summary>
          <pre>{[error.message, error.detail].filter(Boolean).join('\n\n')}</pre>
        </details>
      )}
    </div>
  );
}

function ThemeFan({ themes, accent = true }: { themes: ThemeId[]; accent?: boolean }) {
  return (
    <span className="theme-fan" aria-hidden="true">
      <i className="fan-card is-paper">
        <span className="fan-fill" data-theme={themes[0]} />
      </i>
      <i className="fan-card is-tab">
        {/* 只有"填充"进预览主题的作用域：边框与硬投影必须留在当前主题的墨，
            否则深色主题的 44% 白墨线画在浅色图标栏上就是一条看不见的边。 */}
        <span
          className={accent ? 'fan-fill is-accent' : 'fan-fill'}
          data-theme={themes[themes.length - 1]}
        />
      </i>
    </span>
  );
}

function ThemeGlyph({ pref, theme }: { pref: 'system' | ThemeId; theme: ThemeId }) {
  if (pref === 'system') return <ThemeFan themes={['ice', 'midnight']} accent={false} />;
  return <ThemeFan themes={[theme]} />;
}

export default function App() {
  const locale = useLocale();
  const [route, setRoute] = useState<Route>(() => {
    if (!import.meta.env.DEV) return { kind: 'library' };
    const target = new URLSearchParams(location.search).get('route');
    if (target === 'tasks' || target === 'workshop' || target === 'settings') {
      return { kind: target };
    }
    if (target) return { kind: 'instance', id: target };
    return { kind: 'library' };
  });
  const { confirm: askConfirm, node: askNode } = useAsk();
  const [updateOpen, setUpdateOpen] = useState(false);
  const { pref, theme } = useTheme();
  const [themeAnchor, setThemeAnchor] = useState<HTMLElement | null>(null);
  const closeThemeMenu = useCallback(() => setThemeAnchor(null), []);
  // 壳只取两件**标量**：当前实例的名字、还在跑的任务数。
  // 以前这里订阅的是整份 `items` 与 `tasks`，于是每次进度事件（10 Hz）都换新引用，
  // 图标栏、标题栏和**当前整页**跟着重渲染一遍——装包时切页发顿，根因在这里。
  const instanceName = useInstanceName(route.kind === 'instance' ? route.id : null);
  const working = useActiveTaskCount() + useActiveHelperDownloadCount();
  const updateStore = useUpdateStore();
  const updateDot = selectUpdateDot(updateStore);
  const updateVersion = selectUpdateVersion(updateStore);
  const workshopState = useWorkshopUpdates();
  const workshopCount = workshopUpdateCount(workshopState);
  const workshopDot = useWorkshopUpdateDot();
  const { state: frameState, act: frameAct } = useWindowState();

  /**
   * 舞台的滚动位置按"路由"各记一份：从滚到一半的库页点进详情，返回时该回到原处；
   * 新开的详情页必须从顶部开始。舞台是同一个元素、切换只换里面的视图，浏览器不会
   * 替我们做这件事——不记就是"滚到底点详情，详情页从中间打开"。
   *
   * 记忆点在**切换那一刻**读：等 React 提交后再读，scrollTop 早被新内容的高度夹小了。
   * 恢复用 `useLayoutEffect`（首帧就位，不闪一帧顶部再跳）；懒载 chunk 首次到达时
   * 该路由还没有记忆值，落回 0 正好是"从顶部开始"。
   */
  const stageRef = useRef<HTMLElement | null>(null);
  const scrollMemory = useRef(new Map<string, number>());
  /** 换页前那一个 `.view`（见 `navigate`）：它会在新页面挂上来之前多活一两帧。 */
  const prevView = useRef<HTMLElement | null>(null);
  const routeKey = route.kind === 'instance' ? `instance:${route.id}` : route.kind;

  // 开发期把当前路由挂到根元素上：路由是 React 状态、不写 URL，`tools/debug.mjs scene`
  // 换场景时只能读 URL 的 `?route=`——点进详情后再切场景就会掉回库页。
  useEffect(() => {
    if (!import.meta.env.DEV) return;
    document.documentElement.dataset.route = routeKey;
  }, [routeKey]);

  const navigate = useCallback(
    (next: Route) => {
      const stage = stageRef.current;
      if (stage) {
        scrollMemory.current.set(routeKey, stage.scrollTop);
        // 换页前一帧那张纸：新页面挂上来之前它会多活一两帧，别把它当成"新的一页"去弹。
        prevView.current = stage.querySelector<HTMLElement>('.view');
      }
      setRoute(next);
    },
    [routeKey],
  );

  const [workshopIntent, setWorkshopIntent] = useState<WorkshopIntent | null>(null);
  const [workshopRecheck, setWorkshopRecheck] = useState(0);
  const openWorkshop = useCallback(
    (instanceId?: string) => {
      setWorkshopIntent({ nonce: Date.now(), instanceId });
      navigate({ kind: 'workshop' });
    },
    [navigate],
  );
  const consumeWorkshopIntent = useCallback(() => setWorkshopIntent(null), []);
  const recheckWorkshop = useCallback(() => setWorkshopRecheck((n) => n + 1), []);

  useLayoutEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const target = scrollMemory.current.get(routeKey) ?? 0;
    stage.scrollTop = target;
    if (target === 0) return;
    // 懒载视图的首帧只有 fallback：内容高度还没长出来时，浏览器会把 scrollTop 夹回 0。
    // 下一帧再补一次，且只在"确实被夹住了"时补——已经站住的位置不重设，免得打断惯性滚动。
    const frame = requestAnimationFrame(() => {
      if (stageRef.current === stage && stage.scrollTop === 0) stage.scrollTop = target;
    });
    return () => cancelAnimationFrame(frame);
  }, [routeKey]);

  /**
   * 换页那一拍的回弹（`effects/jelly.ts`）：库页是落地的那一页，不弹；其余页面都被"端上来"。
   *
   * 懒载视图的首帧只有 fallback——对着加载态弹一下，等真正内容挂上来又纹丝不动，
   * 比不弹更糟。所以等 `.view` 真的出现在舞台里再放：先立刻试一次（chunk 已在缓存时
   * 没有 mutation 可等），没有就守着 DOM 变更，2 s 还没等到就放弃。
   */
  const jellyStop = useRef<(() => void) | null>(null);
  useEffect(() => {
    jellyStop.current?.();
    jellyStop.current = null;
    if (routeKey === 'library' || !motionOn('jelly')) return;
    const stage = stageRef.current;
    if (!stage) return;

    /**
     * 等它站稳再放：懒载视图在 chunk 到齐那一刻会**重挂一次**（先 fallback、再真内容），
     * 对着前一个节点起手，等画面真正出现时那个节点已经不在 DOM 里了——class 和内联
     * transform 全落在被丢掉的那张纸上，屏幕上什么都没有。所以要求同一个节点连续两帧
     * 都在，才认它是这一页。
     */
    let frame = 0;
    let last: HTMLElement | null = null;
    let seen: HTMLElement | null = null;
    let stable = 0;
    let cancelled = false;
    const deadline = performance.now() + 1600;

    const poll = () => {
      const view = stage.querySelector<HTMLElement>('.view');
      stable = view && view === seen ? stable + 1 : 0;
      seen = view;
      // 同一节点连续两帧、且不是换页前那张纸——两个条件都满足才是"新的一页站稳了"。
      if (view && stable >= 1 && view !== last && view !== prevView.current) {
        last = view;
        jellyStop.current?.();
        // 弹簧库只在非库页换页时才用：动态加载，不占首屏解析；加载失败也不影响换页。
        void import('./effects/jelly')
          .then(({ jelly }) => {
            if (cancelled) return;
            jellyStop.current?.();
            jellyStop.current = jelly(view);
          })
          .catch(() => undefined);
        return;
      }
      if (performance.now() < deadline) frame = requestAnimationFrame(poll);
    };
    frame = requestAnimationFrame(poll);

    return () => {
      cancelled = true;
      cancelAnimationFrame(frame);
      jellyStop.current?.();
      jellyStop.current = null;
    };
  }, [routeKey]);

  const prefName = copy.theme[pref];
  const themeLabel =
    pref === 'system'
      ? f(copy.theme.systemNow, { name: copy.theme[theme] })
      : f(copy.theme.switch, { name: prefName });

  useEffect(() => {
    markStartup('app_mount');
    // 窗口以 visible:false 起步：等到 React 首帧真的画到屏上才亮窗，而不是干等任务栏。
    // 不等数据——库页有骨架/占位，先看见界面比先看见数据重要；宿主那 1 秒兜底只管前端崩掉的情况。
    let shown = false;
    const show = () => {
      if (shown) return;
      shown = true;
      markStartup('app_show_invoke');
      void processApi.ready().catch(() => undefined);
    };
    const frame = requestAnimationFrame(() => requestAnimationFrame(show));
    // 双帧在冷 WebView2 上也可能被拖到两秒后；800 ms 先亮窗，比宿主那 1 秒兜底早一点。
    const timer = window.setTimeout(show, 800);
    void bootstrap().catch(() => undefined);
    return () => {
      cancelAnimationFrame(frame);
      window.clearTimeout(timer);
    };
  }, []);

  useEffect(() => {
    if (!updateSupported()) return;
    void refreshUpdateState();
  }, []);

  /**
   * 空闲时把另外四页的代码块取下来。
   *
   * 不预取的话，第一次点进某一页要现场下载 + 解析 chunk：玩家先看到骨架，
   * 下一帧才换成内容，读起来就是"页面出现时卡一下"。这段开销本来就要付，
   * 挪到首帧之后没人等的时刻付，切页就只剩一次 React 挂载。
   *
   * 顺序照导航顺序：玩家最可能先点实例，再点任务，最后才进设置。
   * 一条 `requestIdleCallback` 一个视图，不在同一个空闲帧里抢主线程。
   */
  useEffect(() => {
    const queue = [
      () => import('./views/InstanceView'),
      () => import('./views/TasksView'),
      () => import('./views/WorkshopView'),
      () => import('./views/SettingsView'),
    ];
    const idle: (cb: () => void) => number =
      typeof window.requestIdleCallback === 'function'
        ? (cb) => window.requestIdleCallback(cb, { timeout: 2500 })
        : (cb) => window.setTimeout(cb, 300);
    let cancelled = false;
    let handle = 0;
    const step = () => {
      const next = queue.shift();
      if (cancelled || !next) return;
      void next()
        .catch(() => undefined) // 预取失败不影响真跳转：那一次 lazy() 会自己再试。
        .finally(() => {
          if (!cancelled) handle = idle(step);
        });
    };
    handle = idle(step);
    return () => {
      cancelled = true;
      if (typeof window.cancelIdleCallback === 'function') window.cancelIdleCallback(handle);
      else window.clearTimeout(handle);
    };
  }, []);

  // 每次启动静默查一次更新：首帧后再动手，冷启动路径仍然零网络。
  // 查到新版直接弹更新面板，是否更新交给玩家（跳过版本宿主已过滤，不会重复弹）；
  // 失败静默——断网 / 代理没开不弹错，红点由 store 兜底。
  useEffect(() => {
    if (!updateSupported()) return;
    const timer = window.setTimeout(() => {
      void checkInBackground().then((result) => {
        if (result?.phase === 'available' && result.version) setUpdateOpen(true);
      });
    }, SILENT_CHECK_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, []);

  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let alive = true;
    void (async () => {
      const { listen } = await import('@tauri-apps/api/event').catch(() => ({ listen: null }));
      if (!listen || !alive) return;
      try {
        unlisten = await listen<{ count: number }>('baka:launcher-close', async (event) => {
          const count = event.payload?.count ?? 0;
          // 关窗会连带结束游戏进程：这是不可逆的那一类，确认键该是实心红。
          if (await askConfirm(f(copy.dialog.closeRunning, { count }), { danger: true })) {
            await processApi.close().catch(() => undefined);
          }
        });
      } catch {
      }
      if (!alive) unlisten?.();
    })();
    return () => {
      alive = false;
      unlisten?.();
    };
  }, [askConfirm]);

  // Esc 返回：详情页是二级页，退回上一级是唯一"安全"的退路。
  // 有确认框/对话框开着时不抢 Esc——那是它们的取消键。
  // 无边框窗口之后多一层：全屏时 Esc 先退出全屏，别一按就把玩家从详情页弹回库。
  // F11 跟系统一致：进/出全屏。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'F11') {
        event.preventDefault();
        frameAct('toggle_fullscreen');
        return;
      }
      if (event.key !== 'Escape') return;
      if (document.querySelector('.ask-backdrop, .overlay')) return;
      if (frameState.fullscreen) {
        frameAct('toggle_fullscreen');
        return;
      }
      if (route.kind === 'instance') navigate({ kind: 'library' });
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [frameAct, frameState.fullscreen, navigate, route.kind]);

  // 进入工坊视图才触发更新检查：宿主 TTL 内零网络，冷启动不发起（AGENTS §3）。
  useEffect(() => {
    if (route.kind !== 'workshop') return;
    void checkWorkshopUpdates(false);
  }, [route.kind]);

  const onLibrary = route.kind === 'library' || route.kind === 'instance';
  const title =
    route.kind === 'instance'
      ? (instanceName ?? copy.nav.library)
      : route.kind === 'workshop'
        ? copy.nav.workshop
        : route.kind === 'tasks'
          ? copy.nav.tasks
          : route.kind === 'settings'
            ? copy.nav.settings
            : copy.nav.library;

  /**
   * 拖动窗口自己接，**不用 `data-tauri-drag-region`**。
   *
   * 那个属性靠宿主注入的 document 级 `mousedown` 监听消费：一命中就进原生拖动
   * 循环，`mouseup` 再也回不到页面，于是标题栏里所有按钮的 `onClick` 一起哑掉。
   * 真机症状就是"点最小化毫无反应、神灯动画也不播"，而且窗口最大化时稳定复现。
   * 现在只在**按到空白处**时拖动：按钮、链接、输入框一律放行。
   */
  const onDragHandle = useCallback(
    (event: ReactMouseEvent<HTMLElement>) => {
      if (event.button !== 0) return;
      const target = event.target as HTMLElement;
      if (target.closest('button, a, input, select, textarea, [data-no-drag]')) return;
      if (event.detail >= 2) {
        frameAct('toggle_maximize');
        return;
      }
      frameAct('drag');
    },
    [frameAct],
  );

  return (
    <div
      className={[
        'shell',
        frameState.maximized ? 'is-maximized' : '',
        frameState.fullscreen ? 'is-fullscreen' : '',
      ]
        .filter(Boolean)
        .join(' ')}
    >
      <nav className="rail" aria-label={copy.app.title}>
        {/* 图标就是品牌：原先那个 `ば` 只是占位。整块当拖动柄，
            图片本身不吃鼠标事件，否则按在图上拖不动窗口。 */}
        <div
          className="brand"
          onMouseDown={onDragHandle}
          data-tip={copy.app.tagline}
          data-tip-pos="right"
        >
          <img src={brand} alt="" width={32} height={32} draggable={false} />
        </div>

        <button
          className={onLibrary ? 'rail-item is-active' : 'rail-item'}
          aria-current={onLibrary}
          aria-label={copy.nav.library}
          data-tip={copy.nav.library}
          data-tip-pos="right"
          onClick={() => navigate({ kind: 'library' })}
        >
          <IconLibrary />
        </button>
        <button
          className={[
            'rail-item',
            route.kind === 'workshop' ? 'is-active' : '',
            workshopDot ? 'has-dot is-update' : '',
          ]
            .filter(Boolean)
            .join(' ')}
          aria-current={route.kind === 'workshop'}
          aria-label={
            workshopDot ? f(copy.notice.workshopUpdates, { count: workshopCount }) : copy.nav.workshop
          }
          data-tip={
            workshopDot ? f(copy.notice.workshopUpdates, { count: workshopCount }) : copy.nav.workshop
          }
          data-tip-pos="right"
          onClick={() => navigate({ kind: 'workshop' })}
        >
          <IconWorkshop />
        </button>
        <button
          className={[
            'rail-item',
            route.kind === 'tasks' ? 'is-active' : '',
            working > 0 && route.kind !== 'tasks' ? 'has-dot' : '',
          ]
            .filter(Boolean)
            .join(' ')}
          aria-current={route.kind === 'tasks'}
          aria-label={copy.nav.tasks}
          data-tip={working > 0 ? f(copy.nav.tasksWorking, { count: working }) : copy.nav.tasks}
          data-tip-pos="right"
          onClick={() => navigate({ kind: 'tasks' })}
        >
          <IconTasks />
        </button>

        <div className="rail-tail">
          {updateSupported() && (
            <button
              type="button"
              className={updateDot ? 'rail-item has-dot' : 'rail-item'}
              data-tip={
                updateDot && updateVersion
                  ? f(copy.update.checkNew, { version: updateVersion })
                  : copy.update.check
              }
              data-tip-pos="right"
              aria-label={copy.update.check}
              onClick={() => {
                setUpdateOpen(true);
                markUpdateSeen();
              }}
            >
              <IconUpdate />
            </button>
          )}
          <button
            type="button"
            className="rail-item"
            data-tip={themeLabel}
            data-tip-pos="right"
            aria-label={themeLabel}
            aria-haspopup="menu"
            aria-expanded={themeAnchor !== null}
            onClick={(event) => {
              const anchor = event.currentTarget;
              setThemeAnchor((current) => (current ? null : anchor));
            }}
          >
            <ThemeGlyph pref={pref} theme={theme} />
          </button>
          <button
            type="button"
            className={route.kind === 'settings' ? 'rail-item is-active' : 'rail-item'}
            aria-current={route.kind === 'settings'}
            aria-label={copy.nav.settings}
            data-tip={copy.nav.settings}
            data-tip-pos="right"
            onClick={() => navigate({ kind: 'settings' })}
          >
            <IconGear />
          </button>
        </div>
      </nav>

      <div className="body">
        <header className="topbar" onMouseDown={onDragHandle}>
          {route.kind === 'instance' && (
            <button
              className="topbar-back"
              onClick={() => navigate({ kind: 'library' })}
              aria-label={f(copy.actions.backTo, { target: copy.nav.library })}
            >
              <IconBack />
              <span className="topbar-back-label">{copy.nav.library}</span>
            </button>
          )}
          <h1
            className="topbar-title"
            key={title}
            data-tip={title}
            data-tip-pos="bottom"
          >
            {title}
          </h1>
          <div className="topbar-tail">
            {working > 0 && (
              <button
                className="topbar-chip"
                onClick={() => navigate({ kind: 'tasks' })}
                data-tip={copy.nav.tasks}
                data-tip-pos="bottom"
              >
                <span className="topbar-dot" aria-hidden="true" />
                {f(copy.tasks.count, { count: working })}
              </button>
            )}
            {frameSupported() && (
              <div className="win-controls">
                <button
                  type="button"
                  className="win-btn"
                  data-tip={
                    frameState.fullscreen ? copy.window.exitFullscreen : copy.window.fullscreen
                  }
                  data-tip-pos="bottom"
                  aria-label={
                    frameState.fullscreen ? copy.window.exitFullscreen : copy.window.fullscreen
                  }
                  onClick={() => frameAct('toggle_fullscreen')}
                >
                  {frameState.fullscreen ? <IconFullscreenExit /> : <IconFullscreen />}
                </button>
                <button
                  type="button"
                  className="win-btn is-min"
                  data-tip={copy.window.minimize}
                  data-tip-pos="bottom"
                  aria-label={copy.window.minimize}
                  onPointerDown={primeMinimize}
                  onClick={() => frameAct('minimize')}
                >
                  <IconWinMinimize />
                </button>
                <button
                  type="button"
                  className="win-btn is-max"
                  data-tip={frameState.maximized ? copy.window.restore : copy.window.maximize}
                  data-tip-pos="bottom"
                  aria-label={frameState.maximized ? copy.window.restore : copy.window.maximize}
                  onClick={() => frameAct('toggle_maximize')}
                >
                  {frameState.maximized ? <IconWinRestore /> : <IconWinMaximize />}
                </button>
                <button
                  type="button"
                  className="win-btn is-close"
                  data-tip={copy.window.close}
                  data-tip-pos="bottom"
                  aria-label={copy.window.close}
                  onClick={() => frameAct('close')}
                >
                  <IconWinClose />
                </button>
              </div>
            )}
          </div>
        </header>

        <main className="stage" ref={stageRef}>
          <Suspense
            fallback={
              route.kind === 'library' ? (
                <Loading variant="library" />
              ) : route.kind === 'instance' ? (
                <Loading variant="detail" />
              ) : (
                <Loading />
              )
            }
          >
            {route.kind === 'library' && (
              <LibraryView
                key={locale}
                onOpen={(id) => navigate({ kind: 'instance', id })}
              />
            )}
            {route.kind === 'instance' && (
              <InstanceView
                key={`${route.id}:${locale}`}
                instanceId={route.id}
                onBack={() => navigate({ kind: 'library' })}
                onOpen={(id) => navigate({ kind: 'instance', id })}
              />
            )}
            {route.kind === 'tasks' && (
              <TasksView key={locale} onGoLibrary={() => navigate({ kind: 'library' })} />
            )}
            {route.kind === 'workshop' && (
              <WorkshopView
                key={locale}
                onGoLibrary={() => navigate({ kind: 'library' })}
                intent={workshopIntent}
                recheckNonce={workshopRecheck}
                onIntentConsumed={consumeWorkshopIntent}
              />
            )}
            {route.kind === 'settings' && (
              <SettingsView
                onCheckUpdate={() => {
                  setUpdateOpen(true);
                  markUpdateSeen();
                }}
              />
            )}
          </Suspense>
        </main>
      </div>

      <ErrorNotice
        routeKind={route.kind}
        instanceId={route.kind === 'instance' ? route.id : undefined}
        onOpenWorkshop={openWorkshop}
        onRecheckWorkshop={recheckWorkshop}
      />
      <Notices onOpenWorkshop={() => navigate({ kind: 'workshop' })} />
      {askNode}
      {themeAnchor && <ThemeMenu anchor={themeAnchor} onClose={closeThemeMenu} />}
      <TooltipLayer />
      <HelperDownloadDialog />
      <HelperRequiredDialog />
      <ContextMenuLayer />
      {updateOpen && (
        <Suspense fallback={null}>
          <UpdateDialog onClose={() => setUpdateOpen(false)} />
        </Suspense>
      )}
    </div>
  );
}
