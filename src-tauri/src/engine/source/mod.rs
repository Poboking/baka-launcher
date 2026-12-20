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

/// 确保官方助手就位：`only` 指定单个助手时只处理它，缺省处理全部；立即返回状态快照。
pub fn start_helper_downloads(
    layout: &LauncherLayout,
    emit: crate::engine::EmitFn,
    only: Option<&str>,
) -> LauncherResult<Vec<HelperDownloadDto>> {
    helpers::start_downloads(layout, emit, only)
}

/// 取消一个正在下载的助手，返回最新快照（终态 `cancelled`）。
pub fn cancel_helper_download(
    layout: &LauncherLayout,
    emit: crate::engine::EmitFn,
    id: &str,
) -> LauncherResult<Vec<HelperDownloadDto>> {
    helpers::cancel_download(layout, emit, id)
}

/* --------------------------- 助手门控（按来源能力） --------------------------- */

/// 这个来源是否依赖外部助手；直链与蓝奏云原生解析不需要任何助手。
///
/// 未知网盘 provider 返回 `NetdiskUnsupported`，调用方不得据此弹「安装助手」。
pub fn required_helper_for(source: &SourceRef) -> LauncherResult<Option<&'static str>> {
    source.validate()?;
    match source.kind {
        SourceKind::Http => Ok(None),
        SourceKind::Mega => Ok(Some(helpers::MEGA_HELPER)),
        SourceKind::Netdisk => {
            if source.provider == "lanzou" {
                return Ok(None);
            }
            if yunx::LOGIN_PROVIDERS.contains(&source.provider.as_str()) {
                return Ok(Some(helpers::YUNX_HELPER));
            }
            Err(
                LauncherErrorDto::new(ErrorCode::NetdiskUnsupported, "暂不支持这个网盘")
                    .detail(format!("provider={}", source.provider)),
            )
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HelperRequirementDto {
    pub id: String,
    pub required_version: String,
    pub installed_version: Option<String>,
    /// `ready` / `missing` / `outdated`
    pub state: String,
    pub ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HelperRequirementsDto {
    /// 该来源/条目是否需要助手（直链来源恒 false）。
    pub requires_helper: bool,
    /// 是否必须弹窗：需要助手且至少有一个未就绪（缺失/版本不符）。
    pub needs_install: bool,
    pub requirements: Vec<HelperRequirementDto>,
}

impl HelperRequirementsDto {
    fn none() -> Self {
        Self {
            requires_helper: false,
            needs_install: false,
            requirements: Vec::new(),
        }
    }
}

fn requirement_of(layout: &LauncherLayout, id: &str) -> HelperRequirementDto {
    let status = helpers::status_of(layout, id);
    HelperRequirementDto {
        id: id.to_string(),
        required_version: status.required_version.clone().unwrap_or_default(),
        installed_version: status.version.clone(),
        state: status.state.clone(),
        ready: status.available,
    }
}

fn requirements_for_ids<'a>(
    layout: &LauncherLayout,
    ids: impl IntoIterator<Item = &'a str>,
) -> HelperRequirementsDto {
    let mut unique = std::collections::BTreeSet::new();
    for id in ids {
        unique.insert(id.to_string());
    }
    let requirements: Vec<HelperRequirementDto> =
        unique.iter().map(|id| requirement_of(layout, id)).collect();
    let requires_helper = !requirements.is_empty();
    let needs_install = requirements.iter().any(|req| !req.ready);
    HelperRequirementsDto {
        requires_helper,
        needs_install,
        requirements,
    }
}

/// 候选来源组（同一 `into` 是替代顺序）：只要有一条不需要助手，整组不弹助手门；
/// 只有组内所有候选都依赖助手时，才把这些助手列为需要。
#[allow(dead_code)]
pub fn helper_requirements_for_sources(
    layout: &LauncherLayout,
    sources: &[SourceRef],
) -> LauncherResult<HelperRequirementsDto> {
    helper_requirements_for_sources_with_mode(layout, sources, false)
}

/// `include_fallback_candidates = true` 用于「免助手候选已经失败、任务回退到需助手候选」的
/// 运行期门控：预检阶段会被免助手候选短路（不能弹窗），但真正回退点需要把该装哪些助手问清。
pub fn helper_requirements_for_sources_with_mode(
    layout: &LauncherLayout,
    sources: &[SourceRef],
    include_fallback_candidates: bool,
) -> LauncherResult<HelperRequirementsDto> {
    if sources.is_empty() {
        return Ok(HelperRequirementsDto::none());
    }
    let mut required = Vec::<&'static str>::new();
    let mut direct_capable = false;
    let mut first_error: Option<LauncherErrorDto> = None;
    for source in sources {
        match required_helper_for(source) {
            Ok(None) => {
                if !include_fallback_candidates {
                    direct_capable = true;
                }
            }
            Ok(Some(id)) => required.push(id),
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
    }
    if direct_capable {
        return Ok(HelperRequirementsDto::none());
    }
    if required.is_empty() {
        if let Some(err) = first_error {
            return Err(err);
        }
        return Ok(HelperRequirementsDto::none());
    }
    Ok(requirements_for_ids(layout, required))
}

/// 在线安装条目的助手门控：按 `into` 分组，逐组判断是否存在免助手候选
/// （直链兜底的 `parts` / `downloadUrl` 也算候选）。直链条目恒返回空需求。
#[allow(dead_code)]
pub fn helper_requirements_for_entry(
    layout: &LauncherLayout,
    entry: &crate::engine::catalog::CatalogEntryDto,
) -> LauncherResult<HelperRequirementsDto> {
    helper_requirements_for_entry_with_mode(layout, entry, false)
}

/// `include_fallback_candidates = true`：免助手候选已失败后的运行期门控，按组收集需助手候选。
pub fn helper_requirements_for_entry_with_mode(
    layout: &LauncherLayout,
    entry: &crate::engine::catalog::CatalogEntryDto,
    include_fallback_candidates: bool,
) -> LauncherResult<HelperRequirementsDto> {
    use crate::core::source::{SourceKind, SourceRef, SOURCE_SCHEMA_VERSION};
    if entry.sources.is_empty() {
        return Ok(HelperRequirementsDto::none());
    }
    let direct = |url: String, sha1: Option<String>, into: Option<String>| SourceRef {
        schema_version: SOURCE_SCHEMA_VERSION,
        id: "fallback".to_string(),
        kind: SourceKind::Http,
        provider: "http".to_string(),
        url,
        passcode: None,
        file_id: None,
        sha1,
        into,
        label: None,
        size: None,
    };
    let mut groups: Vec<(Option<String>, Vec<SourceRef>)> = Vec::new();
    let mut push = |into: Option<String>, source: SourceRef| {
        if let Some((_, list)) = groups.iter_mut().find(|(key, _)| key == &into) {
            list.push(source);
        } else {
            groups.push((into, vec![source]));
        }
    };
    for source in &entry.sources {
        push(source.into.clone(), source.clone());
    }
    if !entry.parts.is_empty() {
        for part in &entry.parts {
            push(
                part.into.clone(),
                direct(part.url.clone(), part.sha1.clone(), part.into.clone()),
            );
        }
    } else if let Some(url) = entry.download_url.clone() {
        push(None, direct(url, entry.sha1.clone(), None));
    }
    let mut required = Vec::<&'static str>::new();
    for (_, candidates) in &groups {
        let group = helper_requirements_for_sources_with_mode(
            layout,
            candidates,
            include_fallback_candidates,
        )?;
        for req in group.requirements {
            // 重新从静态表取 id 的生命周期：只收集已知助手。
            if req.id == helpers::MEGA_HELPER {
                required.push(helpers::MEGA_HELPER);
            } else if req.id == helpers::YUNX_HELPER {
                required.push(helpers::YUNX_HELPER);
            }
        }
    }
    Ok(requirements_for_ids(layout, required))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelperRequirementRequest {
    #[serde(default)]
    pub entry_id: Option<String>,
    #[serde(default)]
    pub resource_id: Option<String>,
    #[serde(default)]
    pub link_indices: Option<Vec<usize>>,
    /// 预检为 false（有免助手候选即不弹窗）；运行期回退到网盘候选时为 true。
    #[serde(default)]
    pub include_fallback_candidates: bool,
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

#[cfg(test)]
mod helper_gate_tests {
    use super::*;
    use crate::core::source::SOURCE_SCHEMA_VERSION;
    use crate::engine::paths::LauncherLayout;

    fn source(kind: SourceKind, provider: &str, url: &str) -> SourceRef {
        SourceRef {
            schema_version: SOURCE_SCHEMA_VERSION,
            id: "t".to_string(),
            kind,
            provider: provider.to_string(),
            url: url.to_string(),
            passcode: None,
            file_id: None,
            sha1: None,
            into: None,
            label: None,
            size: None,
        }
    }

    fn temp_layout(tag: &str) -> LauncherLayout {
        let dir = std::env::temp_dir().join(format!("baka-gate-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();
        layout
    }

    // 风险：直链来源被错误地要求网盘助手；或需要网盘助手时门控漏报，点击安装直接失败/误弹窗。
    #[test]
    fn helper_gate_follows_source_capability_not_helper_presence() {
        let layout = temp_layout("capability");
        let http = source(SourceKind::Http, "http", "https://example.com/game.zip");
        let baidu = source(SourceKind::Netdisk, "baidu", "https://pan.baidu.com/s/1abc");
        let lanzou = source(
            SourceKind::Netdisk,
            "lanzou",
            "https://example.lanzou.com/abc",
        );
        let mega = source(SourceKind::Mega, "mega", "https://mega.nz/file/abc");

        // 本机缺 yunx 时，直链/蓝奏云都必须不弹助手门。
        assert_eq!(required_helper_for(&http).unwrap(), None);
        assert_eq!(required_helper_for(&lanzou).unwrap(), None);
        let direct = helper_requirements_for_sources(&layout, &[http.clone()]).unwrap();
        assert!(!direct.requires_helper && !direct.needs_install && direct.requirements.is_empty());

        // 百度网盘需要 yunx，缺助手时必须报 needs_install。
        let baidu_req = helper_requirements_for_sources(&layout, &[baidu.clone()]).unwrap();
        assert!(baidu_req.requires_helper && baidu_req.needs_install);
        assert_eq!(baidu_req.requirements[0].id, helpers::YUNX_HELPER);
        assert_eq!(baidu_req.requirements[0].state, "missing");

        // 只要选中的候选里有一条免助手的（蓝奏云/直链替代），整组按直链走，不弹窗。
        let mixed = helper_requirements_for_sources(&layout, &[baidu, lanzou]).unwrap();
        assert!(!mixed.requires_helper && !mixed.needs_install);

        // MEGA 助手是内置的，应判 ready，不弹窗。
        let mega_req = helper_requirements_for_sources(&layout, &[mega]).unwrap();
        assert!(mega_req.requires_helper);
        assert!(!mega_req.needs_install, "内置助手应已就绪：{mega_req:?}");
        assert_eq!(mega_req.requirements[0].state, "ready");

        // 未知网盘不能伪装成「需要助手」，必须给出不支持错误。
        let unknown = source(SourceKind::Netdisk, "139yun", "https://yun.139.com/x");
        assert_eq!(
            required_helper_for(&unknown).unwrap_err().code,
            "LAUNCHER_NETDISK_UNSUPPORTED"
        );
        let _ = std::fs::remove_dir_all(layout.root().parent().unwrap());
    }

    // 风险：条目同时带直链兜底却被要求先装助手，违背「直链不得弹助手门」。
    #[test]
    fn entry_gate_skips_helper_prompt_when_direct_fallback_exists() {
        let layout = temp_layout("entry");
        let entry: crate::engine::catalog::CatalogEntryDto =
            serde_json::from_value(serde_json::json!({
                "id": "sample",
                "name": "sample",
                "description": "",
                "sources": [{
                    "schemaVersion": 1,
                    "id": "s1",
                    "kind": "netdisk",
                    "provider": "baidu",
                    "url": "https://pan.baidu.com/s/1abc"
                }],
                "downloadUrl": "https://example.com/game.zip"
            }))
            .unwrap();
        let req = helper_requirements_for_entry(&layout, &entry).unwrap();
        assert!(!req.requires_helper && !req.needs_install && req.requirements.is_empty());

        // 免助手候选真失败、任务回退到网盘候选时：运行期门控必须能问到 yunx，并据此续跑。
        let fallback = helper_requirements_for_entry_with_mode(&layout, &entry, true).unwrap();
        assert!(fallback.requires_helper && fallback.needs_install);
        assert_eq!(fallback.requirements[0].id, helpers::YUNX_HELPER);

        // 纯直链条目即使走回退模式也不能冒出任何助手需求。
        let pure_direct: crate::engine::catalog::CatalogEntryDto =
            serde_json::from_value(serde_json::json!({
                "id": "manual",
                "name": "manual",
                "description": "",
                "downloadUrl": "https://example.com/game.zip"
            }))
            .unwrap();
        let direct_fallback =
            helper_requirements_for_entry_with_mode(&layout, &pure_direct, true).unwrap();
        assert!(!direct_fallback.requires_helper && !direct_fallback.needs_install);

        let only_netdisk: crate::engine::catalog::CatalogEntryDto =
            serde_json::from_value(serde_json::json!({
                "id": "sample",
                "name": "sample",
                "description": "",
                "sources": [{
                    "schemaVersion": 1,
                    "id": "s1",
                    "kind": "netdisk",
                    "provider": "baidu",
                    "url": "https://pan.baidu.com/s/1abc"
                }]
            }))
            .unwrap();
        let req = helper_requirements_for_entry(&layout, &only_netdisk).unwrap();
        assert!(req.needs_install && req.requirements.iter().any(|r| r.id == "yunx"));
        let _ = std::fs::remove_dir_all(layout.root().parent().unwrap());
    }
}
