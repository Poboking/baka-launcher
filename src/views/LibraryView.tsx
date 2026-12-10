/**
 * 库：实例卡片 + 新建入口。
 *
 * 一个屏幕只有一个主操作：空态是「在线安装」，有实例时每张卡片的「启动」是主操作。
 * 卡片自己订阅自己那一片进程/任务快照，10 Hz 的进度事件不会重渲染整页。
 */
import { lazy, Suspense, useMemo, useState } from 'react';
import type { CSSProperties } from 'react';
import { process as processApi } from '../api/client';
import type { InstanceDto } from '../api/types';
import { copy, errorHeadline, f, stateText, taskLine } from '../copy';
import { lastSegment } from '../lib/format';
import {
  refreshLibrary,
  refreshTasks,
  reportFrom,
  useLibrary,
  useProcess,
  useStorageMigrating,
  useTaskFor,
} from '../store/launcher';
import Loading from '../components/Loading';

// 数据目录条在首屏折叠线以下，且要扫一遍数据根：按需加载，不占主包预算。
const StorageBar = lazy(() => import('../components/StorageBar'));
const LibraryActions = lazy(() => import('./library/LibraryActions'));

// 卡片左侧色带：同一台游戏永远是同一个色，换实例一眼能分。色值只从 token 取。
const TONES = [
  'var(--color-accent)',
  'var(--color-success)',
  'var(--color-warning)',
  'var(--color-danger)',
  'color-mix(in srgb, var(--color-accent) 55%, var(--color-warning))',
];

function toneOf(item: InstanceDto): string {
  let hash = 0;
  for (const char of `${item.name}${item.gameId}`) {
    hash = (hash * 31 + (char.codePointAt(0) ?? 0)) % 9973;
  }
  return TONES[hash % TONES.length];
}

function StatePill({ state }: { state: string }) {
  return <span className={`pill state-${state}`}>{stateText(state)}</span>;
}

function InstanceCard({
  item,
  onOpen,
  locked,
}: {
  item: InstanceDto;
  onOpen: () => void;
  locked: boolean;
}) {
  const status = useProcess(item.id);
  const task = useTaskFor(item.id);
  const [busy, setBusy] = useState(false);

  const state = status?.state ?? item.state;
  const running = state === 'running' || state === 'starting' || state === 'stopping';
  const progress = task?.progress;
  const percent =
    progress && progress.total > 0
      ? Math.min(99, Math.floor((progress.done / progress.total) * 100))
      : null;

  const toggle = async () => {
    setBusy(true);
    try {
      if (running) await processApi.stop(item.id);
      else await processApi.start(item.id);
      await Promise.all([refreshLibrary(), refreshTasks()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  return (
    <article className="card" style={{ '--tone': toneOf(item) } as CSSProperties}>
      <div className="card-head">
        <button className="card-title" onClick={onOpen}>
          <h2>{item.name}</h2>
          {/* gameRoot 的最后一段就是内部的 overlay 目录名，不该上界面：显示来源目录。 */}
          {item.sourceRoot && <span className="card-path">{lastSegment(item.sourceRoot)}</span>}
        </button>
        <StatePill state={state} />
      </div>

      <div className="card-meta">
        <span>{item.executable.relativePath}</span>
        {/* 「启动 0 次」和「从未启动」说的是同一件事，只留一句。 */}
        {item.launchCount > 0 ? (
          <span>{f(copy.library.launchCount, { count: item.launchCount })}</span>
        ) : (
          <span>{copy.library.never}</span>
        )}
        {running && status?.pid && <span>{f(copy.library.pid, { pid: status.pid })}</span>}
      </div>

      {task && (
        <div className="task-line">
          <span>{taskLine(task)}</span>
          {percent !== null && <span className="task-percent">{percent}%</span>}
          {percent !== null && (
            <span className="task-track" aria-hidden="true">
              <span className="task-bar" style={{ width: `${percent}%` }} />
            </span>
          )}
        </div>
      )}

      <div className="card-actions">
        <button
          className={running ? 'button' : 'button primary launch'}
          onClick={() => void toggle()}
          disabled={busy || locked || item.state !== 'ready'}
        >
          {running ? copy.actions.stop : copy.actions.start}
        </button>
        <button className="button ghost" onClick={onOpen}>
          {copy.actions.details}
        </button>
      </div>
    </article>
  );
}

export default function LibraryView({ onOpen }: { onOpen: (id: string) => void }) {
  const { items, loaded, error } = useLibrary();
  const migrating = useStorageMigrating();
  const [query, setQuery] = useState('');
  const [sort, setSort] = useState<'recent' | 'name'>('recent');

  // 只有一两个实例时搜索与排序都是噪音；到六个以上才值得占一行。
  const crowded = items.length >= 6;
  const shown = useMemo(() => {
    const needle = query.trim().toLowerCase();
    const list = needle
      ? items.filter((item) =>
          `${item.name} ${item.gameId} ${item.executable.relativePath}`
            .toLowerCase()
            .includes(needle),
        )
      : items.slice();
    if (sort === 'name') {
      list.sort((left, right) => left.name.localeCompare(right.name, 'zh-Hans'));
    } else {
      list.sort((left, right) =>
        (right.lastLaunchedAt ?? right.createdAt).localeCompare(
          left.lastLaunchedAt ?? left.createdAt,
        ),
      );
    }
    return list;
  }, [items, query, sort]);
  // 超过一屏半才值得关掉离屏卡片的布局与绘制；几十张卡片的 DOM 本身不贵。
  const long = shown.length > 60;

  return (
    <div className="view">
      <header className="view-head">
        <div>
          <h1>{copy.nav.library}</h1>
          <span className="view-sub">{f(copy.library.count, { count: items.length })}</span>
        </div>
        <Suspense fallback={<div className="view-actions" />}>
          <LibraryActions variant="header" />
        </Suspense>
      </header>

      {crowded && (
        <div className="list-tools">
          <input
            className="search"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder={copy.library.search}
            aria-label={copy.library.search}
          />
          <div className="segmented">
            {(['recent', 'name'] as const).map((option) => (
              <button
                key={option}
                type="button"
                className={sort === option ? 'seg is-active' : 'seg'}
                onClick={() => setSort(option)}
              >
                {option === 'recent' ? copy.library.sortRecent : copy.library.sortName}
              </button>
            ))}
          </div>
        </div>
      )}

      {crowded && loaded && shown.length === 0 && query.trim() !== '' && (
        <div className="empty-inline">{copy.library.noMatch}</div>
      )}

      {!loaded && <Loading variant="library" />}

      {/* 读失败不是「没有实例」：空态会让人以为库被清空了，得说清并给重试。 */}
      {loaded && error && items.length === 0 && (
        <div className="empty">
          <div className="empty-mark">ば</div>
          <div className="empty-title">{copy.library.loadFailed}</div>
          <div className="empty-hint">{errorHeadline(error)}</div>
          <div className="empty-actions">
            <button className="button primary" onClick={() => void refreshLibrary()}>
              {copy.actions.retry}
            </button>
          </div>
        </div>
      )}

      {loaded && !error && items.length === 0 && (
        <div className="empty">
          <div className="empty-mark">ば</div>
          <div className="empty-title">{copy.library.empty}</div>
          <div className="empty-hint">{copy.library.emptyHint}</div>
          <Suspense fallback={<div className="empty-actions" />}>
            <LibraryActions variant="empty" />
          </Suspense>
        </div>
      )}

      {shown.length > 0 && (
        <div className={long ? 'cards long' : 'cards'}>
          {shown.map((item) => (
            <InstanceCard key={item.id} item={item} onOpen={() => onOpen(item.id)} locked={migrating} />
          ))}
        </div>
      )}

      <Suspense fallback={null}>
        <StorageBar />
      </Suspense>
    </div>
  );
}



