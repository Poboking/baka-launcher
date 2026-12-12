//! 最小化动画的命令面：预抓、播放、放弃。
//!
//! 三条都**不接受任何参数**（路径、句柄、坐标一个都不收）：位图、覆盖层、
//! 落点全由宿主自己算，前端只负责说"按下了"和"点了"。

use super::*;
use crate::host::genie::{self, GenieMeta, GenieOutcome};

/// `launcher_genie_arm`：按下最小化按钮时先抓一张，藏在按下→松开之间。
///
/// 返回 `null` = 没接管（全屏态 / 上一段还没收尾 / 抓图失败）。前端此时什么都不用做，
/// 点下去之后那条命令会自己再抓一次。
#[tauri::command]
pub async fn launcher_genie_arm(app: tauri::AppHandle) -> LauncherResult<Option<GenieMeta>> {
    Ok(genie::arm(&app))
}

/// `launcher_genie_minimize`：播一段动画，播到 94% 由宿主自己把窗口最小化。
///
/// 返回值分三种（见 [`GenieOutcome`]）：`played` 动画在播、`handled` 宿主已经
/// 最小化了（全屏态）、`skipped` 没接管。只有 `skipped` 前端才补一次普通最小化 ——
/// 补多了会让窗口"最小化两次"，补少了就是"点了没反应"。
#[tauri::command]
pub async fn launcher_genie_minimize(app: tauri::AppHandle) -> LauncherResult<GenieOutcome> {
    Ok(genie::play(&app))
}

/// `launcher_genie_abandon`：放掉预抓的位图与闸（按下之后又把鼠标拖走时用）。
/// 不动窗口 —— 窗口要不要最小化是调用方的事。
#[tauri::command]
pub async fn launcher_genie_abandon(app: tauri::AppHandle) -> LauncherResult<()> {
    genie::abandon(&app);
    Ok(())
}
