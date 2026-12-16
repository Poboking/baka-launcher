//! 来源与网盘命令面（`DESIGN.md` §20.6 / §21.2）。
//!
//! 形状纪律：
//! - 只接受白名单 provider / helperId；不接受路径、URL、Cookie 或登录数据；
//! - 助手包地址内置在引擎固定表里，玩家不选文件、不选目录：用到时才下载，后台跑；
//! - 所有阻塞动作（拉起伴随进程、验签解包）走 `block`，不占 IPC 线程。

use tauri::State;

use crate::core::error::LauncherResult;
use crate::engine::source::{self, HelperDownloadDto, SourceStatusDto};
use crate::engine::LauncherHost;

use super::block;

type HostState<'a> = State<'a, std::sync::Arc<LauncherHost>>;

#[tauri::command]
pub async fn launcher_source_status(state: HostState<'_>) -> LauncherResult<SourceStatusDto> {
    let host = state.inner().clone();
    block("launcher_source_status", move || {
        source::status(&host.layout)
    })
    .await
}

#[tauri::command]
pub async fn launcher_source_connect(
    state: HostState<'_>,
    provider: String,
) -> LauncherResult<SourceStatusDto> {
    let host = state.inner().clone();
    block("launcher_source_connect", move || {
        source::connect(&host.layout, &provider)
    })
    .await
}

/// 两个来源助手的当前下载状态（纯本地读，不触网）。
#[tauri::command]
pub async fn launcher_source_helpers_state(
    state: HostState<'_>,
) -> LauncherResult<Vec<HelperDownloadDto>> {
    let host = state.inner().clone();
    Ok(source::helper_download_states(&host.layout))
}

/// 确保两个官方助手就位：缺失/失败的在后台线程下载安装，立即返回快照。
///
/// 不阻塞 IPC，也不需要对话框配合；进度走 `baka:helper-download` 事件。
#[tauri::command]
pub async fn launcher_source_helpers_download(
    state: HostState<'_>,
) -> LauncherResult<Vec<HelperDownloadDto>> {
    let host = state.inner().clone();
    let emit = host.emit_handle();
    source::start_helper_downloads(&host.layout, emit)
}