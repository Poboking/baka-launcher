/**
 * 折叠卡的高度弹簧。
 *
 * 折叠卡以前是 `hidden` 硬切：展开那一帧，下面那张"关于"卡往上/往下瞬移 174 px，
 * 读起来就是"页面自己抖了一下"。高度必须由弹簧长出来，下面的卡才是被推开的。
 *
 * 展开方向上的过冲是**空档**，不是裁切：高度超过内容高就多露出一截卡片自带的留白，
 * 字一个也不会被切（只有折叠方向才需要夹住 0）。所以这里敢留一点弹（ζ≈0.60）——
 * 实测 174.5 → 峰值 190.8（+9.3%）、344 ms 落地，正是"纸被拉开又回弹"的那一下。
 * 收起反过来：越利落越好，ζ≈0.83、267 ms，不在"关掉"这件事上留情绪。
 */
import { SpringValue } from '@react-spring/web';
import { JELLY_CONFIG } from './jelly';
import { motionOn } from '../lib/motion';

const OPEN_CONFIG = { ...JELLY_CONFIG, tension: 620, friction: 30, precision: 0.5 };
const CLOSE_CONFIG = { ...JELLY_CONFIG, tension: 700, friction: 44, precision: 0.5 };

/** 一个元素只该有一条高度弹簧：连点两下时，先停掉旧的再量新的，否则两条都在写 height。 */
const live = new WeakMap<HTMLElement, SpringValue<number>>();

function calm(): boolean {
  try {
    return matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

/**
 * 把 `el` 的高度从"现在屏幕上的值"弹到 `open ? 内容高 : 0`。
 *
 * 返回的清理函数只停弹簧、不动 `height`：下一次接手要读的正是它停在哪儿。
 */
export function foldHeight(el: HTMLElement | null, open: boolean): () => void {
  if (!el) return () => undefined;

  const prev = live.get(el);
  if (prev) {
    prev.stop();
    live.delete(el);
  }

  // 从上一段动画中途接手时，内联 height 是"上一帧"，getBoundingClientRect 才是屏幕上的真值。
  const from = el.getBoundingClientRect().height;

  if (calm() || !motionOn('jelly')) {
    el.classList.toggle('is-open', open);
    el.style.height = open ? '' : '0px';
    return () => undefined;
  }

  el.style.height = `${from}px`;
  el.classList.remove('is-open');
  // 钉成像素之后 `scrollHeight` 仍是内容全高（overflow: hidden 不改变它），这是唯一准的量法。
  const to = open ? el.scrollHeight : 0;

  const spring = new SpringValue(from);
  live.set(el, spring);
  spring.start({
    to,
    config: open ? OPEN_CONFIG : CLOSE_CONFIG,
    // onChange 拿到的是 AnimationResult（v10 起），这里直接读弹簧自己的值，
    // 少一层解包，也避免"回调参数类型变了"这种只在编译期才发现的漂移。
    onChange: () => {
      // 折叠方向会过冲到负高度，负 height 是无效值，夹住 0 免得某一帧闪一下。
      el.style.height = `${Math.max(0, spring.get()).toFixed(2)}px`;
    },
    onRest: () => {
      // 收尾前被新的切换接管时，这条 onRest 会迟到一步——认一下自己是不是还在册。
      if (live.get(el) !== spring) return;
      live.delete(el);
      // 落地后把高度还给布局：写死像素的话，窗口一拉宽、开关文案一变长就被裁。
      el.classList.toggle('is-open', open);
      el.style.height = open ? '' : '0px';
    },
  });

  return () => {
    spring.stop();
    live.delete(el);
  };
}
