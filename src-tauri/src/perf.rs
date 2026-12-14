//! 启动分段埋点（`BAKA_PERF=1` 门控）。
//!
//! 口径：`run()` 第一行是进程内单调钟零点（`rust_entry`），各段用 `Instant` 记相对
//! 毫秒，经既有 `blog!`（stderr）输出，`tools/perf-startup.mjs` 从每次启动的 run.log
//! 采集。前端首帧标记复用 `launcher_window_ready` 命令附带的 `perf` 字段，不新建 IPC
//! 命令、不新建 UI 面。
//!
//! 成本：默认关闭时 `enabled()` 只做一次 `OnceLock` 初始化与原子读，`mark` 无分配、
//! 无格式化；开启时每次标记一次 QPC + 一行 stderr，整轮启动约十条，量级几十微秒。
//! 不扫盘、不联网、不建清单。

use std::sync::OnceLock;
use std::time::Instant;

static ENABLED: OnceLock<bool> = OnceLock::new();
static ANCHOR: OnceLock<Instant> = OnceLock::new();

/// 前端随 `launcher_window_ready` 附带的一批分段点（时间相对渲染器 timeOrigin）。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontendPerfPayload {
    /// `performance.timeOrigin`（Unix 毫秒），用于与 Rust 单调钟做绝对对齐。
    pub time_origin: f64,
    pub marks: Vec<FrontendPerfMark>,
}

#[derive(Debug, serde::Deserialize)]
pub struct FrontendPerfMark {
    pub name: String,
    pub t: f64,
}

/// 门控：`BAKA_PERF` 未设置或为 `0` 时关闭；其余值（含 `1`）开启。
pub(crate) fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        let on = std::env::var_os("BAKA_PERF")
            .map(|value| value != "0")
            .unwrap_or(false);
        if on {
            let _ = ANCHOR.set(Instant::now());
            let unix_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            crate::blog!("[perf] anchor unix_ms={unix_ms}");
        }
        on
    })
}

/// 记一个 Rust 启动分段点；关闭时直接返回（一次原子读，无分配）。
#[inline]
pub(crate) fn mark(name: &'static str) {
    if !enabled() {
        return;
    }
    let Some(anchor) = ANCHOR.get() else {
        return;
    };
    let t_ms = anchor.elapsed().as_secs_f64() * 1000.0;
    crate::blog!("[perf] rust {name} t_ms={t_ms:.3}");
}

/// 输出前端首帧分段；关闭时连字段都不读（命令层在调用前已判断）。
pub(crate) fn log_frontend(payload: &FrontendPerfPayload) {
    if !enabled() {
        return;
    }
    crate::blog!("[perf] fe time_origin_unix_ms={:.0}", payload.time_origin);
    for mark in &payload.marks {
        crate::blog!("[perf] fe {} t_ms={:.3}", mark.name, mark.t);
    }
}
