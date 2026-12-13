/**
 * 果冻入场：换页那一拍，纸被端上来。
 *
 * 物理交给 `@react-spring/web` 的 `SpringValue`：tension/friction 是社区验证过的口径，
 * 它自己也把所有弹簧挂在同一帧循环上（rafz 合帧），不需要我们再维护一条 rAF。
 * 但**不包 `animated.div`**：那会往 `.stage` 和 `.view` 之间插一层 DOM，`.view` 的
 * `min-height: 100%`、`margin-inline: auto` 全部要重算。这里只订阅数值、写内联样式。
 *
 * 果冻不是缩放：x/y 两条同参弹簧起点一压一挤（1.048 / 0.87），落定时过冲方向天然相反，
 * 就是体积守恒的反向摆；第三条管"抬起 8px 再落下"。
 *
 * 系统要求减动效时整段不启动——一次都不写内联样式。
 */
import { SpringValue } from '@react-spring/web';

const CONFIG = { tension: 300, friction: 14 };

function calm(): boolean {
  try {
    return matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

export function jelly(el: HTMLElement | null): () => void {
  if (!el || calm()) return () => undefined;

  const sx = new SpringValue(1.048);
  const sy = new SpringValue(0.87);
  const lift = new SpringValue(8);

  const apply = () => {
    el.style.transform = `translate3d(0, ${lift.get().toFixed(2)}px, 0) scale(${sx.get().toFixed(4)}, ${sy.get().toFixed(4)})`;
  };

  let stop = false;
  const cleanup = () => {
    if (stop) return;
    stop = true;
    sx.stop();
    sy.stop();
    lift.stop();
    el.style.transform = '';
    el.classList.remove('is-jelly');
  };
  const done = () => {
    if (!sx.isAnimating && !sy.isAnimating && !lift.isAnimating) cleanup();
  };

  el.classList.add('is-jelly');
  const props = { config: CONFIG, onChange: apply, onRest: done };
  sx.start({ to: 1, ...props });
  sy.start({ to: 1, ...props });
  lift.start({ to: 0, ...props });

  return cleanup;
}
