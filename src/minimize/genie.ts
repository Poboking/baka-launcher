/**
 * 最小化动画：在主窗口页面里铺一层全屏覆盖层，把窗口截图按神灯曲线吸向客户区边沿。
 *
 * **为什么不做独立遮罩窗口**：真机上三条路全死了 —— 透明窗口（layered）里
 * WebView2 的内容不上屏；改成不透明窗口后它自己的 WebView 连 canvas 都不渲染
 * （元素在、内容空）；而且遮罩必须预热，预热又必须可见。主窗口的 WebView
 * 一切正常，覆盖层直接继承它的渲染能力，零进程、零预热、零平台坑。
 *
 * **为什么是分条 `drawImage`**：神灯形状 = 每一行有不同的宽度和水平中心，
 * 这是仿射变换做不出来的东西。把截图切成 64 条横带、每条单独 `drawImage`
 * 缩放；条与条之间靠"目标高度多给 0.6 px"互相压住，缩到几十像素也不露缝。
 * 整段 440 ms、64 次调用，实测 3–6 ms/帧。
 *
 * **为什么覆盖层要一直留到系统最小化之后**：最后一帧（缩成边沿上一个小团）
 * 留在屏幕上交给 DWM 那条最小化动画去接，观感是"被吸走 → 顺势飞进任务栏"。
 * 提前撤掉会让中间闪一帧空窗口。
 *
 * 所有坐标都是本页的 CSS px：覆盖层画在哪个坐标系里，就由它自己算那个坐标系。
 */
import type { GenieMeta } from '../api/types';
import { DURATION, LAG, MINIMIZE_AT, easeAt } from './timeline';

/** 横带数量。每条在起点约 11 px，折线看不出来。 */
const ROWS = 64;

/** 行间重叠：相邻两条的目标高度各多给 0.6 px，把亚像素缝隙压死。 */
const SEAM = 0.6;

/** 落点小团的尺寸（CSS px）：一个任务栏按钮那么大。 */
const BLOB_W = 48;
const BLOB_H = 26;

/** 覆盖层的 class，样式由模块加载时注射一次。 */
const LAYER_CLASS = 'baka-genie-layer';

/** 挂在 `<html>` 上：动画期间把界面藏掉，只留覆盖层。 */
const BUSY_CLASS = 'baka-genie-busy';

/** 挂在 `<html>` 上：从"点了按钮"到"覆盖层接管"之间的那口气。 */
const ARM_CLASS = 'baka-genie-arming';

/** 抓不到位图时的替身动画：让整页朝任务栏塌缩一小段。 */
const FALLBACK_CLASS = 'baka-genie-collapse';

/** 替身动画的收尾监听是否已经挂上（重复最小化时不要叠加监听器）。 */
let collapseArmed = false;

/**
 * 抓图失败 / 宿主没接管时的退路：**不能什么都不演**。
 *
 * 玩家点了最小化，如果窗口是"啪一下没了"，他会怀疑自己点错了或者程序崩了；
 * 给一段 220 ms 的就地塌缩（整页缩向任务栏那一侧、同时淡出），至少让人确认
 * "是我点的、它走了"。这一段不需要位图，纯 CSS，永远不会失败。
 */
export async function collapseMinimize(): Promise<void> {
  ensureStyle();
  if (!document.getElementById('root')) return;
  document.documentElement.classList.add(FALLBACK_CLASS);
  await nextFrame();
  await new Promise<void>((resolve) => {
    window.setTimeout(resolve, 220);
  });
  // 类**不在这里撤**：紧接着窗口就最小化了，撤早一帧就会闪回一整屏。
  // 等它回来（焦点 / 尺寸变化）再撤，兜底 4 s —— 那时代码已经缩在任务栏里，
  // 删类也不会被看见。
  if (collapseArmed) return;
  collapseArmed = true;
  const clear = () => {
    collapseArmed = false;
    document.documentElement.classList.remove(FALLBACK_CLASS);
    window.removeEventListener('focus', clear);
    window.removeEventListener('resize', clear);
    window.clearTimeout(timer);
  };
  const timer = window.setTimeout(clear, 4000);
  window.addEventListener('focus', clear);
  window.addEventListener('resize', clear);
}

/**
 * 从点击到第一帧动画之间有 150–200 ms 的空窗（抓图 + 两次 IPC + 两帧预热）。
 * 这段时间界面必须给出反应，否则玩家会怀疑自己没点上。整页缩 0.4% 就够：
 * 是一口气，不是一次变形。
 */
export function armMinimize(): void {
  ensureStyle();
  document.documentElement.classList.add(ARM_CLASS);
}

export function disarmMinimize(): void {
  document.documentElement.classList.remove(ARM_CLASS);
}

/**
 * 一次动画的耗时读数。
 *
 * 放在 `window.__bakaGenieTiming` 上是给调试回路看的（`node tools/debug.mjs eval
 * __bakaGenieTiming`）：性能改动必须能给出改前/改后数字，"感觉变快了"不算。
 * 只在动画结束时写一次，静息态没有任何开销。
 */
export interface GenieTiming {
  /** 位图 → `drawImage` 源（`putImageData`）用了多久。 */
  decodeMs: number;
  /** 从进入动画到第一帧真正提交的间隔。 */
  firstFrameMs: number;
  /** 播了多少帧。 */
  frames: number;
  /** 单帧绘制平均 / 最慢。 */
  paintAvgMs: number;
  paintMaxMs: number;
  /** 整段动画的墙钟时间。 */
  totalMs: number;
  rows: number;
  pixels: number;
  /** 峰值帧间隔（抖动）：与 16.7 ms 的差越大越"卡"。 */
  worstGapMs: number;
  /** 最抖的那一帧是第几帧（`-1` = 没有抖动记录）。 */
  worstGapAt: number;
}

declare global {
  interface Window {
    __bakaGenieTiming?: GenieTiming;
    /** 两跳 IPC 各自的往返耗时（含位图传输）。同样只给调试回路看。 */
    __bakaGenieIpc?: { metaMs: number; frameMs: number; bytes: number };
  }
}

/**
 * 播一段最小化动画。返回的是一个**收尾函数**：
 * 调用方必须在这之后调 `frame.genieEnd()`（真正最小化），再调它撤掉覆盖层。
 */
export async function playMinimize(meta: GenieMeta, bitmap: ArrayBuffer): Promise<() => void> {
  ensureStyle();

  const createdAt = performance.now();
  const canvas = document.createElement('canvas');
  canvas.className = LAYER_CLASS;
  const ctx = canvas.getContext('2d', { alpha: true });
  if (!ctx) throw new Error('拿不到 2D 画布');

  const source = await toSource(bitmap, meta.width, meta.height);
  const decodeMs = performance.now() - createdAt;
  let finished = false;
  const finish = () => {
    if (finished) return;
    finished = true;
    // 位图攥着 15 MB：不还回去，下一次抓图就要和 GC 抢时间（真机上传输耗时
    // 在 95–237 ms 之间晃，差的就是这一段）。
    if (source instanceof ImageBitmap) source.close();
    // 覆盖层先留着：收尾这一刻屏幕上还应该是那个"缩到边沿的小团"，
    // 而不是一块被抽空的界面。等窗口真的被收走（或者玩家已经点回来）
    // 再由 `waitReturn` 一次性撤掉覆盖层并把界面放出来。
    waitReturn(canvas);
  };

  // 位图是**在**藏内容之前抓的，所以覆盖层是唯一该被看见的东西。
  // 不藏的话，动画收缩的中后段会在覆盖层底下露出真实界面 —— 一次明显的闪回。
  document.documentElement.classList.add(BUSY_CLASS);
  document.body.appendChild(canvas);

  // 逻辑宽高以本页视口为唯一真相；位图是物理像素，两者的比值就是这次的实际 DPI。
  const vw = canvas.clientWidth || window.innerWidth;
  const vh = canvas.clientHeight || window.innerHeight;
  const dpr = meta.width > 0 && vw > 0 ? meta.width / vw : window.devicePixelRatio || 1;

  canvas.width = Math.max(1, Math.round(vw * dpr));
  canvas.height = Math.max(1, Math.round(vh * dpr));
  // 之后所有绘制都用 CSS px 说话，缩放交给变换矩阵。
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.imageSmoothingEnabled = true;
  // 1080×720 缩到 48×26 时，低质量采样会闪成噪点。
  ctx.imageSmoothingQuality = 'high';

  const fromW = vw;
  const fromH = vh;
  const fromCx = vw / 2;
  // 落点：小团的中心贴在客户区边沿之外半个团，边缘正好被窗口边界裁住。
  const tip = {
    x: meta.edge === 'left' ? -BLOB_W / 2 : meta.edge === 'right' ? vw + BLOB_W / 2 : vw / 2,
    y: meta.edge === 'top' ? -BLOB_H / 2 : meta.edge === 'bottom' ? vh + BLOB_H / 2 : vh / 2,
  };

  const timing = { frames: 0, paintTotal: 0, paintMax: 0, worstGap: 0, worstGapAt: -1, last: 0 };
  const paint = (t: number) => {
    const t0 = performance.now();
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, fromW, fromH);

    /** 一行的进度：v=1（底边）立刻出发，v=0（顶边）滞后。漏斗就是这条公式。 */
    const ease = (v: number): number => {
      const s = (t - (1 - v) * LAG) / (1 - LAG);
      return Math.min(1, Math.max(0, s));
    };

    /**
     * 宽度收缩带一点凹弧：`e^1.25` 让两侧在接近落点时收得更急。
     * 纯线性插值画出来是一个等腰梯形，像被裁纸刀切掉；凹弧才像被吸住。
     */
    const taper = (e: number): number => Math.pow(e, 1.25);

    for (let row = 0; row < ROWS; row += 1) {
      const v0 = row / ROWS;
      const v1 = (row + 1) / ROWS;
      const top = ease(v0);
      const bottom = ease(v1);
      const topW = Math.max(0, fromW + (BLOB_W - fromW) * taper(top));
      const bottomW = Math.max(0, fromW + (BLOB_W - fromW) * taper(bottom));
      const topCx = fromCx + (tip.x - fromCx) * top;
      const bottomCx = fromCx + (tip.x - fromCx) * bottom;
      const topY = v0 * fromH;
      const bottomY = v1 * fromH;
      const toTopY = tip.y - BLOB_H / 2 + v0 * BLOB_H;
      const toBottomY = tip.y - BLOB_H / 2 + v1 * BLOB_H;
      const dy = topY + (toTopY - topY) * top;
      const nextY = bottomY + (toBottomY - bottomY) * bottom;

      // 这一条带的目标是一个梯形（上下沿宽度不同）。`drawImage` 只能给矩形，
      // 所以取上下沿里更宽的那个，窄的一侧由相邻条带压过去 —— 64 条带的宽度差
      // 在每条上只有零点几像素，看不出来。
      const bandW = Math.max(topW, bottomW);
      const bandCx = (topCx + bottomCx) / 2;
      const bandH = Math.max(nextY - dy, 0.5) + SEAM;
      if (bandW <= 0.05) continue;
      ctx.drawImage(
        source,
        0,
        v0 * source.height,
        source.width,
        Math.max((v1 - v0) * source.height, 0.5),
        bandCx - bandW / 2,
        dy,
        bandW,
        bandH,
      );
    }

    const cost = performance.now() - t0;
    timing.frames += 1;
    timing.paintTotal += cost;
    if (cost > timing.paintMax) timing.paintMax = cost;
    if (timing.last) {
      const gap = performance.now() - timing.last;
      if (gap > timing.worstGap) {
        timing.worstGap = gap;
        timing.worstGapAt = timing.frames;
      }
    }
    timing.last = performance.now();
  };

  let firstFrameMs = 0;
  try {
    // 第一帧先落地，再等两帧才真正开跑：覆盖层刚从 DOM 里插进去，合成器还需要
    // 一帧把它贴上去，否则开头会缺一帧。
    paint(0);
    await nextFrame();
    await nextFrame();
    firstFrameMs = performance.now() - createdAt;

    await new Promise<void>((resolve) => {
      const start = performance.now();
      const step = (now: number) => {
        const elapsed = now - start;
        const progress = Math.min(1, elapsed / DURATION);
        paint(easeAt(elapsed));
        if (progress < MINIMIZE_AT) requestAnimationFrame(step);
        else resolve();
      };
      requestAnimationFrame(step);
    });
  } catch (error) {
    finish();
    throw error;
  }

  window.__bakaGenieTiming = {
    decodeMs,
    firstFrameMs,
    frames: timing.frames,
    paintAvgMs: timing.frames ? timing.paintTotal / timing.frames : 0,
    paintMaxMs: timing.paintMax,
    totalMs: performance.now() - createdAt,
    rows: ROWS,
    pixels: meta.width * meta.height,
    worstGapMs: timing.worstGap,
    worstGapAt: timing.worstGapAt,
  };

  return finish;
}

/** 把覆盖层的样式注射进来（只做一次）。 */
function ensureStyle(): void {
  if (document.getElementById('baka-genie-style')) return;
  const style = document.createElement('style');
  style.id = 'baka-genie-style';
  style.textContent = `
    .${LAYER_CLASS} {
      position: fixed;
      top: 0;
      left: 0;
      width: 100vw;
      height: 100vh;
      z-index: 2147483000;
      pointer-events: none;
    }
    /* 只藏主界面，覆盖层挂在 body 上不受影响。 */
    html.${BUSY_CLASS} #root {
      opacity: 0;
    }
    /* 抓图那 150 ms 的回应：整页收一口气，缩到 0.4%。 */
    html.${ARM_CLASS} #root {
      transform: scale(0.996);
    }
    /* 没有位图时的替身：朝任务栏那头塌缩并淡出，纯 CSS，不可能失败。 */
    html.${FALLBACK_CLASS} #root {
      transform: scale(0.06) translateY(18%);
      transform-origin: 50% 100%;
      opacity: 0;
      transition:
        transform 220ms cubic-bezier(0.45, 0, 0.9, 1),
        opacity 200ms ease-in;
    }
    /* 从任务栏点回来时淡入 140 ms，比"啪一下全亮"体面。 */
    #root {
      transition: opacity 140ms ease-out, transform 160ms cubic-bezier(0.4, 0, 0.2, 1);
      transform-origin: 50% 50%;
    }
    @media (prefers-reduced-motion: reduce) {
      #root {
        transition: none;
        transform: none;
      }
    }
  `;
  document.head.appendChild(style);
}

/**
 * 收尾：撤覆盖层、把界面放出来。
 *
 * 不能只信 `visibilitychange`：真机上这个窗口最小化之后 `visibilityState`
 * 一直是 `visible`（WebView2 不跟着 Win32 走），单靠它会等到超时才还原。
 * 所以几个信号取最先到的那个 —— 可见性、窗口获得焦点、窗口尺寸变化、玩家在
 * 窗口里点了任何地方；再加一条 400 ms 的兜底。
 *
 * 兜底必须短：这一段里 `#root` 是 opacity 0，**只剩覆盖层那张最后一帧**。
 * 早期版本兜底给 1.2 s，玩家从任务栏点回来会在前 1.2 s 里看到一整块黑，
 * 报上来就是"应用没了"。400 ms 足够压过 DWM 那一小段最小化动画。
 */
function waitReturn(canvas: HTMLCanvasElement): void {
  const reveal = () => {
    document.removeEventListener('visibilitychange', onChange);
    window.removeEventListener('focus', reveal);
    window.removeEventListener('resize', reveal);
    document.removeEventListener('pointerdown', reveal, true);
    canvas.remove();
    document.documentElement.classList.remove(BUSY_CLASS, ARM_CLASS);
  };
  const onChange = () => {
    if (document.visibilityState === 'visible') reveal();
  };
  document.addEventListener('visibilitychange', onChange);
  window.addEventListener('focus', reveal);
  window.addEventListener('resize', reveal);
  document.addEventListener('pointerdown', reveal, true);
  window.setTimeout(reveal, 400);
}

/**
 * RGBA → 一张可直接采样的位图源。
 *
 * 优先 `createImageBitmap`：它是**不可变的**现成纹理，`drawImage` 只是采样。
 * 退化成 canvas 的话，Skia 会在第一帧整块上传那张 15 MB 的画布，真机上就是
 * 动画开头一次 70 ms 的停顿（`worstGapMs` 记到的就是这个）。
 * 建不出来（老 WebView2 / 极端尺寸）就退回 canvas，画面一样，只是会卡一下。
 */
async function toSource(
  rgba: ArrayBuffer,
  width: number,
  height: number,
): Promise<HTMLCanvasElement | ImageBitmap> {
  const pixels = new ImageData(new Uint8ClampedArray(rgba), width, height);
  try {
    return await createImageBitmap(pixels);
  } catch {
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, width);
    canvas.height = Math.max(1, height);
    const ctx = canvas.getContext('2d');
    if (!ctx) throw new Error('2D 上下文不可用');
    ctx.putImageData(pixels, 0, 0);
    return canvas;
  }
}

function nextFrame(): Promise<void> {
  return new Promise((resolve) => requestAnimationFrame(() => resolve()));
}
