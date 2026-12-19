/** 展示用格式化：全部是纯函数，不碰 i18n、不读全局状态。 */

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const digits = value >= 100 || unit === 0 ? 0 : 1;
  return `${value.toFixed(digits)} ${units[unit]}`;
}

/** 时间戳（ISO 字符串或毫秒）→ 本地 `MM-DD HH:mm`；字符串坏值原样返回，数字坏值给 `—`。 */
export function formatDate(value: string | number | null | undefined): string {
  if (value === null || value === undefined || value === '') return '—';
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return typeof value === 'string' ? value : '—';
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(
    date.getMinutes(),
  )}`;
}

/** 毫秒时间戳。数字直接交给 `formatDate`：那里已经挡住 Invalid Date，
 *  不经过 `toISOString()`——它对越界的毫秒会抛 RangeError，而渲染里抛一次就是整页白掉。 */
export function formatMtime(ms: number | null | undefined): string {
  return formatDate(ms);
}

/** 毫秒 → `1:23` / `1:02:03`。 */
export function formatElapsed(ms: number): string {
  if (!Number.isFinite(ms)) return "0:00";
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return hours > 0 ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${minutes}:${pad(seconds)}`;
}

export function shortHash(value: string | null | undefined, length = 10): string {
  if (!value) return "—";
  const plain = value.includes(":") ? value.slice(value.indexOf(":") + 1) : value;
  return plain.slice(0, length);
}

export function lastSegment(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

/** Windows 退出码：负的 32 位值按无符号十六进制显示（-1073741515 → 0xC0000135）。 */
export function formatExitCode(code: number): string {
  if (!Number.isFinite(code)) return '—';
  if (code < 0) return `0x${(code >>> 0).toString(16).toUpperCase().padStart(8, '0')}`;
  return String(code);
}
