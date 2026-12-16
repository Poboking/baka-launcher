//! 来源与网盘命令面（`DESIGN.md` §20.6 / §21.2）。
//!
//! 形状纪律：
//! - 只接受白名单 provider / helperId；不接受路径、URL、Cookie 或登录数据；
//! - 助手包由命令内原生对话框选定并**同一命令内**校验安装，前端拿不到写盘路径；
//! - 所有阻塞动作（拉起伴随进程、验签解包）走 `block`，不占 IPC 线程。

use tauri::State;

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::source::{self, SourceStatusDto};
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

#[tauri::command]
pub async fn launcher_source_helper_install(
    state: HostState<'_>,
    helper_id: String,
) -> LauncherResult<Option<SourceStatusDto>> {
    if helper_id != source::MEGA_HELPER && helper_id != source::YUNX_HELPER {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "不认识的助手")
                .detail(format!("helperId={helper_id}")),
        );
    }
    let Some(picked) = rfd::AsyncFileDialog::new()
        .set_title("选择本地助手包")
        .add_filter("ZIP 压缩包", &["zip"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };
    let archive_path = picked.path().to_path_buf();
    let host = state.inner().clone();
    let status = block("launcher_source_helper_install", move || {
        source::install_helper(&host.layout, &archive_path)
    })
    .await?;
    Ok(Some(status))
}
