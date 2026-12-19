//! 口上 / 补丁资源的下载安装任务（`DESIGN.md` §22 的下载面）。
//!
//! 目录只存网盘分享链接；这里把选中的链接收敛成 `SourceRef`（网盘 Resolve / MEGA
//! Materialize 走 `engine::source`），下载到暂存后把散装的 ERB/CSV 归档合成为一份
//! 标准内容包，复用 `content::plan` + `content::apply` 完成校验、事务与提交。

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::source::{SourceKind, SourceRef, SOURCE_SCHEMA_VERSION};
use crate::engine::content::{self, ManifestFileDto, PackManifestDto, ResolutionDto};
use crate::engine::koujou::{self, KoujouCatalogData, KoujouLinkDto, KoujouResourceDto};
use crate::engine::paths::LauncherLayout;
use crate::engine::store::StoredInstance;
use crate::engine::tasks::{
    self, cancelled, cleanup_install_staging, finish_install_error, report_bounded_progress,
    store_task, TaskDto, TaskProgressDto, TaskSlot,
};
use crate::engine::{iso_now, sched, LauncherHost};

const MAX_LINK_INDICES: usize = 8;
const PACK_VERSION: &str = "1";
const PACK_LOAD_ORDER: i64 = 100;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KoujouInstallIntentDto {
    pub resource_id: String,
    pub link_indices: Vec<usize>,
    pub label: String,
}

/* --------------------------- 目录 / 链接映射 --------------------------- */

pub fn catalog_for_install(layout: &LauncherLayout) -> LauncherResult<KoujouCatalogData> {
    if let Some(cached) = koujou::cached_catalog(layout) {
        return Ok(cached);
    }
    koujou::bundled_catalog()
}

fn valid_resource_id(raw: &str) -> bool {
    let Some((category, digits)) = raw.split_once(':') else {
        return false;
    };
    matches!(category, "kojo" | "patch")
        && (1..=20).contains(&digits.len())
        && digits.bytes().all(|b| b.is_ascii_digit())
}

pub fn find_resource<'a>(
    catalog: &'a KoujouCatalogData,
    resource_id: &str,
) -> LauncherResult<&'a KoujouResourceDto> {
    if !valid_resource_id(resource_id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "口上资源标识无效")
                .detail(format!("resourceId={resource_id}")),
        );
    }
    catalog
        .resources
        .iter()
        .find(|resource| resource.id == resource_id)
        .ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "目录中没有这个口上资源")
                .detail(format!("resourceId={resource_id}"))
        })
}

fn passcode_from_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    parsed.query_pairs().find_map(|(key, value)| {
        let key = key.to_ascii_lowercase();
        if matches!(key.as_str(), "pwd" | "passcode" | "password") {
            let value = value.trim().to_string();
            (!value.is_empty()).then_some(value)
        } else {
            None
        }
    })
}

/// 把目录里的网盘链接映射成宿主认识的来源；未知网盘给出稳定 `NetdiskUnsupported`。
pub fn source_for_link(
    resource_id: &str,
    link_index: usize,
    link: &KoujouLinkDto,
) -> LauncherResult<SourceRef> {
    let kind_raw = link.kind.trim().to_ascii_lowercase();
    let provider_raw = link.provider.trim().to_ascii_lowercase();
    let provider_has = |needle: &str| provider_raw.contains(needle);
    let (kind, provider) = match kind_raw.as_str() {
        "baidu" | "baidu_pan" => (SourceKind::Netdisk, "baidu"),
        "quark" | "quark_pan" => (SourceKind::Netdisk, "quark"),
        "uc" | "uc_pan" => (SourceKind::Netdisk, "uc"),
        "pan123" | "123pan" | "123pan_pan" => (SourceKind::Netdisk, "pan123"),
        "aliyun" | "aliyundrive" | "ali_pan" => (SourceKind::Netdisk, "aliyun"),
        "lanzou" | "lanzou_pan" => (SourceKind::Netdisk, "lanzou"),
        "mega" => (SourceKind::Mega, "mega"),
        "http" | "direct" => (SourceKind::Http, "http"),
        "" => {
            if provider_has("百度") {
                (SourceKind::Netdisk, "baidu")
            } else if provider_has("夸克") {
                (SourceKind::Netdisk, "quark")
            } else if provider_has("uc") {
                (SourceKind::Netdisk, "uc")
            } else if provider_raw.contains("123") {
                (SourceKind::Netdisk, "pan123")
            } else if provider_has("阿里") {
                (SourceKind::Netdisk, "aliyun")
            } else if provider_has("蓝奏") {
                (SourceKind::Netdisk, "lanzou")
            } else if provider_has("mega") {
                (SourceKind::Mega, "mega")
            } else if provider_has("直链") || provider_has("http") || provider_has("direct") {
                (SourceKind::Http, "http")
            } else {
                return Err(LauncherErrorDto::new(
                    ErrorCode::NetdiskUnsupported,
                    "暂不支持这个网盘",
                )
                .detail(format!(
                    "resourceId={resource_id} link={link_index} kind={} provider={}",
                    link.kind, link.provider
                )));
            }
        }
        _ => {
            return Err(
                LauncherErrorDto::new(ErrorCode::NetdiskUnsupported, "暂不支持这个网盘").detail(
                    format!(
                        "resourceId={resource_id} link={link_index} kind={} provider={}",
                        link.kind, link.provider
                    ),
                ),
            );
        }
    };
    let passcode = link
        .codes
        .iter()
        .map(|code| code.trim())
        .find(|code| !code.is_empty())
        .map(str::to_string)
        .or_else(|| passcode_from_url(&link.url));
    let file_id = link
        .file_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let source = SourceRef {
        schema_version: SOURCE_SCHEMA_VERSION,
        id: format!("link{link_index}"),
        kind,
        provider: provider.to_string(),
        url: link.url.trim().to_string(),
        passcode,
        file_id,
        sha1: None,
        into: None,
        label: None,
        size: None,
    };
    source.validate()?;
    Ok(source)
}

/// 校验并规范化选中的链接序号：非空、有界、去重且保持选择顺序。
pub fn normalize_link_indices(
    resource: &KoujouResourceDto,
    indices: &[usize],
) -> LauncherResult<Vec<usize>> {
    if indices.is_empty() {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "请选择要下载的链接")
                .detail("linkIndices 为空"),
        );
    }
    if indices.len() > MAX_LINK_INDICES {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "一次选择的链接过多")
                .detail(format!("count={} max={MAX_LINK_INDICES}", indices.len())),
        );
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(indices.len());
    for index in indices {
        if *index >= resource.links.len() {
            return Err(
                LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "所选链接不存在")
                    .detail(format!("resourceId={} linkIndex={index}", resource.id)),
            );
        }
        if seen.insert(*index) {
            out.push(*index);
        }
    }
    Ok(out)
}

/// 给助手门控用：按选择顺序返回对应的源（未知网盘会返回 `NetdiskUnsupported`）。
pub fn sources_for_selection(
    resource: &KoujouResourceDto,
    indices: &[usize],
) -> LauncherResult<Vec<SourceRef>> {
    let normalized = normalize_link_indices(resource, indices)?;
    normalized
        .iter()
        .map(|index| source_for_link(&resource.id, *index, &resource.links[*index]))
        .collect()
}

/// 一个资源对应的稳定内容包 id（单段名，重装同一资源会覆盖自己的旧文件）。
pub fn pack_id_for(resource_id: &str) -> String {
    format!("koujou-{}", resource_id.replace(':', "-"))
}

/* --------------------------- 合成标准内容包 --------------------------- */

#[derive(Debug, Clone)]
struct RootSpec {
    id: String,
    relative_path: String,
    accepts: Option<Vec<String>>,
    merge_mode: Option<String>,
}

fn instance_roots(instance: &StoredInstance) -> Vec<RootSpec> {
    instance
        .content_roots
        .iter()
        .filter_map(|value| {
            let id = value.get("id")?.as_str()?.trim().to_string();
            if id.is_empty() {
                return None;
            }
            let relative_path = value
                .get("relativePath")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let accepts = value.get("accepts").and_then(Value::as_array).map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            });
            let merge_mode = value
                .get("mergeMode")
                .and_then(Value::as_str)
                .map(str::to_string);
            Some(RootSpec {
                id,
                relative_path,
                accepts,
                merge_mode,
            })
        })
        .collect()
}

fn root_matches_segment(root: &RootSpec, segment: &str) -> bool {
    (!root.relative_path.is_empty() && root.relative_path.eq_ignore_ascii_case(segment))
        || root.id.eq_ignore_ascii_case(segment)
}

fn root_by_name<'a>(roots: &'a [RootSpec], name: &str) -> Option<&'a RootSpec> {
    roots.iter().find(|root| {
        root.relative_path.eq_ignore_ascii_case(name) || root.id.eq_ignore_ascii_case(name)
    })
}

fn collect_files(dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf)>) -> LauncherResult<()> {
    let entries = std::fs::read_dir(dir)
        .map_err(|err| crate::core::error::io_failure("读取解包目录", dir, &err))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let file_type = entry
            .file_type()
            .map_err(|err| crate::core::error::io_failure("读取解包条目", &path, &err))?;
        if file_type.is_dir() {
            collect_files(&path, &rel, out)?;
        } else if file_type.is_file() {
            out.push((rel, path));
        }
    }
    Ok(())
}

fn is_junk_entry(path: &str) -> bool {
    let mut segments = path.split('/');
    let first = segments.next().unwrap_or("");
    if first.eq_ignore_ascii_case("__MACOSX") {
        return true;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name.to_ascii_lowercase().as_str(),
        ".ds_store" | "thumbs.db" | "desktop.ini"
    )
}

#[derive(Debug, Clone)]
struct MappedFile {
    root_id: String,
    relative: String,
    source_path: PathBuf,
    size: u64,
}

fn map_archive_files(
    instance: &StoredInstance,
    unpacked: &Path,
) -> LauncherResult<(Vec<MappedFile>, usize)> {
    let roots = instance_roots(instance);
    if roots.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ContentConflict,
            "该实例没有声明可安装的内容目录",
        ));
    }
    let mut files = Vec::new();
    collect_files(unpacked, "", &mut files)?;
    files.retain(|(rel, _)| !is_junk_entry(rel));
    if files.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "安装包为空",
        ));
    }

    let first_segments: BTreeSet<String> = files
        .iter()
        .filter_map(|(rel, _)| rel.split_once('/').map(|(first, _)| first.to_string()))
        .collect();
    let all_nested = files.iter().all(|(rel, _)| rel.contains('/'));
    let strip_prefix = if all_nested && first_segments.len() == 1 {
        let only = first_segments.iter().next().cloned().unwrap_or_default();
        if root_by_name(&roots, &only).is_none() && !only.is_empty() {
            Some(format!("{only}/"))
        } else {
            None
        }
    } else {
        None
    };

    let manifest_kind = resource_kind(instance);
    let mut mapped = Vec::new();
    let mut seen = BTreeSet::new();
    let mut skipped = 0usize;
    for (rel, path) in files {
        let rel = strip_prefix
            .as_deref()
            .and_then(|prefix| rel.strip_prefix(prefix))
            .unwrap_or(&rel)
            .to_string();
        if rel.is_empty() {
            skipped += 1;
            continue;
        }
        let (root_id, inner) = if let Some((first, rest)) = rel.split_once('/') {
            if let Some(root) = roots.iter().find(|root| root_matches_segment(root, first)) {
                if rest.is_empty() {
                    skipped += 1;
                    continue;
                }
                (root.id.clone(), rest.to_string())
            } else {
                match map_by_extension(&roots, &rel, &manifest_kind) {
                    Some((root, inner)) => (root.id.clone(), inner),
                    None => {
                        skipped += 1;
                        continue;
                    }
                }
            }
        } else {
            match map_by_extension(&roots, &rel, &manifest_kind) {
                Some((root, inner)) => (root.id.clone(), inner),
                None => {
                    skipped += 1;
                    continue;
                }
            }
        };
        let normalized = crate::engine::paths::normalize_relative(&inner).map_err(|err| {
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包内路径非法")
                .detail(err.detail.unwrap_or_else(|| format!("{root_id}/{inner}")))
        })?;
        let dedupe = format!("{}/{}", root_id.to_lowercase(), normalized.to_lowercase());
        if !seen.insert(dedupe) {
            return Err(
                LauncherErrorDto::new(ErrorCode::ContentConflict, "安装包内存在同名文件")
                    .detail(format!("{root_id}/{normalized}")),
            );
        }
        let size = std::fs::metadata(&path)
            .map_err(|err| crate::core::error::io_failure("读取安装包文件信息", &path, &err))?
            .len();
        mapped.push(MappedFile {
            root_id,
            relative: normalized,
            source_path: path,
            size,
        });
    }
    if mapped.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "安装包里没有可安装到该实例的文件",
        ));
    }
    Ok((mapped, skipped))
}

fn resource_kind(_instance: &StoredInstance) -> String {
    "mod".to_string()
}

fn map_by_extension(
    roots: &[RootSpec],
    relative: &str,
    manifest_kind: &str,
) -> Option<(RootSpec, String)> {
    let lower = relative.to_ascii_lowercase();
    if lower.ends_with(".erb")
        || lower.ends_with(".erh")
        || lower.ends_with(".emu")
        || lower.ends_with(".er")
    {
        return root_by_name(roots, "ERB")
            .or_else(|| {
                roots.iter().find(|root| {
                    root.accepts
                        .as_ref()
                        .is_some_and(|items| items.iter().any(|item| item == manifest_kind))
                })
            })
            .map(|root| (root.clone(), relative.to_string()));
    }
    if lower.ends_with(".csv") || lower.ends_with(".tsv") {
        return root_by_name(roots, "CSV")
            .or_else(|| {
                roots
                    .iter()
                    .find(|root| root.merge_mode.as_deref() == Some("csv-rows"))
            })
            .map(|root| (root.clone(), relative.to_string()));
    }
    None
}

#[derive(Debug, Clone)]
pub struct BuildSummary {
    pub pack_id: String,
    pub files: usize,
    pub bytes: u64,
    pub skipped: usize,
}

fn build_content_pack(
    instance: &StoredInstance,
    resource: &KoujouResourceDto,
    unpacked: &Path,
    pack_zip: &Path,
    cancel: &AtomicBool,
) -> LauncherResult<BuildSummary> {
    let (mapped, skipped) = map_archive_files(instance, unpacked)?;
    let pack_id = pack_id_for(&resource.id);
    if !crate::engine::paths::valid_component(&pack_id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "口上资源标识无效")
                .detail(format!("packId={pack_id}")),
        );
    }
    let manifest_kind = if resource.category == "patch" {
        "patch".to_string()
    } else {
        resource_kind(instance)
    };
    let mut manifest_files = Vec::with_capacity(mapped.len());
    let mut total_bytes = 0u64;
    for file in &mapped {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        let digest = crate::engine::trust::sha256_file(&file.source_path)?;
        manifest_files.push(ManifestFileDto {
            root_id: file.root_id.clone(),
            path: file.relative.clone(),
            sha256: digest.sha256,
            size: file.size,
        });
        total_bytes = total_bytes.saturating_add(file.size);
    }
    let manifest = PackManifestDto {
        schema_version: 1,
        id: pack_id.clone(),
        name: resource.name.clone(),
        version: PACK_VERSION.to_string(),
        kind: manifest_kind,
        game_id: instance.game_id.clone(),
        files: manifest_files,
        load_order: PACK_LOAD_ORDER,
        requires: None,
        conflicts: None,
        author: (!resource.author.trim().is_empty()).then(|| resource.author.clone()),
        license: None,
        homepage: None,
        description: (!resource.summary.trim().is_empty()).then(|| resource.summary.clone()),
        capabilities: None,
        game_version: None,
        api_version: None,
        save_impact: None,
        entrypoints: None,
        extra: BTreeMap::new(),
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|err| {
        crate::core::error::internal("生成内容包清单失败").detail(err.to_string())
    })?;
    let file = std::fs::File::create(pack_zip)
        .map_err(|err| crate::core::error::io_failure("创建安装包", pack_zip, &err))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("pack.json", options).map_err(|err| {
        crate::core::error::internal("写入安装包清单失败").detail(err.to_string())
    })?;
    zip.write_all(&manifest_bytes).map_err(|err| {
        crate::core::error::internal("写入安装包清单失败").detail(err.to_string())
    })?;
    for file in &mapped {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        let entry_name = format!("{}/{}", file.root_id, file.relative);
        zip.start_file(entry_name.as_str(), options)
            .map_err(|err| {
                crate::core::error::internal("写入安装包失败").detail(err.to_string())
            })?;
        let mut source = std::fs::File::open(&file.source_path).map_err(|err| {
            crate::core::error::io_failure("读取解包文件", &file.source_path, &err)
        })?;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = source.read(&mut buffer).map_err(|err| {
                crate::core::error::io_failure("读取解包文件", &file.source_path, &err)
            })?;
            if read == 0 {
                break;
            }
            zip.write_all(&buffer[..read]).map_err(|err| {
                crate::core::error::internal("写入安装包失败").detail(err.to_string())
            })?;
        }
    }
    zip.finish()
        .map_err(|err| crate::core::error::internal("完成安装包失败").detail(err.to_string()))?;
    Ok(BuildSummary {
        pack_id,
        files: mapped.len(),
        bytes: total_bytes,
        skipped,
    })
}

/* ------------------------------ 任务执行 ------------------------------ */

fn clear_part_files(staging: &Path) {
    let Ok(entries) = std::fs::read_dir(staging) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("part-0.") {
            let path = entry.path();
            if path.is_dir() {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

fn combine_failures(failures: &[(String, LauncherErrorDto)]) -> LauncherErrorDto {
    if failures.is_empty() {
        return crate::core::error::internal("所选链接没有可用来源");
    }
    let helper_blocked = |err: &LauncherErrorDto| {
        matches!(
            err.code.as_str(),
            "LAUNCHER_SOURCE_HELPER_UNAVAILABLE"
                | "LAUNCHER_SOURCE_HELPER_VERSION"
                | "LAUNCHER_NETDISK_SIDECAR_UNAVAILABLE"
                | "LAUNCHER_NETDISK_SIDECAR_VERSION"
        )
    };
    let all_gone = failures
        .iter()
        .all(|(_, err)| err.code == ErrorCode::SourceGone.as_str());
    let chosen = if all_gone {
        &failures[0].1
    } else if let Some(helper_err) = failures.iter().map(|(_, err)| err).find(|err| helper_blocked(err))
    {
        // 免助手链接先失败、回退到网盘链接又缺助手时，错误面必须让前端看见「该装助手」。
        helper_err
    } else {
        failures
            .iter()
            .map(|(_, err)| err)
            .find(|err| err.code != ErrorCode::SourceGone.as_str())
            .unwrap_or(&failures[0].1)
    };
    let mut detail = String::new();
    for (label, err) in failures {
        detail.push_str(&format!(
            "{label}: {} {}\n",
            err.code,
            err.detail.as_deref().unwrap_or(&err.message)
        ));
    }
    let mut out = chosen.clone();
    out.detail = Some(detail.trim_end().to_string());
    out
}

/// 入队瞬间固化的链接快照：排队期间目录缓存刷新/重排也不能把任务指向另一条链接。
#[derive(Debug, Clone)]
struct SelectedLink {
    index: usize,
    provider: String,
    source: SourceRef,
}

#[allow(clippy::too_many_arguments)]
fn execute_koujou_install(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    resource: &KoujouResourceDto,
    selected: &[SelectedLink],
    staging: &Path,
    cancel: &AtomicBool,
    dto: &mut TaskDto,
    progress_state: &mut (TaskDto, std::time::Instant),
) -> LauncherResult<Value> {
    let instance = crate::engine::store::load_instance(&host.layout, instance_id)?;
    if !koujou::instance_supports_koujou(&instance.game_id) {
        return Err(LauncherErrorDto::new(
            ErrorCode::NetdiskUnsupported,
            "该实例不支持安装口上资源",
        )
        .detail(format!("gameId={}", instance.game_id)));
    }
    if selected.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::SourceLinkInvalid,
            "请选择要下载的链接",
        ));
    }
    let resource_id = resource.id.as_str();

    std::fs::create_dir_all(staging)
        .map_err(|err| crate::core::error::io_failure("创建安装暂存目录", staging, &err))?;
    let archive = staging.join("part-0.zip");
    if archive.exists() {
        let _ = std::fs::remove_file(&archive);
    }

    // 多个链接是替代顺序：按勾选顺序依次尝试，直到有一条成功。
    let mut failures: Vec<(String, LauncherErrorDto)> = Vec::new();
    let mut chosen_link: Option<usize> = None;
    let mut chosen_passcode: Option<String> = None;
    for item in selected {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        let progress_task = Arc::new(std::sync::Mutex::new(progress_state.0.clone()));
        let progress_last = std::sync::Mutex::new(std::time::Instant::now());
        let progress_host = host.clone();
        let progress = |done: u64, total: u64| {
            report_bounded_progress(
                &progress_host,
                &progress_task,
                &progress_last,
                done,
                total,
                "koujouDownloading",
                "正在下载口上资源",
            );
        };
        match crate::engine::source::fetch_source(
            &host.layout,
            &item.source,
            &archive,
            cancel,
            &progress,
        ) {
            Ok(()) => {
                chosen_link = Some(item.index);
                chosen_passcode = item.source.passcode.clone();
                break;
            }
            Err(err) => {
                if cancel.load(Ordering::SeqCst) {
                    return Err(cancelled());
                }
                clear_part_files(staging);
                if archive.exists() {
                    let _ = std::fs::remove_file(&archive);
                }
                failures.push((
                    format!("link{}({})", item.index, item.provider),
                    err,
                ));
            }
        }
    }
    let Some(chosen_link) = chosen_link else {
        return Err(combine_failures(&failures));
    };
    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total: 0,
        unit: "files".to_string(),
        message: "正在检查安装包".to_string(),
        message_key: "koujouVerifying".to_string(),
    });
    store_task(host, dto.clone());
    progress_state.0 = dto.clone();
    progress_state.1 = std::time::Instant::now();

    let unpacked = staging.join("unpacked");
    let _ = std::fs::remove_dir_all(&unpacked);
    let first_try =
        crate::engine::install::extract_into_with_password(&archive, &unpacked, None, Some(cancel));
    if let Err(mut err) = first_try {
        if err.code == ErrorCode::TaskCancelled.as_str() {
            return Err(err);
        }
        // 新版目录单独标注解压密码；旧包/未标注时再把分享提取码兼作压缩包密码试一次。
        let explicit = resource
            .unpack_password
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let fallback = chosen_passcode
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty() && Some(*value) != explicit);
        let mut unlocked = false;
        for password in [explicit, fallback].into_iter().flatten() {
            let _ = std::fs::remove_dir_all(&unpacked);
            match crate::engine::install::extract_into_with_password(
                &archive,
                &unpacked,
                Some(password),
                Some(cancel),
            ) {
                Ok(()) => {
                    unlocked = true;
                    break;
                }
                Err(retry_err) => {
                    if retry_err.code == ErrorCode::TaskCancelled.as_str() {
                        return Err(retry_err);
                    }
                    err = retry_err;
                }
            }
        }
        if !unlocked {
            return Err(err);
        }
    }
    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }

    let pack_zip = staging.join("pack.zip");
    if pack_zip.exists() {
        let _ = std::fs::remove_file(&pack_zip);
    }
    let summary = build_content_pack(&instance, resource, &unpacked, &pack_zip, cancel)?;
    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total: summary.bytes,
        unit: "bytes".to_string(),
        message: "正在安装口上资源".to_string(),
        message_key: "koujouApplying".to_string(),
    });
    store_task(host, dto.clone());
    progress_state.0 = dto.clone();

    let pack_path = pack_zip.to_string_lossy().to_string();
    let plan = content::plan(host, instance_id, &pack_path, None)?;
    let cleanup_plan_staging = || {
        if let Ok(dir) = host.layout.staging_plan_dir(instance_id, &plan.plan_id) {
            let _ = std::fs::remove_dir_all(dir);
        }
    };
    if !plan.missing_requirements.is_empty() {
        cleanup_plan_staging();
        let _ = std::fs::remove_dir_all(staging.join("unpacked"));
        return Err(LauncherErrorDto::new(
            ErrorCode::PluginDependency,
            "口上资源缺少必要的前置内容",
        )
        .detail(plan.missing_requirements.join("；")));
    }
    if cancel.load(Ordering::SeqCst) {
        cleanup_plan_staging();
        return Err(cancelled());
    }
    let resolutions: Vec<ResolutionDto> = plan
        .conflicts
        .iter()
        .map(|conflict| ResolutionDto {
            root_id: conflict.root_id.clone(),
            path: conflict.path.clone(),
            action: if conflict.existing_pack_id.is_some() {
                "replace".to_string()
            } else {
                "overwrite".to_string()
            },
        })
        .collect();
    let applied = match content::apply(
        host,
        &plan.plan_id,
        (!resolutions.is_empty()).then_some(resolutions),
    ) {
        Ok(task) => task,
        Err(err) => {
            // 应用在进入执行体前就失败（如实例上已有内容变更）时，计划暂存还没人清。
            cleanup_plan_staging();
            return Err(err);
        }
    };
    if applied.state != "succeeded" {
        // 失败/取消的内容任务自己未必清计划暂存，这里兜底，避免 staging_plan 泄漏。
        cleanup_plan_staging();
        let err = applied.error.unwrap_or_else(|| {
            crate::core::error::internal("口上资源安装未完成")
                .detail(format!("task={}", applied.id))
        });
        return Err(err);
    }
    Ok(json!({
        "instanceId": instance_id,
        "resourceId": resource_id,
        "packId": summary.pack_id,
        "linkIndex": chosen_link,
        "files": summary.files,
        "bytes": summary.bytes,
        "skipped": summary.skipped,
        "contentTaskId": applied.id,
    }))
}

fn run_koujou_install(
    host: Arc<LauncherHost>,
    task_id: String,
    instance_id: String,
    resource: KoujouResourceDto,
    selected: Vec<SelectedLink>,
    cancel: Arc<AtomicBool>,
) {
    let _lease = crate::engine::lease::shared(&host.layout);
    let mut dto = {
        let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
        match tasks.get(&task_id) {
            Some(slot) => slot.dto.clone(),
            None => return,
        }
    };
    if dto.state == "cancelled" {
        return;
    }
    if cancel.load(Ordering::SeqCst) {
        // 排队期间已被取消但任务态还没落盘：补终态，不能把 queued 留成僵尸任务。
        finish_install_error(&host, dto, cancelled(), &cancel, None);
        return;
    }
    dto.state = "running".to_string();
    dto.started_at = Some(iso_now());
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total: 0,
        unit: "bytes".to_string(),
        message: "正在下载口上资源".to_string(),
        message_key: "koujouDownloading".to_string(),
    });
    store_task(&host, dto.clone());

    let staging_id = pack_id_for(&resource.id);
    let staging = match host.layout.install_task_dir(&staging_id) {
        Ok(path) => path,
        Err(err) => {
            finish_install_error(&host, dto, err, &cancel, None);
            return;
        }
    };
    let mut progress_state = (dto.clone(), std::time::Instant::now());
    let result = execute_koujou_install(
        &host,
        &instance_id,
        &resource,
        &selected,
        &staging,
        &cancel,
        &mut dto,
        &mut progress_state,
    );
    match result {
        Ok(value) => {
            cleanup_install_staging(&host, Some(&staging));
            dto.state = "succeeded".to_string();
            dto.ended_at = Some(iso_now());
            dto.progress = Some(TaskProgressDto {
                done: 0,
                total: 0,
                unit: "files".to_string(),
                message: "口上资源已安装".to_string(),
                message_key: "koujouDone".to_string(),
            });
            dto.result = Some(value);
            store_task(&host, dto);
        }
        Err(err) => finish_install_error(&host, dto, err, &cancel, Some(&staging)),
    }
}

/// 登记并调度一条口上资源下载安装任务；参数在入队前校验，错误立即可见。
pub fn enqueue_koujou_install(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    resource_id: &str,
    link_indices: &[usize],
) -> LauncherResult<TaskDto> {
    let instance = crate::engine::store::load_instance(&host.layout, instance_id)?;
    if !koujou::instance_supports_koujou(&instance.game_id) {
        return Err(LauncherErrorDto::new(
            ErrorCode::NetdiskUnsupported,
            "该实例不支持安装口上资源",
        )
        .detail(format!("gameId={}", instance.game_id)));
    }
    let catalog = catalog_for_install(&host.layout)?;
    let resource = find_resource(&catalog, resource_id)?;
    let indices = normalize_link_indices(resource, link_indices)?;
    // 立即把每条所选链接映射一次：未知网盘在这里就报稳定错，不落一条必失败的任务；
    // 同时固化链接快照，排队/执行期间目录刷新不能把任务换成另一批链接。
    let sources = sources_for_selection(resource, &indices)?;
    let selected: Vec<SelectedLink> = indices
        .iter()
        .copied()
        .zip(sources.into_iter())
        .map(|(index, source)| SelectedLink {
            index,
            provider: resource
                .links
                .get(index)
                .map(|link| link.provider.clone())
                .unwrap_or_default(),
            source,
        })
        .collect();

    let intent = KoujouInstallIntentDto {
        resource_id: resource_id.to_string(),
        link_indices: indices.clone(),
        label: resource.name.clone(),
    };
    let task = TaskDto {
        id: tasks::new_task_id(host),
        kind: "koujou-install".to_string(),
        instance_id: Some(instance_id.to_string()),
        state: "queued".to_string(),
        progress: None,
        created_at: iso_now(),
        started_at: None,
        ended_at: None,
        error: None,
        result: None,
        cancellable: true,
        intent: None,
        koujou_intent: Some(intent),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut table = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
        // 同实例同资源的重复点击/并发入口合并到已在途的那条任务，不叠两个 staging、两次提交。
        if let Some(slot) = table.values().find(|slot| {
            slot.dto.kind == "koujou-install"
                && slot.dto.instance_id.as_deref() == Some(instance_id)
                && slot
                    .dto
                    .koujou_intent
                    .as_ref()
                    .is_some_and(|intent| intent.resource_id == resource_id)
                && matches!(slot.dto.state.as_str(), "queued" | "running" | "cancelling")
        }) {
            return Ok(slot.dto.clone());
        }
        table.insert(
            task.id.clone(),
            TaskSlot {
                dto: task.clone(),
                cancel: cancel.clone(),
                last_emit: std::time::Instant::now(),
            },
        );
    }
    tasks::emit_task(host, &task);

    let host_worker = host.clone();
    let task_id = task.id.clone();
    let instance_worker = instance_id.to_string();
    let resource_worker = resource.clone();
    match sched::submit(
        sched::Lane::Install,
        sched::Priority::UserVisible,
        move || {
            run_koujou_install(
                host_worker,
                task_id,
                instance_worker,
                resource_worker,
                selected,
                cancel,
            )
        },
    ) {
        Ok(()) => Ok(task),
        Err(err) => Ok(tasks::fail(host, task, err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_resource() -> KoujouResourceDto {
        KoujouResourceDto {
            id: "kojo:123456".to_string(),
            name: "测试口上".to_string(),
            character: "魔理沙".to_string(),
            category: "kojo".to_string(),
            author: "作者".to_string(),
            platform: "百度贴吧".to_string(),
            source_url: String::new(),
            summary: String::new(),
            legacy_note: String::new(),
            characters: Vec::new(),
            tags: Vec::new(),
            status: String::new(),
            version: String::new(),
            updated_at: String::new(),
            game_type: String::new(),
            game_version: String::new(),
            unpack_password: None,
            links: vec![
                KoujouLinkDto {
                    provider: "百度网盘".to_string(),
                    kind: "baidu_pan".to_string(),
                    url: "https://pan.baidu.com/s/1abc?pwd=0010".to_string(),
                    codes: vec!["0010".to_string()],
                    floor: None,
                    link_id: None,
                    file_id: None,
                },
                KoujouLinkDto {
                    provider: "蓝奏云".to_string(),
                    kind: "lanzou".to_string(),
                    url: "https://example.lanzou.com/abc".to_string(),
                    codes: vec!["7710".to_string()],
                    floor: None,
                    link_id: None,
                    file_id: None,
                },
                KoujouLinkDto {
                    provider: "139云盘".to_string(),
                    kind: "139yun".to_string(),
                    url: "https://yun.139.com/shareweb/abc".to_string(),
                    codes: vec![],
                    floor: None,
                    link_id: None,
                    file_id: None,
                },
                KoujouLinkDto {
                    provider: "外部链接".to_string(),
                    kind: "other_repo".to_string(),
                    url: "https://example.com/repo".to_string(),
                    codes: vec![],
                    floor: None,
                    link_id: None,
                    file_id: None,
                },
            ],
        }
    }

    // 风险：网盘链接映射漏掉 provider/kind 或把提取码丢了，下载必失败且无法区分是链接问题还是助手问题。
    #[test]
    fn link_mapping_builds_source_ref_and_rejects_unknown_provider() {
        let resource = sample_resource();
        let baidu = source_for_link(&resource.id, 0, &resource.links[0]).unwrap();
        assert_eq!(baidu.kind, SourceKind::Netdisk);
        assert_eq!(baidu.provider, "baidu");
        assert_eq!(baidu.passcode.as_deref(), Some("0010"));

        let lanzou = source_for_link(&resource.id, 1, &resource.links[1]).unwrap();
        assert_eq!(lanzou.provider, "lanzou");
        assert_eq!(lanzou.passcode.as_deref(), Some("7710"));
        assert_eq!(
            crate::engine::source::required_helper_for(&lanzou).unwrap(),
            None
        );
        assert_eq!(
            crate::engine::source::required_helper_for(&baidu).unwrap(),
            Some("yunx")
        );

        for index in [2usize, 3] {
            let err = source_for_link(&resource.id, index, &resource.links[index]).unwrap_err();
            assert_eq!(err.code, "LAUNCHER_NETDISK_UNSUPPORTED");
        }

        // 多文件分享的 fileId 必须从目录一路带到 SourceRef；旧字段 file_id 也要兼容。
        let with_file: KoujouLinkDto = serde_json::from_value(json!({
            "provider": "百度网盘",
            "kind": "baidu_pan",
            "url": "https://pan.baidu.com/s/1share",
            "fileId": "1234567890"
        }))
        .unwrap();
        let mapped = source_for_link(&resource.id, 0, &with_file).unwrap();
        assert_eq!(mapped.file_id.as_deref(), Some("1234567890"));
        let legacy_file: KoujouLinkDto = serde_json::from_value(json!({
            "provider": "百度网盘",
            "kind": "baidu_pan",
            "url": "https://pan.baidu.com/s/1share",
            "file_id": "legacy-id"
        }))
        .unwrap();
        assert_eq!(
            source_for_link(&resource.id, 0, &legacy_file)
                .unwrap()
                .file_id
                .as_deref(),
            Some("legacy-id")
        );
        // 旧目录没写 kind、provider 写“直链”时也要按免助手 HTTP 处理，不能误判成未知网盘。
        let kindless_direct: KoujouLinkDto = serde_json::from_value(json!({
            "provider": "直链",
            "kind": "",
            "url": "https://example.com/patch.zip"
        }))
        .unwrap();
        let mapped_direct = source_for_link(&resource.id, 0, &kindless_direct).unwrap();
        assert_eq!(mapped_direct.kind, SourceKind::Http);
        assert_eq!(
            crate::engine::source::required_helper_for(&mapped_direct).unwrap(),
            None
        );
    }

    // 风险：选择序号越界/重复/为空时把错链接交给下载器，或在同一任务里重复尝试同一条。
    #[test]
    fn link_index_normalization_rejects_bad_selection_and_keeps_order() {
        let resource = sample_resource();
        assert!(normalize_link_indices(&resource, &[]).is_err());
        assert!(normalize_link_indices(&resource, &[1, 1, 0]).unwrap() == vec![1, 0]);
        assert!(normalize_link_indices(&resource, &[9]).is_err());
        assert!(normalize_link_indices(&resource, &vec![0; MAX_LINK_INDICES + 1]).is_err());
    }

    // 风险：把散装口上包映射进内容根时丢文件、把 README 当 ERB、或解掉真正的 ERB 根目录。
    #[test]
    fn loose_archive_maps_into_content_roots_and_strips_wrapper_folder() {
        let dir = std::env::temp_dir().join(format!("baka-kojo-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let unpacked = dir.join("unpacked");
        std::fs::create_dir_all(unpacked.join("我的口上/ERB")).unwrap();
        std::fs::create_dir_all(unpacked.join("我的口上/CSV")).unwrap();
        std::fs::write(unpacked.join("我的口上/ERB/kojo.ERB"), b"@KOJOU").unwrap();
        std::fs::write(unpacked.join("我的口上/CSV/chara.csv"), "a,b\n").unwrap();
        std::fs::write(unpacked.join("我的口上/README.txt"), "readme").unwrap();

        let instance = StoredInstance {
            schema_version: crate::engine::store::INSTANCE_SCHEMA_VERSION,
            id: "inst".to_string(),
            name: "inst".to_string(),
            adapter_id: "eratw".to_string(),
            game_id: "eratw".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            source_root: None,
            isolation: "overlay".to_string(),
            state: "ready".to_string(),
            base_id: None,
            overlay_mode: "hardlink".to_string(),
            save_policy: "legacy".to_string(),
            executable: Default::default(),
            runtime: None,
            content: Default::default(),
            locale: None,
            encoding: None,
            save_roots: Vec::new(),
            content_roots: vec![
                json!({"id":"erb","relativePath":"ERB"}),
                json!({"id":"csv","relativePath":"CSV","mergeMode":"csv-rows"}),
            ],
            executable_trust: None,
            launch_count: 0,
            last_launched_at: None,
            last_exit: None,
            notes: None,
            tags: None,
        };
        let (mapped, skipped) = map_archive_files(&instance, &unpacked).unwrap();
        assert_eq!(skipped, 1);
        let keys: Vec<String> = mapped
            .iter()
            .map(|file| format!("{}/{}", file.root_id, file.relative))
            .collect();
        assert!(keys.contains(&"erb/kojo.ERB".to_string()), "{keys:?}");
        assert!(keys.contains(&"csv/chara.csv".to_string()), "{keys:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：合成包清单的哈希/大小/路径与 zip 载荷不一致，content::plan 必拒，玩家只会看到“校验失败”。
    #[test]
    fn synthetic_pack_manifest_matches_zip_payload() {
        let dir = std::env::temp_dir().join(format!("baka-kojo-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let unpacked = dir.join("unpacked");
        std::fs::create_dir_all(unpacked.join("ERB")).unwrap();
        std::fs::write(unpacked.join("ERB/k.ERB"), b"@KOJOU\n").unwrap();
        let instance = StoredInstance {
            schema_version: crate::engine::store::INSTANCE_SCHEMA_VERSION,
            id: "inst".to_string(),
            name: "inst".to_string(),
            adapter_id: "eratw".to_string(),
            game_id: "eratw".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            source_root: None,
            isolation: "overlay".to_string(),
            state: "ready".to_string(),
            base_id: None,
            overlay_mode: "hardlink".to_string(),
            save_policy: "legacy".to_string(),
            executable: Default::default(),
            runtime: None,
            content: Default::default(),
            locale: None,
            encoding: None,
            save_roots: Vec::new(),
            content_roots: vec![json!({"id":"erb","relativePath":"ERB"})],
            executable_trust: None,
            launch_count: 0,
            last_launched_at: None,
            last_exit: None,
            notes: None,
            tags: None,
        };
        let resource = sample_resource();
        let pack_zip = dir.join("pack.zip");
        let cancel = AtomicBool::new(false);
        let summary =
            build_content_pack(&instance, &resource, &unpacked, &pack_zip, &cancel).unwrap();
        assert_eq!(summary.pack_id, "koujou-kojo-123456");
        assert_eq!(summary.files, 1);
        assert_eq!(summary.skipped, 0);

        let file = std::fs::File::open(&pack_zip).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut manifest_text = String::new();
        {
            use std::io::Read as _;
            zip.by_name("pack.json")
                .unwrap()
                .read_to_string(&mut manifest_text)
                .unwrap();
        }
        let manifest: Value = serde_json::from_str(&manifest_text).unwrap();
        assert_eq!(manifest["id"], "koujou-kojo-123456");
        assert_eq!(manifest["gameId"], "eratw");
        assert_eq!(manifest["kind"], "mod");
        let files = manifest["files"].as_array().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["rootId"], "erb");
        assert_eq!(files[0]["path"], "k.ERB");
        assert_eq!(files[0]["size"], 7);
        assert_eq!(
            files[0]["sha256"].as_str().unwrap(),
            crate::engine::trust::sha256_bytes(b"@KOJOU\n")
        );
        let mut payload = Vec::new();
        {
            use std::io::Read as _;
            zip.by_name("erb/k.ERB")
                .unwrap()
                .read_to_end(&mut payload)
                .unwrap();
        }
        assert_eq!(payload, b"@KOJOU\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
