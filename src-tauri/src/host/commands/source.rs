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

/// 确保官方助手就位：`helperId` 指定单个助手时只处理它，缺省处理全部；缺失/失败的在后台线程下载安装。
///
/// 不阻塞 IPC，也不需要对话框配合；进度走 `baka:helper-download` 事件。
#[tauri::command]
pub async fn launcher_source_helpers_download(
    state: HostState<'_>,
    helper_id: Option<String>,
) -> LauncherResult<Vec<HelperDownloadDto>> {
    let host = state.inner().clone();
    let emit = host.emit_handle();
    source::start_helper_downloads(&host.layout, emit, helper_id.as_deref())
}

/// 取消正在下载的助手；`helperId` 仍是白名单，只接受 mega/yunx。
#[tauri::command]
pub async fn launcher_source_helpers_cancel(
    state: HostState<'_>,
    helper_id: String,
) -> LauncherResult<Vec<HelperDownloadDto>> {
    let host = state.inner().clone();
    let emit = host.emit_handle();
    source::cancel_helper_download(&host.layout, emit, &helper_id)
}

/// 安装前的助手门控：只按来源能力判断是否需要助手（直链恒不弹），并给出待下载/待更新清单。
///
/// 只接受 `entryId` 或口上 `resourceId + linkIndices`，不接收任意 URL。
#[tauri::command]
pub async fn launcher_source_helper_requirements(
    state: HostState<'_>,
    request: source::HelperRequirementRequest,
) -> LauncherResult<source::HelperRequirementsDto> {
    let host = state.inner().clone();
    if let Some(entry_id) = request.entry_id.clone() {
        crate::engine::catalog::ensure_root(&host.layout)?;
        let page = crate::engine::catalog::page(&host.layout, false).await?;
        let entry = crate::engine::catalog::entry_of(&page, &entry_id)?;
        let layout = host.layout.clone();
        let include_fallback = request.include_fallback_candidates;
        return block("launcher_source_helper_requirements", move || {
            source::helper_requirements_for_entry_with_mode(&layout, &entry, include_fallback)
        })
        .await;
    }
    if let Some(resource_id) = request.resource_id.clone() {
        let link_indices = request.link_indices.clone();
        let include_fallback = request.include_fallback_candidates;
        let layout = host.layout.clone();
        return block("launcher_source_helper_requirements", move || {
            let catalog = crate::engine::koujou_install::catalog_for_install(&layout)?;
            let resource = crate::engine::koujou_install::find_resource(&catalog, &resource_id)?;
            let indices = match link_indices {
                Some(list) => {
                    crate::engine::koujou_install::normalize_link_indices(resource, &list)?
                }
                None => (0..resource.links.len()).collect(),
            };
            if indices.is_empty() {
                return Ok(source::HelperRequirementsDto {
                    requires_helper: false,
                    needs_install: false,
                    requirements: Vec::new(),
                });
            }
            let mut first_error = None;
            let mut sources = Vec::new();
            for index in &indices {
                match crate::engine::koujou_install::source_for_link(
                    &resource.id,
                    *index,
                    &resource.links[*index],
                ) {
                    Ok(mapped) => sources.push(mapped),
                    Err(err) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }
            if sources.is_empty() {
                if let Some(err) = first_error {
                    return Err(err);
                }
                return Ok(source::HelperRequirementsDto {
                    requires_helper: false,
                    needs_install: false,
                    requirements: Vec::new(),
                });
            }
            source::helper_requirements_for_sources_with_mode(&layout, &sources, include_fallback)
        })
        .await;
    }
    Err(crate::core::error::LauncherErrorDto::new(
        crate::core::error::ErrorCode::SourceLinkInvalid,
        "缺少安装来源",
    ))
}
