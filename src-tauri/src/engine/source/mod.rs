//! 来源引擎总入口：把清单 `sources[]` 收敛成暂存目录里的一个待校验文件。
//!
//! 两层：
//! - **Resolve**（直链 / 蓝奏 / YunX 登录网盘）：来源出直链 + 请求头，下载复用
//!   `engine/download.rs`（分段、断点、SHA-1、取消全部同一条路径）；
//! - **Materialize**（MEGA）：伴随进程直接把明文写进调用方给的暂存路径。
//!
//! 写落点只由调用方（安装任务）传入 `install/{taskId}/part-*.zip`，本模块不接受任意路径。

pub mod helpers;
pub mod lanzou;
pub mod mega;
pub mod sidecar;
pub mod yunx;

use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::source::{ResolvedLink, SourceAccess, SourceKind, SourceRef};
use crate::engine::paths::LauncherLayout;

pub use helpers::{HelperDownloadDto, HelperStatusDto};
pub use yunx::ProviderStatusDto;

/// 设置页网盘卡的数据源：登录型网盘状态 + 助手安装状态（含免登录的蓝奏）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStatusDto {
    pub providers: Vec<ProviderStatusDto>,
    pub helpers: Vec<HelperStatusDto>,
}

fn combined_status(providers: Vec<ProviderStatusDto>, layout: &LauncherLayout) -> SourceStatusDto {
    let mut all = Vec::with_capacity(providers.len() + 1);
    all.push(ProviderStatusDto {
        id: "lanzou".to_string(),
        status: "anon".to_string(),
    });
    all.extend(providers);
    SourceStatusDto {
        providers: all,
        helpers: helpers::statuses(layout),
    }
}

/// 读取当前状态（不联网；只有登录状态查询会短暂拉起伴随进程）。
pub fn status(layout: &LauncherLayout) -> LauncherResult<SourceStatusDto> {
    let providers = yunx::statuses(layout)?;
    Ok(combined_status(providers, layout))
}

/// 触发一个登录网盘的连接流程并返回最新状态。
pub fn connect(layout: &LauncherLayout, provider: &str) -> LauncherResult<SourceStatusDto> {
    if provider == "lanzou" {
        return status(layout);
    }
    let providers = yunx::connect(layout, provider)?;
    Ok(combined_status(providers, layout))
}

/// 安装一个本地签名助手包并返回最新状态（真机冒烟 / 离线兜底；界面走内置地址下载）。
#[allow(dead_code)]
pub fn install_helper(
    layout: &LauncherLayout,
    archive_path: &Path,
) -> LauncherResult<SourceStatusDto> {
    helpers::install_helper(layout, archive_path)?;
    status(layout)
}

/// 两个助手的下载状态快照（已安装的直接是 done）。
pub fn helper_download_states(layout: &LauncherLayout) -> Vec<HelperDownloadDto> {
    helpers::download_states(layout)
}

/// 确保两个官方助手就位：缺失/失败的后台线程下载安装，立即返回快照。
pub fn start_helper_downloads(
    layout: &LauncherLayout,
    emit: crate::engine::EmitFn,
) -> LauncherResult<Vec<HelperDownloadDto>> {
    helpers::start_downloads(layout, emit)
}

/// 把一个来源取到 `dest`（暂存文件）。
///
/// 对 Resolve 来源：解析 → `download_with_headers`（SHA-1 由下载器校验）。
/// 对 Materialize 来源：助手落盘 → 这里补 SHA-1 校验。
pub fn fetch_source(
    layout: &LauncherLayout,
    source: &SourceRef,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<()> {
    source.validate()?;
    match source.access() {
        SourceAccess::Resolve => {
            let link: ResolvedLink = match source.kind {
                SourceKind::Http => ResolvedLink {
                    url: source.url.clone(),
                    headers: Vec::new(),
                    expires_at_ms: None,
                },
                SourceKind::Netdisk if source.provider == "lanzou" => {
                    tauri::async_runtime::block_on(lanzou::resolve(source, cancel))?
                }
                SourceKind::Netdisk => yunx::resolve_direct(layout, source, cancel)?,
                SourceKind::Mega => {
                    return Err(
                        LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "来源链接无效")
                            .detail("mega 来源不能走直链模式"),
                    )
                }
            };
            if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(LauncherErrorDto::new(
                    ErrorCode::TaskCancelled,
                    "操作已取消",
                ));
            }
            let client = crate::engine::install::client()?;
            tauri::async_runtime::block_on(crate::engine::download::download_with_headers(
                &client,
                &link.url,
                &link.headers,
                dest,
                source.sha1.as_deref(),
                cancel,
                progress,
            ))?;
            Ok(())
        }
        SourceAccess::Materialize => {
            if source.kind != SourceKind::Mega {
                return Err(
                    LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "来源链接无效")
                        .detail(format!("kind={:?}", source.kind)),
                );
            }
            mega::materialize(layout, source, dest, cancel, progress)?;
            if let Some(expected) = source.sha1.as_deref() {
                let actual = crate::engine::download::sha1_file(dest)?;
                if !actual.eq_ignore_ascii_case(expected) {
                    let _ = std::fs::remove_file(dest);
                    return Err(
                        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包校验失败")
                            .detail(format!("SHA-1 不符（期望 {expected}，实际 {actual}）")),
                    );
                }
            }
            Ok(())
        }
    }
}
