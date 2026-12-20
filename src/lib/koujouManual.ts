import type { TaskDto } from '../api/types';

/** 后端 `manual_fallback` 的 detail 约定：`{原因}；文件已保存到 {目录}`。 */
const SAVED_MARKER = '；文件已保存到 ';

export interface KoujouManualState {
  /** 自动安装无法安全继续，文件已保留到手动目录。 */
  required: boolean;
  /** 玩家主动选择「准备手动安装」，文件已保留到手动目录。 */
  succeeded: boolean;
  /** 两种就绪态之一：可以打开手动安装目录。 */
  ready: boolean;
  reason: string | null;
  dir: string | null;
}

/**
 * 从任务里提取手动安装信息。
 * 失败任务的 detail 是玩家可见原因与保存位置的唯一结构化来源；取不到时保持 null，
 * 界面仍有通用说明与打开目录按钮，不因为文案格式变化而报错。
 */
export function koujouManualState(task: TaskDto | null | undefined): KoujouManualState {
  if (!task) {
    return { required: false, succeeded: false, ready: false, reason: null, dir: null };
  }
  const required =
    task.state === 'failed' && task.error?.code === 'LAUNCHER_PATCH_MANUAL_REQUIRED';
  const result =
    task.result && typeof task.result === 'object'
      ? (task.result as { manual?: unknown; manualDir?: unknown })
      : null;
  const succeeded =
    task.state === 'succeeded' &&
    (task.koujouIntent?.manual === true || result?.manual === true);
  let reason: string | null = null;
  let dir: string | null = null;
  if (required) {
    const detail = task.error?.detail ?? '';
    const split = detail.indexOf(SAVED_MARKER);
    if (split >= 0) {
      const head = detail.slice(0, split).trim();
      const tail = detail.slice(split + SAVED_MARKER.length).trim();
      reason = head || null;
      dir = tail || null;
    }
  }
  if (succeeded && typeof result?.manualDir === 'string' && result.manualDir.trim()) {
    dir = result.manualDir.trim();
  }
  return { required, succeeded, ready: required || succeeded, reason, dir };
}