/**
 * 主题切换的圆形揭示（移植自 `Poboking/kojo-editor` 的 `packages/app/src/ui/theme-pref.ts`）。
 *
 * 为什么要 View Transition 而不是交叉淡入：换主题是整块换装，交叉淡入会让两套色同时存在
 * 半帧（浅色压在深色上读成灰泥）。这里只让一张画面在屏上，半径从点击处推到最远角。
 *
 * 本模块只做一件事：把"写 data-theme"这一步**同步**包进一次过渡，并在切换前把圆心与半径
 * 写到根元素上（几何量由 motion.css 的 `@keyframes baka-reveal` 消费）。
 */

export type RevealOrigin = { x: number; y: number };

/** 只为 `startViewTransition` 立的最小结构类型（DOM lib 不一定带它，也不引 any）。 */
interface ViewTransitionHandle {
  readonly finished?: Promise<void>;
}

type RevealCapableDocument = Document & {
  startViewTransition?: (update: () => void) => ViewTransitionHandle;
};

const REVEAL_X = '--theme-reveal-x';
const REVEAL_Y = '--theme-reveal-y';
const REVEAL_R = '--theme-reveal-r';

/**
 * 能不能做揭示。三条硬条件，任一不满足就**直接硬切**（与没有揭示的世界逐字一致）：
 * ① 内核认 `startViewTransition`（WebView2 的旧档没有）；
 * ② 系统没要求减弱动效——揭示是纯装饰，宁可少放一次动画。
 *
 * 读 matchMedia 抛错按"允许"走：这里没有靠动画才能成立的事实，不该因抛错丢掉观感。
 */
export function revealAllowed(): boolean {
  if (typeof document === 'undefined' || typeof window === 'undefined') return false;
  if (typeof (document as RevealCapableDocument).startViewTransition !== 'function') return false;
  try {
    if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches === true) return false;
  } catch {
    /* 读不到系统档：按允许处理 */
  }
  return true;
}

/** 元素中心。键盘触发没有鼠标点，返回 null，由调用方退到视口中心。 */
export function centerOf(element: Element | null | undefined): RevealOrigin | null {
  try {
    if (!element) return null;
    const rect = element.getBoundingClientRect();
    if (rect.width === 0 && rect.height === 0) return null;
    return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
  } catch {
    return null;
  }
}

/** 圆环要盖满视口：取原点到最远那个角的距离（窗口尺寸变化不必另判）。 */
function radiusToCorner(x: number, y: number): number {
  const w = window.innerWidth;
  const h = window.innerHeight;
  return Math.hypot(Math.max(x, w - x), Math.max(y, h - y));
}

/** 揭示的代数。连点时后一次会打断前一次，前一次的收尾不能把后一次的几何量抹掉。 */
let revealSeq = 0;

/**
 * 执行一次切换。`apply` 必须是**同步**写 DOM 的那一步（调用方用 `flushSync` 提交 React 状态），
 * 否则新快照拍到的还是旧主题。
 *
 * 返回 true 表示走了揭示，false 表示硬切——只用于调试与测试，调用方无需分支。
 */
export function runWithReveal(apply: () => void, origin?: RevealOrigin | null): boolean {
  const root = typeof document === 'undefined' ? null : document.documentElement;
  if (!root || !revealAllowed()) {
    apply();
    return false;
  }

  const mine = ++revealSeq;
  const center = origin ?? { x: window.innerWidth / 2, y: window.innerHeight / 2 };
  const radius = radiusToCorner(center.x, center.y);

  root.style.setProperty(REVEAL_X, `${Math.round(center.x)}px`);
  root.style.setProperty(REVEAL_Y, `${Math.round(center.y)}px`);
  root.style.setProperty(REVEAL_R, `${Math.round(radius)}px`);

  const clear = (): void => {
    // 只撤自己这一代。这里不能像上游那样比对坐标：换主题的按钮永远是同一个点，
    // 连点两次的两个圆心逐像素相同，比对坐标会把第二次写得正好的几何量一起抹掉，
    // 圆的终值当场跳回兜底的 150vmax。
    if (mine !== revealSeq) return;
    root.style.removeProperty(REVEAL_X);
    root.style.removeProperty(REVEAL_Y);
    root.style.removeProperty(REVEAL_R);
  };

  const view = (document as RevealCapableDocument).startViewTransition!(() => {
    apply();
  });

  // `finished` 在被打断（连点）时会 reject；两种结局都要收尾。
  if (view.finished) void view.finished.then(clear, clear);
  else clear();
  return true;
}
