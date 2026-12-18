import { useEffect, useState } from 'react';

/**
 * 一个全站共用的"现在"。
 *
 * 运行时长不是一次快照：游戏跑着，读数就该跟着走。但每行各挂一个 `setInterval`
 * 是十行十个定时器，且每行各写一份 `now`；这里只留**一个**定时器，只通知
 * 真正在显示时长的那些行（订阅者都是"在跑"的行）。
 *
 * 10 秒一跳：分钟级的读数，1 秒一跳是白花 CPU；10 秒也足够让"开了多久"看起来是活的。
 * 没有订阅者时定时器不存在——静息的库页零定时器。
 */
const INTERVAL_MS = 10_000;

let current = Date.now();
let timer: number | null = null;
const listeners = new Set<() => void>();

function start() {
  if (timer !== null) return;
  timer = window.setInterval(() => {
    current = Date.now();
    for (const listener of listeners) listener();
  }, INTERVAL_MS);
}

function stop() {
  if (timer === null) return;
  window.clearInterval(timer);
  timer = null;
}

/**
 * 只给"确实在走"的读数用：`active=false` 时不建定时器。
 *
 * 初值与 `active` 变化时都必须刷新成真实当前时间：模块级 `current` 只在
 * 有订阅者时跳动，拿它当非激活面板的初值会让 `now` 停在应用启动那一刻，
 * 晚于它的会话被 `Math.min(end, now)` 夹成负数（游玩时长显示 -1 小时）。
 */
export function useNow(active = true): number {
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    current = Date.now();
    setNow(current);
    if (!active) return;
    const listener = () => setNow(current);
    listeners.add(listener);
    start();
    return () => {
      listeners.delete(listener);
      if (listeners.size === 0) stop();
    };
  }, [active]);

  return now;
}

/** `startedAt` → 已运行毫秒；坏值给 0，界面会显示 `0:00` 而不是 `NaN`。 */
export function elapsedSince(startedAt: string | null | undefined, now: number): number {
  if (!startedAt) return 0;
  const started = Date.parse(startedAt);
  if (Number.isNaN(started)) return 0;
  return Math.max(0, now - started);
}
