/**
 * 壳：图标栏 + 顶栏 + 一个舞台 + 一条错误面。
 *
 * 布局照搬成熟启动器的骨架：左边只放图标（导航是肌肉记忆，不是阅读材料），
 * 页面标题提到顶栏——那是眼睛最先落到的地方，也让内容区不再被标题吃掉一行。
 * 路由不引库：四个视图靠一个联合类型切换；实例详情与任务中心代码分割，
 * 首屏只加载库（主包预算 ≤250 KB raw）。
 */
import { lazy, Suspense, useEffect, useState } from 'react';
import { copy, errorHeadline, f } from './copy';
import { process as processApi } from './api/client';
import { bootstrap, reportError, useLibrary, useTasks } from './store/launcher';
import { useAsk } from './components/Ask';
import Loading from './components/Loading';
import { useTheme } from './theme/ThemeProvider';
import {
  IconBack,
  IconLibrary,
  IconMonitor,
  IconMoon,
  IconMoonNight,
  IconSun,
  IconTasks,
  IconUpdate,
  IconWorkshop,
} from './components/icons';
import { checkInBackground, SILENT_CHECK_DELAY_MS, updateSupported } from './lib/updater';
import type { UpdateInfo } from './lib/updater';

const LibraryView = lazy(() => import('./views/LibraryView'));
const InstanceView = lazy(() => import('./views/InstanceView'));
const TasksView = lazy(() => import('./views/TasksView'));
const WorkshopView = lazy(() => import('./views/WorkshopView'));
// 更新面板只在玩家点开时才加载：不点的人一个字节都不付。
const UpdateDialog = lazy(() => import('./components/UpdateDialog'));

export type Route =
  | { kind: 'library' }
  | { kind: 'workshop' }
  | { kind: 'instance'; id: string }
  | { kind: 'tasks' };

export function ErrorNotice() {
  const { error } = useLibrary();
  if (!error) return null;
  return (
    <div className="notice" role="alert">
      <div className="notice-line">
        {/* 主行只认错误码对应的本地文案；宿主 message 是原始排障串，只能进技术详情。 */}
        <span className="notice-text">{errorHeadline(error)}</span>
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

/** 外观按钮的图形跟着当前值走：按钮上只留图形，名字进 title/aria-label。 */
function ThemeGlyph({ pref }: { pref: 'system' | 'light' | 'dark' | 'midnight' }) {
  if (pref === 'system') return <IconMonitor />;
  if (pref === 'light') return <IconSun />;
  if (pref === 'midnight') return <IconMoonNight />;
  return <IconMoon />;
}

export default function App() {
  const [route, setRoute] = useState<Route>(() => {
    // 开发期直开某个视图：改版时每一屏都要亲眼看一遍，别靠手点。
    if (!import.meta.env.DEV) return { kind: 'library' };
    const target = new URLSearchParams(location.search).get('route');
    if (target === 'tasks' || target === 'workshop') return { kind: target };
    if (target) return { kind: 'instance', id: target };
    return { kind: 'library' };
  });
  const { confirm: askConfirm, node: askNode } = useAsk();
  const [updateOpen, setUpdateOpen] = useState(false);
  const { pref, cycle: cycleTheme } = useTheme();
  const { items } = useLibrary();
  const { all: tasks } = useTasks();
  // 静默查到的版本：只用来点一颗红点，不预下载、不打断玩家。
  const [updateInfo, setUpdateInfo] = useState<UpdateInfo | null>(null);
  const [updateDot, setUpdateDot] = useState(false);

  const prefName = copy.theme[pref];
  const themeLabel = f(copy.theme.switch, { name: prefName });

  useEffect(() => {
    // 窗口以 visible:false 起步：等到 React 首帧真的画到屏上才亮窗，而不是干等任务栏。
    // 不等数据——库页有骨架/占位，先看见界面比先看见数据重要；宿主那 1 秒兜底只管前端崩掉的情况。
    let shown = false;
    const show = () => {
      if (shown) return;
      shown = true;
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

  // 静默查一次更新：首帧 90 s 之后，24 小时最多一次，找到就点红点。
  // 这条路径不 await、不弹窗、失败静默——冷启动仍然零网络。
  useEffect(() => {
    if (!updateSupported()) return;
    const timer = window.setTimeout(() => {
      void checkInBackground().then((outcome) => {
        if (outcome?.phase === 'available' && outcome.info) {
          setUpdateInfo(outcome.info);
          setUpdateDot(true);
        }
      });
    }, SILENT_CHECK_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, []);

  // 宿主拦下了关窗：有游戏在跑。问一句再关——关启动器会连带结束它们。
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let alive = true;
    void (async () => {
      const { listen } = await import('@tauri-apps/api/event').catch(() => ({ listen: null }));
      if (!listen || !alive) return;
      unlisten = await listen<{ count: number }>('baka:launcher-close', async (event) => {
        const count = event.payload?.count ?? 0;
        if (await askConfirm(f(copy.dialog.closeRunning, { count }))) {
          await processApi.close().catch(() => undefined);
        }
      });
    })();
    return () => {
      alive = false;
      unlisten?.();
    };
  }, [askConfirm]);

  // Esc 返回：详情页是二级页，退回上一级是唯一"安全"的退路。
  // 有确认框/对话框开着时不抢 Esc——那是它们的取消键。
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      if (document.querySelector('.ask-backdrop, .overlay')) return;
      setRoute((current) => (current.kind === 'instance' ? { kind: 'library' } : current));
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const onLibrary = route.kind === 'library' || route.kind === 'instance';
  const title =
    route.kind === 'instance'
      ? (items.find((item) => item.id === route.id)?.name ?? copy.nav.library)
      : route.kind === 'workshop'
        ? copy.nav.workshop
        : route.kind === 'tasks'
          ? copy.nav.tasks
          : copy.nav.library;

  // 顶栏只报"正在干活"的任务数：结束了的不值得占一行全局位置。
  const working = tasks.filter((task) => task.state === 'running' || task.state === 'queued').length;

  return (
    <div className="shell">
      <nav className="rail" aria-label={copy.app.title}>
        <div className="brand" title={copy.app.tagline} aria-hidden="true">
          ば
        </div>

        <button
          className={onLibrary ? 'rail-item is-active' : 'rail-item'}
          aria-current={onLibrary}
          aria-label={copy.nav.library}
          title={copy.nav.library}
          onClick={() => setRoute({ kind: 'library' })}
        >
          <IconLibrary />
        </button>
        <button
          className={route.kind === 'workshop' ? 'rail-item is-active' : 'rail-item'}
          aria-current={route.kind === 'workshop'}
          aria-label={copy.nav.workshop}
          title={copy.nav.workshop}
          onClick={() => setRoute({ kind: 'workshop' })}
        >
          <IconWorkshop />
        </button>
        <button
          className={route.kind === 'tasks' ? 'rail-item is-active' : 'rail-item'}
          aria-current={route.kind === 'tasks'}
          aria-label={copy.nav.tasks}
          title={copy.nav.tasks}
          onClick={() => setRoute({ kind: 'tasks' })}
        >
          <IconTasks />
        </button>

        <div className="rail-tail">
          {updateSupported() && (
            <button
              type="button"
              className={updateDot ? 'rail-item has-dot' : 'rail-item'}
              title={
                updateInfo
                  ? f(copy.update.checkNew, { version: updateInfo.version })
                  : copy.update.check
              }
              aria-label={copy.update.check}
              onClick={() => {
                setUpdateOpen(true);
                // 红点只表示"你没看见过"；点开就算看见，不再重弹。
                setUpdateDot(false);
              }}
            >
              <IconUpdate />
            </button>
          )}
          <button
            type="button"
            className="rail-item"
            title={themeLabel}
            aria-label={themeLabel}
            onClick={cycleTheme}
          >
            <ThemeGlyph pref={pref} />
          </button>
        </div>
      </nav>

      <div className="body">
        <header className="topbar">
          {route.kind === 'instance' && (
            <button
              className="topbar-back"
              onClick={() => setRoute({ kind: 'library' })}
              aria-label={copy.actions.back}
              title={copy.actions.back}
            >
              <IconBack />
            </button>
          )}
          <h1 className="topbar-title" title={title}>
            {title}
          </h1>
          <div className="topbar-tail">
            {working > 0 && (
              <button
                className="topbar-chip"
                onClick={() => setRoute({ kind: 'tasks' })}
                title={copy.nav.tasks}
              >
                <span className="topbar-dot" aria-hidden="true" />
                {f(copy.tasks.count, { count: working })}
              </button>
            )}
          </div>
        </header>

        <main className="stage">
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
              <LibraryView onOpen={(id) => setRoute({ kind: 'instance', id })} />
            )}
            {route.kind === 'instance' && (
              <InstanceView
                key={route.id}
                instanceId={route.id}
                onBack={() => setRoute({ kind: 'library' })}
              />
            )}
            {route.kind === 'tasks' && <TasksView />}
            {route.kind === 'workshop' && <WorkshopView />}
          </Suspense>
        </main>
      </div>

      <ErrorNotice />
      {askNode}
      {updateOpen && (
        <Suspense fallback={null}>
          <UpdateDialog initial={updateInfo} onClose={() => setUpdateOpen(false)} />
        </Suspense>
      )}
    </div>
  );
}
