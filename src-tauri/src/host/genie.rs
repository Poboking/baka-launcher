//! 最小化动画：**宿主自己画**，前端只发一条命令。
//!
//! 为什么不再让前端 `drawImage`：整条链路的耗时全在"把位图递给渲染器"这一步
//! （实测 15 MB 走 IPC 224 ms、走自定义协议 237 ms，同一条 60 MB/s 的墙），
//! 而真正的绘制只要 0.2 ms/帧。既然绘制这么便宜，把位图留在宿主里、由宿主直接
//! 交给 DWM，那 220 ms 就不用付了 —— 这正是 [`crate::platform::overlay`] 存在的理由。
//!
//! 一次最小化的完整时序：
//!   按下按钮  → `arm`：抓一张主窗口位图存着（真机 78 ms，藏在按下→松开之间）
//!   松开      → `play`：起一个线程，在这张位图上逐帧做漏斗形变，
//!                `UpdateLayeredWindow` 直接贴到屏幕上（零拷贝进渲染器）
//!   94%       → 真窗口 `minimize()`：任务栏按钮出现，DWM 那段被覆盖层挡着看不见
//!   播完      → 整层淡出，销毁分层窗口
//!
//! 覆盖层是一张不透明的"残影"底 + 一层全亮的漏斗：底图盖住真窗口，漏斗从里面被
//! 吸出去。这样不需要抓桌面、不需要隐藏主窗口、也不需要让主窗口透明
//! （WebView2 的透明主窗口是另一条已知会翻车的路）。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::platform::overlay::Surface;
use crate::platform::screen;

/// 整段时长（ms）。低于 380 看不出漏斗，高于 520 变成慢动作。
const DURATION_MS: f32 = 440.0;
/// 播完之后的整层淡出（ms）。
const FADE_MS: f32 = 110.0;
/// 行间滞后：底边先走、顶边后走，这就是漏斗。
const LAG: f32 = 0.30;
/// 播到这里交给系统最小化。
const MINIMIZE_AT: f32 = 0.94;
/// 落点小团（物理像素）：一个任务栏按钮那么大。
const BLOB_W: f32 = 56.0;
const BLOB_H: f32 = 30.0;
/// 残影亮度：真窗口被这层不透明的暗色盖住，漏斗从它里面被吸走。
const VEIL_GAIN: f32 = 0.5;
/// 预抓的位图保鲜期。超过就重抓，宁可多花 80 ms 也不用一张过期的画面。
const ARM_TTL_MS: u64 = 1200;
/// 防重入闸的保质期。一段 440+110 ms 的动画给 1.5 s 是 3 倍余量。
const GATE_TTL_MS: u64 = 1500;

/// 内容被吸向哪条边。方向由任务栏位置决定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GenieEdge {
    Top,
    Bottom,
    Left,
    Right,
}

/// 一段动画的几何参数。只报尺寸与方向，**几何一律在宿主里算**：
/// 位图、覆盖层、落点全在物理像素坐标系里，中间没有第二个坐标系。
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenieMeta {
    pub width: u32,
    pub height: u32,
    pub edge: GenieEdge,
}

/// 一次预抓的结果：位图已经转成"残影"与"内容"两份打包像素，
/// **下载链路里最贵的三步（抓图、降亮度、打包）全在按下那一刻做完了**。
struct Pending {
    meta: GenieMeta,
    rect: screen::PhysRect,
    veil: Vec<u32>,
    packed: Vec<u32>,
}

/// 按下时预热好的动画线程：分层窗口已经建出来，只等一个"开始"。
struct Armed {
    start: std::sync::mpsc::Sender<(Pending, Instant)>,
    pending: Pending,
}

#[derive(Default)]
pub struct GenieState {
    armed: Mutex<Option<Armed>>,
    /// 预抓正在进行（按下已发出、位图还没转完）。点得比抓得快时，`play` 靠它等一等，
    /// 而不是直接判"没接管"把动画丢掉 —— 手快的人不该被罚。
    arming: AtomicBool,
    running: AtomicBool,
    since: AtomicU64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn take_gate(state: &GenieState, stage: &str) -> bool {
    let now = now_ms();
    if !state.running.swap(true, Ordering::SeqCst) {
        state.since.store(now, Ordering::SeqCst);
        return true;
    }
    let idle = now.saturating_sub(state.since.load(Ordering::SeqCst));
    if idle < GATE_TTL_MS {
        crate::blog!("[launcher] 最小化动画：上一段仍在收尾（{idle} ms），{stage} 不接管");
        return false;
    }
    crate::blog!("[launcher] 最小化动画：上一段闸已超时（{idle} ms），{stage} 接管");
    state.since.store(now, Ordering::SeqCst);
    true
}

fn release_gate(app: &AppHandle) {
    if let Some(state) = app.try_state::<Arc<GenieState>>() {
        state.since.store(0, Ordering::SeqCst);
        state.running.store(false, Ordering::SeqCst);
    }
}

/// 内容该往哪条边吸：任务栏在哪边就往哪边。
///
/// 不去查"本应用的任务栏按钮"——那要遍历 `MSTaskSwWClass` 子窗口并匹配进程，
/// 换一个任务栏实现（Win11 的新托盘、第三方 dock）就全废。任务栏矩形只用来判
/// **方向**：自动隐藏时会退化成 0 高、某些 dock 干脆画在屏幕外，所以只比中心点。
fn edge_of(physical: screen::PhysRect) -> GenieEdge {
    let window_cx = physical.x as f64 + physical.width as f64 / 2.0;
    let window_cy = physical.y as f64 + physical.height as f64 / 2.0;
    let Some(bar) = screen::taskbar_rect().filter(|bar| bar.width > 8 && bar.height > 8) else {
        // 拿不到任务栏：按最常见的"底部任务栏"处理。
        return GenieEdge::Bottom;
    };
    let dx = (bar.x as f64 + bar.width as f64 / 2.0) - window_cx;
    let dy = (bar.y as f64 + bar.height as f64 / 2.0) - window_cy;
    if dy.abs() >= dx.abs() {
        if dy > 0.0 {
            GenieEdge::Bottom
        } else {
            GenieEdge::Top
        }
    } else if dx > 0.0 {
        GenieEdge::Right
    } else {
        GenieEdge::Left
    }
}

/// 抓一张主窗口位图、转好两份打包像素、把分层窗口建出来等着。
///
/// `None` = 没接管（上一段还没收尾 / 抓图失败 / 建不出分层窗口）。
pub fn arm(app: &AppHandle) -> Option<GenieMeta> {
    let state = app.try_state::<Arc<GenieState>>()?;
    if !take_gate(&state, "arm") {
        return None;
    }
    // 从这里到 return 之间，`play` 会等：整个过程 100–150 ms，落在按下→松开之间。
    state.arming.store(true, Ordering::SeqCst);
    let _arming = Arming(&state);
    let Some(pending) = grab(app) else {
        release_gate(app);
        return None;
    };
    let meta = pending.meta;
    let Some(armed) = warm(app, pending) else {
        release_gate(app);
        return None;
    };
    *state.armed.lock().unwrap_or_else(|e| e.into_inner()) = Some(armed);
    Some(meta)
}

/// 预抓进行中这面旗的收尾：**所有路径**都要放下，否则 `play` 会白等一次。
struct Arming<'a>(&'a GenieState);

impl Drop for Arming<'_> {
    fn drop(&mut self) {
        self.0.arming.store(false, Ordering::SeqCst);
    }
}

/// 起动画线程并**等它就绪**：这几十毫秒落在"按下→松开"之间，玩家看不见。
///
/// 就绪之后线程就停在那儿等一个"开始"；`ARM_TTL_MS` 内没等到（按下又拖走了）
/// 就自己收摊 —— 分层窗口从建到销全在同一个线程上，`DestroyWindow` 才认。
fn warm(app: &AppHandle, pending: Pending) -> Option<Armed> {
    let window = app.get_webview_window("main")?;
    let handle = app.clone();
    let rect = pending.rect;
    let (start, jobs) = std::sync::mpsc::channel::<(Pending, Instant)>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();

    let spawned = std::thread::Builder::new()
        .name("baka-genie".into())
        .spawn(move || {
            let Some(surface) = Surface::create(rect) else {
                let _ = ready_tx.send(false);
                release_gate(&handle);
                return;
            };
            if ready_tx.send(true).is_err() {
                release_gate(&handle);
                return;
            }
            match jobs.recv_timeout(std::time::Duration::from_millis(ARM_TTL_MS)) {
                Ok((pending, clicked)) => {
                    // 中途 panic 也要把窗口带走：宁可没有动画，不能"点了没反应"。
                    let _guard = KeepMinimized(window);
                    run(surface, pending, clicked, handle.clone());
                }
                // 按下之后没点：什么都不做，Surface 在这里 Drop（同一个线程）。
                Err(_) => release_gate(&handle),
            }
        });
    if spawned.is_err() {
        return None;
    }
    // 建分层窗口 20–30 ms。给 400 ms 余量：这一等发生在按下→松开之间。
    match ready_rx.recv_timeout(std::time::Duration::from_millis(400)) {
        Ok(true) => Some(Armed { start, pending }),
        _ => None,
    }
}

/// 播一段动画。`false` = 没接管，调用方补一次普通最小化。
///
/// 到这一步只剩"叫醒线程"：位图、分层窗口都在按下那一刻准备好了。
/// 唯一的例外是手比抓图快 —— 那就最多等 250 ms，等它备好，别把这段动画丢掉。
pub fn play(app: &AppHandle) -> bool {
    let Some(state) = app.try_state::<Arc<GenieState>>() else {
        return false;
    };
    let deadline = Instant::now() + std::time::Duration::from_millis(250);
    let armed = loop {
        let taken = state.armed.lock().unwrap_or_else(|e| e.into_inner()).take();
        if taken.is_some() {
            break taken;
        }
        if !state.arming.load(Ordering::SeqCst) || Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(4));
    };
    let Some(armed) = armed else {
        release_gate(app);
        return false;
    };
    let clicked = Instant::now();
    if armed.start.send((armed.pending, clicked)).is_err() {
        release_gate(app);
        return false;
    }
    true
}

/// 放弃这次动画（窗口还要最小化，由调用方补）：只清状态、放闸。
///
/// 丢掉 `start` 就等于告诉预热好的线程"这次不算"：它自己收摊、自己销毁分层窗口。
pub fn abandon(app: &AppHandle) {
    if let Some(state) = app.try_state::<Arc<GenieState>>() {
        *state.armed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        release_gate(app);
    }
}

fn grab(app: &AppHandle) -> Option<Pending> {
    let window = app.get_webview_window("main")?;
    let hwnd = window.hwnd().ok()?.0 as isize;
    // 窗口矩形用 Win32 的，不用 `inner_size()`：后者在窗口被最小化过之后会回
    // 一个荒谬的小尺寸（真机上是 144×19），覆盖层会变成一小团黑块。
    let rect = screen::window_rect(hwnd)?;
    let started = Instant::now();
    let bitmap = screen::capture(hwnd, rect)?;
    let grabbed = started.elapsed().as_secs_f32() * 1000.0;
    let turning = Instant::now();
    let veil = veil_of(&bitmap.rgba);
    let packed = pack_of(&bitmap.rgba);
    let turned = turning.elapsed().as_secs_f32() * 1000.0;
    drop(bitmap.rgba);
    crate::blog!(
        "[launcher] 最小化动画：抓图 {}×{} 用时 {grabbed:.0} ms / 转打包 {turned:.0} ms",
        bitmap.width,
        bitmap.height
    );
    Some(Pending {
        meta: GenieMeta {
            width: bitmap.width,
            height: bitmap.height,
            edge: edge_of(rect),
        },
        rect,
        veil,
        packed,
    })
}

/// 收尾保险：`run` 正常走完时窗口已经最小化，这里什么都不做；
/// 只有 panic 让它半路退出时才补一次，避免"点了最小化、窗口还在"。
struct KeepMinimized(tauri::WebviewWindow);

impl Drop for KeepMinimized {
    fn drop(&mut self) {
        if let Ok(false) = self.0.is_minimized() {
            let _ = self.0.minimize();
        }
    }
}

/// 把 RGBA 位图压成"残影"底：整层不透明，亮度打 `VEIL_GAIN`。
///
/// 不透明是关键：它必须把真窗口盖死，否则玩家会看见"残影 + 真界面"两层。
fn veil_of(rgba: &[u8]) -> Vec<u32> {
    let gain = (VEIL_GAIN * 256.0) as u32;
    rgba.chunks_exact(4)
        .map(|px| {
            let r = ((px[0] as u32 * gain) >> 8).min(255);
            let g = ((px[1] as u32 * gain) >> 8).min(255);
            let b = ((px[2] as u32 * gain) >> 8).min(255);
            0xFF00_0000 | (r << 16) | (g << 8) | b
        })
        .collect()
}

/// 源像素也转成同样的打包格式。一次转换，之后每帧只搬 32 位。
fn pack_of(rgba: &[u8]) -> Vec<u32> {
    rgba.chunks_exact(4)
        .map(|px| 0xFF00_0000 | ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | px[2] as u32)
        .collect()
}

/// 0→1 的整体位移曲线：smoothstep 为主，掺 22% 线性项 —— 纯 smoothstep 在起步
/// 那两帧的斜率是 0，点完会有"卡了一下才动"的错觉。
fn ease_at(elapsed_ms: f32) -> f32 {
    let t = (elapsed_ms / DURATION_MS).clamp(0.0, 1.0);
    0.78 * (t * t * (3.0 - 2.0 * t)) + 0.22 * t
}

/// 某一行的进度：底边立刻出发，顶边滞后。漏斗就是这条公式。
fn row_ease(v: f32, t: f32) -> f32 {
    ((t - (1.0 - v) * LAG) / (1.0 - LAG)).clamp(0.0, 1.0)
}

/// 宽度收缩的曲线。指数 <1 让锥体**尽早收窄**：线性插值画出来是个等腰梯形，
/// 指数 >1 又会让它整段都像个下坠的帘子（真机 t=0.6 还有 65% 宽），
/// 只有 0.7 附近才既收得快、边缘又还是缓的。
fn taper(e: f32) -> f32 {
    e.powf(0.72)
}

fn tip_of(edge: GenieEdge, width: f32, height: f32) -> (f32, f32) {
    match edge {
        GenieEdge::Bottom => (width / 2.0, height + BLOB_H / 2.0),
        GenieEdge::Top => (width / 2.0, -BLOB_H / 2.0),
        GenieEdge::Left => (-BLOB_W / 2.0, height / 2.0),
        GenieEdge::Right => (width + BLOB_W / 2.0, height / 2.0),
    }
}

/// 每帧要复用的临时表，避免逐帧分配。
struct Scratch {
    /// 每个目标行取自哪个源行（`u32::MAX` = 这一行没有漏斗内容）。
    from_row: Vec<u32>,
    /// 该目标行覆盖的**第一**条源行。收缩时一行要吃掉几十条源行，
    /// 只采中间那条会漏掉大部分内容 —— 屏幕上一道道横向条纹。
    first_row: Vec<u32>,
    /// 目标行的漏斗宽度与中心（像素）。
    width: Vec<f32>,
    center: Vec<f32>,
}

impl Scratch {
    fn new(height: usize) -> Self {
        Self {
            from_row: vec![u32::MAX; height],
            first_row: vec![u32::MAX; height],
            width: vec![0.0; height],
            center: vec![0.0; height],
        }
    }
}

/// 一行一行的映射：源行 `sy` 缩到目标行 `d`，宽度 `w`、中心 `cx`。
///
/// 单调收缩（目标行永不越过源行）保证不会有空洞，所以可以正着推、再并行地画。
fn plan(scratch: &mut Scratch, width_px: usize, height: usize, tip: (f32, f32), t: f32) {
    let h = height as f32;
    let w = width_px as f32;
    scratch.from_row.fill(u32::MAX);
    scratch.first_row.fill(u32::MAX);
    for sy in 0..height {
        let v = (sy as f32 + 0.5) / h;
        let e = row_ease(v, t);
        let target_y = tip.1 - BLOB_H / 2.0 + v * BLOB_H;
        let dy = sy as f32 + (target_y - sy as f32) * e;
        let d = dy.round().clamp(0.0, h - 1.0) as usize;
        // 后写覆盖先写：收缩时多条源行落到同一目标行，取更靠下的那条 —— 顶边滞后，
        // 这样锥体内部不会露出上一条的旧宽度。
        if scratch.from_row[d] == u32::MAX {
            scratch.first_row[d] = sy as u32;
        }
        scratch.from_row[d] = sy as u32;
        scratch.width[d] = (w + (BLOB_W - w) * taper(e)).max(0.0);
        scratch.center[d] = w / 2.0 + (tip.0 - w / 2.0) * e;
    }
}

/// 画一帧：残影打底，再把漏斗逐行盖上去。
///
/// 并行是按**目标行**切的：每行都是"抄一行残影 + 画一段漏斗"，彼此不重叠，
/// 所以不需要任何锁。1440p 满窗也只要几毫秒。
fn render(
    out: &mut [u32],
    veil: &[u32],
    src: &[u32],
    width: usize,
    scratch: &Scratch,
) {
    let height = src.len().checked_div(width).unwrap_or(0);
    out.par_chunks_mut(width)
        .zip(veil.par_chunks(width))
        .enumerate()
        .for_each(|(d, (row, veil_row))| {
            row.copy_from_slice(veil_row);
            let sy_last = scratch.from_row[d];
            if sy_last == u32::MAX {
                return;
            }
            let row_w = scratch.width[d];
            if row_w < 1.0 {
                return;
            }
            // 横向：先夹到画面内再算覆盖，锥体贴边时不会画出画面外。
            let center = scratch.center[d];
            let left_f = (center - row_w / 2.0).max(0.0);
            let right_f = (center + row_w / 2.0).min(width as f32);
            if right_f - left_f < 1.0 {
                return;
            }
            let sy_first = scratch.first_row[d].min(sy_last) as usize;
            let span = (sy_last as usize - sy_first + 1) as f32;
            // 一条目标行吃掉几条源行，就在这几条里均匀采几个点：只采一条会把整段
            // 内容压成一道亮线，画面上是一层层横向条纹。
            let taps_y = (span.round() as usize).clamp(1, 6);
            let step_y = span / taps_y as f32;
            let step_x = row_w.recip() * width as f32;
            let pair = step_x > 1.6;
            let x0 = left_f.floor() as usize;
            let x1 = (right_f.ceil() as usize).min(width);
            let taps = taps_y as u32 * if pair { 2 } else { 1 };

            for (offset, slot) in row.iter_mut().take(x1).skip(x0).enumerate() {
                let x = x0 + offset;
                let sx = (x as f32 - left_f + 0.5) * step_x;
                let i = (sx as usize).min(width - 1);
                let j = if pair { (i + 1).min(width - 1) } else { i };
                let (mut sr, mut sg, mut sb) = (0_u32, 0_u32, 0_u32);
                for k in 0..taps_y {
                    let off = ((k as f32 + 0.5) * step_y) as usize;
                    let sy = (sy_first + off.min(span as usize - 1)).min(height - 1);
                    let base = sy * width;
                    let a = src[base + i];
                    sr += (a >> 16) & 0xFF;
                    sg += (a >> 8) & 0xFF;
                    sb += a & 0xFF;
                    if pair {
                        let b = src[base + j];
                        sr += (b >> 16) & 0xFF;
                        sg += (b >> 8) & 0xFF;
                        sb += b & 0xFF;
                    }
                }
                let mut px = 0xFF00_0000 | ((sr / taps) << 16) | ((sg / taps) << 8) | (sb / taps);
                // 曲线边按覆盖率混一次：不然漏斗两侧是一级级的台阶。
                let lo = (x as f32).max(left_f);
                let hi = (x as f32 + 1.0).min(right_f);
                let cov = (hi - lo).clamp(0.0, 1.0);
                if cov < 0.99 {
                    // 此刻 `*slot` 还是残影那一行（上面整行抄过），正好拿来当底。
                    px = blend_w(*slot, px, cov);
                }
                *slot = px;
            }
        });
}

/// 两个打包像素按权重混：`weight` 是 `b` 的占比（0.0 = 全 `a`，1.0 = 全 `b`）。
fn blend_w(a: u32, b: u32, weight: f32) -> u32 {
    let w = (weight.clamp(0.0, 1.0) * 256.0) as u32;
    let mix = |shift: u32| {
        let x = (a >> shift) & 0xFF;
        let y = (b >> shift) & 0xFF;
        ((x * (256 - w) + y * w) >> 8) << shift
    };
    0xFF00_0000 | mix(16) | mix(8) | mix(0)
}

/// 动画线程的全身：逐帧画 → 到点最小化 → 淡出 → 销毁。
///
/// `surface` 是按下那一刻就建好的分层窗口（`warm`），所以这里一帧都不用等创建。
fn run(mut surface: Surface, pending: Pending, clicked: Instant, handle: AppHandle) {
    let width = pending.meta.width as usize;
    let height = pending.meta.height as usize;
    if width == 0 || height == 0 {
        crate::blog!("[launcher] 最小化动画：位图尺寸为零，直接最小化");
        if let Some(window) = handle.get_webview_window("main") {
            let _ = window.minimize();
        }
        release_gate(&handle);
        return;
    }

    let veil = pending.veil;
    let source = pending.packed;
    let tip = tip_of(pending.meta.edge, width as f32, height as f32);
    let mut scratch = Scratch::new(height);

    let started = Instant::now();
    // 玩家按下到现在：唤醒线程 + 首帧绘制全算在内，这一口径才是他真正等的时间。
    let mut first_ms = 0.0_f32;
    let mut frames = 0_u32;
    let mut paint_total = 0.0_f32;
    let mut paint_max = 0.0_f32;
    let mut worst_gap = 0.0_f32;
    let mut last = 0.0_f32;
    let mut minimized = false;
    let budget = DURATION_MS + FADE_MS;

    loop {
        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        if elapsed > budget {
            break;
        }

        let paint_at = Instant::now();
        let t = ease_at(elapsed.min(DURATION_MS));
        plan(&mut scratch, width, height, tip, t);
        render(surface.pixels(), &veil, &source, width, &scratch);
        let cost = paint_at.elapsed().as_secs_f32() * 1000.0;
        paint_total += cost;
        if cost > paint_max {
            paint_max = cost;
        }

        // 整层淡出：这一步只用常量 alpha，逐像素改亮度的话 15 MB 每帧都要过一遍。
        let alpha = if elapsed <= DURATION_MS {
            255
        } else {
            let fade = 1.0 - (elapsed - DURATION_MS) / FADE_MS;
            (fade.clamp(0.0, 1.0) * 255.0) as u8
        };
        surface.commit(alpha);
        if frames == 0 {
            first_ms = clicked.elapsed().as_secs_f32() * 1000.0;
        }

        if !minimized && elapsed >= DURATION_MS * MINIMIZE_AT {
            // 这一刻屏幕上是一团贴在边沿的小窗口缩略图，交给 DWM 顺势带走。
            crate::blog!("[launcher] 最小化动画：收尾 minimize（{elapsed:.0} ms）");
            if let Some(window) = handle.get_webview_window("main") {
                let _ = window.minimize();
            }
            minimized = true;
        }

        frames += 1;
        if last > 0.0 {
            worst_gap = worst_gap.max(elapsed - last);
        }
        last = elapsed;

        // 定帧：按 16 ms 对齐，落后就立刻补下一帧（不追帧，避免末尾一口气刷 5 帧）。
        let target = frames as f32 * 16.0;
        let now = started.elapsed().as_secs_f32() * 1000.0;
        if target > now {
            std::thread::sleep(std::time::Duration::from_secs_f32((target - now) / 1000.0));
        }
    }

    if !minimized {
        // 中途退出（预算到了但没走到收尾点）：仍然要保证窗口被最小化。
        if let Some(window) = handle.get_webview_window("main") {
            let _ = window.minimize();
        }
    }

    crate::blog!(
        "[launcher] 最小化动画：{}×{} / 首帧 {:.0} ms / {} 帧 / 绘制平均 {:.2} ms 最大 {:.2} ms / 峰值帧间隔 {:.0} ms",
        width,
        height,
        first_ms,
        frames,
        if frames > 0 { paint_total / frames as f32 } else { 0.0 },
        paint_max,
        worst_gap
    );
    // 分层窗口必须在这个线程里销毁（窗口属于创建它的线程）。
    drop(surface);
    release_gate(&handle);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 风险：漏斗的行映射出现空洞或越界 —— 画面上一道道横向裂缝，
    /// 或者并行任务写到别人的行上去（内存越界）。
    #[test]
    fn funnel_rows_stay_monotonic_and_in_bounds() {
        let width = 120;
        let height = 90;
        let mut scratch = Scratch::new(height);
        let tip = tip_of(GenieEdge::Bottom, width as f32, height as f32);

        for step in 0..=20 {
            let t = step as f32 / 20.0;
            plan(&mut scratch, width, height, tip, t);
            let mut previous = 0_u32;
            let mut covered = 0;
            for d in 0..height {
                let sy = scratch.from_row[d];
                if sy == u32::MAX {
                    continue;
                }
                covered += 1;
                assert!(
                    sy >= previous,
                    "t={t}：第 {d} 行取到了更靠上的源行 {sy}（上一条是 {previous}）"
                );
                previous = sy;
                assert!((sy as usize) < height, "t={t}：源行 {sy} 越界");
                assert!(scratch.width[d] >= 0.0, "t={t}：宽度为负");
                assert!(
                    scratch.center[d].is_finite(),
                    "t={t}：中心坐标不是有限值"
                );
            }
            // 起手就必须铺满（否则第一帧会露出残影/桌面），收尾时缩成一小团。
            if t == 0.0 {
                assert_eq!(covered, height, "t=0 必须铺满整窗");
            }
            if t == 1.0 {
                assert!(covered < 8, "t=1 该缩成一团，实占 {covered} 行");
            }
        }
    }

    /// 风险：末行除零 —— `width = 0` 时 `step = w / 0` 变成 inf，
    /// 光标一步跨出画面，漏斗最后几帧整行空白。
    #[test]
    fn render_survives_zero_width_rows() {
        let width = 8;
        let height = 4;
        let veil = vec![0xFF00_0000; width * height];
        let src = vec![0xFF11_2233; width * height];
        let mut out = vec![0_u32; width * height];
        let mut scratch = Scratch::new(height);
        let tip = tip_of(GenieEdge::Bottom, width as f32, height as f32);
        plan(&mut scratch, width, height, tip, 1.0);
        render(&mut out, &veil, &src, width, &scratch);
        assert!(out.iter().all(|px| (*px >> 24) == 0xFF), "不该出现半透明垃圾");
    }

    /// 风险：一条目标行只承认自己那条源行 —— 收缩到中后段时整段内容被压成
    /// 一道亮线，屏幕上是一层层横向条纹（`taps_y` 靠这个区间决定采几个点）。
    #[test]
    fn dest_row_covers_every_source_row_it_swallowed() {
        let width = 60;
        let height = 600;
        let mut scratch = Scratch::new(height);
        let tip = tip_of(GenieEdge::Bottom, width as f32, height as f32);

        for step in 0..=20 {
            let t = step as f32 / 20.0;
            plan(&mut scratch, width, height, tip, t);
            for sy in 0..height {
                let v = (sy as f32 + 0.5) / height as f32;
                let e = row_ease(v, t);
                let target_y = tip.1 - BLOB_H / 2.0 + v * BLOB_H;
                let dy = sy as f32 + (target_y - sy as f32) * e;
                let d = dy.round().clamp(0.0, height as f32 - 1.0) as usize;
                assert!(
                    (scratch.first_row[d] as usize) <= sy && sy <= (scratch.from_row[d] as usize),
                    "t={t}：源行 {sy} 落在第 {d} 行，但该行只认 {}..={}",
                    scratch.first_row[d],
                    scratch.from_row[d]
                );
            }
        }
    }

    /// 调试回路：把漏斗按时间采样渲成 BMP，直接看形态和条纹，不必起 GUI。
    /// `cargo test --lib dump_funnel_frames -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn dump_funnel_frames() {
        let width = 1280;
        let height = 760;
        // 合成一张"像界面"的源图：亮标题栏、细横纹（锯齿诱饵）、几块色块与文字条。
        let mut rgba = vec![0_u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let i = (y * width + x) * 4;
                let mut v = if y % 3 == 0 { 34 } else { 26 };
                if y < 46 {
                    v = 58 + (y as u32 % 2) as u8;
                }
                if (240..300).contains(&y) && (300..980).contains(&x) {
                    v = 96;
                }
                if (520..560).contains(&y) && (420..760).contains(&x) {
                    v = 150;
                }
                if (600..604).contains(&y) && (120..1160).contains(&x) {
                    v = 210;
                }
                rgba[i] = v;
                rgba[i + 1] = v.saturating_add(4);
                rgba[i + 2] = v.saturating_add(18);
                rgba[i + 3] = 255;
            }
        }

        let veil = veil_of(&rgba);
        let source = pack_of(&rgba);
        let tip = tip_of(GenieEdge::Bottom, width as f32, height as f32);
        let mut scratch = Scratch::new(height);
        let dir = std::env::var("BAKA_FUNNEL_DIR").unwrap_or_else(|_| "../.baka-debug/funnel".into());
        std::fs::create_dir_all(&dir).expect("建不出调试目录");

        for (n, t) in [0.0_f32, 0.2, 0.4, 0.6, 0.8, 0.95, 1.0].iter().enumerate() {
            let mut out = vec![0_u32; width * height];
            plan(&mut scratch, width, height, tip, *t);
            render(&mut out, &veil, &source, width, &scratch);
            let mut bmp = Vec::with_capacity(54 + width * height * 3);
            let row_bytes = width * 3;
            let pad = (4 - row_bytes % 4) % 4;
            let size = (54 + (row_bytes + pad) * height) as u32;
            bmp.extend_from_slice(b"BM");
            bmp.extend_from_slice(&size.to_le_bytes());
            bmp.extend_from_slice(&[0, 0, 0, 0]);
            bmp.extend_from_slice(&54_u32.to_le_bytes());
            bmp.extend_from_slice(&40_u32.to_le_bytes());
            bmp.extend_from_slice(&(width as i32).to_le_bytes());
            bmp.extend_from_slice(&(height as i32).to_le_bytes());
            bmp.extend_from_slice(&1_u16.to_le_bytes());
            bmp.extend_from_slice(&24_u16.to_le_bytes());
            bmp.extend_from_slice(&0_u32.to_le_bytes());
            bmp.extend_from_slice(&(((row_bytes + pad) * height) as u32).to_le_bytes());
            bmp.extend_from_slice(&[0; 16]);
            for y in (0..height).rev() {
                for x in 0..width {
                    let px = out[y * width + x];
                    bmp.push((px & 0xFF) as u8);
                    bmp.push(((px >> 8) & 0xFF) as u8);
                    bmp.push(((px >> 16) & 0xFF) as u8);
                }
                bmp.extend(std::iter::repeat(0).take(pad));
            }
            let path = format!("{dir}/t{:02}.bmp", n);
            std::fs::write(&path, &bmp).expect("写不出 BMP");
            println!("t={t:.2} → {path}");
        }
    }
}
