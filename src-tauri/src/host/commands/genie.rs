//! 最小化动画的命令面。
//!
//! 前端只发这四条；**没有任何一条接受路径或窗口句柄**，全部由宿主自己取
//! （铁律：命令只认 ID / 不收任意目标）。

use super::*;
use crate::host::genie::{self, GenieMeta};

/// `launcher_genie_minimize`：请求用动画接管这次最小化。
///
/// 返回 `null` = 宿主没能接管（抓图失败 / 上一段还没收尾 / 平台不支持），
/// 前端据此改发一次普通最小化。动画失败绝不能变成"点了没反应"。
#[tauri::command]
pub async fn launcher_genie_minimize(app: tauri::AppHandle) -> LauncherResult<Option<GenieMeta>> {
    Ok(genie::begin(&app))
}

/// 本次动画的几何参数（方向 / 位图尺寸）。
#[tauri::command]
pub async fn launcher_genie_meta(app: tauri::AppHandle) -> LauncherResult<Option<GenieMeta>> {
    Ok(genie::meta(&app))
}

/// 位图本体：走二进制 IPC，一次 `ArrayBuffer`，不做 base64。
#[tauri::command]
pub async fn launcher_genie_frame(app: tauri::AppHandle) -> LauncherResult<tauri::ipc::Response> {
    match genie::frame(&app) {
        Some(bytes) => Ok(tauri::ipc::Response::new(bytes)),
        None => Err(internal("这一帧已经不在了").detail("genie frame 已被释放")),
    }
}

/// 动画结束：真正最小化 + 释放位图。覆盖层由前端在收到本次调用的回执后自己撤。
#[tauri::command]
pub async fn launcher_genie_end(app: tauri::AppHandle) -> LauncherResult<()> {
    genie::end(&app).map_err(|err| internal("收尾最小化动画失败").detail(err))
}

/// 放弃这次动画但不动窗口（前端渲染器建不出来时用）：由调用方补一次普通最小化。
#[tauri::command]
pub async fn launcher_genie_abandon(app: tauri::AppHandle) -> LauncherResult<()> {
    genie::abandon(&app);
    Ok(())
}
