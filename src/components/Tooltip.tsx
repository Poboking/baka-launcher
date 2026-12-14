import { useEffect, useRef, useState } from 'react';
import type { CSSProperties } from 'react';

type Placement = 'top' | 'bottom' | 'right';

interface TipState {
  text: string;
  rect: DOMRect;
  placement: Placement;
  /** 同一段文案在不同元素上要重播入场，所以拿元素的位置当 key 的一部分。 */
  key: string;
}

/** 出现延迟：鼠标扫过工具栏时不该一路弹气泡。 */
const SHOW_DELAY = 320;

/**
 * 全站唯一的悬浮提示层。
 *
 * 浏览器自带的 `title` 是系统组件：字体、内边距、投影、出现时机、消失时机全由系统决定，
 * 深色主题里它就是一块浅灰方块——而且和这套墨线纸片放在一起，一眼能看出"这不是这里的东西"。
 * 所以 `title` 一律换成 `data-tip`，由这一层来画。
 *
 * 用事件委托而不是给每个元素包一个组件：带提示的元素只会越来越多，
 * 而这一层在 DOM 里永远只有一个节点，也不会被父级的 `overflow` 裁掉
 * （真 tooltip 常死在 `overflow: hidden` 上）。
 */
export default function TooltipLayer() {
  const [tip, setTip] = useState<TipState | null>(null);
  const timerRef = useRef<number>(0);
  const currentRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    const clear = () => {
      window.clearTimeout(timerRef.current);
      currentRef.current = null;
      setTip(null);
    };

    const show = (el: HTMLElement) => {
      const text = el.dataset.tip;
      if (!text) return;
      const rect = el.getBoundingClientRect();
      setTip({
        text,
        rect,
        placement: (el.dataset.tipPos as Placement | undefined) ?? 'top',
        key: `${text}|${Math.round(rect.left)}|${Math.round(rect.top)}`,
      });
    };

    const onOver = (event: MouseEvent) => {
      const target = event.target as Element | null;
      const el = target?.closest?.<HTMLElement>('[data-tip]') ?? null;
      if (el === currentRef.current) return;
      window.clearTimeout(timerRef.current);
      setTip(null);
      currentRef.current = el;
      if (el) timerRef.current = window.setTimeout(() => show(el), SHOW_DELAY);
    };

    // 位置一旦变了（滚动、点下去、按键、窗口失焦）就收起：固定定位的气泡跟不住滚动，
    // 留着只会变成一块飘在原地的纸。
    // 键盘走到哪，提示就跟到哪：只认鼠标的话，Tab 出来的那颗图标永远没有说明。
    // 但鼠标点出来的焦点不算——按钮被点完仍持焦，气泡会在正上方赖着不走，挡住它刚打开的东西。
    // 所以只在 `:focus-visible` 成立时当作"键盘走到这里"。
    const onFocus = (event: FocusEvent) => {
      const el = (event.target as Element | null)?.closest?.<HTMLElement>('[data-tip]') ?? null;
      window.clearTimeout(timerRef.current);
      setTip(null);
      currentRef.current = null;
      if (el && el.matches(':focus-visible')) {
        currentRef.current = el;
        show(el);
      }
    };

    const onLeave = () => clear();

    document.addEventListener('mouseover', onOver);
    document.addEventListener('focusin', onFocus);
    document.addEventListener('focusout', onLeave);
    document.addEventListener('mouseleave', onLeave, true);
    document.addEventListener('mousedown', clear, true);
    document.addEventListener('keydown', clear, true);
    window.addEventListener('blur', clear);
    window.addEventListener('scroll', clear, true);
    window.addEventListener('resize', clear);

    return () => {
      document.removeEventListener('mouseover', onOver);
      document.removeEventListener('focusin', onFocus);
      document.removeEventListener('focusout', onLeave);
      document.removeEventListener('mouseleave', onLeave, true);
      document.removeEventListener('mousedown', clear, true);
      document.removeEventListener('keydown', clear, true);
      window.removeEventListener('blur', clear);
      window.removeEventListener('scroll', clear, true);
      window.removeEventListener('resize', clear);
      window.clearTimeout(timerRef.current);
    };
  }, []);

  if (!tip) return null;

  const style: CSSProperties =
    tip.placement === 'right'
      ? {
          left: tip.rect.right + 10,
          top: tip.rect.top + tip.rect.height / 2,
          transform: 'translateY(-50%)',
        }
      : tip.placement === 'bottom'
        ? {
            left: tip.rect.left + tip.rect.width / 2,
            top: tip.rect.bottom + 8,
            transform: 'translateX(-50%)',
          }
        : {
            left: tip.rect.left + tip.rect.width / 2,
            top: tip.rect.top - 8,
            transform: 'translate(-50%, -100%)',
          };

  return (
    // `key` 让"换到另一个元素"这件事被当成换了一张纸：`.tip` 的入场动画只在挂载时播，
    // 复用同一个节点的话，第二个元素的说明是直接"出现"的（`TipState.key` 就是为它留的）。
    <div key={tip.key} className="tip" style={style} role="tooltip">
      {tip.text}
    </div>
  );
}
