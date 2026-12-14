//! Tauri 适配层：只放命令面、DTO 与窗口/事件接线。
//!
//! 真正的实例、基座、内容包、存档动作在 `engine/`；这里不直接碰盘，也不认识具体游戏。

pub mod assets;
pub mod commands;
pub mod genie;
pub mod window;

use crate::engine;

/// 生产环境的发射器（`tauri::AppHandle` 是 `Send + Sync` 且可克隆）。
pub fn app_emitter(app: tauri::AppHandle) -> engine::EmitFn {
    use tauri::Emitter;
    std::sync::Arc::new(move |event: &str, payload: serde_json::Value| {
        if let Err(err) = app.emit(event, payload) {
            eprintln!("[launcher] 事件 {event} 发送失败：{err}");
        }
    })
}
