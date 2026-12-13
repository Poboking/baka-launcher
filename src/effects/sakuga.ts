/**
 * Sakuga 特效层 —— 内核移植自 `Poboking/sakuga-vfx`（上游 `finktheartist/sakuga-vfx`，MIT）。
 *
 * 搬过来的是内核，不是那套控件：
 *   · `Spring`——子步积分的弹簧（过冲后自己收住），手感靠它，不靠缓动曲线；
 *   · 一张整屏 canvas + 一条共享时钟，**没东西在动就停 rAF、把画布摘掉**；
 *   · "两色 + 一根线"的画法，以及"靠缩小离场、不靠淡出"这条。
 *
 * 形只有两个，都是东方的语汇：
 *   `petal`  散开的樱瓣
 *   `word`   拟声字（**Baka 自己的词**，写在 `copy.fx.start`）
 *
 * 删掉的：冲击星（一天按十几次，每次白闪一下太吵，而且盖住「启动」二字）、
 * 魔法阵（西式神秘学符号，不是东方 Project 的语汇，铺满半屏还抢注意力）。
 *
 * 三条纪律照抄上游（这是他们踩出来的，不是审美偏好）：
 *   ① **两个色 + 一根线**：每块形都是亮面、暗面、描边各一层，没有渐变、没有模糊；
 *   ② **靠缩/变细离场，不靠淡出**：效果的 opacity 从头到尾是 1；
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

type Palette = {
  ink: string;
  paper: string;
  accent: string;
  petal: string;
  petalDeep: string;
};
type Draw = (k: number, t: number) => void;
type Effect = { life: number; t: number; draw: Draw };

const TAU = Math.PI * 2;
const clamp = (v: number, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const rnd = (a = 1, b?: number) => (b === undefined ? Math.random() * a : a + Math.random() * (b - a));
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
    accent: read('--fx-accent', '#f0a0ba'),
    petal: read('--fx-petal', '#f7c0d2'),
    petalDeep: read('--fx-petal-deep', '#f0a0ba'),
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

/* ------------------------------ 形 ------------------------------ */

let pal: Palette = palette();

/**
 * 一片花瓣：上沿带一个缺口、下沿收成圆肩——樱瓣和"粉色胶囊"的区别全在那个缺口上，
 * 6 像素的尺寸也认得出。两色各一层（深的在外、浅的在内缩一点），不描边：
 * 那么小的形描一圈线只会糊成一团。
 */
function petalShape(): Path2D {
  const p = new Path2D();
  p.moveTo(0, -0.86);
  p.bezierCurveTo(0.36, -1.02, 0.94, -0.7, 0.86, -0.1);
  p.bezierCurveTo(0.79, 0.46, 0.42, 0.9, 0, 1);
  p.bezierCurveTo(-0.42, 0.9, -0.79, 0.46, -0.86, -0.1);
  p.bezierCurveTo(-0.94, -0.7, -0.36, -1.02, 0, -0.86);
  p.closePath();
  return p;
}

const PETAL = petalShape();

/**
 * 散开的樱瓣：从一点飘出去，落得慢、摆得轻，最后缩没。
 *
 * `pad` 让它们**从一片区域里冒出来**而不是同一点：全堆在一个像素上就是一团粉色，
 * 看不出是花瓣。`stagger` 一枚一枚放，像被风带着走，不是一口气喷出去。
 */
function petals(
  x: number,
  y: number,
  { n = 7, speed = 130, size = 6, life = 1.2, lift = 1, pad = 0, stagger = 0, spread = 0 } = {},
): void {
  for (let i = 0; i < n; i++) {
    const a = -Math.PI / 2 + rnd(-1.5, 1.5) * lift;
    const v = speed * rnd(0.45, 1);
    const s = size * rnd(0.65, 1.35);
    const spin = rnd(-2.6, 2.6);
    const sway = rnd(0.4, 1.1);
    const ph = rnd(TAU);
    const lf = life * rnd(0.75, 1.15);
    // 起手就离原点 `spread` 那么远：花瓣从第一帧就各走各的方向，
    // 否则前 100ms 全叠在同一个像素上，看着像一串葡萄。
    const r0 = rnd(0, spread);
    const x0 = x + rnd(-pad, pad) + Math.cos(a) * r0;
    const y0 = y + rnd(-pad * 0.35, pad * 0.35) + Math.sin(a) * r0;
    const emit = () =>
      add(lf, (k, t) => {
        if (!ctx) return;
        const px = x0 + Math.cos(a) * v * t + Math.sin(t * 3.4 * sway + ph) * 7;
        const py = y0 + Math.sin(a) * v * t + 46 * t * t;
        const sc = s * (1 - inCubic(clamp((k - 0.62) / 0.38)));
        if (sc < 0.4) return;
        ctx.translate(px, py);
        ctx.rotate(spin * t + ph);
        ctx.scale(sc, sc);
        ctx.fillStyle = pal.petalDeep;
        ctx.fill(PETAL);
        ctx.scale(0.62, 0.62);
        ctx.fillStyle = pal.petal;
        ctx.fill(PETAL);
      });
    if (stagger > 0 && i > 0) later(i * stagger, emit);
    else emit();
  }
}

/**
 * 拟声字。词由调用方给（写在 `copy` 里，见 `fx.start`），这里只管画。
 *
 * 画法就是漫画拟声字的那三样：纸色字身、一圈粗墨边、一块墨色硬投影（右下错开）。
 * 三样都是实色，40px 上笔画与描边分得开；投影不模糊——模糊就不是这套语言了。
 *
 * 两个字号的硬纪律，都是试出来的：
 *   ① 字号必须踏实（≥40px）：30px 以下笔画互相咬住，只剩一团墨；
 *   ② 不做斜切：`transform` 斜 0.12 在 40px 上还能看，在小键上立刻糊成色块。
 *
 * 位置默认在元素**左边**：按钮上的字是给玩家读的，拟声字不许压住它。
 */
function word(
  text: string,
  x: number,
  y: number,
  { size = 44, rot = -0.06, life = 0.66 } = {},
): void {
  const s = new Spring(0.35, 380, 15);
  s.to = 1;
  add(life, (k) => {
    if (!ctx) return;
    s.step(1 / 60);
    // 1 → 0：最后三成缩回去，和上游"离场靠缩"一致。
    const leave = 1 - inCubic(clamp((k - 0.7) / 0.3));
    const scale = s.x * leave;
    if (scale <= 0.02) return;
    ctx.translate(x, y - (1 - leave) * 10);
    ctx.rotate(rot);
    ctx.scale(scale, scale);
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `900 ${size}px "Noto Sans JP", "Yu Gothic", "Meiryo", "Noto Sans SC", "Microsoft YaHei", system-ui, sans-serif`;

    // 硬投影先画（它垫在最底下），再描边，再字身。
    ctx.fillStyle = pal.ink;
    ctx.fillText(text, size * 0.1, size * 0.12);
    ctx.lineJoin = 'round';
    ctx.lineWidth = Math.max(3, size * 0.2);
    ctx.strokeStyle = pal.ink;
    ctx.strokeText(text, 0, 0);
    ctx.fillStyle = pal.paper;
    ctx.fillText(text, 0, 0);
  });
}

/* ------------------------------ 对外 ------------------------------ */

/** 元素中心点，屏外返回 null。 */
function visibleCenter(el: HTMLElement | null): { x: number; y: number; w: number; h: number } | null {
  if (!el) return null;
  const r = el.getBoundingClientRect();
  if (r.width === 0 || r.bottom < 0 || r.top > innerHeight) return null;
  return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height };
}

/**
 * 按下"启动"那一拍：几片樱瓣、一声拟声字。
 *
 * 拟声字摆在按钮**左边那片空地上**，右端离按钮 14px、与按钮中线齐平：行里和详情页的
 * 主按钮右边都是卡片边，左边才是留白；压在按钮上会盖住「启动」，画到卡片顶边之外又
 * 像贴纸没贴住。左边塞不下（按钮已经贴左沿）才退回按钮上方。
 *
 * 樱瓣从按钮**上沿**冒，不从按钮中心冒：中心起就是一团粉色糊在「启动」二字上，
 * 那一瞬正好是最该看清按下去了没有的瞬间。
 *
 * `petals: false` 只留字：一排按钮挨在一起时，樱瓣会飘到邻键上去，那片纸已经够花了。
 */
export function launch(el: HTMLElement | null, text?: string, { petals: bloom = true } = {}): void {
  if (!el || calm()) return;
  const at = visibleCenter(el);
  if (!at) return;
  pal = palette();
  if (bloom) {
    petals(at.x, at.y - at.h * 0.5, {
      n: 5,
      speed: 110,
      size: 6.5,
      life: 1.05,
      pad: at.w * 0.3,
      stagger: 18,
      spread: 12,
    });
  }
  if (text) {
    const size = clamp(at.h * 1.15, 38, 48);
    const wide = size * [...text].length * 1.02;
    const beside = at.x - at.w / 2 - 14 - wide / 2;
    const fits = beside - wide / 2 > 8;
    const x = fits ? beside : clamp(at.x, wide / 2 + 8, innerWidth - wide / 2 - 8);
    const y = fits ? at.y - 2 : Math.max(size * 0.62 + 6, at.y - at.h / 2 - size * 0.68);
    later(90, () => {
      word(text, x, y, { size });
    });
  }
}

/**
 * 收尾那一拍：安装装完时在行右端开一朵小的。
 *
 * 只开花、不放字：行里那一带正是进度与文件名，字压上去就是把玩家要读的东西糊了。
 * 只在元素**真的在屏幕上**时才画：安装动辄几分钟，玩家很可能已经翻到别的页了，
 * 那时候开给谁看——更别提画布会被重新挂起来又摘掉。
 */
export function complete(el: HTMLElement | null): void {
  if (!el || calm()) return;
  const at = visibleCenter(el);
  if (!at) return;
  pal = palette();
  const x = Math.min(at.x, innerWidth - 24);
  petals(x, at.y, { n: 4, speed: 90, size: 5.5, life: 1, lift: 0.6 });
}
