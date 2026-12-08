/**
 * 壳：左侧导航 + 一个舞台 + 一条错误面。
 *
 * 路由不引库：三个视图靠一个联合类型切换；实例详情与任务中心代码分割，
 * 首屏只加载库（主包预算 ≤250 KB raw）。
 */
import { lazy, Suspense, useEffect, useState } from 'react';
import { copy, errorText } from './copy';
import { bootstrap, reportError, useLibrary } from './store/launcher';
import Loading from './components/Loading';
import LibraryView from './views/LibraryView';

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
        {/* 宿主给的是已经写好的玩家话（按场景具体到"这个目录还没经过批准"）；
            没有 message 才退回按码映射，最后才用通用句。原始错误只在下面的技术详情。 */}
        <span className="notice-text">{error.message || errorText(error.code)}</span>
        <button className="ghost tiny" onClick={() => reportError(null)}>
          {copy.actions.close}
        </button>
      </div>
      {error.detail && (
        <details className="detail">
          <summary>{copy.misc.details}</summary>
          <pre>{error.detail}</pre>
        </details>
      )}
    </div>
  );
}

export default function App() {
  const [route, setRoute] = useState<Route>({ kind: 'library' });

  useEffect(() => {
    void bootstrap();
  }, []);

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

        <div className="rail-foot">{copy.app.tagline}</div>
      </nav>

      <main className="stage">
        <Suspense fallback={<Loading />}>
          {route.kind === 'library' && (
            <LibraryView onOpen={(id) => setRoute({ kind: 'instance', id })} />
          )}
          {route.kind === 'instance' && (
            <InstanceView
              instanceId={route.id}
              onBack={() => setRoute({ kind: 'library' })}
            />
          )}
          {route.kind === 'tasks' && <TasksView />}
          {route.kind === 'workshop' && <WorkshopView />}
        </Suspense>
      </main>

      <ErrorNotice />
    </div>
  );
}

