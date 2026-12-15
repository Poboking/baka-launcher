//! 最小化动画：**宿主自己画**，前端只发一条命令。
//!
//! 为什么不再让前端 `drawImage`：整条链路的耗时全在"把位图递给渲染器"这一步
//! （实测 15 MB 走 IPC 224 ms、走自定义协议 237 ms，同一条 60 MB/s 的墙），
//! 而真正的绘制只要 2–3 ms/帧。既然绘制这么便宜，把位图留在宿主里、由宿主直接
//! 交给 DWM，那 220 ms 就不用付了 —— 这正是 [`crate::platform::overlay`] 存在的理由。
//!
//! 一次最小化的完整时序（透明底版）：
//!   按下按钮  → `arm`：抓窗、算落点、建好分层窗口（全落在按下→松开之间）
//!   松开      → `play`：叫醒线程
//!   第 0 帧   → 整窗原样贴上去（此时漏斗还没开始动，屏幕上和真窗口一模一样）
//!   紧接着    → `SW_HIDE` 真窗口：屏幕已经被那一帧盖死，谁也看不出来
//!   逐帧      → 漏斗之外的像素 **alpha = 0**，所以漏斗外面就是实时桌面
//!   94%       → `SW_MINIMIZE`（隐藏态 → 任务栏按钮出现，没有 DWM 收窗动画）
//!   播完      → 整层淡出，销毁分层窗口
//!
//! 落点是 **dock 中心**：最大化时窗口底边本来就贴着 dock，漏斗原地收成一小团；
//! 普通窗口时落点在远处，每行的落点沿二次贝塞尔走 —— 先垂直下坠、末段再甩向
//! dock 中心，这就是 macOS 那个"卷"的观感。行映射仍然单调，所以逐行并行那套
//! 渲染照旧成立。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::platform::overlay::Surface;
use crate::platform::{screen, window as raw};

/// 基础时长（ms）。
///
/// 曾取 440 + 最多 90、再加 110 淡出 —— 一次最小化固定 596 ms，比系统原生
/// 神灯（~250 ms）慢一倍多，点下去像在看慢动作。现在整体压到 300 ms 出头：
/// 视觉上仍是"被吸进任务栏"，但不像等一段动画。
const DURATION_BASE_MS: f32 = 240.0;
/// 走远路时追加的上限（ms）：位移越大给的时间越多，否则远处的窗口会"瞬间被吸走"。
const DURATION_EXTRA_MS: f32 = 50.0;
/// 位移归一化的参考距离（物理像素）：超过这个距离就按上限算。
const TRAVEL_FULL_PX: f32 = 700.0;
/// 播完之后的整层淡出（ms）。
const FADE_MS: f32 = 70.0;
/// 行间滞后：近端先走、远端后走，这就是漏斗。
const LAG: f32 = 0.30;
/// 播到这里交给系统最小化。
const MINIMIZE_AT: f32 = 0.94;
/// 落点小团（物理像素）：一个任务栏按钮那么大。
const BLOB_W: f32 = 56.0;
const BLOB_H: f32 = 30.0;
/// 预抓的位图保鲜期。超过就重抓，宁可多花 80 ms 也不用一张过期的画面。
const ARM_TTL_MS: u64 = 1200;
/// 防重入闸的保质期。一段 240+70 ms 的动画给 1.5 s 富余到离谱，但闸放太紧会让
/// 连点两次最小化时第二段误判成"上一段还在收尾"而掉到替身动画，宁可松。
const GATE_TTL_MS: u64 = 1500;

/// 内容被吸向哪条边。方向由 dock（任务栏）位置决定。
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

/// 一次最小化的结论，前端据此决定要不要补一次普通最小化。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GenieOutcome {
    /// 动画已经在播，窗口自己会在 94% 处最小化。
    Played,
    /// 宿主自己处理掉了（全屏态不播动画，直接最小化）。
    Handled,
    /// 没接管：调用方必须补一次普通最小化。
    Skipped,
}

/// 一段"从这里飞到 dock 中心"的几何。全部是覆盖层坐标系里的物理像素。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Flight {
    /// 覆盖层在屏幕上的矩形 = bbox(窗口, 落点) 夹到显示器内。
    overlay: screen::PhysRect,
    /// 源位图左上角在覆盖层里的位置。
    src_x: f32,
    src_y: f32,
    src_w: f32,
    src_h: f32,
    /// 落点：dock 内边沿的中心。
    anchor_x: f32,
    anchor_y: f32,
    /// 落点小团尺寸。
    blob_w: f32,
    blob_h: f32,
    /// 这一段的时长（ms）。
    duration: f32,
}

/// 一次预抓的结果：位图已经转成打包像素，几何也全算好了。
///
/// **抓图、打包、算几何、建分层窗口全部发生在按下那一刻**，藏在按下→松开之间。
struct Pending {
    meta: GenieMeta,
    flight: Flight,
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

/// 落点：dock（任务栏）**内边沿的中心**，以及它贴在哪条边。
///
/// 不去查"本应用的任务栏按钮"——那要遍历 `MSTaskSwWClass` 子窗口并匹配进程，
/// 换一个任务栏实现（Win11 的新托盘、第三方 dock）就全废。也用不了工作区：
/// 这台机器上任务栏是自动隐藏的，`rcWork` 直接等于整屏（实测 0,0 2560×1440）。
fn dock_of(mon: screen::PhysRect) -> ((f32, f32), GenieEdge) {
    let fallback = (
        (mon.x as f32 + mon.width as f32 / 2.0, (mon.y + mon.height as i32) as f32),
        GenieEdge::Bottom,
    );
    let Some(bar) = screen::taskbar_rect().filter(|bar| bar.width > 8 && bar.height > 8) else {
        return fallback;
    };
    // 只认"落在这块屏附近"的任务栏：多屏时另一块屏的任务栏不该把漏斗拽过去。
    let overlap_x = (mon.x + mon.width as i32).min(bar.x + bar.width as i32) - mon.x.max(bar.x);
    let overlap_y = (mon.y + mon.height as i32).min(bar.y + bar.height as i32) - mon.y.max(bar.y);
    if overlap_x <= 0 || overlap_y <= 0 {
        return fallback;
    }

    let bar_cx = bar.x as f32 + bar.width as f32 / 2.0;
    let bar_cy = bar.y as f32 + bar.height as f32 / 2.0;
    if bar.width >= bar.height {
        // 横条：贴底还是贴顶，看它在屏幕中线的哪一边。
        if bar_cy > mon.y as f32 + mon.height as f32 / 2.0 {
            ((bar_cx, bar.y as f32), GenieEdge::Bottom)
        } else {
            ((bar_cx, (bar.y + bar.height as i32) as f32), GenieEdge::Top)
        }
    } else if bar_cx > mon.x as f32 + mon.width as f32 / 2.0 {
        (((bar.x) as f32, bar_cy), GenieEdge::Right)
    } else {
        (((bar.x + bar.width as i32) as f32, bar_cy), GenieEdge::Left)
    }
}

/// 从窗口矩形和落点推出整段几何（覆盖层、源偏移、时长）。
fn flight_of(
    win: screen::PhysRect,
    mon: screen::PhysRect,
    anchor: (f32, f32),
    blob: (f32, f32),
) -> Flight {
    let src_w = win.width as f32;
    let src_h = win.height as f32;
    // 覆盖层 = 窗口 ∪ 落点小团，再夹到显示器内。
    let left = (win.x as f32).min(anchor.0 - blob.0 / 2.0).floor();
    let top = (win.y as f32).min(anchor.1 - blob.1 / 2.0).floor();
    let right = (win.x as f32 + src_w)
        .max(anchor.0 + blob.0 / 2.0)
        .ceil();
    let bottom = (win.y as f32 + src_h)
        .max(anchor.1 + blob.1 / 2.0)
        .ceil();
    let mon_left = mon.x as f32;
    let mon_top = mon.y as f32;
    let mon_right = mon_left + mon.width as f32;
    let mon_bottom = mon_top + mon.height as f32;
    let left = left.max(mon_left);
    let top = top.max(mon_top);
    let right = right.min(mon_right);
    let bottom = bottom.min(mon_bottom);

    // 位移多大给多少时间：贴着 dock 的最大化窗口 ≈ 0，飘在天上的小窗口按上限。
    let win_cx = win.x as f32 + src_w / 2.0;
    let win_cy = win.y as f32 + src_h / 2.0;
    let gap_x = (win_cx - anchor.0).abs() - src_w / 2.0;
    let gap_y = (win_cy - anchor.1).abs() - src_h / 2.0;
    let gap = gap_x.max(gap_y).max(0.0);
    let duration = DURATION_BASE_MS + DURATION_EXTRA_MS * (gap / TRAVEL_FULL_PX).clamp(0.0, 1.0);

    Flight {
        overlay: screen::PhysRect {
            x: left as i32,
            y: top as i32,
            width: (right - left).max(1.0) as u32,
            height: (bottom - top).max(1.0) as u32,
        },
        src_x: win.x as f32 - left,
        src_y: win.y as f32 - top,
        src_w,
        src_h,
        anchor_x: anchor.0 - left,
        anchor_y: anchor.1 - top,
        blob_w: blob.0.min(src_w),
        blob_h: blob.1,
        duration,
    }
}

/// 抓起一张主窗口位图、算好几何、把分层窗口建出来等着。
///
/// `None` = 没接管（上一段还没收尾 / 抓图失败 / 建不出分层窗口）。
pub fn arm(app: &AppHandle) -> Option<GenieMeta> {
    let state = app.try_state::<Arc<GenieState>>()?;
    let window = app.get_webview_window("main")?;
    // 全屏态没有 dock 可落：不抓图、不预热，`play` 会直接交给系统。
    if window.is_fullscreen().unwrap_or(false) {
        return None;
    }
    if !take_gate(&state, "arm") {
        return None;
    }
    // 从这里到 return 之间，`play` 会等：整个过程 100–150 ms，落在按下→松开之间。
    state.arming.store(true, Ordering::SeqCst);
    let _arming = Arming(&state);
    let Some(pending) = grab(&window) else {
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
    let rect = pending.flight.overlay;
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
            match jobs.recv_timeout(Duration::from_millis(ARM_TTL_MS)) {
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
    match ready_rx.recv_timeout(Duration::from_millis(400)) {
        Ok(true) => Some(Armed { start, pending }),
        _ => None,
    }
}

/// 播一段动画。到这一步只剩"叫醒线程"：位图、几何、分层窗口都准备好了。
///
/// 唯一的例外是手比抓图快（按下后 100 ms 内就松手）：那就等它备好，别把这段
/// 动画丢掉 —— 但只等 150 ms，超时就走普通最小化，"点了没反应"是更坏的结局。
pub fn play(app: &AppHandle) -> GenieOutcome {
    let Some(window) = app.get_webview_window("main") else {
        return GenieOutcome::Skipped;
    };
    // 全屏：任务栏是隐藏的，没有"dock 中心"可落，动画的意义就没了。
    // 直接交给系统最小化，并告诉前端"已经处理了"，别让页面再演一遍替身塌缩。
    if window.is_fullscreen().unwrap_or(false) {
        let _ = window.minimize();
        return GenieOutcome::Handled;
    }
    let Some(state) = app.try_state::<Arc<GenieState>>() else {
        return GenieOutcome::Skipped;
    };
    let deadline = Instant::now() + Duration::from_millis(150);
    let armed = loop {
        let taken = state.armed.lock().unwrap_or_else(|e| e.into_inner()).take();
        if taken.is_some() {
            break taken;
        }
        if !state.arming.load(Ordering::SeqCst) || Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(4));
    };
    let Some(armed) = armed else {
        // 不能在这里放闸：上一段动画可能正在 run() 里跑（连点两次最小化），
        // 或预热线程还在等开工信号（按下后拖走又补了一次 play）。闸的 owner 是
        // run() 收尾或预热线程超时/断连；这里提前放会让下一段动画与当前段重叠，
        // 屏幕上两层漏斗打架。无 arm 的普通调用下闸本就是 false，放了也是空操作。
        return GenieOutcome::Skipped;
    };
    let clicked = Instant::now();
    if armed.start.send((armed.pending, clicked)).is_err() {
        release_gate(app);
        return GenieOutcome::Skipped;
    }
    GenieOutcome::Played
}

/// 放弃这次动画（窗口还要最小化，由调用方补）：只把预热的位图丢掉。
///
/// **不能在这里放闸**：前端有一条 1.2 s 的兜底 `abandon`（按下之后拖走不松手时用），
/// 它完全可能在动画已经开播之后才到；那时放闸会让下一次最小化在上一段还没收尾时
/// 就接管，屏幕上是两层漏斗打架。丢 `armed` 就够了 —— 预热线程收不到开工信号会
/// 自己退，闸由它放。
pub fn abandon(app: &AppHandle) {
    if let Some(state) = app.try_state::<Arc<GenieState>>() {
        *state.armed.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn grab(window: &tauri::WebviewWindow) -> Option<Pending> {
    let hwnd = window.hwnd().ok()?.0 as isize;
    // 已经最小化（连点两下、或者上一次动画还在收尾）时 `GetWindowRect` 给的是图标矩形
    // （真机上是 160×28、坐标 -32000 一带），抓出来的会是一张压扁的缩略图。
    if raw::is_minimized(hwnd) {
        crate::blog!("[launcher] 最小化动画：窗口已在最小化态，不抓图");
        return None;
    }
    let win = screen::window_rect(hwnd)?;
    // 尺寸/坐标不像一个真窗口就别演：动画宁可没有，也不能是一团乱码。
    if win.width < 64 || win.height < 64 || win.x < -20_000 || win.y < -20_000 {
        crate::blog!(
            "[launcher] 最小化动画：窗口矩形 {}×{} @({},{}) 不像真窗口，不抓图",
            win.width,
            win.height,
            win.x,
            win.y
        );
        return None;
    }
    let mon = screen::monitor_rect(hwnd).unwrap_or(win);
    let (anchor, edge) = dock_of(mon);
    let flight = flight_of(win, mon, anchor, (BLOB_W, BLOB_H));

    let started = Instant::now();
    let bitmap = screen::capture(hwnd, win)?;
    let grabbed = started.elapsed().as_secs_f32() * 1000.0;
    crate::blog!(
        "[launcher] 最小化动画：抓图 {}×{} 用时 {grabbed:.0} ms / 覆盖层 {}×{} / 时长 {:.0} ms",
        bitmap.width,
        bitmap.height,
        flight.overlay.width,
        flight.overlay.height,
        flight.duration
    );
    Some(Pending {
        meta: GenieMeta {
            width: bitmap.width,
            height: bitmap.height,
            edge,
        },
        flight,
        packed: bitmap.pixels,
    })
}

/// 收尾保险：`run` 正常走完时窗口已经最小化，这里什么都不做；
/// 只有 panic 让它半路退出时才补一次 —— 那时窗口还藏着，`SW_MINIMIZE`
/// 正好把任务栏按钮放回来（真机已验证：隐藏态最小化 → visible + iconic，不抢前台）。
struct KeepMinimized(tauri::WebviewWindow);

impl Drop for KeepMinimized {
    fn drop(&mut self) {
        if let Ok(hwnd) = self.0.hwnd() {
            let hwnd = hwnd.0 as isize;
            if !raw::is_minimized(hwnd) {
                raw::minimize(hwnd);
            }
        }
    }
}

/// 0→1 的整体位移曲线：smoothstep 为主，掺 22% 线性项 —— 纯 smoothstep 在起步
/// 那两帧的斜率是 0，点完会有"卡了一下才动"的错觉。
fn ease_at(elapsed_ms: f32, duration_ms: f32) -> f32 {
    let t = (elapsed_ms / duration_ms.max(1.0)).clamp(0.0, 1.0);
    0.78 * (t * t * (3.0 - 2.0 * t)) + 0.22 * t
}

/// 某一行的进度：近端立刻出发，远端滞后。漏斗就是这条公式。
fn row_ease(v: f32, t: f32) -> f32 {
    ((t - (1.0 - v) * LAG) / (1.0 - LAG)).clamp(0.0, 1.0)
}

/// 宽度收缩的曲线。指数 <1 让锥体**尽早收窄**：线性插值画出来是个等腰梯形，
/// 指数 >1 又会让它整段都像个下坠的帘子（真机 t=0.6 还有 65% 宽），
/// 只有 0.7 附近才既收得快、边缘又还是缓的。
fn taper(e: f32) -> f32 {
    e.powf(0.72)
}

/// 每帧要复用的临时表，避免逐帧分配。数组长度按**覆盖层**高，不是窗口高。
struct Scratch {
    /// 每个目标行取自哪个源行（`u32::MAX` = 这一行没有漏斗内容）。
    from_row: Vec<u32>,
    /// 该目标行覆盖的**第一**条源行。收缩时一行要吃掉几十条源行，
    /// 只采中间那条会漏掉大部分内容 —— 屏幕上一道道横向条纹。
    first_row: Vec<u32>,
    /// 目标行的漏斗宽度与中心（覆盖层坐标）。
    width: Vec<f32>,
    center: Vec<f32>,
    /// 本帧真正画到的行区间（含两端）。上一帧的区间要先清成透明。
    band: (usize, usize),
}

impl Scratch {
    fn new(height: usize) -> Self {
        Self {
            from_row: vec![u32::MAX; height],
            first_row: vec![u32::MAX; height],
            width: vec![0.0; height],
            center: vec![0.0; height],
            band: (0, 0),
        }
    }
}

/// 一行一行的映射：源行 `i` 缩到目标行 `d`，宽度 `w`、中心 `cx`。
///
/// 落点走二次贝塞尔：控制点取终点，于是 y 是"先走"（`1-(1-q)²`）、x 是"后甩"（`q²`）。
/// 这条 y 单调，所以"多条源行落到同一目标行"的整行覆盖规则仍然成立 —— 逐行并行
/// 那套渲染不用改成逐像素贴图。
///
/// 两个方向都要补：**收缩**时多条源行落到同一目标行（后写覆盖先写，取更靠下的那条）；
/// **拉伸**时相邻两条源行会隔开好几个目标行，中间那些行没有任何源行 —— 不补就是
/// 一道道透明黑缝，屏幕上像百叶窗（真机上这就是"色彩变了"的样子）。补法是按
/// 宽度与中心插值铺满，和位图被拉开是一回事。
fn plan(scratch: &mut Scratch, flight: &Flight, t: f32) {
    let dst_h = scratch.from_row.len();
    if dst_h == 0 || flight.src_h < 1.0 {
        return;
    }
    scratch.from_row.fill(u32::MAX);
    scratch.first_row.fill(u32::MAX);
    scratch.band = (usize::MAX, 0);

    let h = flight.src_h;
    let x0 = flight.src_x + flight.src_w / 2.0;
    let mut previous: Option<usize> = None;
    let (mut prev_w, mut prev_cx) = (flight.src_w, x0);
    for i in 0..h as usize {
        let v = (i as f32 + 0.5) / h;
        let e = row_ease(v, t);
        let q = e.powf(1.6);
        let inv = 1.0 - q;
        // y 先走：1-(1-q)²；x 后甩：q²。两者都是 0→1 单调，起止点各归各位。
        let along = 1.0 - inv * inv;
        let swing = q * q;

        let y0 = flight.src_y + i as f32;
        let y1 = flight.anchor_y - flight.blob_h / 2.0 + v * flight.blob_h;
        let dy = (y0 + along * (y1 - y0)).round();
        // 单调保护：宁可让多出来的行挤在上一行，也不许出现"下面的行跳回上面"，
        // 否则同一目标行会被来回覆盖，锥体内部露出旧宽度。
        let floor = previous.unwrap_or(0);
        let d = (dy.clamp(0.0, (dst_h - 1) as f32) as usize).max(floor);

        let w = (flight.src_w + (flight.blob_w - flight.src_w) * taper(e)).max(0.0);
        let cx = x0 + swing * (flight.anchor_x - x0);

        // 上一行写到 `floor`，这一行要写到 `d`：中间空出来的就是拉伸区。
        let start = previous.map_or(d, |p| (p + 1).min(d));
        let gap = (d - start) as f32;
        for row in start..=d {
            // 拉伸区按行的位置在"上一行的宽度/中心"和"这一行的宽度/中心"之间插值，
            // 这样锥体两侧的轮廓还是连续的，而不是一级级台阶。
            let f = if gap > 0.0 { (row - start) as f32 / (gap + 1.0) } else { 1.0 };
            let live = row == d;
            let (row_w, row_cx) = if live {
                (w, cx)
            } else {
                (prev_w + (w - prev_w) * f, prev_cx + (cx - prev_cx) * f)
            };
            // 后写覆盖先写：收缩时多条源行落到同一目标行，取更靠后的那条。
            if scratch.from_row[row] == u32::MAX {
                scratch.first_row[row] = i as u32;
            }
            scratch.from_row[row] = i as u32;
            scratch.width[row] = row_w;
            scratch.center[row] = row_cx;
            scratch.band = (scratch.band.0.min(row), scratch.band.1.max(row));
        }
        previous = Some(d);
        prev_w = w;
        prev_cx = cx;
    }
}

/// 半覆盖像素必须写成**预乘**（rgb ≤ a）：DWM 按预乘合成，写错就是一圈白边。
fn premul(px: u32, cov: f32) -> u32 {
    let a = (cov.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let mix = |shift: u32| ((((px >> shift) & 0xFF) * a + 127) / 255) << shift;
    (a << 24) | mix(16) | mix(8) | mix(0)
}

/// 画一帧：先把 `clear` 这一段清成完全透明，再把漏斗逐行画上去。
///
/// 漏斗之外一律 alpha = 0 —— 这是"透明底"的全部秘密：覆盖层不再有任何底色，
/// 漏斗外面看到的就是**实时桌面**，和 macOS 一致。
///
/// 并行是按**目标行**切的：每行都是"清一行 + 画一段"，彼此不重叠，所以不需要锁。
///
/// 走自己的小池（`parallel::render_pool`）而不是全局池：全局池会把逻辑核全吃满，
/// 而这半秒里游戏可能正在跑。
fn render(
    out: &mut [u32],
    src: &[u32],
    dst_w: usize,
    src_w: usize,
    scratch: &Scratch,
    clear: (usize, usize),
) {
    let src_h = src.len().checked_div(src_w).unwrap_or(0);
    if dst_w == 0 || src_w == 0 || src_h == 0 {
        return;
    }
    crate::core::parallel::render_pool().install(|| {
            out.par_chunks_mut(dst_w)
            .enumerate()
            .for_each(|(d, row)| {
                if d < clear.0 || d > clear.1 {
                    return;
                }
                row.fill(0);
                if d < scratch.band.0 || d > scratch.band.1 {
                    return;
                }
                let sy_last = scratch.from_row[d];
                if sy_last == u32::MAX {
                    return;
                }
                let row_w = scratch.width[d];
                if row_w < 1.0 {
                    return;
                }
                let center = scratch.center[d];
                let left_f = center - row_w / 2.0;
                let right_f = center + row_w / 2.0;
                let x0 = left_f.floor().max(0.0) as usize;
                let x1 = (right_f.ceil().max(0.0) as usize).min(dst_w);
                if x1 <= x0 {
                    return;
                }
                let sy_first = scratch.first_row[d].min(sy_last) as usize;
                let span = (sy_last as usize - sy_first + 1) as f32;
                // 一条目标行吃掉几条源行，就在这几条里均匀采几个点：只采一条会把整段
                // 内容压成一道亮线，画面上是一层层横向条纹。
                let taps_y = (span.round() as usize).clamp(1, 6);
                let step_y = span / taps_y as f32;
                let step_x = row_w.recip() * src_w as f32;
                let pair = step_x > 1.6;
                let taps = taps_y as u32 * if pair { 2 } else { 1 };

                for (offset, slot) in row.iter_mut().take(x1).skip(x0).enumerate() {
                    let x = x0 + offset;
                    let sx = (x as f32 - left_f + 0.5) * step_x;
                    let i = (sx.max(0.0) as usize).min(src_w - 1);
                    let j = if pair { (i + 1).min(src_w - 1) } else { i };
                    let (mut sr, mut sg, mut sb) = (0_u32, 0_u32, 0_u32);
                    for k in 0..taps_y {
                        let off = ((k as f32 + 0.5) * step_y) as usize;
                        let sy = (sy_first + off.min(span as usize - 1)).min(src_h - 1);
                        let base = sy * src_w;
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
                    let px = 0xFF00_0000 | ((sr / taps) << 16) | ((sg / taps) << 8) | (sb / taps);
                    // 曲线边按覆盖率混到**透明**上：漏斗两侧才不会是一级级的台阶。
                    let lo = (x as f32).max(left_f);
                    let hi = (x as f32 + 1.0).min(right_f);
                    let cov = (hi - lo).clamp(0.0, 1.0);
                    *slot = if cov < 0.99 { premul(px, cov) } else { px };
                }
            });
    });
}

/// 调试回路：设了 `BAKA_GENIE_DUMP=<目录>` 就把**每一帧真实上屏的覆盖层**降采样落盘。
///
/// 为什么要这个：整屏 BitBlt 抓一帧要 150 ms，440 ms 的动画只抓得到三帧，判断不了
/// 形态也没法验"漏斗外面是不是真透明"。这里是进程内、按帧、零时钟猜测。
/// 不设这个变量就只有一次 `getenv`，其余什么都不做。
fn dump_enabled() -> Option<std::path::PathBuf> {
    std::env::var_os("BAKA_GENIE_DUMP").map(std::path::PathBuf::from)
}

/// `BAKA_GENIE_NODIRT=1` 关掉每帧的脏矩形提交，退回整块 —— 只为了 A/B 读数：
/// 同一个二进制里跑两遍，才比得出"少拷多少行"到底省了多少毫秒。
fn no_dirty() -> bool {
    std::env::var_os("BAKA_GENIE_NODIRT").is_some_and(|v| v != "0")
}

/// 一帧的降采样快照：宽度、高度、像素（漏斗外是 0 = 全透明）。
fn snapshot(out: &[u32], width: usize, height: usize, step: usize) -> (usize, usize, Vec<u32>) {
    let w = width.div_ceil(step);
    let h = height.div_ceil(step);
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        let row = (y * step).min(height.saturating_sub(1)) * width;
        for x in 0..w {
            let i = row + (x * step).min(width.saturating_sub(1));
            px.push(out.get(i).copied().unwrap_or(0));
        }
    }
    (w, h, px)
}

/// 32 位 BMP（BGRA，自上而下）。留着 alpha：预乘写错的边一眼就能看出来。
fn write_bmp32(path: &std::path::Path, px: &[u32], width: usize, height: usize) {
    let size = 54 + width * height * 4;
    let mut buf = Vec::with_capacity(size);
    buf.extend_from_slice(b"BM");
    buf.extend_from_slice(&(size as u32).to_le_bytes());
    buf.extend_from_slice(&[0, 0, 0, 0]);
    buf.extend_from_slice(&54_u32.to_le_bytes());
    buf.extend_from_slice(&40_u32.to_le_bytes());
    buf.extend_from_slice(&(width as i32).to_le_bytes());
    buf.extend_from_slice(&(height as i32).to_le_bytes()); // 负高度的写法见下：这里用正高度 + 倒序写
    buf.extend_from_slice(&1_u16.to_le_bytes());
    buf.extend_from_slice(&32_u16.to_le_bytes());
    buf.extend_from_slice(&0_u32.to_le_bytes());
    buf.extend_from_slice(&((width * height * 4) as u32).to_le_bytes());
    buf.extend_from_slice(&[0; 16]);
    for y in (0..height).rev() {
        for x in 0..width {
            let p = px[y * width + x];
            buf.extend_from_slice(&p.to_le_bytes());
        }
    }
    let _ = std::fs::write(path, &buf);
}

/// 一段动画的帧序列，攒在内存里、播完再落盘 —— 逐帧写文件会自己把 16 ms 预算吃掉。
struct Recorder {
    dir: Option<std::path::PathBuf>,
    frames: Vec<(usize, f32, usize, usize, Vec<u32>)>,
}

impl Recorder {
    fn new(dir: Option<std::path::PathBuf>) -> Self {
        Self {
            dir,
            frames: Vec::new(),
        }
    }

    fn push(&mut self, n: usize, elapsed: f32, out: &[u32], width: usize, height: usize) {
        if self.dir.is_none() {
            return;
        }
        let (w, h, px) = snapshot(out, width, height, 4);
        self.frames.push((n, elapsed, w, h, px));
    }

    fn flush(self) {
        let Some(dir) = self.dir else { return };
        let _ = std::fs::create_dir_all(&dir);
        for (n, ms, w, h, px) in &self.frames {
            write_bmp32(&dir.join(format!("f{n:03}-{ms:.0}ms.bmp")), px, *w, *h);
        }
        crate::blog!(
            "[launcher] 最小化动画：{} 帧落盘 → {}",
            self.frames.len(),
            dir.display()
        );
    }
}

/// 动画线程的全身：首帧盖屏 → 藏窗 → 逐帧漏斗 → 收尾最小化 → 淡出 → 销毁。
///
/// `surface` 是按下那一刻就建好的分层窗口（`warm`），所以这里一帧都不用等创建。
fn run(mut surface: Surface, pending: Pending, clicked: Instant, handle: AppHandle) {
    let Some(window) = handle.get_webview_window("main") else {
        release_gate(&handle);
        return;
    };
    let Ok(hwnd_handle) = window.hwnd() else {
        let _ = window.minimize();
        release_gate(&handle);
        return;
    };
    let hwnd = hwnd_handle.0 as isize;

    let mut flight = pending.flight;
    let dst_w = flight.overlay.width as usize;
    let dst_h = flight.overlay.height as usize;
    let src_w = flight.src_w as usize;
    let src_h = flight.src_h as usize;
    if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
        crate::blog!("[launcher] 最小化动画：几何为零，直接最小化");
        raw::minimize(hwnd);
        release_gate(&handle);
        return;
    }

    let source = pending.packed;
    let mut scratch = Scratch::new(dst_h);
    let mut recorder = Recorder::new(dump_enabled());
    if recorder.dir.is_some() {
        // 落盘模式同时慢放：整屏 BitBlt（150 ms/帧）这样才抓得到中间态。
        // **别用落盘模式读时序**，它慢 8 倍；读数一律取自不设变量的那一次。
        flight.duration *= 8.0;
    }
    surface.pixels().fill(0);

    // 第 0 帧：整窗原样。这一帧把真窗口**一个像素不差**地盖住，之后才敢藏它。
    plan(&mut scratch, &flight, 0.0);
    render(
        surface.pixels(),
        &source,
        dst_w,
        src_w,
        &scratch,
        (0, dst_h.saturating_sub(1)),
    );
    surface.commit(255);
    let first_ms = clicked.elapsed().as_secs_f32() * 1000.0;
    recorder.push(0, 0.0, surface.pixels(), dst_w, dst_h);

    // 屏幕已经被上面那一帧盖死，此刻藏窗口谁也看不出来。
    raw::hide(hwnd);

    let started = Instant::now();
    let mut frames = 0_u32;
    let mut paint_total = 0.0_f32;
    let mut paint_max = 0.0_f32;
    let mut commit_total = 0.0_f32;
    let mut commit_max = 0.0_f32;
    let mut worst_gap = 0.0_f32;
    let mut last = 0.0_f32;
    let mut minimized = false;
    let mut previous_band = (0, dst_h.saturating_sub(1));
    let budget = flight.duration + FADE_MS;

    loop {
        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        if elapsed > budget {
            break;
        }

        let paint_at = Instant::now();
        let t = ease_at(elapsed.min(flight.duration), flight.duration);
        plan(&mut scratch, &flight, t);
        // 上一帧画过的那一段也要清：不清就会留下上一帧的漏斗残迹。
        let band = scratch.band;
        let clear = (
            previous_band.0.min(band.0),
            previous_band.1.max(band.1),
        );
        render(surface.pixels(), &source, dst_w, src_w, &scratch, clear);
        previous_band = band;
        let cost = paint_at.elapsed().as_secs_f32() * 1000.0;
        paint_total += cost;
        if cost > paint_max {
            paint_max = cost;
        }

        // 整层淡出：这一步只用常量 alpha，逐像素改亮度的话 15 MB 每帧都要过一遍。
        let alpha = if elapsed <= flight.duration {
            255
        } else {
            let fade = 1.0 - (elapsed - flight.duration) / FADE_MS;
            (fade.clamp(0.0, 1.0) * 255.0) as u8
        };
        // 飞行阶段只提交**变过的那几条行**（`clear` 已经是上下两帧的并集），淡出阶段整块：
        // 不透明度是整层的属性，局部更新管不了它。
        let commit_at = Instant::now();
        let dirty = alpha == 255 && !no_dirty();
        if !dirty || !surface.commit_rows(clear) {
            surface.commit(alpha);
        }
        let commit_cost = commit_at.elapsed().as_secs_f32() * 1000.0;
        commit_total += commit_cost;
        if commit_cost > commit_max {
            commit_max = commit_cost;
        }
        // 调试回路：隔帧采样，落盘在播完之后做，不占这 16 ms。
        if frames % 2 == 0 {
            recorder.push(frames as usize, elapsed, surface.pixels(), dst_w, dst_h);
        }

        if !minimized && elapsed >= flight.duration * MINIMIZE_AT {
            // 窗口还藏着：这一步等于"把任务栏按钮放回来"，没有 DWM 收窗动画。
            crate::blog!("[launcher] 最小化动画：收尾 minimize（{elapsed:.0} ms）");
            raw::minimize(hwnd);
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
            std::thread::sleep(Duration::from_secs_f32((target - now) / 1000.0));
        }
    }

    if !minimized {
        // 中途退出（预算到了但没走到收尾点）：仍然要保证窗口落到任务栏。
        raw::minimize(hwnd);
    }

    crate::blog!(
        "[launcher] 最小化动画：{}×{} → {}×{} / 首帧 {:.0} ms / {} 帧 / 绘制平均 {:.2} ms 最大 {:.2} ms / 提交平均 {:.2} ms 最大 {:.2} ms / 峰值帧间隔 {:.0} ms",
        src_w,
        src_h,
        dst_w,
        dst_h,
        first_ms,
        frames,
        if frames > 0 { paint_total / frames as f32 } else { 0.0 },
        paint_max,
        if frames > 0 { commit_total / frames as f32 } else { 0.0 },
        commit_max,
        worst_gap
    );
    // 分层窗口必须在这个线程里销毁（窗口属于创建它的线程）。
    drop(surface);
    recorder.flush();
    release_gate(&handle);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn windowed() -> Flight {
        // 一块屏 2560×1440，窗口 800×600 挂在左上角，dock 在底边中心。
        let win = screen::PhysRect {
            x: 120,
            y: 90,
            width: 800,
            height: 600,
        };
        let mon = screen::PhysRect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        };
        flight_of(win, mon, (1280.0, 1440.0), (BLOB_W, BLOB_H))
    }

    fn maximized() -> Flight {
        let win = screen::PhysRect {
            x: -8,
            y: -8,
            width: 2576,
            height: 1456,
        };
        let mon = screen::PhysRect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        };
        flight_of(win, mon, (1280.0, 1438.0), (BLOB_W, BLOB_H))
    }

    /// 风险：漏斗的行映射出现空洞或越界 —— 画面上一道道横向裂缝，
    /// 或者并行任务写到别人的行上去（内存越界）。
    #[test]
    fn funnel_rows_stay_monotonic_and_in_bounds() {
        for flight in [windowed(), maximized()] {
            let mut scratch = Scratch::new(flight.overlay.height as usize);
            for step in 0..=20 {
                let t = step as f32 / 20.0;
                plan(&mut scratch, &flight, t);
                let mut previous = 0_u32;
                for d in 0..scratch.from_row.len() {
                    let sy = scratch.from_row[d];
                    if sy == u32::MAX {
                        continue;
                    }
                    assert!(
                        sy >= previous,
                        "t={t}：第 {d} 行取到了更靠前的源行 {sy}（上一条是 {previous}）"
                    );
                    previous = sy;
                    assert!((sy as usize) < flight.src_h as usize, "t={t}：源行越界");
                    assert!(scratch.width[d].is_finite(), "t={t}：宽度不是有限值");
                    assert!(scratch.center[d].is_finite(), "t={t}：中心不是有限值");
                }
                // 起手必须铺满整窗（否则第一帧盖不住真窗口，藏窗时会闪）。
                // 最大化窗口的物理矩形比屏幕还大（-8,-8 2576×1456），多出来的那圈
                // 本来就落在屏幕外，能铺到的是屏幕那么多行。
                let covered = scratch.from_row.iter().filter(|sy| **sy != u32::MAX).count();
                if t == 0.0 {
                    let full = (flight.src_h as usize).min(flight.overlay.height as usize);
                    assert_eq!(covered, full, "t=0 必须铺满整窗");
                }
                if t == 1.0 {
                    let expect = flight.blob_h as usize + 1;
                    assert!(covered <= expect, "t=1 该缩成一团，实占 {covered} 行");
                }
                // 无论走到哪一步，都不能画出覆盖层之外。
                assert!(scratch.band.1 < flight.overlay.height as usize, "越界绘制");
                assert!(scratch.band.0 <= scratch.band.1, "band 反了");
            }
        }
    }

    /// 风险：普通窗口的漏斗没真正落到 dock —— 尾巴停在半空，或者落到了屏幕另一个角。
    #[test]
    fn windowed_funnel_lands_on_the_dock_anchor() {
        let flight = windowed();
        let mut scratch = Scratch::new(flight.overlay.height as usize);
        plan(&mut scratch, &flight, 1.0);
        let mut top = f32::MAX;
        let mut bottom = f32::MIN;
        let mut min_cx = f32::MAX;
        let mut max_cx = f32::MIN;
        for d in 0..scratch.from_row.len() {
            if scratch.from_row[d] == u32::MAX {
                continue;
            }
            top = top.min(d as f32);
            bottom = bottom.max(d as f32);
            min_cx = min_cx.min(scratch.center[d]);
            max_cx = max_cx.max(scratch.center[d]);
        }
        // 落点小团以 dock 中心为准：纵向不超出 blob，横向也要收到 blob 宽以内。
        assert!(
            (top - (flight.anchor_y - flight.blob_h / 2.0)).abs() <= flight.blob_h,
            "尾巴纵向落在 {top}，dock 在 {}",
            flight.anchor_y
        );
        assert!(
            (bottom - flight.anchor_y).abs() <= flight.blob_h,
            "尾巴超出 dock 之外：{bottom} vs {}",
            flight.anchor_y
        );
        assert!(
            (min_cx - flight.anchor_x).abs() <= flight.blob_w,
            "尾巴横向没对准 dock 中心：{min_cx} vs {}",
            flight.anchor_x
        );
        assert!(
            (max_cx - flight.anchor_x).abs() <= flight.blob_w,
            "尾巴横向没对准 dock 中心：{max_cx} vs {}",
            flight.anchor_x
        );
    }

    /// 风险：从抓图到上屏这条链上任何一处把 R 和 B 弄反，整段最小化动画就会
    /// 从幽蓝变砖红 —— 静态截图看不出来，因为整条链路是对称自洽的。
    #[test]
    fn funnel_keeps_source_colors_exactly() {
        let flight = windowed();
        let src_w = flight.src_w as usize;
        let src_h = flight.src_h as usize;
        // 界面的暗蓝底色，RGB = 10 14 1F。
        let navy = 0xFF10_141F;
        let source = vec![navy; src_w * src_h];
        let dst_w = flight.overlay.width as usize;
        let dst_h = flight.overlay.height as usize;
        let mut scratch = Scratch::new(dst_h);
        let mut out = vec![0_u32; dst_w * dst_h];
        plan(&mut scratch, &flight, 0.0);
        render(&mut out, &source, dst_w, src_w, &scratch, (0, dst_h - 1));
        let opaque: Vec<u32> = out.iter().copied().filter(|px| px >> 24 == 0xFF).collect();
        assert!(!opaque.is_empty(), "整帧没有不透明像素");
        for px in opaque {
            assert_eq!(px, navy, "漏斗里的像素必须就是源像素，不能偏色");
        }
    }

    /// 风险：末行宽度趋零时 `row_w.recip()` 放大成大数 —— 光标一步跨出画面，
    /// 或者边缘混出一个"rgb > a"的像素（DWM 按预乘合成，那会是一圈白边）。
    #[test]
    fn render_survives_zero_width_rows() {
        let width = 8;
        let height = 4;
        let src = vec![0xFF11_2233; width * height];
        let mut out = vec![0_u32; width * height];
        let mut scratch = Scratch::new(height);
        let flight = Flight {
            overlay: screen::PhysRect {
                x: 0,
                y: 0,
                width: width as u32,
                height: height as u32,
            },
            src_x: 0.0,
            src_y: 0.0,
            src_w: width as f32,
            src_h: height as f32,
            anchor_x: 0.0,
            anchor_y: height as f32,
            blob_w: 0.0,
            blob_h: 1.0,
            duration: 440.0,
        };
        plan(&mut scratch, &flight, 1.0);
        render(&mut out, &src, width, width, &scratch, (0, height - 1));
        for (i, px) in out.iter().enumerate() {
            let a = (px >> 24) & 0xFF;
            let r = (px >> 16) & 0xFF;
            let g = (px >> 8) & 0xFF;
            let b = px & 0xFF;
            assert!(
                r <= a && g <= a && b <= a,
                "第 {i} 个像素不是预乘（a={a} rgb={r},{g},{b}）—— 屏幕上会是一圈白边"
            );
        }
    }

    /// 风险：一条目标行只承认自己那条源行 —— 收缩到中后段时整段内容被压成
    /// 一道亮线，屏幕上是一层层横向条纹（`taps_y` 靠这个区间决定采几个点）。
    #[test]
    fn dest_row_covers_every_source_row_it_swallowed() {
        let flight = windowed();
        let height = flight.src_h as usize;
        let mut scratch = Scratch::new(flight.overlay.height as usize);

        for step in 0..=20 {
            let t = step as f32 / 20.0;
            plan(&mut scratch, &flight, t);
            let mut previous = 0_usize;
            for sy in 0..height {
                let v = (sy as f32 + 0.5) / flight.src_h;
                let e = row_ease(v, t);
                let q = e.powf(1.6);
                let inv = 1.0 - q;
                let along = 1.0 - inv * inv;
                let y0 = flight.src_y + sy as f32;
                let y1 = flight.anchor_y - flight.blob_h / 2.0 + v * flight.blob_h;
                let dy = (y0 + along * (y1 - y0)).round();
                let d = (dy.clamp(0.0, (scratch.from_row.len() - 1) as f32) as usize).max(previous);
                previous = d;
                assert!(
                    (scratch.first_row[d] as usize) <= sy && sy <= (scratch.from_row[d] as usize),
                    "t={t}：源行 {sy} 落在第 {d} 行，但该行只认 {}..={}",
                    scratch.first_row[d],
                    scratch.from_row[d]
                );
            }
        }
    }

    /// 风险：两条源行之间被整数取整吃掉一行 —— 那一条目标行没有内容，漏斗上就是
    /// 一道透明黑缝。真机上表现为百叶窗式的横向条纹、整体发黑。
    #[test]
    fn funnel_has_no_transparent_holes_between_rows() {
        let flight = windowed();
        let dst_w = flight.overlay.width as usize;
        let dst_h = flight.overlay.height as usize;
        let src_w = flight.src_w as usize;
        let src_h = flight.src_h as usize;
        let src = vec![0xFF60_80A0_u32; src_w * src_h];
        let mut out = vec![0_u32; dst_w * dst_h];
        let mut scratch = Scratch::new(dst_h);

        for step in 0..=20 {
            let t = step as f32 / 20.0;
            out.fill(0);
            plan(&mut scratch, &flight, t);
            render(&mut out, &src, dst_w, src_w, &scratch, (0, dst_h - 1));
            let painted: Vec<bool> = (0..dst_h)
                .map(|d| out[d * dst_w..(d + 1) * dst_w].iter().any(|px| *px != 0))
                .collect();
            let top = painted.iter().position(|p| *p).unwrap_or(usize::MAX);
            assert!(top != usize::MAX, "t={t}：整帧没内容");
            let bottom = painted.iter().rposition(|p| *p).unwrap_or(top);
            for (d, hit) in painted.iter().enumerate().take(bottom + 1).skip(top) {
                assert!(
                    *hit,
                    "t={t}：第 {d} 行（{top}..={bottom}）没有内容 —— 屏幕上是一道透明黑缝"
                );
            }
        }
    }

    /// 调试回路：按时间采样渲成 BMP，直接看形态，不必起 GUI。
    /// `cargo test --lib dump_funnel_frames -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn dump_funnel_frames() {
        let dir = std::env::var("BAKA_FUNNEL_DIR").unwrap_or_else(|_| "../.baka-debug/funnel".into());
        std::fs::create_dir_all(&dir).expect("建不出调试目录");

        for (tag, flight) in [("win", windowed()), ("max", maximized())] {
            let dst_w = flight.overlay.width as usize;
            let dst_h = flight.overlay.height as usize;
            let src_w = flight.src_w as usize;
            let src_h = flight.src_h as usize;
            // 合成一张"像界面"的源图：亮标题栏、细横纹（锯齿诱饵）、几块色块与文字条。
            let mut source = vec![0_u32; src_w * src_h];
            for y in 0..src_h {
                for x in 0..src_w {
                    let mut v = if y % 3 == 0 { 34 } else { 26 };
                    if y < 46 {
                        v = 58 + (y as u32 % 2) as u8;
                    }
                    if (src_h / 3..src_h / 3 + 60).contains(&y) && x > src_w / 5 && x < src_w * 4 / 5 {
                        v = 96;
                    }
                    if (src_h * 2 / 3..src_h * 2 / 3 + 40).contains(&y) {
                        v = 150;
                    }
                    let g = v.saturating_add(4) as u32;
                    let b = v.saturating_add(18) as u32;
                    source[y * src_w + x] = 0xFF00_0000 | ((v as u32) << 16) | (g << 8) | b;
                }
            }
            let mut scratch = Scratch::new(dst_h);

            for (n, t) in [0.0_f32, 0.2, 0.4, 0.6, 0.8, 0.95, 1.0].iter().enumerate() {
                let mut out = vec![0_u32; dst_w * dst_h];
                plan(&mut scratch, &flight, *t);
                render(&mut out, &source, dst_w, src_w, &scratch, (0, dst_h - 1));
                write_bmp(&format!("{dir}/{tag}{n:02}.bmp"), &out, dst_w, dst_h);
                // 一行读数比肉眼看图可靠：漏斗到哪儿了、占多宽、尾巴有没有对准落点。
                let (mut top, mut bottom, mut min_x, mut max_x) =
                    (usize::MAX, 0_usize, usize::MAX, 0_usize);
                for y in 0..dst_h {
                    for x in 0..dst_w {
                        if (out[y * dst_w + x] >> 24) & 0xFF > 8 {
                            top = top.min(y);
                            bottom = bottom.max(y);
                            min_x = min_x.min(x);
                            max_x = max_x.max(x);
                        }
                    }
                }
                println!(
                    "{tag} t={t:.2} → {dir}/{tag}{n:02}.bmp  y=[{top},{bottom}] x=[{min_x},{max_x}] 落点=({:.0},{:.0})",
                    flight.anchor_x, flight.anchor_y
                );
            }
        }
    }

    /// 只给调试回路用：把覆盖层原始像素写成 32 位 BMP（alpha 丢掉，看形状够了）。
    #[cfg(test)]
    fn write_bmp(path: &str, px: &[u32], width: usize, height: usize) {
        let row_bytes = width * 3;
        let pad = (4 - row_bytes % 4) % 4;
        let stride = row_bytes + pad;
        let size = 54 + stride * height;
        let mut buf = Vec::with_capacity(size);
        buf.extend_from_slice(b"BM");
        buf.extend_from_slice(&(size as u32).to_le_bytes());
        buf.extend_from_slice(&[0, 0, 0, 0]);
        buf.extend_from_slice(&54_u32.to_le_bytes());
        buf.extend_from_slice(&40_u32.to_le_bytes());
        buf.extend_from_slice(&(width as i32).to_le_bytes());
        buf.extend_from_slice(&(height as i32).to_le_bytes());
        buf.extend_from_slice(&1_u16.to_le_bytes());
        buf.extend_from_slice(&24_u16.to_le_bytes());
        buf.extend_from_slice(&0_u32.to_le_bytes());
        buf.extend_from_slice(&((stride * height) as u32).to_le_bytes());
        buf.extend_from_slice(&[0; 16]);
        for y in (0..height).rev() {
            for x in 0..width {
                let p = px[y * width + x];
                // 透明处按纯黑落盘：BMP 没有 alpha，"漏斗外是什么"靠形状看。
                buf.push((p & 0xFF) as u8);
                buf.push(((p >> 8) & 0xFF) as u8);
                buf.push(((p >> 16) & 0xFF) as u8);
            }
            buf.resize(buf.len() + pad, 0);
        }
        std::fs::write(path, &buf).expect("写不出 BMP");
    }
}
