/**
 * 任务中心：安装 / 更新 / 修复 / 切基座 / 导入的唯一进度面。
 *
 * 数据来自任务 store（事件驱动，10 Hz 合并）；取消走 `launcher_task_cancel`。
 */
import { useState } from 'react';
import { tasks as taskApi } from '../api/client';
import { useAsk } from '../components/Ask';
import { copy, errorDetail, errorHeadline, f, kindText, taskLine, taskStateText } from '../copy';
import { formatDate } from '../lib/format';
import { refreshTasks, reportFrom, useLibrary, useTasks } from '../store/launcher';

export default function TasksView() {
  const { all } = useTasks();
  const { items } = useLibrary();
  const [busy, setBusy] = useState<string | null>(null);
  const ask = useAsk();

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

  // 实例删了就别拿 UUID 当名字糊在界面上。
  const nameOf = (instanceId: string | null) =>
    instanceId
      ? (items.find((item) => item.id === instanceId)?.name ?? copy.tasks.goneInstance)
      : '—';

  const finished = all.filter((task) => task.state !== 'queued' && task.state !== 'running');
  const clearFinished = async () => {
    if (!(await ask.confirm(copy.tasks.clearConfirm))) return;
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
        <span className="view-sub">{f(copy.tasks.count, { count: all.length })}</span>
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

      {all.length === 0 && <div className="empty-inline">{copy.tasks.empty}</div>}

      {all.length > 0 && (
        <ul className={all.length > 60 ? 'rows long' : 'rows'}>
          {all.map((task) => {
            const percent =
              task.progress && task.progress.total > 0
                ? Math.min(100, Math.floor((task.progress.done / task.progress.total) * 100))
                : null;
            const active = task.state === 'queued' || task.state === 'running';
            return (
              <li key={task.id} className={`row-item task-${task.state}`}>
                <div className="row-main">
                  <div className="row-title">
                    <span>{kindText(task.kind)}</span>
                    <span className="muted">{nameOf(task.instanceId)}</span>
                    <span className={`pill state-${task.state}`}>{taskStateText(task.state)}</span>
                  </div>
                  <div className="row-sub">
                    <span>{taskLine(task)}</span>
                    {percent !== null && <span className="mono">{percent}%</span>}
                    <span>{formatDate(task.createdAt)}</span>
                  </div>
                  {percent !== null && active && (
                    <span className="task-track wide" aria-hidden="true">
                      <span className="task-bar" style={{ width: `${percent}%` }} />
                    </span>
                  )}
                  {task.state === 'failed' && task.error && (
                    <p className="row-error">{errorHeadline(task.error)}</p>
                  )}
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
                  {active && task.cancellable && (
                    <button
                      className="button tiny"
                      onClick={() => void cancel(task.id)}
                      disabled={busy === task.id}
                    >
                      {copy.tasks.cancel}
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
