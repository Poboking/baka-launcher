/**
 * 库：实例列表 + 新建入口。
 *
 * 一个屏幕只有一个主操作：空态是「在线安装」，有实例时每行的「启动」是主操作。
 * 每行自己订阅自己那一片进程/任务快照，10 Hz 的进度事件不会重渲染整页。
 */
import { lazy, memo, Suspense, useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import type { CSSProperties, MouseEvent as ReactMouseEvent } from 'react';
import { process as processApi, tasks as taskApi } from '../api/client';
import { complete, launch } from '../effects/sakuga';
import { useProgressChase } from '../effects/chase';
import type { InstanceSummary } from '../api/types';
import { copy, errorDetail, errorHeadline, f, stateText, taskLine } from '../copy';
import { libraryCopy } from '../copy/library';
import brand from '../assets/brand.png';
import { elapsedSince, useNow } from '../lib/clock';
import { formatDate, formatElapsed, lastSegment } from '../lib/format';
import { toneOf } from '../lib/tone';
import {
  refreshLibrary,
  refreshTasks,
  reportFrom,
  useLibrary,
  useProcess,
  useStorageMigrating,
  useTaskFor,
  useTasks,
} from '../store/launcher';
import { percentOf } from '../components/TaskBar';
import {
  initInstanceUpdates,
  startInstanceCheckAll,
  useInstanceUpdate,
} from '../store/instanceUpdates';
import Loading from '../components/Loading';
import { IconChevron, IconInfo } from '../components/icons';
import PlaytimePanel from './library/PlaytimePanel';
// 口上与网盘游戏目录分开懒加载：未展开实例时不拉 chunk、不联网。
const KoujouPanel = lazy(() => import('./library/KoujouPanel'));
const EraGamesPanel = lazy(() => import('./library/EraGamesPanel'));
import './library/library.css';

// 数据目录条在首屏折叠线以下，且要扫一遍数据根：按需加载，不占主包预算。
const StorageBar = lazy(() => import('../components/StorageBar'));
const LibraryActions = lazy(() => import('./library/LibraryActions'));

// 行首色标：同一台游戏永远是同一个色，换实例一眼能分。色值只从 token 取。
// 详情页用同一个函数取同一个色，两屏之间不用重新找对应关系。

/** 状态点的语义色：在跑给强调色，失败给危险色，准备中给警告色，其余留灰。 */
function stateTone(state: string): string {
  if (state === 'running' || state === 'starting' || state === 'stopping') return 'is-live';
  if (state === 'failed' || state === 'incomplete' || state === 'crashed') return 'is-bad';
  if (state === 'preparing') return 'is-warn';
  return '';
}

/**
 * 库页头部的批量检查入口：发起 `instanceCheckAll` 后台任务，进度与取消都走任务中心，
 * 这里不另造进度条。检查中这颗按钮变成「检查中 + 取消」，点取消即调任务取消。
 */
function BatchCheckButton() {
  const { all } = useTasks();
  const { items } = useLibrary();
  const active = all.find(
    (task) =>
      task.kind === 'instanceCheckAll' &&
      (task.state === 'queued' || task.state === 'running'),
  );
  const [busy, setBusy] = useState(false);

  const start = async () => {
    setBusy(true);
    try {
      await startInstanceCheckAll(true);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const cancel = async () => {
    if (!active) return;
    setBusy(true);
    try {
      await taskApi.cancel(active.id);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  if (active) {
    const percent = percentOf(active);
    return (
      <span className="batch-check">
        <span className="batch-check-state">
          {copy.library.checkingUpdates}
          {percent !== null ? ` ${percent}%` : ''}
        </span>
        {active.cancellable && (
          <button
            type="button"
            className="button tiny ghost"
            onClick={() => void cancel()}
            disabled={busy}
          >
            {busy ? copy.tasks.cancelling : copy.actions.cancel}
          </button>
        )}
      </span>
    );
  }

  return (
    <button
      type="button"
      className="button ghost"
      onClick={() => void start()}
      disabled={busy || items.length === 0}
    >
      {busy ? copy.library.checkingUpdates : copy.library.checkUpdates}
    </button>
  );
}

/** 运行计时单独成组件：共享时钟一跳只重绘这段文字，不带着整张手风琴和隐藏面板重渲染。 */
function RunningElapsed({ startedAt, pid }: { startedAt: string; pid?: number | null }) {
  const now = useNow(true);
  return (
    <span
      className="mono"
      data-tip={pid ? f(copy.library.pid, { pid }) : undefined}
    >
      {f(copy.library.running, { time: formatElapsed(elapsedSince(startedAt, now)) })}
    </span>
  );
}

function InstanceRow({
  item,
  onOpen,
  locked,
  open,
  onToggle,
}: {
  item: InstanceSummary;
  onOpen: (id: string) => void;
  locked: boolean;
  open: boolean;
  onToggle: (id: string) => void;
}) {
  const status = useProcess(item.id);
  const task = useTaskFor(item.id);
  const update = useInstanceUpdate(item.id);
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const toggleId = useId();
  const panelId = useId();
  const headRef = useRef<HTMLDivElement>(null);
  const toggleRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const prevOpen = useRef(open);
  const restoreFocus = useRef(false);

  const state = status?.state ?? item.state;
  const running = state === 'running' || state === 'starting' || state === 'stopping';
  /** 正在被移除：这一行的所有入口都收起来，别让玩家往一个马上要消失的目录里点。 */
  const removing = task?.kind === 'instance-remove';
  const progress = task?.progress;
  const percent =
    progress && progress.total > 0
      ? Math.min(99, Math.floor((progress.done / progress.total) * 100))
      : null;
  const initial = Array.from(item.name)[0] ?? 'ば';

  // 进度条：宿主按 10 Hz 抛数字，条按"每秒最多 90%、最少 12%"去追——跳变也是骑着走的，
  // 不会"啪"地闪过去。宽度逐帧写进 DOM，不进 state（否则整行每帧重渲染）。
  const barRef = useProgressChase(percent);

  // 装完那一拍：任务从有到无、且最后停在 ≥95%，就算收工——在行左端开一朵小樱。
  // 停在半路的（失败/取消）不放，那会让"没装成"看起来像成功。
  const rowRef = useRef<HTMLLIElement>(null);
  const lastPercent = useRef(0);
  const hadTask = useRef(false);
  useEffect(() => {
    if (percent !== null) lastPercent.current = percent;
    const was = hadTask.current;
    hadTask.current = task !== undefined;
    if (was && !task && lastPercent.current >= 95) {
      lastPercent.current = 0;
      complete(rowRef.current);
    }
  }, [task, percent]);

  // 按下「启动」那一拍散几片樱瓣、落一声拟声字。效果只装饰，`toggle` 该怎么走还怎么走
  // ——删掉这一行，行为一字不变。按压手感由样式负责（纸片落平），这里不挂弹簧。
  const toggle = async (button: HTMLButtonElement) => {
    setBusy(true);
    try {
      if (running) await processApi.stop(item.id);
      else {
        launch(button, copy.fx.start);
        await processApi.start(item.id);
      }
      await Promise.all([refreshLibrary(), refreshTasks()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  /** 行内取消：装包/复制/修复跑在这一行上，退出口就该在这一行上，不必去任务页找。 */
  const cancelTask = async () => {
    if (!task) return;
    setCancelling(true);
    try {
      await taskApi.cancel(task.id);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setCancelling(false);
    }
  };

  // 展开后把条目头部拉回视口；从面板里触发的收起，在提交后把焦点还给触发按钮。
  useEffect(() => {
    if (prevOpen.current === open) return;
    prevOpen.current = open;
    if (!open) {
      if (restoreFocus.current) {
        restoreFocus.current = false;
        toggleRef.current?.focus();
      }
      return;
    }
    const raf = requestAnimationFrame(() => {
      const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
      headRef.current?.scrollIntoView({ block: 'nearest', behavior: reduced ? 'auto' : 'smooth' });
    });
    return () => cancelAnimationFrame(raf);
  }, [open]);

  const toggleFromPanel = () => {
    restoreFocus.current = Boolean(panelRef.current?.contains(document.activeElement));
    onToggle(item.id);
  };

  const onHeadClick = (event: ReactMouseEvent<HTMLDivElement>) => {
    // 行内按钮/输入自己处理事件；拖选文字结束后的 click 也不该误触展开。
    if ((event.target as Element).closest('button, a, input, select, textarea')) return;
    const selection = window.getSelection();
    if (
      selection &&
      !selection.isCollapsed &&
      selection.toString() &&
      selection.anchorNode &&
      headRef.current?.contains(selection.anchorNode)
    ) {
      return;
    }
    onToggle(item.id);
  };

  const revision = `${item.updatedAt}|${status?.state ?? ''}|${status?.startedAt ?? ''}`;

  return (
    <li
      className={`lib-game${open ? ' is-open' : ''}`}
      ref={rowRef}
      style={{ '--tone': toneOf(item) } as CSSProperties}
    >
      <div
        ref={headRef}
        className="inst lib-game-head lib-detail-rail-host"
        onClick={onHeadClick}
      >
        <span className="inst-mark" aria-hidden="true">
          {initial}
        </span>

        <div className="inst-main">
          <div className="inst-line">
            <button
              ref={toggleRef}
              id={toggleId}
              type="button"
              className="inst-name lib-game-toggle"
              aria-expanded={open}
              aria-controls={panelId}
              data-tip={item.name}
              onClick={() => onToggle(item.id)}
            >
              {item.name}
            </button>
            {/* 就绪是常态，不值得一行字；只有偏离常态（在跑/失败/准备中）才报。 */}
            {state !== 'ready' && (
              <span className={`inst-state ${stateTone(state)}`}>{stateText(state)}</span>
            )}
            {/* 可更新只在有结论时亮一颗点；latest 不吵，unknown 是「推不出来」，不当错误标红。 */}
            {update?.state === 'update_available' && (
              <span className="inst-state is-update" data-tip={copy.library.updateAvailableTip}>
                {copy.library.updateAvailable}
              </span>
            )}
          </div>

          <div className="inst-meta">
            {/* gameRoot 的最后一段就是内部的 overlay 目录名，不该上界面：显示来源目录。 */}
            {item.sourceRoot && <span>{lastSegment(item.sourceRoot)}</span>}
            {/* 「启动 0 次」和「从未启动」说的是同一件事，只留一句。 */}
            {item.launchCount > 0 ? (
              <span>{f(copy.library.launchCount, { count: item.launchCount })}</span>
            ) : (
              <span>{copy.library.never}</span>
            )}
            {/* 跑着的时候「上次启动」指的就是这一次，再写一遍等于自相矛盾：
                这一格换成「已运行」，PID 退进提示（排障时才要）。 */}
            {running && status?.startedAt ? (
              <RunningElapsed startedAt={status.startedAt} pid={status.pid} />
            ) : (
              // 「从未启动」旁边再挂一个「上次启动」会自相矛盾；只信次数，时间只在真跑过时才有意义。
              item.launchCount > 0 &&
              item.lastLaunchedAt && (
                <span>
                  {f(copy.library.lastLaunched, { time: formatDate(item.lastLaunchedAt) })}
                </span>
              )
            )}
          </div>

          {task && (
            <div className="inst-task">
              <span>{taskLine(task)}</span>
              {percent !== null && (
                // key 每 5% 换一次：数字"跳一下"就靠重挂载重放那一段 spring（上游的 tag 弹簧）。
                <span className="task-percent" key={Math.floor(percent / 5)}>
                  {percent}%
                </span>
              )}
              {percent !== null && (
                <span className="task-track" aria-hidden="true">
                  <span className="task-bar" ref={barRef} />
                </span>
              )}
              {task.cancellable && (
                <button
                  type="button"
                  className="button tiny ghost"
                  onClick={() => void cancelTask()}
                  disabled={cancelling}
                >
                  {cancelling ? copy.tasks.cancelling : copy.actions.cancel}
                </button>
              )}
            </div>
          )}
        </div>

        <div className="inst-actions">
          <button
            className={running ? 'button compact' : 'button compact primary launch'}
            onClick={(event) => void toggle(event.currentTarget)}
            // 有任务压在这一行上（装包、导入、复制、修复…）时不能启动：搬到一半的目录
            // 起不来，宿主只会回一句「实例正在忙」。理由就在上面的进度行里，不用另说。
            disabled={busy || locked || removing || task !== undefined || item.state !== 'ready'}
          >
            {/* 被数据目录迁移挡住时，按钮自己说清楚为什么按不动——灰键不给理由是死路。 */}
            {locked
              ? copy.storage.migrating
              : running
                ? busy
                  ? copy.state.stopping
                  : copy.actions.stop
                : busy
                  ? copy.state.starting
                  : copy.actions.start}
          </button>
          <span className="lib-row-arrow" aria-hidden="true">
            <IconChevron size={18} />
          </span>
        </div>

        <button
          type="button"
          className="lib-detail-rail"
          title={libraryCopy.detail}
          aria-label={f(libraryCopy.openDetail, { name: item.name })}
          disabled={removing}
          onClick={(event) => {
            event.stopPropagation();
            onOpen(item.id);
          }}
        >
          <IconInfo size={17} />
          <span>{libraryCopy.detail}</span>
        </button>
      </div>

      <div
        ref={panelRef}
        id={panelId}
        className={`lib-jelly${open ? ' is-open' : ''}`}
        role="region"
        aria-labelledby={toggleId}
        aria-hidden={!open}
        inert={!open}
        onKeyDown={(event) => {
          if (event.key !== 'Escape' || event.defaultPrevented) return;
          if ((event.target as HTMLElement).matches('input, textarea, select')) return;
          if (document.querySelector('.overlay, .ask-backdrop')) return;
          event.stopPropagation();
          toggleFromPanel();
        }}
      >
        <div className="lib-jelly-inner">
          <div className="lib-expand">
            <PlaytimePanel
              open={open}
              item={item}
              status={status}
              running={running}
              revision={revision}
            />
            <Suspense fallback={<div className="lib-res-loading">{libraryCopy.koujou.loading}</div>}>
              <KoujouPanel open={open} instanceId={item.id} />
            </Suspense>
            <Suspense fallback={<div className="lib-res-loading">{libraryCopy.eraGames.loading}</div>}>
              <EraGamesPanel open={open} />
            </Suspense>
          </div>
        </div>
      </div>
    </li>
  );
}

const MemoInstanceRow = memo(InstanceRow);

export default function LibraryView({ onOpen }: { onOpen: (id: string) => void }) {
  const { items, loaded, error } = useLibrary();
  const migrating = useStorageMigrating();
  const [query, setQuery] = useState('');
  const [sort, setSort] = useState<'recent' | 'name'>('recent');

  // 批量检查的逐实例结论由事件推进 store；库页是首屏，挂载即挂监听。
  useEffect(() => {
    initInstanceUpdates();
  }, []);

  // 只有一两个实例时搜索与排序都是噪音；到六个以上才值得占一行。
  const crowded = items.length >= 6;
  const shown = useMemo(() => {
    const needle = query.trim().toLowerCase();
    const list = needle
      ? items.filter((item) =>
          `${item.name} ${item.gameId} ${item.executableRelativePath} ${item.sourceRoot ?? ''}`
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
  // 进库默认全部折叠，只露游戏条目；展开由玩家自己点，保持单开手风琴。
  const [expanded, setExpanded] = useState<string | null>(null);
  const handleToggle = useCallback(
    (id: string) => setExpanded((value) => (value === id ? null : id)),
    [],
  );
  // 条目被搜索/删除移出列表时收起，避免清空搜索后又突然弹开旧面板。
  useEffect(() => {
    if (expanded && !shown.some((item) => item.id === expanded)) setExpanded(null);
  }, [expanded, shown]);

  return (
    <div className="view">
      <header className="view-head">
        <span className="view-sub">{f(copy.library.count, { count: items.length })}</span>
        {/* 空库时头部操作与空态身体的主操作重复（两颗「在线安装」）；空态身体已给全入口，头部只在有实例时出现。 */}
        {items.length > 0 && (
          <div className="view-head-actions">
            <BatchCheckButton />
            <Suspense fallback={<div className="view-actions" />}>
              <LibraryActions variant="header" />
            </Suspense>
          </div>
        )}
      </header>

      {crowded && (
        <div className="list-tools">
          <div className="search-wrap">
            <input
              className="search"
              type="text"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              onKeyDown={(event) => {
                // Esc 只清搜索，不冒泡成「返回上一级」。
                if (event.key === 'Escape' && query) {
                  event.preventDefault();
                  event.stopPropagation();
                  setQuery('');
                }
              }}
              placeholder={copy.library.search}
              aria-label={copy.library.search}
            />
            {query && (
              <button
                type="button"
                className="search-clear"
                aria-label={copy.library.searchClear}
                data-tip={copy.library.searchClear}
                onClick={() => setQuery('')}
              >
                ×
              </button>
            )}
          </div>
          <div className="segmented">
            {(['recent', 'name'] as const).map((option) => (
              <button
                key={option}
                type="button"
                className={sort === option ? 'seg is-active' : 'seg'}
                aria-pressed={sort === option}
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
          <div className="empty-mark"><img src={brand} alt="" width={40} height={40} /></div>
          <div className="empty-title">{copy.library.loadFailed}</div>
          <div className="empty-hint">{errorHeadline(error)}</div>
          {(error.detail || error.message) && (
            <details className="detail">
              <summary>{copy.misc.details}</summary>
              <pre>{errorDetail(error)}</pre>
            </details>
          )}
          <div className="empty-actions">
            <button className="button primary" onClick={() => void refreshLibrary()}>
              {copy.actions.retry}
            </button>
          </div>
        </div>
      )}

      {loaded && !error && items.length === 0 && (
        <div className="empty">
          <div className="empty-mark"><img src={brand} alt="" width={40} height={40} /></div>
          <div className="empty-title">{copy.library.empty}</div>
          <div className="empty-hint">{copy.library.emptyHint}</div>
          <Suspense fallback={<div className="empty-actions" />}>
            <LibraryActions variant="empty" />
          </Suspense>
        </div>
      )}

      {shown.length > 0 && (
        <ul className="lib-games">
          {shown.map((item) => (
            <MemoInstanceRow
              key={item.id}
              item={item}
              onOpen={onOpen}
              locked={migrating}
              open={expanded === item.id}
              onToggle={handleToggle}
            />
          ))}
        </ul>
      )}

      <Suspense fallback={null}>
        <StorageBar />
      </Suspense>
    </div>
  );
}
