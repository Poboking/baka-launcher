/**
 * 宿主窗口外观适配：把解析后的底色交给浏览器外壳。
 *
 * 主题系统只负责算出语义 Token；知道 `launcher_window_background` 这条命令的只有这里。
 * 以后再要一个 Web 预览环境，换掉本文件即可，主题实现不用动。
 *
 * 颜色唯一来源仍是 `tokens.css`：这里读 `--color-background` 的计算值，不复制调色板。
 * 浏览器里（`?mock=1`）没有真实宿主，`invoke` 走夹具，直接跳过。
 */
import { invoke } from '@tauri-apps/api/core';

type Applied = { color: string; done: Promise<void> };

let applied: Applied | null = null;

/** 当前主题底色；读不到合法值就返回 null（宿主保留配置里的颜色）。 */
export function currentBackground(): string | null {
  const value = getComputedStyle(document.documentElement)
    .getPropertyValue('--color-background')
    .trim();
  return /^#[0-9a-f]{6}$/i.test(value) ? value : null;
}

/** 主题切换后同步窗口底色；同一颜色只发一次，在途请求复用同一个 promise。 */
export function syncWindowBackground(): Promise<void> {
  if (!('__TAURI_INTERNALS__' in window)) {
    return Promise.resolve();
  }
  const color = currentBackground();
  if (!color) {
    return Promise.resolve();
  }
  if (applied?.color === color) {
    return applied.done;
  }
  const done = invoke('launcher_window_background', { color }).then(
    () => {},
    () => {
      // 失败就忘掉：下一次主题切换还能重试。
      if (applied?.color === color) {
        applied = null;
      }
    },
  );
  applied = { color, done };
  return done;
}
