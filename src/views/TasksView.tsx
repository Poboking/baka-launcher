/**
 * 任务中心：安装 / 更新 / 修复 / 切基座 / 导入的唯一进度面。
 *
 * 数据来自任务 store（事件驱动，10 Hz 合并）；取消走 `launcher_task_cancel`。
 */
import { useEffect, useRef, useState } from 'react';
import { sources as sourceApi, tasks as taskApi, koujou as koujouApi } from '../api/client';
import { useAsk } from '../components/Ask';
import ManualInstallNotice from '../components/ManualInstallNotice';
import { copy, errorDetail, errorHeadline, f, kindText, taskLine, taskStateText } from '../copy';
import { libraryCopy } from '../copy/library';
import { useProgressChase } from '../effects/chase';
import { useNow } from '../lib/clock';
import { formatDate, formatElapsed } from '../lib/format';
import {
  cancelHelperDownload,
  downloadHelper,
  refreshHelperDownloads,
  useHelperDownloads,
} from '../lib/helperDownload';
import { isHelperError, openHelperGate } from '../lib/helperGate';
import { koujouManualState } from '../lib/koujouManual';
import { refreshTasks, reportFrom, useLibrary, useTasks } from '../store/launcher';
import type { HelperDownload, TaskDto } from '../api/types';

type Filter = 'all' | 'active' | 'finished';

/**
 * 一条任务跑了多久。结束的用 `endedAt - startedAt` 定死；在跑的跟着共享时钟走，
 * 但只在真在跑时才订阅——已结束的行不该继续唤醒任何东西。
 */
function Duration({ task }: { task: TaskDto }) {
  const running = task.state === 'queued' || task.state === 'running';
  const now = useNow(running && Boolean(task.startedAt));
  const started = task.startedAt ? Date.parse(task.startedAt) : Number.NaN;
  if (Number.isNaN(started)) return null;
  const end = task.endedAt ? Date.parse(task.endedAt) : now;
  const ms = end - started;
  if (!Number.isFinite(ms) || ms < 1000) return null;
  return <span className="mono">{formatElapsed(ms)}</span>;
}

/**
 * 一条任务的进度条。单独成组件只为一件事：钩子不能写在 `map` 里。
 * 追数的口径见 `effects/chase.ts`（10 Hz 的事件不许直接把宽度拍上去）。
 */
function TaskBar({ percent }: { percent: number }) {
  const barRef = useProgressChase(percent);
  return (
    <span className="task-track wide" aria-hidden="true">
      <span className="task-bar" ref={barRef} />
    </span>
  );
}

function helperPercent(item: HelperDownload): number | null {
  if (item.total <= 0) return null;
  return Math.max(0, Math.min(100, Math.round((item.done / item.total) * 100)));
}

function helperName(id: string): string {
  const labels = copy.netdisk.helpers as Record<string, string>;
  return labels[id] ?? id;
}

/**
 * 后台助手下载在任务中心的投影：引擎线程不属于任务账本，但玩家把它丢到后台后，
 * 任务页必须能看到同一条进度（实时百分比 + 追数条），失败时还能就地重试。
 */
function HelperTaskRow({
  item,
  busy,
  onRetry,
  onCancel,
}: {
  item: HelperDownload;
  busy: boolean;
  onRetry: () => void;
  onCancel: () => void;
}) {
  const downloading = item.state === 'downloading';
  const percent = downloading ? helperPercent(item) : null;
  return (
    <li className={`row-item helper-task-row task-${downloading ? 'running' : 'failed'}`}>
      <div className="row-main">
        <div className="row-title">
          <span>{copy.helperDownload.title}</span>
          <span className="muted">{helperName(item.id)}</span>
          <span className={`pill state-${downloading ? 'running' : 'failed'}`}>
            {taskStateText(downloading ? 'running' : 'failed')}
          </span>
        </div>
        <div className="row-sub">
          <span>
            {downloading ? copy.task.helperDownloading : copy.task.helperDownloadFailed}
          </span>
          {percent !== null && <span className="mono">{percent}%</span>}
          {downloading && percent === null && <span>{copy.helperDownload.connecting}</span>}
        </div>
        {downloading && percent !== null && <TaskBar percent={percent} />}
        {!downloading && (
          <p className="row-error">
            {item.error ? errorHeadline(item.error) : copy.helperDownload.failed}
          </p>
        )}
        {!downloading && item.error && (
          <details className="detail">
            <summary>{copy.misc.details}</summary>
            <pre>{errorDetail(item.error)}</pre>
          </details>
        )}
      </div>
      <div className="row-actions">
        {downloading ? (
          <button className="button tiny" onClick={onCancel} disabled={busy}>
            {copy.actions.cancel}
          </button>
        ) : (
          <button className="button tiny" onClick={onRetry} disabled={busy}>
            {busy ? copy.tasks.retrying : copy.actions.retry}
          </button>
        )}
      </div>
    </li>
  );
}

/**
 * 工坊多包安装的半途失败回执：`result.installed` 是装好的那几包，
 * `result.failed.id` 是卡住的那个。只认这两样都在的那一形，其余返回 null。
 */
function partialInstall(task: TaskDto): { installed: number; failed: string } | null {
  const result = task.result as
    | { installed?: unknown; failed?: { id?: unknown } }
    | null
    | undefined;
  if (!result || !Array.isArray(result.installed)) return null;
  const failed = typeof result.failed?.id === 'string' ? result.failed.id : null;
  if (!failed) return null;
  return { installed: result.installed.length, failed };
}

export default function TasksView({ onGoLibrary }: { onGoLibrary: () => void }) {
  const { all } = useTasks();
  const { items: helperItems } = useHelperDownloads();
  const { items } = useLibrary();
  const [busy, setBusy] = useState<string | null>(null);
  const [filter, setFilter] = useState<Filter>('all');
  const ask = useAsk();
  const retryInflightRef = useRef<Set<string>>(new Set());

  // 进入任务页时对一次宿主快照：下载在弹窗关闭前就开始、事件监听未必赶得上。
  useEffect(() => {
    void refreshHelperDownloads().catch(() => {});
  }, []);

  const retryHelper = async (helperId: string) => {
    const key = `helper:${helperId}`;
    setBusy(key);
    try {
      await downloadHelper(helperId);
      if (filter === 'finished') setFilter('active');
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  const cancelHelper = async (helperId: string) => {
    const key = `helper:${helperId}`;
    setBusy(key);
    try {
      await cancelHelperDownload(helperId);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  const cancel = async (taskId: string) => {
    setBusy(taskId);
    try {
      await taskApi.cancel(taskId);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  /**
   * 重来一遍：新任务由宿主按**当时**的安装意图重新登记，旧的那条留在已结束里。
   * 停在「已结束」筛选时必须跟着切到「进行中」，否则刚按下的重试看不见任何变化。
   */
  const retry = async (taskId: string) => {
    if (retryInflightRef.current.has(taskId)) return;
    retryInflightRef.current.add(taskId);
    setBusy(taskId);
    try {
      // 任务中心重试同样过助手门控：助手缺失时先安装再重放，不让玩家撞同一堵墙两次。
      const task = all.find((item) => item.id === taskId);
      if (task && isHelperError(task.error?.code)) {
        const requirement = task.koujouIntent
          ? await sourceApi.helperRequirements({
              resourceId: task.koujouIntent.resourceId,
              linkIndices: task.koujouIntent.linkIndices,
              includeFallbackCandidates: true,
            })
          : task.intent?.entryId
            ? await sourceApi.helperRequirements({
                entryId: task.intent.entryId,
                includeFallbackCandidates: true,
              })
            : null;
        if (requirement?.needsInstall === true && requirement.requiresHelper === true) {
          openHelperGate(requirement.requirements, async () => {
            if (retryInflightRef.current.has(taskId)) return;
            retryInflightRef.current.add(taskId);
            try {
              await taskApi.retry(taskId);
              await refreshTasks();
              if (filter === 'finished') setFilter('active');
            } catch (raw) {
              reportFrom(raw);
            } finally {
              retryInflightRef.current.delete(taskId);
            }
          });
          return;
        }
      }
      await taskApi.retry(taskId);
      await refreshTasks();
      if (filter === 'finished') setFilter('active');
    } catch (raw) {
      reportFrom(raw);
    } finally {
      retryInflightRef.current.delete(taskId);
      setBusy(null);
    }
  };

  const openManual = async (task: TaskDto) => {
    if (!task.instanceId || !task.koujouIntent) return;
    setBusy(task.id);
    try {
      await koujouApi.openManual(task.instanceId, task.koujouIntent.resourceId);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  /** 手动安装任务成功、或自动安装回退到手动目录时，任务行必须能直达目录。 */
  const needsManualOpen = (task: TaskDto) =>
    Boolean(task.instanceId && task.koujouIntent) && koujouManualState(task).ready;

  /** 单行关闭：摘掉一条终态任务；运行中的任务后端会拒绝，错误进根 notice。 */
  const dismiss = async (taskId: string) => {
    setBusy(taskId);
    try {
      await taskApi.dismiss(taskId);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  // 实例删了就别拿 UUID 当名字糊在界面上。
  const nameOf = (instanceId: string) =>
    items.find((item) => item.id === instanceId)?.name ?? copy.tasks.goneInstance;

  const active = all.filter((task) => task.state === 'queued' || task.state === 'running');
  const finished = all.filter((task) => task.state !== 'queued' && task.state !== 'running');
  const shown = filter === 'active' ? active : filter === 'finished' ? finished : all;

  const helperRows = helperItems.filter(
    (item) => item.state === 'downloading' || item.state === 'failed',
  );
  const activeHelpers = helperRows.filter((item) => item.state === 'downloading');
  const finishedHelpers = helperRows.filter((item) => item.state === 'failed');
  const shownHelpers =
    filter === 'active' ? activeHelpers : filter === 'finished' ? finishedHelpers : helperRows;
  const totalCount = all.length + helperRows.length;
  const shownCount = shown.length + shownHelpers.length;

  /** 已经在排队的那些条目/口上资源：同一个目标再点一次「重试」只会多下载一遍。 */
  const pending = new Set(
    active
      .flatMap((task) => [task.intent?.entryId, task.koujouIntent?.resourceId])
      .filter((value): value is string => Boolean(value)),
  );

  const clearFinished = async () => {
    if (!(await ask.confirm(copy.tasks.clearConfirm, { danger: true }))) return;
    setBusy('clear');
    try {
      await taskApi.clearFinished();
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="view">
      <header className="view-head">
        <span className="view-sub">{f(copy.tasks.count, { count: totalCount })}</span>
        {totalCount > 0 && (
          <div className="segmented" role="group" aria-label={copy.tasks.title}>
            {(['all', 'active', 'finished'] as const).map((option) => (
              <button
                key={option}
                type="button"
                className={filter === option ? 'seg is-active' : 'seg'}
                aria-pressed={filter === option}
                onClick={() => setFilter(option)}
              >
                {option === 'all'
                  ? copy.tasks.filterAll
                  : option === 'active'
                    ? copy.tasks.filterActive
                    : copy.tasks.filterFinished}
              </button>
            ))}
          </div>
        )}
        {finished.length > 0 && (
          <button
            className="button ghost tiny"
            onClick={() => void clearFinished()}
            disabled={busy === 'clear'}
          >
            {copy.tasks.clear}
          </button>
        )}
      </header>

      {totalCount === 0 && (
        <div className="empty">
          <div className="empty-title">{copy.tasks.empty}</div>
          <div className="empty-hint">{copy.tasks.emptyHint}</div>
          <div className="empty-actions">
            <button type="button" className="button primary" onClick={onGoLibrary}>
              {copy.tasks.emptyAction}
            </button>
          </div>
        </div>
      )}

      {totalCount > 0 && shownCount === 0 && (
        <div className="empty-inline">
          {filter === 'active' ? copy.tasks.emptyActive : copy.tasks.emptyFinished}
        </div>
      )}

      {shownCount > 0 && (
        <ul className={shownCount > 60 ? 'rows long' : 'rows'}>
          {shownHelpers.map((item) => (
            <HelperTaskRow
              key={`helper:${item.id}`}
              item={item}
              busy={busy === `helper:${item.id}`}
              onRetry={() => void retryHelper(item.id)}
              onCancel={() => void cancelHelper(item.id)}
            />
          ))}
          {shown.map((task) => {
            const percent =
              task.progress && task.progress.total > 0
                ? Math.min(100, Math.floor((task.progress.done / task.progress.total) * 100))
                : null;
            const running = task.state === 'queued' || task.state === 'running';
            const manual = koujouManualState(task);
            return (
              <li key={task.id} className={`row-item task-${task.state}`}>
                <div className="row-main">
                  <div className="row-title">
                    <span>{kindText(task.kind)}</span>
                    {task.instanceId && <span className="muted">{nameOf(task.instanceId)}</span>}
                    {/* 安装任务还没有实例：标题得靠意图里存下来的条目名，否则一条失败记录
                        在界面上只剩「安装游戏」，而旁边那颗按钮正要重装它。 */}
                    {!task.instanceId && task.intent?.label && (
                      <span className="muted">{task.intent.label}</span>
                    )}
                    {task.koujouIntent?.label && (
                      <span className="muted">{task.koujouIntent.label}</span>
                    )}
                    {manual.ready ? (
                      <span className={`pill ${manual.required ? 'state-warning' : 'state-succeeded'}`}>
                        {manual.required
                          ? libraryCopy.koujou.taskManualRequired
                          : libraryCopy.koujou.taskManualSucceeded}
                      </span>
                    ) : (
                      <span className={`pill state-${task.state}`}>{taskStateText(task.state)}</span>
                    )}
                  </div>
                  <div className="row-sub">
                    {!manual.ready && <span>{taskLine(task)}</span>}
                    <Duration task={task} />
                    {percent !== null && <span className="mono">{percent}%</span>}
                    <span>{formatDate(task.createdAt)}</span>
                  </div>
                  {percent !== null && running && <TaskBar percent={percent} />}
                  {task.state === 'failed' && task.error && !manual.required && (
                    <p className="row-error">{errorHeadline(task.error)}</p>
                  )}
                  {manual.ready && <ManualInstallNotice state={manual} />}
                  {task.state === 'failed' &&
                    (() => {
                      const partial = partialInstall(task);
                      if (!partial || partial.installed === 0) return null;
                      return (
                        <p className="row-sub">
                          {f(copy.tasks.partial, {
                            done: partial.installed,
                            id: partial.failed,
                          })}
                        </p>
                      );
                    })()}
                  {task.error && (
                    // 错误码可能来自比文案表更新的一版宿主：折叠层里必须留下码、
                    // 原始 message 和 detail，否则「操作失败。」之外什么都查不到。
                    <details className="detail">
                      <summary>{copy.misc.details}</summary>
                      <pre>{errorDetail(task.error)}</pre>
                    </details>
                  )}
                </div>
                <div className="row-actions">
                  {running && task.cancellable && (
                    <button
                      className="button tiny"
                      onClick={() => void cancel(task.id)}
                      disabled={busy === task.id}
                    >
                      {busy === task.id ? copy.tasks.cancelling : copy.tasks.cancel}
                    </button>
                  )}
                  {!running && needsManualOpen(task) && (
                    <button
                      className="button tiny primary"
                      data-testid="task-open-manual"
                      onClick={() => void openManual(task)}
                      disabled={busy === task.id}
                    >
                      {libraryCopy.koujou.openManualDir}
                    </button>
                  )}
                  {/* 只有失败/取消且带意图的任务能重来，且同一个条目已经在排队时不再给按钮：
                      再点一次只会多下载一遍，玩家等的是那一条，不是两条。
                      宿主明确标了 retryable=false（死链、需手动安装等）时不给重试按钮。
                      手动安装就绪时自动安装已无法安全继续，重试只会再失败一次。 */}
                  {!running &&
                    (task.state === 'cancelled' ||
                      (task.state === 'failed' && task.error?.retryable !== false)) &&
                    !manual.required &&
                    (task.intent || task.koujouIntent) &&
                    !pending.has(task.intent?.entryId ?? task.koujouIntent?.resourceId ?? '') && (
                      <button
                        className="button tiny"
                        data-testid="task-retry"
                        onClick={() => void retry(task.id)}
                        disabled={busy === task.id}
                      >
                        {busy === task.id ? copy.tasks.retrying : copy.actions.retry}
                      </button>
                    )}
                  {/* 终态行至少有一个真能点的动作：没有重试意图的失败/取消/成功行用关闭摘掉。 */}
                  {!running && (
                    <button
                      className="button tiny"
                      onClick={() => void dismiss(task.id)}
                      disabled={busy === task.id}
                    >
                      {copy.actions.close}
                    </button>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      )}
      {ask.node}
    </div>
  );
}
