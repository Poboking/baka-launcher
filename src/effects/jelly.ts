/**
 * 果冻入场：换页那一拍，纸被端上来。
 *
 * 不是缩放。单个 `scale` 出来的是"放大"，不是"果冻"——果冻要的是**体积守恒的反向摆**：
 * 落定时纵向冲过 1，横向同时被挤瘦；再反过来摆一次，两次之后停住。
 *
 * 所以这里用两条同参弹簧分别喂 x/y，起点是一压一挤（0.9 / 1.045）：两条曲线过冲的
 * 方向天然相反，不需要额外写插值。第三个弹簧只管"抬起来 6px 再落下"。
 *
 * 复用 sakuga 的 `Spring`（子步积分，低帧率下不会变软）与共享时钟：页面里没别的特效时
 * rAF 整条停下，不为入场白烧帧。参数是照 ζ≈0.43 试出来的：约两次可见回摆，0.85 s 收净。
 *
 * 系统要求减动效时整段不启动——一次都不写内联样式，免得闪一下再清。
 */
import { onFrame, Spring } from './sakuga';

/** 0.85 s 后收工：留内联 transform 会让这个元素变成后代 `position: fixed` 的包含块。 */
const LIFE = 0.85;
const FADE = 0.16;

function calm(): boolean {
  try {
    return matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

export function jelly(el: HTMLElement | null): () => void {
  if (!el || calm()) return () => undefined;

  const sy = new Spring(0.87, 300, 14);
  const sx = new Spring(1.048, 300, 14);
  const lift = new Spring(8, 300, 14);
  sy.to = 1;
  sx.to = 1;
  lift.to = 0;

  el.classList.add('is-jelly');
  let t = 0;
  let off: (() => void) | null = null;

  const finish = () => {
    off?.();
    off = null;
    el.style.transform = '';
    el.style.opacity = '';
    el.classList.remove('is-jelly');
  };

  off = onFrame((dt) => {
    t += dt;
    if (t >= LIFE) {
      finish();
      return;
    }
    sy.step(dt);
    sx.step(dt);
    lift.step(dt);
    el.style.transform = `translate3d(0, ${lift.x.toFixed(2)}px, 0) scale(${sx.x.toFixed(4)}, ${sy.x.toFixed(4)})`;
    el.style.opacity = String(Math.min(1, 0.55 + 0.45 * (t / FADE)));
  });

  return finish;
}
