//! 平台命令：只回答"本机能不能"，不回答"这台机器是什么系统"。
//!
//! UI 拿这一条决定哪些入口该出现（在文件夹里显示、选数据盘、原生对话框），
//! 而不是去猜 `navigator.platform` 或写 `if (isWindows)`。新增平台只改
//! `platform::caps`，命令面不动。

use super::*;
use crate::platform::caps::PlatformCaps;

/// `launcher_platform_caps`：宿主能力位。
///
/// 无参数、无副作用、可缓存：前端在窗口聚焦时取一次就够，不做轮询。
#[tauri::command]
pub async fn launcher_platform_caps() -> LauncherResult<PlatformCaps> {
    Ok(crate::platform::caps::current())
}
