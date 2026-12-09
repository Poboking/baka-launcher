import { invoke } from '@tauri-apps/api/core';

/**
 * 把当前主题的窗口底色交给宿主。
 *
 * WebView 提交首帧之前，屏幕上露出的是宿主窗口的底色；`tauri.conf` 里只能写死一个值，
 * 浅色主题冷启动就会先闪一下深色。这里读的是 `--color-background` 的计算值，宿主
 * 只负责设置，颜色仍然只有 `tokens.css` 一份。
 *
 * 浏览器里（`?mock=1`）没有真实宿主，`invoke` 走夹具，直接跳过。
 */

type Applied = { color: string; done: Promise<void> };

let applied: Applied | null = null;

function currentBackground(): string | null {
  const value = getComputedStyle(document.documentElement)
    .getPropertyValue('--color-background')
    .trim();
  return /^#[0-9a-f]{6}$/i.test(value) ? value : null;
}

export function syncWindowBackground(): Promise<void> {
  if (!('__TAURI_INTERNALS__' in window)) {
    return Promise.resolve();
  }
  const color = currentBackground();
  if (!color) {
    return Promise.resolve();
  }
  // 同一颜色只发一次；在途请求也返回同一个 promise，调用方 await 到的是真正落地的时刻。
  if (applied?.color === color) {
    return applied.done;
  }
  const done = invoke('launcher_window_background', { color }).then(
    () => {},
    () => {
      // 失败就忘掉，下一次主题切换还能重试。
      if (applied?.color === color) {
        applied = null;
      }
    },
  );
  applied = { color, done };
  return done;
}
