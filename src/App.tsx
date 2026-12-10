/**
 * 壳：左侧导航 + 一个舞台 + 一条错误面。
 *
 * 路由不引库：三个视图靠一个联合类型切换；实例详情与任务中心代码分割，
 * 首屏只加载库（主包预算 ≤250 KB raw）。
 */
import { lazy, Suspense, useEffect, useState } from 'react';
import { copy, errorHeadline, f } from './copy';
import { process as processApi } from './api/client';
import { bootstrap, reportError, useLibrary } from './store/launcher';
import { useAsk } from './components/Ask';
import Loading from './components/Loading';
import { useTheme } from './theme/ThemeProvider';

const LibraryView = lazy(() => import('./views/LibraryView'));
const InstanceView = lazy(() => import('./views/InstanceView'));
const TasksView = lazy(() => import('./views/TasksView'));
const WorkshopView = lazy(() => import('./views/WorkshopView'));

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

export default function App() {
  const [route, setRoute] = useState<Route>({ kind: 'library' });
  const { confirm: askConfirm, node: askNode } = useAsk();
  const { pref, cycle: cycleTheme } = useTheme();
  const prefName = copy.theme[pref];
  const themeGlyph =
    pref === 'system' ? '◔' : pref === 'light' ? '○' : pref === 'midnight' ? '◑' : '◐';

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

  const onLibrary = route.kind === 'library' || route.kind === 'instance';

  return (
    <div className="shell">
      <nav className="rail" aria-label={copy.app.title}>
        <div className="brand" title={copy.app.tagline}>
          <span className="brand-glyph">ば</span>
          <span className="brand-name">{copy.app.title}</span>
        </div>

        <button
          className={onLibrary ? 'rail-item is-active' : 'rail-item'}
          aria-current={onLibrary}
          onClick={() => setRoute({ kind: 'library' })}
        >
          <span className="rail-glyph">◆</span>
          {copy.nav.library}
        </button>
        <button
          className={route.kind === 'workshop' ? 'rail-item is-active' : 'rail-item'}
          aria-current={route.kind === 'workshop'}
          onClick={() => setRoute({ kind: 'workshop' })}
        >
          <span className="rail-glyph">✦</span>
          {copy.nav.workshop}
        </button>
        <button
          className={route.kind === 'tasks' ? 'rail-item is-active' : 'rail-item'}
          aria-current={route.kind === 'tasks'}
          onClick={() => setRoute({ kind: 'tasks' })}
        >
          <span className="rail-glyph">◇</span>
          {copy.nav.tasks}
        </button>

        <div className="rail-tail">
          <button
            type="button"
            className="rail-theme"
            title={f(copy.theme.switch, { name: prefName })}
            aria-label={f(copy.theme.switch, { name: prefName })}
            onClick={cycleTheme}
          >
            <span className="rail-glyph" aria-hidden="true">
              {themeGlyph}
            </span>
            {prefName}
          </button>
          <div className="rail-foot">{copy.app.tagline}</div>
        </div>
      </nav>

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

      <ErrorNotice />
      {askNode}
    </div>
  );
}

