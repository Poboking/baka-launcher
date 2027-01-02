import type { LauncherError } from '../api/types';

function fallbackDetail(raw: unknown): string {
  if (typeof raw === 'string') return raw;
  try {
    const text = JSON.stringify(raw);
    return text && text !== '{}' ? text : String(raw);
  } catch {
    return String(raw);
  }
}

/**
 * 任何 catch 到的值 → 宿主错误形状。
 *
 * 带 code 的对象原样保留；没有 code 的 JS Error / IPC 字符串统一归到 `LAUNCHER_INTERNAL`，
 * 原始串只进 `detail`，主行仍走本地文案表，不把英文栈或 IPC 异常直接铺到玩家面前。
 */
export function toLauncherError(raw: unknown): LauncherError {
  if (typeof raw === 'object' && raw !== null) {
    const value = raw as Record<string, unknown>;
    const code = typeof value.code === 'string' && value.code.trim() ? value.code : undefined;
    const message = typeof value.message === 'string' ? value.message : undefined;
    const detail = typeof value.detail === 'string' ? value.detail : undefined;
    const retryable = typeof value.retryable === 'boolean' ? value.retryable : undefined;
    if (code) return { code, message, detail, retryable };
    const combined = [message, detail].filter(Boolean).join('\n');
    return { code: 'LAUNCHER_INTERNAL', detail: combined || fallbackDetail(raw) };
  }
  return { code: 'LAUNCHER_INTERNAL', detail: String(raw) };
}
