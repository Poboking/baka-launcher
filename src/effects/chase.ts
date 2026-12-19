/**
 * 进度条追数 —— 移植自 `Poboking/sakuga-vfx` 的 `progress` 组件（MIT）。
 *
 * 上游的条本身就是"被骑着走"的：云在前面冲，数字和条底下的地面都慢半拍。Baka 这边
 * 没有云（3 像素高的条也放不下云），但**追数这件事**必须照搬，它解决的是真问题：
 * 宿主按 10 Hz 抛进度事件，一次 0→52% 的跳变直接落到 `<span style="width">` 上就是"啪"
 * 地跳过去，玩家读到的不是"在装"，是"刷新了一下"。
 *
 * 上游那条律令原样抄下来（`progress.js` 的 `frame()`）：
 *
 *     p += dt * clamp((goal - p) * 3, 0.12, 0.9)
 *
 * 每秒钟只走「差距 × 3」那一截，但夹在 12%–90%/s 之间。效果是：小跳也至少走 0.17 s
 * （不会顿），大跳最多 90%/s（不会瞬移），而且**永远不超过目标**——进度条只会追上，
 * 不会先冲过头再退回。
 *
 * 与上游的两处不同，都是为这层架构改的：
 *   ① 不重渲染：宽度一帧一帧写进 DOM，不进 React state。Baka 的规矩是 10 Hz 的进度事件
 *      不许震整页（见 LibraryView 头注释），用 state 会每帧重渲染一整行。
 *   ② 首次挂载直接落在真值上，不演一遍 0→40%：条是"中途切进来看见的"，从零爬上来是假戏。
 */
import { useLayoutEffect, useRef } from 'react';

import { onFrame } from './sakuga';
import { motionOn } from '../lib/motion';

const clamp01 = (v: number) => Math.min(1, Math.max(0, v));

/** 系统要求减动效：不追，直接落到位。 */
function calm(): boolean {
  try {
    return matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

export function useProgressChase(percent: number | null) {
  const barRef = useRef<HTMLSpanElement>(null);
  const goal = useRef(percent === null ? 0 : clamp01(percent / 100));
  const value = useRef(goal.current);
  /** 上一次真正写进 DOM 的值：只在变化够大时才碰样式，避免每帧都触发样式重算。 */
  const painted = useRef(-1);
  /** `painted` 记的是**哪一根**条上的值：条被条件渲染摘掉再挂回来时是一个新节点。 */
  const paintedOn = useRef<HTMLSpanElement | null>(null);

  // 用 layout effect 在首次绘制前落宽度：`.task-bar` / `.update-bar` 是块级元素，
  // 等普通 effect（首帧之后）再写宽度，会先闪一帧 100% 再跳回真实进度。
  useLayoutEffect(() => {
    const bar = barRef.current;
    if (!bar) return;
    if (paintedOn.current !== bar) {
      // 新节点从 CSS 默认宽度开始，旧值还在 ref 里；不复位就会"同值跳过写入"，
      // 屏幕上是一根空条，直到百分比再动一格才出现。
      paintedOn.current = bar;
      painted.current = -1;
    }

    const paint = (v: number) => {
      if (Math.abs(v - painted.current) < 0.0004) return;
      painted.current = v;
      bar.style.width = `${(v * 100).toFixed(2)}%`;
    };

    const next = percent === null ? null : clamp01(percent / 100);
    if (next === null) {
      // 未知进度 / 连接中：空轨道，不能沿用上一次宽度或 CSS 的 auto（=100%）。
      // 保留 goal/value，进度恢复已知时还能从上次位置接上。
      paint(0);
      return;
    }

    if (next < goal.current) {
      // 往回走（任务重来、换了一个更大的分母）：直接落，别倒放动画。
      goal.current = value.current = next;
      paint(next);
      return;
    }
    goal.current = next;

    if (calm() || !motionOn('chase') || Math.abs(goal.current - value.current) < 0.0005) {
      value.current = goal.current;
      paint(value.current);
      return;
    }

    // 新挂载的节点先落当前值，别在等第一帧 RAF 时停在 0%。
    paint(value.current);
    let stop = () => {};
    stop = onFrame((dt) => {
      const gap = goal.current - value.current;
      if (gap <= 0.0005) {
        value.current = goal.current;
        paint(value.current);
        stop();
        return;
      }
      value.current = Math.min(goal.current, value.current + dt * Math.min(0.9, Math.max(0.12, gap * 3)));
      paint(value.current);
    });
    return stop;
  }, [percent]);

  return barRef;
}
