//! 最小化动画的宿主侧：只做两件事 —— 抓一张主窗口位图、一次 `minimize` 收尾。
//!
//! **动画为什么不在独立遮罩窗口里播**：真机上走不通，三条路都试过了。
//! 1. 透明遮罩（`WS_EX_LAYERED`）里 WebView2 的合成内容不上屏：`IsWindowVisible`
//!    为真、`readPixels` 读到的像素全对、屏幕上什么都没有；`SetLayeredWindowAttributes`
//!    与 `DwmExtendFrameIntoClientArea` 都无效。
//! 2. 改成不透明遮罩后，得自己画整屏底图冒充桌面（抓屏 + 修补 + 编码），而那个
//!    窗口的 WebView 在真机上**连 canvas 都不渲染** —— 元素在、内容是空的，
//!    `data:` / `blob:` 背景图同样不显示，只有纯 CSS 底色能出来。
//! 3. 遮罩窗口必须预热（新建要 200–400 ms），预热又必须让它可见，可见就得压光。
//!
//! 主窗口自己的 WebView 一切正常，所以动画放在**主窗口页面里的一个全屏覆盖层**上播：
//! canvas、位图、缓存全部走它本来就在用的那条渲染链。代价是窗口矩形本身不飞，
//! 玩家看到的是"窗口内容被吸向客户区边沿"—— 紧接着窗口消失、任务栏出现按钮，
//! 观感是连贯的一段，而且零平台坑、零额外进程、零预热。
//!
//! 时序（一次最小化）：
//!   前端 `act('minimize')`
//!     → invoke `launcher_genie_minimize`：抓位图、定方向、存 state，返回 meta
//!     → invoke `launcher_genie_frame`（二进制 IPC）→ 覆盖层播 440 ms
//!     → invoke `launcher_genie_end`：minimize，释放位图
//! 任何一步失败都退回普通最小化：动画是锦上添花，不能挡住最小化本身。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::platform::screen;

/// 内容被吸向哪条边。只有四个值，方向由任务栏位置决定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GenieEdge {
    Top,
    Bottom,
    Left,
    Right,
}

/// 前端渲染需要的全部输入：一张位图 + 一个方向。
///
/// **几何一律由前端自己算**。宿主只报"位图多大"和"往哪条边吸"，客户区尺寸、
/// 落点、DPI 换算全在前端做：它画在哪个坐标系里，就由它决定那个坐标系。
/// 早期版本把 `from/to/dpr` 从 Rust 传过去，靠 `window.inner_size()` 取尺寸，
/// 结果窗口被最小化过之后那条命令会回 144×19 —— 前端拿到一个 144 px 宽的
/// "整个窗口"，画出来是一小团黑块。坐标只有一个真相，就别传两份。
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenieMeta {
    /// 位图的物理像素尺寸。
    pub width: u32,
    pub height: u32,
    /// 往哪条边收。
    pub edge: GenieEdge,
}

struct Pending {
    meta: GenieMeta,
    bytes: Vec<u8>,
}

#[derive(Default)]
pub struct GenieState {
    pending: Mutex<Option<Pending>>,
    /// 一段动画在跑：防重入（连点最小化不许叠两层覆盖层）。
    running: AtomicBool,
    /// 这一段是什么时候起跑的（UNIX 毫秒）。闸门必须能自己弹回来：前端在
    /// `end` 之前断掉（IPC 应答丢了、页面重载、渲染进程没了）就没人来关闸，
    /// 之后**每一次**最小化都会静默退回系统动画 —— 玩家看到的是"动画突然
    /// 永久失效"，而且再也恢复不了。所以带时间戳，超时即接管。
    since: AtomicU64,
}

/// 闸门的保质期。一次动画 440 ms，收尾两跳 IPC，1.5 s 已经是 3 倍余量。
const GATE_TTL_MS: u64 = 1500;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 拿防重入闸：`true` = 这一轮归我们接管。上一段卡的太久就夺过来。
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

fn release_gate(state: &GenieState) {
    state.since.store(0, Ordering::SeqCst);
    state.running.store(false, Ordering::SeqCst);
}

/// 内容该往哪条边吸：任务栏在哪边就往哪边。
///
/// 不去查"本应用的任务栏按钮"——那要遍历 `MSTaskSwWClass` 子窗口并匹配进程，
/// 换一个任务栏实现（Win11 的新托盘、第三方 dock）就全废。任务栏矩形只用来判
/// **方向**：自动隐藏时会退化成 0 高、某些 dock 干脆画在屏幕外，所以只比中心点。
fn edge(physical: screen::PhysRect) -> GenieEdge {
    let window_cx = physical.x as f64 + physical.width as f64 / 2.0;
    let window_cy = physical.y as f64 + physical.height as f64 / 2.0;
    let bar = screen::taskbar_rect();
    let Some(bar) = bar.filter(|bar| bar.width > 8 && bar.height > 8) else {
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

/// 起一段最小化动画：抓图 + 定方向。返回 `None` 表示"没接管，请直接最小化"。
pub fn begin(app: &AppHandle) -> Option<GenieMeta> {
    let state = app.try_state::<Arc<GenieState>>()?;
    if !take_gate(&state, "begin") {
        // 上一段还没收尾：不排队、不等待，这次直接走系统最小化。
        return None;
    }

    // 任何一条 `?` 提前返回都必须把闸放掉，否则动画一辈子都起不来。
    let Some(meta) = start(app, &state) else {
        release_gate(&state);
        return None;
    };
    Some(meta)
}

fn start(app: &AppHandle, state: &Arc<GenieState>) -> Option<GenieMeta> {
    let window = app.get_webview_window("main")?;
    let hwnd = window.hwnd().ok()?.0 as isize;
    // 窗口矩形用 Win32 的，不用 `inner_size()`：后者在窗口被最小化过之后会回
    // 一个荒谬的小尺寸（真机上是 144×19），方向判断会跟着错。
    let physical = screen::window_rect(hwnd)?;

    // 抓图的耗时与拆解由 `screen::capture` 自己打一行（窗口越大越慢，
    // 真机上"动画偶尔晚半拍"先看那行）。
    let Some(bitmap) = screen::capture(hwnd, physical) else {
        crate::blog!("[launcher] 最小化动画：抓图失败，走系统最小化");
        return None;
    };

    let meta = GenieMeta {
        width: bitmap.width,
        height: bitmap.height,
        edge: edge(physical),
    };
    *state.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending {
        meta,
        bytes: bitmap.rgba,
    });
    Some(meta)
}

/// 这一次动画的几何参数（方向 / 位图尺寸）。留给调试与 CDP 探针。
pub fn meta(app: &AppHandle) -> Option<GenieMeta> {
    let state = app.try_state::<Arc<GenieState>>()?;
    let pending = state.pending.lock().unwrap_or_else(|e| e.into_inner());
    pending.as_ref().map(|item| item.meta)
}

/// 位图本体：**取走**，不复制。
///
/// 15 MB 复制一遍是 5–10 ms 的白给；同一次动画也只该有一个人来取，取走之后
/// 再问就是空 —— 两条都能靠 `mem::take` 一起解决。
///
/// 实测两条通道的同速：IPC 3.66 MB / 71 ms、15 MB / 224 ms；自定义协议
/// `genie://frame` 15 MB / 237 ms。**换通道没用**，瓶颈在 WebView2 往渲染器
/// 递字节这一步（约 60 MB/s），所以这里就留在 IPC 上，少一层自定义协议。
pub fn frame(app: &AppHandle) -> Option<Vec<u8>> {
    let state = app.try_state::<Arc<GenieState>>()?;
    let mut pending = state.pending.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = pending.as_mut().map(|item| std::mem::take(&mut item.bytes));
    crate::blog!(
        "[launcher] 最小化动画：取位图 {} 字节",
        bytes.as_ref().map(|b| b.len()).unwrap_or(0)
    );
    bytes.filter(|data| !data.is_empty())
}

/// 收尾：真正最小化，然后释放位图。
///
/// **只 `minimize`，不 `hide`**：隐藏窗口会连任务栏按钮一起摘掉，玩家就再也
/// 点不回来了。代价是 DWM 会在这之后补一段自己的最小化动画，而前端此刻
/// 留着的覆盖层上正好是"缩到边沿的一小块窗口缩略图" —— 那一段被 DWM 顺势带走，
/// 看上去就是"被吸走、飞进任务栏"，而不是两段动作。
pub fn end(app: &AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("main") {
        crate::blog!("[launcher] 最小化动画：收尾 minimize");
        let _ = window.minimize();
    }
    if let Some(state) = app.try_state::<Arc<GenieState>>() {
        *state.pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
        release_gate(&state);
    }
    Ok(())
}

/// 放弃这次动画（前端播不下去 / 遮罩建不出来）：只清状态，不动窗口。
pub fn abandon(app: &AppHandle) {
    if let Some(state) = app.try_state::<Arc<GenieState>>() {
        crate::blog!("[launcher] 最小化动画：前端放弃，放闸");
        *state.pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
        release_gate(&state);
    }
}
