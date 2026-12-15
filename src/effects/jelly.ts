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
 *
 * 手感是量出来的：同样的 300 / 14（就是手写那版的 k / d，阻尼比 0.40）交给库，
 * 起手那一压一模一样，收尾却拖到 1 s——最后那 0.7% 在原地抖，读起来像橡皮筋没停。
 * 病根不在参数，在库的 `precision` 默认 0.01：**差 1% 就算到了**，那 1% 是肉眼能看见
 * 的缝，而且离手时还有速度。收到 0.002 之后同一条曲线 366 ms 落地，过冲仍是 3.2%：
 * 形和手写那版一致，尾巴短了。
 */
import { SpringValue } from '@react-spring/web';

/**
 * 全站唯一一套弹簧口径。别的动效（折叠卡的高度、开关旋钮）都从这里取 k/d，
 * 手感才不会一边是果冻、一边是橡皮。
 */
export const JELLY_CONFIG = { tension: 300, friction: 14, precision: 0.002 };
/**
 * `precision` 是**绝对值**：缩放上 0.002 是 0.2%；位移上 0.002 px 等于永远到不了。
 * 所以抬起那一条单独放宽到 0.3 px——肉眼在这一层分辨不出 1 px 的差。
 */
const LIFT_CONFIG = { ...JELLY_CONFIG, precision: 0.3 };
/** 硬兜底：这时候残余不足 1 px，一律收场（正常路径 366 ms 自己就停了）。 */
const HARD_LAND = 420;

/**
 * 超过这个高度就不做缩放，只抬起 + 淡入。
 *
 * 缩放一页 1000 px 以上、文字排满的面，每一帧都要把整层重新栅格化一次
 * （合成器只能缩已有纹理，字会先糊再锐）。真机上读到的就是"换页那一下有点顿"，
 * 而且字在 366 ms 里是虚的。矮页面缩放区小、代价可接受，果冻感留着；
 * 长页面退成"抬起来再落下"，位移走合成器，一帧都不用重画。
 */
const SCALE_MAX_HEIGHT = 900;

function calm(): boolean {
  try {
    return matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

function screenHeight(): number {
  try {
    return window.innerHeight || 900;
  } catch {
    return 900;
  }
}

export function jelly(el: HTMLElement | null): () => void {
  if (!el || calm()) return () => undefined;

  const shelf = el.scrollHeight <= SCALE_MAX_HEIGHT + screenHeight() * 0.35;
  const sx = new SpringValue(shelf ? 1.048 : 1);
  const sy = new SpringValue(shelf ? 0.87 : 1);
  const lift = new SpringValue(shelf ? 8 : 10);

  const apply = () => {
    el.style.transform = shelf
      ? `translate3d(0, ${lift.get().toFixed(2)}px, 0) scale(${sx.get().toFixed(4)}, ${sy.get().toFixed(4)})`
      : `translate3d(0, ${lift.get().toFixed(2)}px, 0)`;
  };

  let stop = false;
  let timer = 0;
  const cleanup = () => {
    if (stop) return;
    stop = true;
    window.clearTimeout(timer);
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
  const props = { config: JELLY_CONFIG, onChange: apply, onRest: done };
  sx.start({ to: 1, ...props });
  sy.start({ to: 1, ...props });
  lift.start({ to: 0, ...props, config: LIFT_CONFIG });
  timer = window.setTimeout(cleanup, HARD_LAND);

  return cleanup;
}
