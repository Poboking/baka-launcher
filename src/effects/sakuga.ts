/**
 * Sakuga 特效层 —— 移植自 `Poboking/sakuga-vfx`（上游 `finktheartist/sakuga-vfx`，MIT）。
 *
 * 搬过来的只有内核，不是那套控件：
 *   · `Spring`——子步积分的弹簧（过冲后自己收住），控件的手感靠它，不靠缓动曲线；
 *   · 一张整屏 canvas + 一条共享时钟，**没东西在动就停 rAF、把画布摘掉**；
 *   · 四个特效：`burst`（冲击星）、`lines`（速度线）、`ticks`（楔形尖刺）、`shards`（晶屑）。
 *
 * 没搬：漫画拟声字（`sfx`/`WORDS` 那一坨描出来的假名路径）。启动器的口吻是官方的，
 * 屏幕上突然蹦一个「ドン!」比不加更糟；同一条规矩也不允许效果承担任何玩家要读的信息。
 *
 * 三条纪律照抄上游（这是他们踩出来的，不是审美偏好）：
 *   ① **两个色 + 一根线**：每块形都是亮面、暗面、描边各一层，没有渐变、没有模糊；
 *   ② **靠缩/thin 离场，不靠淡出**：效果的 opacity 从头到尾是 1；
 *   ③ **静息态什么都不画**：没有常驻动画，不按下去就没有像素。
 *
 * 调色只读 `--fx-*`（tokens.css 每个主题各给一份，且必须是能直接喂 canvas 的纯色值：
 * canvas 认不得 `color-mix()` 这种"还没算成颜色"的表达式）。
 */

/** 子步积分：dt 大的时候拆成 8ms 的小步，弹簧才不会随帧率变软。 */
export class Spring {
  x: number;
  v = 0;
  to: number;
  k: number;
  d: number;

  constructor(x = 0, k = 300, d = 20) {
    this.x = x;
    this.to = x;
    this.k = k;
    this.d = d;
  }

  step(dt: number): number {
    if (!(dt > 0)) return this.x;
    const n = Math.ceil(dt / 0.008);
    const h = dt / n;
    for (let i = 0; i < n; i++) {
      this.v += (-this.k * (this.x - this.to) - this.d * this.v) * h;
      this.x += this.v * h;
    }
    return this.x;
  }
}

type Palette = { ink: string; paper: string; shade: string; accent: string };
type Draw = (k: number, t: number) => void;
type Effect = { life: number; t: number; draw: Draw };

const TAU = Math.PI * 2;
const clamp = (v: number, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const rnd = (a = 1, b?: number) => (b === undefined ? Math.random() * a : a + Math.random() * (b - a));
const outCubic = (t: number) => 1 - (1 - t) ** 3;
const inCubic = (t: number) => t * t * t;

/** 系统要求减动效时整层不启动——但"状态照样变"由调用方保证，这里只管画不画。 */
function calm(): boolean {
  try {
    return matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

function palette(): Palette {
  const cs = getComputedStyle(document.documentElement);
  const read = (name: string, fallback: string) => cs.getPropertyValue(name).trim() || fallback;
  return {
    ink: read('--fx-ink', '#0f2244'),
    paper: read('--fx-paper', '#ffffff'),
    shade: read('--fx-shade', '#c3d8f7'),
    accent: read('--fx-accent', '#f0a0ba'),
  };
}

/* ------------------------------ 层与时钟 ------------------------------ */

let canvas: HTMLCanvasElement | null = null;
let ctx: CanvasRenderingContext2D | null = null;
let live: Effect[] = [];
const frames = new Set<(dt: number) => void>();
const timers: { at: number; fn: () => void }[] = [];
let now = 0;
let last = 0;
let running = false;

function ensureCanvas(): CanvasRenderingContext2D | null {
  if (ctx) return ctx;
  if (!document.body) return null;
  canvas = document.createElement('canvas');
  canvas.className = 'sakuga-layer';
  canvas.setAttribute('aria-hidden', 'true');
  document.body.append(canvas);
  ctx = canvas.getContext('2d');
  sizeCanvas();
  return ctx;
}

function sizeCanvas(): void {
  if (!canvas) return;
  const dpr = Math.min(2.5, devicePixelRatio || 1);
  canvas.width = Math.round(innerWidth * dpr);
  canvas.height = Math.round(innerHeight * dpr);
  ctx?.setTransform(dpr, 0, 0, dpr, 0, 0);
}

addEventListener('resize', sizeCanvas);

function paint(dt: number): void {
  if (!ctx || !canvas) return;
  ctx.clearRect(0, 0, canvas.width, canvas.height);
  ctx.lineJoin = ctx.lineCap = 'round';
  live = live.filter((fx) => (fx.t += dt) < fx.life);
  for (const fx of live) {
    ctx.save();
    fx.draw(fx.t / fx.life, fx.t);
    ctx.restore();
  }
}

function advance(dt: number): void {
  now += dt;
  if (timers.length) {
    const due = timers.filter((q) => q.at <= now);
    if (due.length) {
      for (const q of due) timers.splice(timers.indexOf(q), 1);
      for (const q of due) q.fn();
    }
  }
  for (const fn of frames) fn(dt);
  paint(dt);
}

function loop(ms: number): void {
  if (!running) return;
  // 一帧的 timestamp 可能早于起播那一拍，夹住，否则第一帧的 dt 是负的。
  const dt = clamp((ms - last) / 1000, 0, 0.034);
  last = ms;
  advance(dt);
  if (!frames.size && !timers.length && !live.length) {
    running = false;
    canvas?.remove();
    canvas = null;
    ctx = null;
    return;
  }
  requestAnimationFrame(loop);
}

function start(): void {
  if (running) return;
  running = true;
  last = performance.now();
  requestAnimationFrame(loop);
}

/** 让一段绘制活 `life` 秒。效果为零时整层不启动。 */
function add(life: number, draw: Draw): void {
  if (calm() || !ensureCanvas()) return;
  live.push({ life, t: 0, draw });
  start();
}

/** 共享时钟上的延时（和特效同一条时间轴，不会在画布摘掉之后还在跑）。 */
function later(ms: number, fn: () => void): void {
  if (calm()) return;
  timers.push({ at: now + ms / 1000, fn });
  start();
}

/* ------------------------------ 形 ------------------------------ */

let pal: Palette = palette();

/** 线 + 暗面 + 侧面亮面：所有实心形都走这一条，形状本身只提供路径。 */
function shape(path: Path2D, lw: number, off: number, fill: string): void {
  if (!ctx) return;
  ctx.save();
  ctx.lineWidth = lw * 2;
  ctx.strokeStyle = pal.ink;
  ctx.stroke(path);
  ctx.restore();
  ctx.save();
  ctx.clip(path);
  ctx.fillStyle = pal.shade;
  ctx.fillRect(-1e4, -1e4, 2e4, 2e4);
  ctx.translate(-off * 0.7, -off);
  ctx.fillStyle = fill;
  ctx.fill(path);
  ctx.restore();
}

/** 冲击星：粉针先开，暗色大星跟上，亮色星压在描边上；中间**一开始就掏空**。
 *
 * 上游的星是实心的、靠"空洞慢慢长大"离场，那是给几十像素见方的按钮准备的。启动器的
 * 启动键只有 30–40 像素高，实心星会把标签整个盖住，看起来像界面崩了一帧；这里改成
 * 从头就带一个圆孔（evenodd 挖洞），星是绕过按钮炸开的环，标签始终透出来。
 * 离场仍照上游的规矩——整颗星缩到零，不靠淡出。 */
function burst(x: number, y: number, { r = 44, spikes = 11, life = 0.36 } = {}): void {
  const jags = Array.from({ length: spikes * 2 }, (_, i) =>
    i % 2 ? rnd(0.46, 0.6) : rnd(0.78, 1.12),
  );
  const rot = rnd(TAU);
  const pins = Array.from({ length: 8 }, (_, i) => ({
    a: (i / 8) * TAU + rnd(0.5),
    l: rnd(1.25, 1.75),
    w: rnd(0.03, 0.055),
  }));

  const star = (R: number, turn: number) => {
    const p = new Path2D();
    jags.forEach((m, i) => {
      const a = rot + turn + (i / jags.length) * TAU;
      const rr = R * m;
      p[i ? 'lineTo' : 'moveTo'](x + Math.cos(a) * rr, y + Math.sin(a) * rr);
    });
    p.closePath();
    // 挖孔：单独一条子路径，evenodd 下与星重叠的部分即空。不能直接 arc 接上去，
    // 那样会从闭合点拉一条半径线出来，描边时看得见。
    const hole = new Path2D();
    hole.arc(x, y, R * 0.48, 0, TAU);
    p.addPath(hole);
    return p;
  };

  add(life, (k) => {
    if (!ctx) return;
    // 先长满（前 25%），再缩到零（后 45%）。
    const grow = outCubic(clamp(k / 0.25));
    const fade = 1 - inCubic(clamp((k - 0.55) / 0.45));
    const R = r * grow * fade;
    const ring = R * 0.48;

    ctx.save();
    ctx.fillStyle = pal.accent;
    ctx.beginPath();
    for (const n of pins) {
      const l = R * n.l;
      if (l <= ring) continue;
      ctx.moveTo(x + Math.cos(n.a - n.w) * ring, y + Math.sin(n.a - n.w) * ring);
      ctx.lineTo(x + Math.cos(n.a) * l, y + Math.sin(n.a) * l);
      ctx.lineTo(x + Math.cos(n.a + n.w) * ring, y + Math.sin(n.a + n.w) * ring);
    }
    ctx.fill();
    ctx.restore();

    if (R < 1) return;
    ctx.save();
    ctx.fillStyle = pal.shade;
    ctx.fill(star(R * 1.12, 0.19), 'evenodd');
    ctx.fillStyle = pal.paper;
    ctx.fill(star(R * 0.86, 0), 'evenodd');
    ctx.strokeStyle = pal.ink;
    ctx.lineWidth = Math.max(0.6, 1.3 * fade);
    ctx.stroke(star(R * 0.86, 0));
    ctx.restore();
  });
}

/** 速度线：一根根射出去、顺手变细。方向按弧度给，`spread` 是横向散开的像素。 */
function lines(
  x: number,
  y: number,
  { n = 7, dir = Math.PI, len = 46, spread = 26, life = 0.3 } = {},
): void {
  for (let i = 0; i < n; i++) {
    const off = rnd(-spread, spread);
    const l = len * rnd(0.5, 1.3);
    const delay = rnd(0, 0.25);
    const w = rnd(1, 2.6);
    add(life, (k) => {
      if (!ctx) return;
      const kk = clamp((k - delay) / (1 - delay));
      const a = outCubic(kk);
      const b = inCubic(kk);
      const px = x - Math.sin(dir) * off;
      const py = y + Math.cos(dir) * off;
      ctx.strokeStyle = pal.ink;
      ctx.lineWidth = w * (1 - b);
      ctx.beginPath();
      ctx.moveTo(px + Math.cos(dir) * l * b * 1.4, py + Math.sin(dir) * l * b * 1.4);
      ctx.lineTo(px + Math.cos(dir) * l * (0.2 + a * 1.2), py + Math.sin(dir) * l * (0.2 + a * 1.2));
      if (kk > 0) ctx.stroke();
    });
  }
}

/** 楔形尖刺：几个小三角指向某处再飞出去。 */
function ticks(
  x: number,
  y: number,
  { n = 3, r = 16, len = 9, dir = -0.9, life = 0.4, fan = 0.42 } = {},
): void {
  add(life, (k) => {
    if (!ctx) return;
    const a = outCubic(clamp(k / 0.5));
    const b = inCubic(clamp((k - 0.4) / 0.6));
    ctx.save();
    ctx.fillStyle = pal.accent;
    ctx.beginPath();
    for (let i = 0; i < n; i++) {
      const an = dir + (i - (n - 1) / 2) * fan;
      const r0 = r + len * b * 1.25;
      const r1 = r + len * a * 1.25;
      const hw = 0.07 + 2.2 / (r1 + 8);
      if (r1 - r0 < 0.6) continue;
      ctx.moveTo(x + Math.cos(an) * r0, y + Math.sin(an) * r0);
      ctx.lineTo(x + Math.cos(an - hw) * r1, y + Math.sin(an - hw) * r1);
      ctx.lineTo(x + Math.cos(an + hw) * r1, y + Math.sin(an + hw) * r1);
      ctx.closePath();
    }
    ctx.fill();
    ctx.restore();
  });
}

/** 晶屑：带一条棱线的长碎片，翻滚着下坠。 */
function shards(
  x: number,
  y: number,
  { n = 7, speed = 190, size = 5, life = 0.75, dir = -Math.PI / 2, arc = Math.PI, grav = 420 } = {},
): void {
  for (let i = 0; i < n; i++) {
    const a = dir + rnd(-arc, arc) / 2;
    const v = speed * rnd(0.5, 1.15);
    const s = size * rnd(0.6, 1.4);
    const spin = rnd(-7, 7);
    const pts = [
      [-1.4, 0.1],
      [-0.6, -0.7],
      [1.2, -0.45],
      [1.5, 0.15],
      [0.4, 0.75],
    ].map(([px, py]) => [px * rnd(0.8, 1.2), py * rnd(0.8, 1.2)]);
    add(life * rnd(0.7, 1), (k, t) => {
      if (!ctx) return;
      const px = x + Math.cos(a) * v * t;
      const py = y + Math.sin(a) * v * t + grav * t * t;
      const sc = s * (1 - inCubic(clamp((k - 0.6) / 0.4)));
      ctx.translate(px, py);
      ctx.rotate(spin * t + a);
      const p = new Path2D();
      pts.forEach(([u, w], q) => p[q ? 'lineTo' : 'moveTo'](u * sc, w * sc));
      p.closePath();
      shape(p, 1.1, sc * 0.45, pal.paper);
      if (sc > 2.5) {
        ctx.strokeStyle = pal.ink;
        ctx.lineWidth = 0.9;
        ctx.beginPath();
        ctx.moveTo(pts[1][0] * sc, pts[1][1] * sc);
        ctx.lineTo(pts[4][0] * sc, pts[4][1] * sc);
        ctx.stroke();
      }
    });
  }
}

/**
 * 挂一帧回调到共享时钟上，返回解绑函数。
 *
 * 给"需要逐帧推进、但自己不画 canvas"的东西用（进度条追数）。共用一个时钟的好处是：
 * 这些回调与特效同生共死——屏幕上既没有特效也没有在追的条时，rAF 整个停下。
 */
export function onFrame(fn: (dt: number) => void): () => void {
  frames.add(fn);
  start();
  return () => {
    frames.delete(fn);
  };
}

/* ------------------------------ 对外 ------------------------------ */

/**
 * 给按钮挂弹簧按压：按住压扁（同时按体积变宽），松开过冲回弹。
 * 返回解绑函数；系统要求减动效时直接返回空壳，按钮退回纯 CSS 的按下态。
 */
export function squashPress(el: HTMLElement | null, { low = 0.88, wide = 0.5 } = {}): () => void {
  if (!el || calm()) return () => {};
  // 阻尼取 11 而不是上游压在按钮上的 15：这里的键只有 30 来像素高，15 只有 3% 过冲
  // （不到 1 像素），等于没有回弹；11 给到 ~8%，还是"弹一下"而不是"晃两下"。
  const s = new Spring(1, 520, 11);
  // transform 每帧由这里写，再让 CSS 过渡去插值只会变成橡皮筋。
  el.setAttribute('data-spring', '');

  const frame = (dt: number) => {
    const y = s.step(dt);
    // 只在**目标已经是 1、且真的停住了**时才退场。这条判据只能看 s.to：第一帧 y 本来
    // 就是 1，只看"离 1 不远"会让弹簧自己注销，按住就再也没反应。
    const rest = s.to === 1 && Math.abs(y - 1) < 0.002 && Math.abs(s.v) < 0.02;
    if (rest) {
      if (el.style.transform) el.style.transform = '';
      frames.delete(frame);
      return;
    }
    el.style.transform = `scale(${(1 + (1 - y) * wide).toFixed(4)}, ${y.toFixed(4)})`;
  };
  // 静息态不占帧：挂载时不入队，按下/松开才登记，弹簧停住后自己注销。
  const press = () => {
    if (calm() || (el as HTMLButtonElement).disabled) return;
    s.to = low;
    frames.add(frame);
    start();
  };
  const release = () => {
    if (calm()) return;
    s.to = 1;
    frames.add(frame);
    start();
  };

  el.addEventListener('pointerdown', press);
  for (const type of ['pointerup', 'pointerleave', 'pointercancel', 'blur']) {
    el.addEventListener(type, release);
  }
  return () => {
    el.removeEventListener('pointerdown', press);
    for (const type of ['pointerup', 'pointerleave', 'pointercancel', 'blur']) {
      el.removeEventListener(type, release);
    }
    el.removeAttribute('data-spring');
    el.style.transform = '';
    frames.delete(frame);
  };
}

/**
 * 一记冲击帧：星在按钮上炸开，速度线从两侧扫出，晶屑翻着落下去。
 *
 * 节拍照上游的按钮：先「预兆」（尖端楔形在按钮上沿扎一下），再「命中」（星 + 速度线），
 * 最后「跟随」（晶屑与更小的星）。一次反应只讲一件事，所以这里不叠第二套特效。
 */
export function impact(el: HTMLElement | null): void {
  if (!el || calm()) return;
  pal = palette();
  play(el.getBoundingClientRect());
}

function play(rect: DOMRect): void {
  const cx = rect.left + rect.width / 2;
  const cy = rect.top + rect.height / 2;
  // 尺寸跟着按钮走，且刻意压在"刚好盖住按钮"这一档：库页一行只有 30 来像素高，
  // 星再大就会同时压住上下两行，读起来是"这整页炸了"，不是"这个键按了"。
  const r = clamp(rect.height * 0.82, 26, 44);

  ticks(cx, rect.top - 4, { dir: -Math.PI / 2, n: 3, r: 4, len: 11, fan: 0.5, life: 0.34 });
  burst(cx, cy, { r, spikes: 11, life: 0.4 });
  lines(cx - rect.width * 0.44, cy, { n: 3, dir: Math.PI, len: 22, spread: 7, life: 0.24 });
  lines(cx + rect.width * 0.44, cy, { n: 3, dir: 0, len: 22, spread: 7, life: 0.24 });
  // 晶屑只在该行旁边落：飞得远、活得久就不是"跟着落下去"，是屏幕上多了几片不会走的杂点。
  shards(cx, cy, { n: 6, speed: 110, size: 5, life: 0.45, arc: Math.PI, dir: Math.PI / 2, grav: 640 });
  later(150, () => {
    ticks(rect.right + 6, rect.top + 2, { dir: -0.6, n: 2, r: 4, len: 16, life: 0.4 });
    ticks(rect.left - 6, rect.bottom - 2, { dir: 2.5, n: 2, r: 4, len: 16, life: 0.4 });
  });
}

/**
 * 收尾的小爆点：进度条走完、安装结束时在行的右端炸一枚硬币大小的星。
 *
 * 比按钮那一记小一个数量级，而且只在元素**真的在屏幕上**时才画：安装动辄几分钟，
 * 玩家很可能已经翻到别的页了，那时候炸给谁看——更别提画布会被重新挂起来又摘掉。
 */
export function flourish(el: HTMLElement | null): void {
  if (!el || calm()) return;
  const rect = el.getBoundingClientRect();
  if (rect.width === 0 || rect.bottom < 0 || rect.top > innerHeight) return;
  pal = palette();
  const x = Math.min(rect.right - 4, innerWidth - 6);
  const y = rect.top + rect.height / 2;
  burst(x, y, { r: 17, spikes: 9, life: 0.3 });
  shards(x, y, { n: 4, speed: 90, size: 4, life: 0.38, arc: Math.PI, dir: -Math.PI / 2, grav: 520 });
  lines(x - 12, y, { n: 2, dir: Math.PI, len: 16, spread: 3, life: 0.2 });
}
