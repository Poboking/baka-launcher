/**
 * 一条任务进度：细条 + 百分比。**唯一**的进度画法 —— 库里的行、详情页的头部都用它。
 *
 * 百分比直接取自任务的 `done/total`；宿主没有量纲（`total=0`）时返回 `null`，
 * 这时候不画条，只让文案说话（"正在移除实例"），免得演一条永远 0% 的假进度。
 */
import type { TaskDto } from '../api/types';
import { useProgressChase } from '../effects/chase';

export function percentOf(task: TaskDto | null | undefined): number | null {
  const total = task?.progress?.total ?? 0;
  if (!task || total <= 0) return null;
  const done = Math.min(task.progress?.done ?? 0, total);
  return Math.min(100, Math.floor((done / total) * 100));
}

export default function TaskBar({
  task,
  className,
}: {
  task: TaskDto | null | undefined;
  className?: string;
}) {
  const percent = percentOf(task);
  const ref = useProgressChase(percent);
  if (percent === null) return null;
  return (
    <span
      className={['task-track', 'wide', className].filter(Boolean).join(' ')}
      aria-hidden="true"
    >
      <span className="task-bar" ref={ref} />
    </span>
  );
}
