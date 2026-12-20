import { useEffect, useLayoutEffect, useRef } from 'react';
import type { ReactNode } from 'react';
import { dialogJelly } from '../effects/dialogJelly';

type Variant = 'card' | 'ask';

/** 浮层栈：只有最上面一层吃 Esc。 */
const stack: Record<string, never>[] = [];

/**
 * 每一层浮层的"开门人"。
 *
 * 不能等到 `useEffect` 里再读 `document.activeElement`：子组件上的 `autoFocus` 在提交阶段
 * 就已经把焦点抢走了，读到的永远是浮层里那个输入框，于是关闭后焦点落到 `body`（键盘玩家
 * 直接失忆）。这里在**按下那一刻**就记住被按的控件；键位激活（Enter/空格）记当前焦点。
 * 按层号存：嵌套浮层（计划框上再弹确认框）关闭时各回各家，不会退到第一层背后的按钮上。
 */
const openers: (HTMLElement | null)[] = [];

document.addEventListener(
  'pointerdown',
  (event) => {
    const target = event.target as Element | null;
    openers[stack.length] =
      target?.closest<HTMLElement>('button, a, input, select, textarea, [tabindex]') ?? null;
  },
  true,
);

document.addEventListener(
  'keydown',
  (event) => {
    if (event.key !== 'Enter' && event.key !== ' ' && event.key !== 'Spacebar') return;
    openers[stack.length] = document.activeElement as HTMLElement | null;
  },
  true,
);

const FOCUSABLE = [
  'button:not(:disabled)',
  '[href]',
  'input:not(:disabled)',
  'select:not(:disabled)',
  'textarea:not(:disabled)',
  '[tabindex]:not([tabindex="-1"])',
].join(',');

/**
 * 全站唯一的浮层壳：遮罩、Esc、点背板、焦点圈、焦点归还。
 *
 * 以前每张对话框各写一遍 `role="dialog" aria-modal`，于是只有确认框能按 Esc，
 * 版本列表、候选程序、内容包计划、存档导入这四张只能靠鼠标找那颗按钮——同一个
 * 界面里"浮层怎么退出"不该有四种答案。
 *
 * 三条纪律：
 * ① **Esc 只归最上面那一层**：宿主-backdrop 可以嵌套（计划框上再弹确认框），
 *    用栈判定，一次按键只关一层。
 * ② **Tab 不出圈**：焦点在浮层内循环；关掉后还给打开它的那个按钮——键盘玩家的
 *    焦点不能掉到 body 上（那等于"我按到哪了"）。
 * ③ **点背板 = 取消**，但只认 `mousedown` 落在背板本身：从框内拖选文字、松手时
 *    划过背板不该把整个对话框带走。
 */
export default function Modal({
  children,
  variant = 'card',
  wide = false,
  className,
  label,
  onClose,
  jelly = false,
}: {
  children: ReactNode;
  variant?: Variant;
  wide?: boolean;
  className?: string;
  /** 无障碍名：没有可见标题的浮层也得能被读出来。 */
  label?: string;
  /** 给了才可关（Esc / 点背板）；不给就是必须走完的流程。 */
  onClose?: () => void;
  /** 卡片弹窗的果冻入场；只驱动 transform/opacity，减动效或设置关闭时自动跳过。 */
  jelly?: boolean;
}) {
  const boxRef = useRef<HTMLDivElement>(null);
  // 渲染那一刻的焦点。到 effect 里再读就晚了：框内的 `autoFocus` 已经在提交阶段生效。
  const preOpen = useRef<HTMLElement | null>(document.activeElement as HTMLElement | null);
  const token = useRef<Record<string, never>>({});
  // `onClose` 通常是内联箭头，每次父组件重渲染都会换一个新的。把它放进依赖数组，
  // 效果就会跟着每次按键重跑一遍：栈被弹出再压回、焦点被还给开门人再抢回来、
  // 输入框的 `onFocus` 全选把刚敲的字重新选中。所以只认第一次拿到的那个函数。
  const closeRef = useRef(onClose);
  closeRef.current = onClose;

  // 入场弹簧必须在浏览器绘制前落好第一帧，否则会先闪一下满尺寸再压扁。
  useLayoutEffect(() => {
    if (!jelly) return;
    return dialogJelly(boxRef.current);
  }, [jelly]);

  useEffect(() => {
    const tokenValue = token.current;
    const depth = stack.length;
    const opener = openers[depth] ?? null;
    openers[depth] = null;
    stack.push(tokenValue);

    // 有开门人就还给开门人；没有（程序化打开）才退回当时焦点。
    // 当时焦点已经落在框里（`autoFocus` 在提交阶段就抢了）说明它不算数，
    // 否则关闭后会把焦点"还"给一个马上被卸载的输入框，最后掉到 body 上。
    const active = preOpen.current;
    const inside = boxRef.current?.contains(active ?? null) ?? false;
    const previous =
      opener && document.contains(opener)
        ? opener
        : active && active !== document.body && !inside && document.contains(active)
          ? active
          : null;

    const onKey = (event: KeyboardEvent) => {
      if (stack[stack.length - 1] !== tokenValue) return;
      const box = boxRef.current;
      if (!box) return;

      if (event.key === 'Escape') {
        if (!closeRef.current) return;
        // 捕获阶段就截住：壳自己那条「Esc 返回上一级」不该在关浮层的同时把页面也退掉。
        event.preventDefault();
        event.stopPropagation();
        closeRef.current();
        return;
      }

      if (event.key !== 'Tab') return;
      const nodes = Array.from(box.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
        (node) => node.offsetParent !== null,
      );
      if (nodes.length === 0) {
        event.preventDefault();
        box.focus();
        return;
      }
      const first = nodes[0];
      const last = nodes[nodes.length - 1];
      const active = document.activeElement;
      const outside = !box.contains(active);
      if (event.shiftKey && (active === first || outside)) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && (active === last || outside)) {
        event.preventDefault();
        first.focus();
      }
    };

    document.addEventListener('keydown', onKey, true);

    // 首帧落点：让组件自己的 `autoFocus` 先说话；没人抢就进框（不是第一个按钮——
    // 确认框的第一个按钮往往是「取消」，焦点不该默认压在破坏性动作的邻居上）。
    const box = boxRef.current;
    if (box && !box.contains(document.activeElement)) {
      const first = box.querySelector<HTMLElement>('[autofocus], ' + FOCUSABLE);
      (first ?? box).focus();
    }

    return () => {
      const index = stack.lastIndexOf(tokenValue);
      if (index >= 0) stack.splice(index, 1);
      document.removeEventListener('keydown', onKey, true);
      // 焦点归还：目标可能已经被卸载（例如它打开的那个实例没了），accept 失败即可。
      if (previous && document.contains(previous)) previous.focus();
    };
  }, []);

  return (
    <div
      className={variant === 'ask' ? 'ask-backdrop' : 'overlay'}
      onMouseDown={
        onClose
          ? (event) => {
              if (event.target === event.currentTarget) onClose();
            }
          : undefined
      }
    >
      <div
        ref={boxRef}
        className={[
          variant === 'ask' ? 'ask' : 'dialog',
          wide ? 'wide' : '',
          className ?? '',
        ]
          .filter(Boolean)
          .join(' ')}
        role="dialog"
        aria-modal="true"
        aria-label={label}
        tabIndex={-1}
      >
        {children}
      </div>
    </div>
  );
}
