/**
 * 弹窗果冻入场：整张纸先横向压宽、纵向压扁再回弹到原状。
 *
 * 用 Web Animations API 把解析出来的阻尼弹簧采样成关键帧，交给合成器播放：
 * 只动 transform / opacity，不碰 width、height、filter，整段动画没有逐帧 JS 写入。
 * 采样点每 20 ms 一个，浏览器在两帧之间线性插值已经足够接近真弹簧。
 * 系统减动效或设置里关掉「果冻」时直接不启动。
 */
import { motionOn } from '../lib/motion';

const DURATION = 580;
const STEPS = 29;
/** 欠阻尼弹簧参数：ζ≈0.32 给到约 34% 过冲，收尾 580 ms 内落到肉眼不可见。 */
const OMEGA = 24;
const ZETA = 0.32;
const OMEGA_D = OMEGA * Math.sqrt(1 - ZETA * ZETA);
const DECAY = ZETA * OMEGA;

function calm(): boolean {
  try {
    return matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

function dialogKeyframes(): Keyframe[] {
  const frames: Keyframe[] = [];
  for (let index = 0; index <= STEPS; index += 1) {
    const progress = index / STEPS;
    const seconds = (progress * DURATION) / 1000;
    const tail = index === STEPS ? 0 : Math.exp(-DECAY * seconds);
    const spring =
      tail === 0
        ? 0
        : tail *
          (Math.cos(OMEGA_D * seconds) + (DECAY / OMEGA_D) * Math.sin(OMEGA_D * seconds));
    const scaleX = 1 + 0.11 * spring;
    const scaleY = 1 - 0.21 * spring;
    const lift = 18 * spring;
    const opacity = index === STEPS ? 1 : Math.min(1, 1 - Math.exp(-seconds * 30));
    frames.push({
      transform: `translate3d(0, ${lift.toFixed(2)}px, 0) scale(${scaleX.toFixed(4)}, ${scaleY.toFixed(4)})`,
      opacity: opacity.toFixed(3),
    });
  }
  return frames;
}

const KEYFRAMES = dialogKeyframes();

export function dialogJelly(el: HTMLElement | null): () => void {
  if (!el || calm() || !motionOn('jelly')) return () => undefined;
  if (typeof el.animate !== 'function') return () => undefined;

  const overlay = el.closest<HTMLElement>('.overlay');
  overlay?.classList.add('is-jelly-anim');
  el.style.willChange = 'transform, opacity';

  const animation = el.animate(KEYFRAMES, {
    duration: DURATION,
    easing: 'linear',
    fill: 'both',
  });

  let stopped = false;
  const cleanup = () => {
    if (stopped) return;
    stopped = true;
    animation.onfinish = null;
    animation.cancel();
    el.style.willChange = '';
    overlay?.classList.remove('is-jelly-anim');
  };
  animation.onfinish = cleanup;
  return cleanup;
}