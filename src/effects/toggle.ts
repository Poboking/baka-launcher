/**
 * 开关旋钮：位置交给弹簧，不用 CSS transition。
 *
 * 这里的"果冻"不是位移过冲，是**挤压**：弹簧在路上时按距离横向拉宽一点（最多 12%），
 * 到站回弹成 1。位移只有 20 px，光有过冲读不出弹性，加上这点形变才像一块被推着走的软东西。
 *
 * 不用 CSS 曲线的原因：`cubic-bezier(.34,1.4,.64,1)` 是定长的，快慢由曲线决定；
 * 弹簧则是"被推了一把"，中途被反向点击时能带着当前速度拐回去——连点两下最容易看出差别。
 */
import { useLayoutEffect, useRef } from 'react';
import type { RefObject } from 'react';
import { SpringValue } from '@react-spring/web';
import { JELLY_CONFIG } from './jelly';

/** 轨道行程：轨道内宽 41（44 减两侧 1.5 的边）减旋钮 17，再留 4 的空隙。 */
const TRAVEL = 20;
const SQUASH = 0.12;
/**
 * 20 px 的行程上，落地时间由摩擦决定（≈ 摩擦/2 每秒的衰减），过冲由阻尼比决定
 * （ζ = 摩擦 / 2√张力）。想"一弹就停"，两个一起抬：ζ≈0.6 留一点点弹，落地 ~230 ms。
 * 参数照旧不凭手感猜——`probe-knob.js` 逐帧读 matrix 的 x 与 sx 量出来的。
 */
const KNOB_CONFIG = { ...JELLY_CONFIG, tension: 1700, friction: 50, precision: 0.004 };

function calm(): boolean {
  try {
    return matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

/** 首帧内联值：旋钮不该在挂载那一刻从左滑到右。 */
export function knobAt(on: boolean): string {
  return `translateX(${(on ? 1 : 0) * TRAVEL}px)`;
}

/**
 * `on` 的初始位置直接落在终点——否则设置页一挂载，四颗旋钮会齐刷刷滑一遍；
 * 只有之后的变化才走弹簧。
 */
export function useKnobSpring(on: boolean): RefObject<HTMLSpanElement | null> {
  const node = useRef<HTMLSpanElement | null>(null);
  const spring = useRef<SpringValue<number> | null>(null);

  // 必须 layout 阶段：JSX 上的内联 transform 在提交阶段就被写成了**终点**，
  // useEffect 要等这一帧画完才跑——中间会露出一帧"旋钮已经到站、又跳回起点重新弹"。
  useLayoutEffect(() => {
    const el = node.current;
    if (!el) return;
    if (!spring.current) spring.current = new SpringValue(on ? 1 : 0);
    const s = spring.current;
    const target = on ? 1 : 0;
    const apply = (value: number) => {
      const squash = 1 + SQUASH * Math.min(1, Math.abs(value - target));
      el.style.transform = `translateX(${(value * TRAVEL).toFixed(2)}px) scaleX(${squash.toFixed(3)})`;
    };

    apply(s.get());
    if (calm()) {
      el.style.transform = `translateX(${target * TRAVEL}px)`;
      return;
    }
    s.start({ to: target, config: KNOB_CONFIG, onChange: () => apply(s.get()) });
    return () => {
      s.stop();
    };
  }, [on]);

  return node;
}
