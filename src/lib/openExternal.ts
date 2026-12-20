import { external } from '../api/client';

function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/** 用系统默认浏览器打开外部链接；宿主侧负责校验 http/https。 */
export async function openExternal(url: string): Promise<void> {
  if (!url) return;
  if (!isTauriHost()) {
    window.open(url, '_blank', 'noopener,noreferrer');
    return;
  }
  try {
    await external.open(url);
  } catch {
    window.open(url, '_blank', 'noopener,noreferrer');
  }
}