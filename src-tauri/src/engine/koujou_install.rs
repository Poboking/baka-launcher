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
/// 单文件载荷的读取上限：口上脚本与表补丁按 KB 计，超过这个体积的一定是别的东西。
const MAX_SINGLE_PAYLOAD_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KoujouInstallIntentDto {
    pub resource_id: String,
    pub link_indices: Vec<usize>,
    pub label: String,
    /// 手动安装模式：只下载并解压到实例手动安装目录，不改动游戏文件。
    #[serde(default)]
    pub manual: bool,
}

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
        "xunlei" | "xunlei_pan" | "xl" => (SourceKind::Netdisk, "xunlei"),
        "c139" | "139" | "139pan" | "139yun" | "m139" => (SourceKind::Netdisk, "c139"),
        "pan115" | "115" | "115pan" | "115_pan" | "115cloud" => (SourceKind::Netdisk, "pan115"),
        "guangya" | "guangyapan" | "guangya_pan" => (SourceKind::Netdisk, "guangya"),
        "ilanzou" | "ilanzou_pan" | "lanzouy" | "lanzou_y" => (SourceKind::Netdisk, "ilanzou"),
        "lanzou" | "lanzou_pan" | "lanzouyun" => (SourceKind::Netdisk, "lanzou"),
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
            } else if provider_has("139") || provider_has("和彩云") || provider_has("移动云盘")
            {
                (SourceKind::Netdisk, "c139")
            } else if provider_has("115") {
                (SourceKind::Netdisk, "pan115")
            } else if provider_has("迅雷") {
                (SourceKind::Netdisk, "xunlei")
            } else if provider_has("光鸭") {
                (SourceKind::Netdisk, "guangya")
            } else if provider_has("蓝奏") && provider_has("优享") {
                (SourceKind::Netdisk, "ilanzou")
            } else if provider_has("蓝奏") {
                (SourceKind::Netdisk, "lanzou")
            } else if provider_has("mega") {
                (SourceKind::Mega, "mega")
            } else if provider_has("直链") || provider_has("http") || provider_has("direct") {
                (SourceKind::Http, "http")
            } else if crate::engine::source::lanzou::is_lanzou_url(&link.url) {
                (SourceKind::Netdisk, "lanzou")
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
            if crate::engine::source::lanzou::is_lanzou_url(&link.url) {
                (SourceKind::Netdisk, "lanzou")
            } else {
                return Err(
                    LauncherErrorDto::new(ErrorCode::NetdiskUnsupported, "暂不支持这个网盘")
                        .detail(format!(
                            "resourceId={resource_id} link={link_index} kind={} provider={}",
                            link.kind, link.provider
                        )),
                );
            }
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
    map_legacy_file_list(&roots, files)
}

fn map_legacy_file_list(
    roots: &[RootSpec],
    files: Vec<(String, PathBuf)>,
) -> LauncherResult<(Vec<MappedFile>, usize)> {
    let first_segments: BTreeSet<String> = files
        .iter()
        .filter_map(|(rel, _)| rel.split_once('/').map(|(first, _)| first.to_string()))
        .collect();
    let all_nested = files.iter().all(|(rel, _)| rel.contains('/'));
    let strip_prefix = if all_nested && first_segments.len() == 1 {
        let only = first_segments.iter().next().cloned().unwrap_or_default();
        if root_by_name(roots, &only).is_none() && !only.is_empty() {
            Some(format!("{only}/"))
        } else {
            None
        }
    } else {
        None
    };

    let manifest_kind = "mod";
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
                match map_by_extension(roots, &rel, manifest_kind) {
                    Some((root, inner)) => (root.id.clone(), inner),
                    None => {
                        skipped += 1;
                        continue;
                    }
                }
            }
        } else {
            match map_by_extension(roots, &rel, manifest_kind) {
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
    match single_payload_kind(relative)? {
        SinglePayloadKind::Script => root_by_name(roots, "ERB")
            .or_else(|| {
                roots.iter().find(|root| {
                    root.accepts
                        .as_ref()
                        .is_some_and(|items| items.iter().any(|item| item == manifest_kind))
                })
            })
            .map(|root| (root.clone(), relative.to_string())),
        SinglePayloadKind::Table => root_by_name(roots, "CSV")
            .or_else(|| {
                roots
                    .iter()
                    .find(|root| root.merge_mode.as_deref() == Some("csv-rows"))
            })
            .map(|root| (root.clone(), relative.to_string())),
    }
}

#[derive(Debug, Clone)]
pub struct BuildSummary {
    pub pack_id: String,
    pub files: usize,
    pub bytes: u64,
    pub skipped: usize,
}

struct LayoutBuildCtx<'a> {
    layout: &'a LauncherLayout,
}

fn resource_characters(resource: &KoujouResourceDto) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        for part in raw.split(|c: char| matches!(c, ',' | '，' | '、' | '/' | ';' | '；' | '|'))
        {
            let name = part.trim();
            if !name.is_empty() && !out.iter().any(|existing| existing == name) {
                out.push(name.to_string());
            }
        }
    };
    push(&resource.character);
    for character in &resource.characters {
        push(character);
    }
    out
}

#[cfg(test)]
fn build_content_pack(
    instance: &StoredInstance,
    resource: &KoujouResourceDto,
    unpacked: &Path,
    pack_zip: &Path,
    cancel: &AtomicBool,
) -> LauncherResult<BuildSummary> {
    build_content_pack_inner(instance, resource, unpacked, pack_zip, cancel, None)
}

fn build_content_pack_inner(
    instance: &StoredInstance,
    resource: &KoujouResourceDto,
    unpacked: &Path,
    pack_zip: &Path,
    cancel: &AtomicBool,
    ctx: Option<&LayoutBuildCtx<'_>>,
) -> LauncherResult<BuildSummary> {
    let pack_id = pack_id_for(&resource.id);
    if !crate::engine::paths::valid_component(&pack_id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "口上资源标识无效")
                .detail(format!("packId={pack_id}")),
        );
    }
    let (mapped, skipped) = match ctx {
        Some(ctx) if resource.category != "patch" => {
            map_archive_files_with_layout(instance, resource, unpacked, ctx, &pack_id, cancel)?
        }
        _ => map_archive_files(instance, unpacked)?,
    };
    let manifest_kind = if resource.category == "patch" {
        "patch".to_string()
    } else {
        resource_kind(instance)
    };
    write_pack_from_mapped(
        &pack_id,
        resource,
        instance,
        mapped,
        skipped,
        &manifest_kind,
        pack_zip,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_pack_from_mapped(
    pack_id: &str,
    resource: &KoujouResourceDto,
    instance: &StoredInstance,
    mapped: Vec<MappedFile>,
    skipped: usize,
    manifest_kind: &str,
    pack_zip: &Path,
    cancel: &AtomicBool,
) -> LauncherResult<BuildSummary> {
    let pack_id = pack_id.to_string();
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
        kind: manifest_kind.to_string(),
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

fn map_archive_files_with_layout(
    instance: &StoredInstance,
    resource: &KoujouResourceDto,
    unpacked: &Path,
    ctx: &LayoutBuildCtx<'_>,
    pack_id: &str,
    cancel: &AtomicBool,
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
    let Some(erb_root) = root_by_name(&roots, "ERB")
        .or_else(|| {
            roots.iter().find(|root| {
                root.accepts
                    .as_ref()
                    .is_some_and(|items| items.iter().any(|item| item == "mod"))
            })
        })
        .cloned()
    else {
        return map_legacy_file_list(&roots, files);
    };
    let existing_erb_root = match instance.isolation.as_str() {
        "copy" => ctx
            .layout
            .game_dir(&instance.id)?
            .join(&erb_root.relative_path),
        _ => ctx
            .layout
            .overlay_dir(&instance.id)?
            .join(&erb_root.relative_path),
    };
    let characters = resource_characters(resource);
    let request = crate::engine::koujou_layout::LayoutRequest {
        resource_name: &resource.name,
        resource_author: &resource.author,
        characters: &characters,
        existing_erb_root: &existing_erb_root,
    };
    let Some(plan) = crate::engine::koujou_layout::plan_layout(&files, &request, unpacked)? else {
        return map_legacy_file_list(&roots, files);
    };

    let mut mapped: Vec<MappedFile> = Vec::with_capacity(plan.files.len());
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for planned in &plan.files {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        let normalized =
            crate::engine::paths::normalize_relative(&planned.target_rel).map_err(|err| {
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包内路径非法")
                    .detail(err.detail.unwrap_or_else(|| planned.target_rel.clone()))
            })?;
        let dedupe = format!(
            "{}/{}",
            erb_root.id.to_lowercase(),
            normalized.to_lowercase()
        );
        if !seen.insert(dedupe) {
            continue;
        }
        let size = std::fs::metadata(&planned.source_path)
            .map_err(|err| {
                crate::core::error::io_failure("读取安装包文件信息", &planned.source_path, &err)
            })?
            .len();
        mapped.push(MappedFile {
            root_id: erb_root.id.clone(),
            relative: normalized,
            source_path: planned.source_path.clone(),
            size,
        });
    }
    let mut skipped = plan.skipped;

    // 未归口上的剩余文件（例如顶层 CSV 表补丁）按旧逻辑落根；读不懂的 README 等直接跳过。
    let remaining: Vec<(String, PathBuf)> = files
        .into_iter()
        .filter(|(rel, _)| !plan.consumed.contains(rel))
        .collect();
    if !remaining.is_empty() {
        match map_legacy_file_list(&roots, remaining.clone()) {
            Ok((legacy_mapped, legacy_skipped)) => {
                skipped += legacy_skipped;
                for file in legacy_mapped {
                    let dedupe = format!(
                        "{}/{}",
                        file.root_id.to_lowercase(),
                        file.relative.to_lowercase()
                    );
                    if !seen.insert(dedupe) {
                        return Err(LauncherErrorDto::new(
                            ErrorCode::ContentConflict,
                            "安装包内存在同名文件",
                        )
                        .detail(format!("{}/{}", file.root_id, file.relative)));
                    }
                    mapped.push(file);
                }
            }
            Err(err) if err.code == ErrorCode::ArchiveInvalid.as_str() => {
                skipped += remaining.len();
            }
            Err(err) => return Err(err),
        }
    }

    // 旧版安装把文件错写到 ERB 根（或改名前的旧文件）时，重装同资源要顺手清理：
    // 有原始快照的恢复原始文件，没有快照的旧脚本写无害占位，防止 Emuino 重复加载。
    let mut scratch_counter = 0usize;
    let stale = collect_stale_cleanup(
        instance,
        ctx,
        &roots,
        pack_id,
        unpacked,
        &seen,
        &mut scratch_counter,
    )?;
    for file in stale {
        let dedupe = format!(
            "{}/{}",
            file.root_id.to_lowercase(),
            file.relative.to_lowercase()
        );
        if seen.insert(dedupe) {
            mapped.push(file);
        }
    }
    if mapped.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "安装包里没有可安装到该实例的文件",
        ));
    }
    Ok((mapped, skipped))
}

#[allow(clippy::too_many_arguments)]
fn collect_stale_cleanup(
    instance: &StoredInstance,
    ctx: &LayoutBuildCtx<'_>,
    roots: &[RootSpec],
    pack_id: &str,
    unpacked: &Path,
    seen: &BTreeSet<String>,
    scratch_counter: &mut usize,
) -> LauncherResult<Vec<MappedFile>> {
    let ownership_path = ctx
        .layout
        .pack_dir(&instance.id, pack_id)?
        .join(crate::engine::paths::OWNERSHIP_FILE);
    if !ownership_path.is_file() {
        return Ok(Vec::new());
    }
    let Ok(bytes) = std::fs::read(&ownership_path) else {
        return Ok(Vec::new());
    };
    let Ok(doc) = serde_json::from_slice::<crate::engine::content::OwnershipDoc>(&bytes) else {
        return Ok(Vec::new());
    };
    let mut out: Vec<MappedFile> = Vec::new();
    for owned in &doc.files {
        let Ok(normalized) = crate::engine::paths::normalize_relative(&owned.path) else {
            continue;
        };
        let Some(root) = roots.iter().find(|root| {
            root.id.eq_ignore_ascii_case(&owned.root_id)
                || root_matches_segment(root, &owned.root_id)
        }) else {
            continue;
        };
        let old_key = format!(
            "{}/{}",
            owned.root_id.to_lowercase(),
            normalized.to_lowercase()
        );
        let new_key = format!("{}/{}", root.id.to_lowercase(), normalized.to_lowercase());
        if seen.contains(&old_key) || seen.contains(&new_key) {
            continue;
        }
        let root_base = match instance.isolation.as_str() {
            "copy" => ctx.layout.game_dir(&instance.id)?.join(&root.relative_path),
            _ => ctx
                .layout
                .overlay_dir(&instance.id)?
                .join(&root.relative_path),
        };
        let Ok(target) = crate::engine::paths::resolve_relative(&root_base, &normalized) else {
            continue;
        };
        if !target.is_file() {
            continue;
        }
        let Ok(digest) = crate::engine::trust::sha256_file(&target) else {
            continue;
        };
        if !digest.sha256.eq_ignore_ascii_case(owned.sha256.trim()) {
            continue;
        }
        let backups = ctx.layout.pack_backups_dir(&instance.id, pack_id)?;
        let original = [
            backups
                .join(crate::engine::paths::ORIGINAL_SNAPSHOT_DIR)
                .join(&owned.root_id)
                .join(&normalized),
            backups
                .join(crate::engine::paths::ORIGINAL_SNAPSHOT_DIR)
                .join(&root.id)
                .join(&normalized),
        ]
        .into_iter()
        .find(|path| path.is_file());
        let source_path = if let Some(original) = original {
            original
        } else if is_script_relative(&normalized) {
            let scratch = unpacked.join(".baka_koujou_cleanup");
            std::fs::create_dir_all(&scratch).map_err(|err| {
                crate::core::error::io_failure("创建口上清理临时目录", &scratch, &err)
            })?;
            *scratch_counter += 1;
            let stub = scratch.join(format!("stale-{}.ERB", *scratch_counter));
            std::fs::write(&stub, b"; superseded by Baka Launcher\n").map_err(|err| {
                crate::core::error::io_failure("写入口上清理占位文件", &stub, &err)
            })?;
            stub
        } else {
            continue;
        };
        let size = std::fs::metadata(&source_path)
            .map_err(|err| crate::core::error::io_failure("读取清理文件信息", &source_path, &err))?
            .len();
        out.push(MappedFile {
            root_id: root.id.clone(),
            relative: normalized,
            source_path,
            size,
        });
    }
    Ok(out)
}

fn is_script_relative(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".erb")
        || lower.ends_with(".erh")
        || lower.ends_with(".emu")
        || lower.ends_with(".er")
}

fn contains_koujou_script(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if is_junk_entry(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            if contains_koujou_script(&path) {
                return true;
            }
        } else if ft.is_file() && is_script_relative(&name) {
            return true;
        }
    }
    false
}

fn collect_nested_archives(dir: &Path, out: &mut Vec<PathBuf>) {
    if out.len() >= 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if out.len() >= 8 {
            break;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if is_junk_entry(&name) || name.starts_with(".baka") {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            collect_nested_archives(&path, out);
        } else if ft.is_file() {
            let lower = name.to_lowercase();
            if [".zip", ".7z", ".rar", ".tar", ".gz", ".bz2", ".xz", ".zst"]
                .iter()
                .any(|ext| lower.ends_with(ext))
            {
                out.push(path);
            }
        }
    }
}

fn expand_nested_archives(
    dir: &Path,
    passwords: &[String],
    cancel: &AtomicBool,
    depth: usize,
) -> LauncherResult<bool> {
    if contains_koujou_script(dir) {
        return Ok(true);
    }
    if depth >= 2 {
        return Ok(false);
    }
    let mut archives = Vec::new();
    collect_nested_archives(dir, &mut archives);
    let mut found = false;
    for (index, archive) in archives.into_iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        let dest = dir.join(format!("__nested_{depth}_{index}"));
        let _ = std::fs::remove_dir_all(&dest);
        match crate::engine::install::extract_into_with_passwords(
            &archive,
            &dest,
            passwords,
            Some(cancel),
        ) {
            Ok(()) => {
                if contains_koujou_script(&dest) {
                    found = true;
                } else if expand_nested_archives(&dest, passwords, cancel, depth + 1)? {
                    found = true;
                }
            }
            Err(err) if err.code == ErrorCode::TaskCancelled.as_str() => return Err(err),
            Err(_) => {
                let _ = std::fs::remove_dir_all(&dest);
            }
        }
    }
    Ok(found)
}

fn collect_patch_archives(dir: &Path, out: &mut Vec<PathBuf>, cap: usize) {
    if out.len() >= cap {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if out.len() >= cap {
            break;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if is_junk_entry(&name) || name.starts_with(".baka") {
            continue;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            let lower = name.to_lowercase();
            if matches!(
                lower.as_str(),
                ".git" | ".svn" | ".hg" | "__macosx" | ".idea" | ".vscode"
            ) {
                continue;
            }
            collect_patch_archives(&path, out, cap);
        } else if file_type.is_file() {
            let lower = name.to_lowercase();
            if crate::engine::patch_layout::has_archive_extension(&lower) {
                out.push(path);
            }
        }
    }
}

/// 展开补丁里嵌套的压缩包（网盘补丁常把真正内容再套一层）。
///
/// 返回 `Ok(Some(reason))` 表示需要转手动安装：例如加密无法用已知密码解开、嵌套层级过深。
fn expand_patch_nested_archives(
    dir: &Path,
    passwords: &[String],
    cancel: &AtomicBool,
    depth: usize,
) -> LauncherResult<Option<String>> {
    // 同一轮展开共享总预算，避免多分支各自 16 个导致 16^3 次解压。
    let mut budget = 24usize;
    expand_patch_nested_archives_with_budget(dir, passwords, cancel, depth, &mut budget)
}

fn expand_patch_nested_archives_with_budget(
    dir: &Path,
    passwords: &[String],
    cancel: &AtomicBool,
    depth: usize,
    budget: &mut usize,
) -> LauncherResult<Option<String>> {
    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    let mut archives = Vec::new();
    collect_patch_archives(dir, &mut archives, 17);
    if archives.is_empty() {
        return Ok(None);
    }
    if archives.len() > 16 {
        return Ok(Some("压缩包内嵌套压缩包过多，无法自动处理".to_string()));
    }
    if depth >= 3 {
        return Ok(Some("压缩包嵌套层级过深，无法自动处理".to_string()));
    }
    for (index, archive) in archives.into_iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        if *budget == 0 {
            return Ok(Some("压缩包内嵌套压缩包过多，无法自动处理".to_string()));
        }
        *budget -= 1;
        let parent = archive.parent().unwrap_or(dir).to_path_buf();
        let stem = archive
            .file_stem()
            .map(|value| value.to_string_lossy().to_string())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("archive-{depth}-{index}"));
        let mut dest = parent.join(&stem);
        if dest.exists() {
            dest = parent.join(format!("{stem}-unpacked-{depth}-{index}"));
        }
        let _ = std::fs::remove_dir_all(&dest);
        match crate::engine::install::extract_into_with_passwords(
            &archive,
            &dest,
            passwords,
            Some(cancel),
        ) {
            Ok(()) => {
                let _ = std::fs::remove_file(&archive);
                if let Some(reason) = expand_patch_nested_archives_with_budget(
                    &dest,
                    passwords,
                    cancel,
                    depth + 1,
                    budget,
                )? {
                    return Ok(Some(reason));
                }
            }
            Err(err) if err.code == ErrorCode::TaskCancelled.as_str() => return Err(err),
            Err(_) => {
                let _ = std::fs::remove_dir_all(&dest);
                let name = archive
                    .file_name()
                    .map(|value| value.to_string_lossy().to_string())
                    .unwrap_or_else(|| "压缩包".to_string());
                return Ok(Some(format!("压缩包内的「{name}」无法用已知密码解压")));
            }
        }
    }
    Ok(None)
}

fn copy_dir_all(src: &Path, dst: &Path) -> LauncherResult<()> {
    std::fs::create_dir_all(dst)
        .map_err(|err| crate::core::error::io_failure("创建手动安装目录", dst, &err))?;
    let entries = std::fs::read_dir(src)
        .map_err(|err| crate::core::error::io_failure("读取解包目录", src, &err))?;
    for entry in entries {
        let entry =
            entry.map_err(|err| crate::core::error::io_failure("读取解包目录", src, &err))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(".baka_koujou_cleanup") {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let file_type = entry
            .file_type()
            .map_err(|err| crate::core::error::io_failure("读取解包条目", &from, &err))?;
        if file_type.is_dir() {
            copy_dir_all(&from, &to)?;
        } else if file_type.is_file() {
            std::fs::copy(&from, &to)
                .map_err(|err| crate::core::error::io_failure("复制手动安装文件", &to, &err))?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SinglePayloadKind {
    /// 脚本（ERB/ERH/EMU/ER）：内容根按扩展名直接收，装错就是游戏起不来。
    Script,
    /// 表补丁（CSV/TSV）：必须真是一张多行表，单行文本多半是说明文件。
    Table,
}

/// 载荷解码为文本：UTF-8（可带 BOM）或 Shift-JIS；含 NUL / 两种都解不开返回 `None`。
///
/// 网盘直链的暂存名永远是 `part-0.zip`，扩展名不可信，判断只能落在内容和网盘原名上。
fn decode_text_payload(bytes: &[u8]) -> Option<String> {
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if body.is_empty() || body.iter().take(4096).any(|byte| *byte == 0) {
        return None;
    }
    match std::str::from_utf8(body) {
        Ok(text) => Some(text.to_string()),
        Err(_) => {
            let (decoded, _, had_errors) = encoding_rs::SHIFT_JIS.decode(body);
            (!had_errors).then(|| decoded.into_owned())
        }
    }
}

/// era 脚本标志：`@函数` 定义，或 ERH 里的 `#DIM` / `#FUNCTION` 一类预处理指令。
///
/// 不用「有 `#` 开头的行」这种松口径：Markdown 说明文档第一行就是 `# 标题`。
fn text_has_era_directive(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        if let Some(rest) = line.strip_prefix('@') {
            return rest
                .chars()
                .next()
                .is_some_and(|first| !first.is_whitespace() && first != '@');
        }
        let upper = line.to_ascii_uppercase();
        [
            "#DIM",
            "#DIMS",
            "#DIMENSIONS",
            "#FUNCTION",
            "#FUNCTIONS",
            "#DEFINE",
        ]
        .iter()
        .any(|keyword| upper.starts_with(keyword))
    })
}

fn single_payload_kind(name: &str) -> Option<SinglePayloadKind> {
    let lower = name.to_ascii_lowercase();
    if [".erb", ".erh", ".emu", ".er"]
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        return Some(SinglePayloadKind::Script);
    }
    if lower.ends_with(".csv") || lower.ends_with(".tsv") {
        return Some(SinglePayloadKind::Table);
    }
    None
}

fn sanitize_payload_name(raw: &str) -> Option<String> {
    let name = raw.rsplit(|ch| ch == '/' || ch == '\\').next()?.trim();
    let cleaned: String = name
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches(|ch: char| ch == '.' || ch.is_whitespace());
    if cleaned.is_empty() || cleaned.chars().count() > 96 {
        return None;
    }
    Some(cleaned.to_string())
}

/// 单文件口上的落盘名：优先网盘原名，其次资源标题。内容已判定是脚本，扩展名不可信。
fn bare_script_file_name(suggested: Option<&str>, resource: &KoujouResourceDto) -> String {
    if let Some(name) = suggested.and_then(sanitize_payload_name) {
        if single_payload_kind(&name) == Some(SinglePayloadKind::Script) {
            return name;
        }
        let stem = Path::new(&name)
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default();
        if let Some(stem) = sanitize_payload_name(&stem) {
            return format!("{stem}.erb");
        }
    }
    let base = sanitize_payload_name(&resource.name).unwrap_or_else(|| "口上".to_string());
    format!("{base}.erb")
}

/// 单文件口上的口上目录名：拿网盘原名的词干，只认带中文的名字，
/// 否则 `koujou` / `upload` 这类下载器垃圾名会变成游戏里的口上标题。
fn bare_script_variant_dir(file_name: &str) -> Option<String> {
    let stem = Path::new(file_name)
        .file_stem()?
        .to_string_lossy()
        .to_string();
    let has_cjk = stem.chars().any(|ch| {
        matches!(
            ch as u32,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x3040..=0x30FF
        )
    });
    if !has_cjk || stem.chars().count() < 2 || !safe_segment(&stem) {
        return None;
    }
    Some(stem)
}

/// 口上目录名可以是中文（游戏里就是这份口上的标题），只挡路径分隔/控制字符。
fn safe_segment(stem: &str) -> bool {
    !stem.is_empty()
        && stem.chars().count() <= 48
        && !stem.starts_with('.')
        && stem.trim() == stem
        && !stem.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
}

/// 网盘里直接放一份脚本/表格（没有压缩壳）时，解压必然报「格式无法识别」，
/// 但这份字节本身就是可安装的载荷：按网盘原名铺进 `unpacked`，后面照旧走归一与事务。
///
/// 收下的前提是**内容也对得上**：装了打不开的东西比报错更糟。
fn stage_single_payload(
    archive: &Path,
    unpacked: &Path,
    suggested_name: Option<&str>,
    resource: &KoujouResourceDto,
) -> LauncherResult<Option<PathBuf>> {
    let Ok(meta) = std::fs::metadata(archive) else {
        return Ok(None);
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SINGLE_PAYLOAD_BYTES {
        return Ok(None);
    }
    // 分卷/base64 包装已在解压阶段处理过；这里只接管压根不是压缩包的载荷。
    if crate::engine::game_archive::sniff_format(archive).is_some() {
        return Ok(None);
    }
    let bytes = std::fs::read(archive)
        .map_err(|err| crate::core::error::io_failure("读取下载文件", archive, &err))?;
    let Some(text) = decode_text_payload(&bytes) else {
        return Ok(None);
    };
    let named = suggested_name.and_then(sanitize_payload_name);
    let (file_name, kind) = match named
        .as_deref()
        .and_then(|name| single_payload_kind(name).map(|kind| (name.to_string(), kind)))
    {
        Some(found) => found,
        None => {
            // 网盘原名丢了：只有认得出是脚本才收，落盘名退回资源标题。
            if !text_has_era_directive(&text) {
                return Ok(None);
            }
            (
                bare_script_file_name(named.as_deref(), resource),
                SinglePayloadKind::Script,
            )
        }
    };
    match kind {
        SinglePayloadKind::Script => {
            if !text_has_era_directive(&text) {
                return Ok(None);
            }
        }
        SinglePayloadKind::Table => {
            if text.lines().count() < 2 {
                return Ok(None);
            }
        }
    }
    // 表补丁直接落 CSV 根；脚本再套一层口上目录，归一时它就是这份口上的标题。
    let target_dir = match kind {
        SinglePayloadKind::Script => match bare_script_variant_dir(&file_name) {
            Some(dir) => unpacked.join(dir),
            None => unpacked.to_path_buf(),
        },
        SinglePayloadKind::Table => unpacked.to_path_buf(),
    };
    std::fs::create_dir_all(&target_dir)
        .map_err(|err| crate::core::error::io_failure("创建解包目录", &target_dir, &err))?;
    let dest = target_dir.join(&file_name);
    std::fs::write(&dest, &bytes)
        .map_err(|err| crate::core::error::io_failure("写入单文件载荷", &dest, &err))?;
    Ok(Some(dest))
}

fn archive_extension(path: &Path) -> &'static str {
    let mut head = [0u8; 8];
    let read = std::fs::File::open(path)
        .and_then(|mut file| file.read(&mut head))
        .unwrap_or(0);
    let bytes = &head[..read.min(8)];
    if bytes.starts_with(b"PK") {
        "zip"
    } else if bytes.starts_with(b"Rar!") {
        "rar"
    } else if bytes.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]) {
        "7z"
    } else {
        "bin"
    }
}

/// 把原始压缩包与已解压目录保留到实例的 `manual-install/{packId}/`，供玩家自己复制到游戏目录。
fn prepare_manual_install(
    layout: &LauncherLayout,
    instance_id: &str,
    pack_id: &str,
    archive: Option<&Path>,
    unpacked: Option<&Path>,
) -> LauncherResult<PathBuf> {
    let final_dir = layout.manual_install_dir(instance_id, pack_id)?;
    let parent = final_dir
        .parent()
        .ok_or_else(|| crate::core::error::internal("手动安装目录无效"))?
        .to_path_buf();
    std::fs::create_dir_all(&parent)
        .map_err(|err| crate::core::error::io_failure("创建手动安装目录", &parent, &err))?;
    let tmp = parent.join(format!(".{pack_id}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)
        .map_err(|err| crate::core::error::io_failure("创建手动安装暂存", &tmp, &err))?;
    let copied = (|| -> LauncherResult<()> {
        if let Some(archive) = archive {
            if archive.is_file() {
                let ext = archive_extension(archive);
                let target = tmp.join(format!("原始压缩包.{ext}"));
                std::fs::copy(archive, &target).map_err(|err| {
                    crate::core::error::io_failure("保存原始压缩包", &target, &err)
                })?;
            }
        }
        if let Some(unpacked) = unpacked {
            if unpacked.is_dir() {
                copy_dir_all(unpacked, &tmp.join("unpacked"))?;
            }
        }
        Ok(())
    })();
    if let Err(err) = copied {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(err);
    }
    if final_dir.exists() {
        std::fs::remove_dir_all(&final_dir).map_err(|err| {
            crate::core::error::io_failure("清理旧手动安装目录", &final_dir, &err)
        })?;
    }
    std::fs::rename(&tmp, &final_dir).map_err(|err| {
        let _ = std::fs::remove_dir_all(&tmp);
        crate::core::error::io_failure("保存手动安装目录", &final_dir, &err)
    })?;
    Ok(final_dir)
}

fn manual_result(instance_id: &str, resource_id: &str, manual_dir: &Path) -> Value {
    json!({
        "instanceId": instance_id,
        "resourceId": resource_id,
        "manual": true,
        "manualDir": manual_dir.to_string_lossy(),
    })
}

fn manual_fallback(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    resource_id: &str,
    archive: Option<&Path>,
    unpacked: Option<&Path>,
    reason: String,
) -> LauncherResult<Value> {
    let pack_id = pack_id_for(resource_id);
    let manual_dir =
        prepare_manual_install(&host.layout, instance_id, &pack_id, archive, unpacked)?;
    Err(LauncherErrorDto::new(
        ErrorCode::PatchManualRequired,
        "此补丁无法安全自动安装，请手动安装",
    )
    .detail(format!("{reason}；文件已保存到 {}", manual_dir.display())))
}

/// 旧实例只带 `erb` / `csv` 两个内容根；安装补丁前把游戏定义新增的受控根幂等补进实例。
fn sync_patch_roots(host: &Arc<LauncherHost>, instance: &mut StoredInstance) -> LauncherResult<()> {
    let Ok(definition) = host.games.definition(&instance.game_id) else {
        return Ok(());
    };
    let existing: BTreeSet<String> = instance
        .content_roots
        .iter()
        .filter_map(|root| {
            root.get("id")
                .and_then(Value::as_str)
                .map(|id| id.trim().to_ascii_lowercase())
        })
        .collect();
    let mut changed = false;
    for root in &definition.content_roots {
        let Some(id) = root.get("id").and_then(Value::as_str) else {
            continue;
        };
        let id = id.trim().to_ascii_lowercase();
        if id.is_empty() || existing.contains(&id) {
            continue;
        }
        instance.content_roots.push(root.clone());
        changed = true;
    }
    if changed {
        instance.updated_at = iso_now();
        crate::engine::store::save_instance(&host.layout, instance)?;
    }
    Ok(())
}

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
    } else if let Some(helper_err) = failures
        .iter()
        .map(|(_, err)| err)
        .find(|err| helper_blocked(err))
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
    manual: bool,
) -> LauncherResult<Value> {
    let mut instance = crate::engine::store::load_instance(&host.layout, instance_id)?;
    if !crate::engine::instance::instance_supports_koujou(&host.layout, &instance) {
        return Err(LauncherErrorDto::new(
            ErrorCode::NetdiskUnsupported,
            "该实例不支持安装口上资源",
        )
        .detail(format!(
            "gameId={}",
            crate::engine::instance::effective_game_id(&host.layout, &instance)
        )));
    }
    if selected.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::SourceLinkInvalid,
            "请选择要下载的链接",
        ));
    }
    let resource_id = resource.id.as_str();
    if resource.category == "patch" && !manual {
        sync_patch_roots(host, &mut instance)?;
    }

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
    // 网盘上的原始文件名：直链不带扩展名，单文件口上（直接放 .erb）只能靠它认出来。
    let mut payload_name: Option<String> = None;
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
            Ok(name) => {
                chosen_link = Some(item.index);
                chosen_passcode = item.source.passcode.clone();
                payload_name = name;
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
                failures.push((format!("link{}({})", item.index, item.provider), err));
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
    let mut passwords: Vec<String> = Vec::new();
    for password in [explicit, fallback].into_iter().flatten() {
        if !passwords.iter().any(|existing| existing == password) {
            passwords.push(password.to_string());
        }
    }
    let first_try =
        crate::engine::install::extract_into_with_password(&archive, &unpacked, None, Some(cancel));
    if let Err(mut err) = first_try {
        if err.code == ErrorCode::TaskCancelled.as_str() {
            return Err(err);
        }
        let mut unlocked = false;
        for password in passwords.clone() {
            let _ = std::fs::remove_dir_all(&unpacked);
            match crate::engine::install::extract_into_with_password(
                &archive,
                &unpacked,
                Some(&password),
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
            // 网盘里直接放一份 `.erb` / 表补丁时没有压缩壳，解压必然报「格式无法识别」，但载荷本身是好的。
            let bare =
                stage_single_payload(&archive, &unpacked, payload_name.as_deref(), resource)?;
            if bare.is_none() {
                if manual {
                    let manual_dir = prepare_manual_install(
                        &host.layout,
                        instance_id,
                        &pack_id_for(resource_id),
                        Some(&archive),
                        None,
                    )?;
                    return Ok(manual_result(instance_id, resource_id, &manual_dir));
                }
                if resource.category == "patch" {
                    // 补丁压缩包格式不常见或需要玩家自己的密码时，不把唯一的包困在任务失败里：
                    // 保留原始压缩包到手动目录，玩家可以自行用熟悉解压工具处理。
                    return manual_fallback(
                        host,
                        instance_id,
                        resource_id,
                        Some(&archive),
                        None,
                        "压缩包无法解压（可能缺少解压密码或格式不受支持）".to_string(),
                    );
                }
                return Err(err);
            }
        }
    }
    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    if manual {
        let manual_dir = prepare_manual_install(
            &host.layout,
            instance_id,
            &pack_id_for(resource_id),
            Some(&archive),
            Some(&unpacked),
        )?;
        return Ok(manual_result(instance_id, resource_id, &manual_dir));
    }
    let mut patch_manual_reason: Option<String> = None;
    if resource.category != "patch" {
        // 网盘常见「外层压缩包只有说明文档，真正口上在里面再套一层压缩包」。
        // 只在当前树里没有任何脚本时展开，避免把附带的其他版本/未完成包误装出来。
        expand_nested_archives(&unpacked, &passwords, cancel, 0)?;
    } else if let Some(reason) = expand_patch_nested_archives(&unpacked, &passwords, cancel, 0)? {
        patch_manual_reason = Some(reason);
    }
    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    if let Some(reason) = patch_manual_reason {
        return manual_fallback(
            host,
            instance_id,
            resource_id,
            Some(&archive),
            Some(&unpacked),
            reason,
        );
    }

    let pack_zip = staging.join("pack.zip");
    if pack_zip.exists() {
        let _ = std::fs::remove_file(&pack_zip);
    }
    let summary = if resource.category == "patch" {
        let mut patch_files = Vec::new();
        collect_files(&unpacked, "", &mut patch_files)?;
        patch_files.retain(|(rel, _)| !is_junk_entry(rel));
        if patch_files.is_empty() {
            return manual_fallback(
                host,
                instance_id,
                resource_id,
                Some(&archive),
                Some(&unpacked),
                "安装包为空".to_string(),
            );
        }
        let roots = instance_roots(&instance);
        let patch_roots: Vec<crate::engine::patch_layout::PatchRoot> = roots
            .iter()
            .map(|root| crate::engine::patch_layout::PatchRoot {
                id: root.id.clone(),
                relative_path: root.relative_path.clone(),
            })
            .collect();
        let effective_root = instance.game_root(&host.layout)?;
        let instance_label = format!(
            "{} {}",
            instance.name,
            instance.source_root.as_deref().unwrap_or("")
        );
        let request = crate::engine::patch_layout::PatchRequest {
            game_root: &effective_root,
            roots: &patch_roots,
            resource_name: &resource.name,
            resource_summary: &resource.summary,
            game_type: &resource.game_type,
            game_version: &resource.game_version,
            instance_label: &instance_label,
        };
        match crate::engine::patch_layout::plan_patch_layout(&patch_files, &request)? {
            crate::engine::patch_layout::PatchPlan::Manual { reason } => {
                return manual_fallback(
                    host,
                    instance_id,
                    resource_id,
                    Some(&archive),
                    Some(&unpacked),
                    reason,
                );
            }
            crate::engine::patch_layout::PatchPlan::Ready { files, skipped } => {
                let mapped: Vec<MappedFile> = files
                    .into_iter()
                    .map(|file| MappedFile {
                        root_id: file.root_id,
                        relative: file.relative,
                        source_path: file.source_path,
                        size: file.size,
                    })
                    .collect();
                write_pack_from_mapped(
                    &pack_id_for(resource_id),
                    resource,
                    &instance,
                    mapped,
                    skipped,
                    "patch",
                    &pack_zip,
                    cancel,
                )?
            }
        }
    } else {
        let layout_ctx = LayoutBuildCtx {
            layout: &host.layout,
        };
        build_content_pack_inner(
            &instance,
            resource,
            &unpacked,
            &pack_zip,
            cancel,
            Some(&layout_ctx),
        )?
    };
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
    manual: bool,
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
        message: if manual {
            "正在准备手动安装文件".to_string()
        } else {
            "正在下载口上资源".to_string()
        },
        message_key: if manual {
            "koujouManualPreparing".to_string()
        } else {
            "koujouDownloading".to_string()
        },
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
        manual,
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
                message: if manual {
                    "手动安装文件已就绪".to_string()
                } else {
                    "口上资源已安装".to_string()
                },
                message_key: if manual {
                    "koujouManualDone".to_string()
                } else {
                    "koujouDone".to_string()
                },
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
    enqueue_koujou_install_with_mode(host, instance_id, resource_id, link_indices, false)
}

/// 手动安装模式：只下载并把原始压缩包/解压内容保留到实例手动安装目录，不改游戏文件。
pub fn enqueue_koujou_manual(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    resource_id: &str,
    link_indices: &[usize],
) -> LauncherResult<TaskDto> {
    enqueue_koujou_install_with_mode(host, instance_id, resource_id, link_indices, true)
}

fn enqueue_koujou_install_with_mode(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    resource_id: &str,
    link_indices: &[usize],
    manual: bool,
) -> LauncherResult<TaskDto> {
    let instance = crate::engine::store::load_instance(&host.layout, instance_id)?;
    if !crate::engine::instance::instance_supports_koujou(&host.layout, &instance) {
        return Err(LauncherErrorDto::new(
            ErrorCode::NetdiskUnsupported,
            "该实例不支持安装口上资源",
        )
        .detail(format!(
            "gameId={}",
            crate::engine::instance::effective_game_id(&host.layout, &instance)
        )));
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
        manual,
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
                && slot.dto.koujou_intent.as_ref().is_some_and(|intent| {
                    intent.resource_id == resource_id && intent.manual == manual
                })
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
    let guard_host = host.clone();
    let guard_task = task.clone();
    match sched::submit(
        sched::Lane::Install,
        sched::Priority::UserVisible,
        crate::engine::tasks::guard_worker(guard_host, guard_task, move || {
            run_koujou_install(
                host_worker,
                task_id,
                instance_worker,
                resource_worker,
                selected,
                cancel,
                manual,
            )
        }),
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
                    flags: Vec::new(),
                    dead_reason: None,
                },
                KoujouLinkDto {
                    provider: "蓝奏云".to_string(),
                    kind: "lanzou".to_string(),
                    url: "https://example.lanzou.com/abc".to_string(),
                    codes: vec!["7710".to_string()],
                    floor: None,
                    link_id: None,
                    file_id: None,
                    flags: Vec::new(),
                    dead_reason: None,
                },
                KoujouLinkDto {
                    provider: "139云盘".to_string(),
                    kind: "139yun".to_string(),
                    url: "https://yun.139.com/shareweb/abc".to_string(),
                    codes: vec![],
                    floor: None,
                    link_id: None,
                    file_id: None,
                    flags: Vec::new(),
                    dead_reason: None,
                },
                KoujouLinkDto {
                    provider: "外部链接".to_string(),
                    kind: "other_repo".to_string(),
                    url: "https://example.com/repo".to_string(),
                    codes: vec![],
                    floor: None,
                    link_id: None,
                    file_id: None,
                    flags: Vec::new(),
                    dead_reason: None,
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

        let c139 = source_for_link(&resource.id, 2, &resource.links[2]).unwrap();
        assert_eq!(c139.provider, "c139");
        assert_eq!(
            crate::engine::source::required_helper_for(&c139).unwrap(),
            Some("yunx")
        );
        let err = source_for_link(&resource.id, 3, &resource.links[3]).unwrap_err();
        assert_eq!(err.code, "LAUNCHER_NETDISK_UNSUPPORTED");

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
        // 目录 kind 缺失/滞后（如新蓝奏域名族）时按 URL 域名兜底，不能当成未知网盘只读打开。
        for kind in ["", "external"] {
            let lanzou_url: KoujouLinkDto = serde_json::from_value(json!({
                "provider": "外部链接",
                "kind": kind,
                "url": "https://www.lanzn.com/iabc123?pwd=ab12"
            }))
            .unwrap();
            let mapped_lanzou = source_for_link(&resource.id, 0, &lanzou_url).unwrap();
            assert_eq!(mapped_lanzou.kind, SourceKind::Netdisk);
            assert_eq!(mapped_lanzou.provider, "lanzou");
        }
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

    // 风险：网盘里直接放一份 `.erb`（没有压缩壳）时被当成坏压缩包，这个口上永远装不上。
    #[test]
    fn single_script_payload_lands_in_koujou_tree() {
        let app_data = std::env::temp_dir().join(format!("baka-kojo-bare-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&app_data);
        let layout = LauncherLayout::new(&app_data);
        let instance_id = "22222222-2222-2222-2222-222222222222";
        let staging = app_data.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let archive = staging.join("part-0.zip");
        std::fs::write(
            &archive,
            "\u{feff}; 装嫩萃香 / ZHINEN\n@M_KOJO_K10_2(ARG)\nRESULTS = _ZHINEN\n",
        )
        .unwrap();
        let resource = sample_resource();
        let unpacked = staging.join("unpacked");
        let staged = stage_single_payload(&archive, &unpacked, Some("装嫩萃香.erb"), &resource)
            .unwrap()
            .expect("单文件脚本必须被接管");
        assert_eq!(
            staged,
            unpacked.join("装嫩萃香").join("装嫩萃香.erb"),
            "口上目录取网盘原名词干"
        );

        let instance = StoredInstance {
            schema_version: crate::engine::store::INSTANCE_SCHEMA_VERSION,
            id: instance_id.to_string(),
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
        let ctx = LayoutBuildCtx { layout: &layout };
        let cancel = AtomicBool::new(false);
        let (mapped, skipped) = map_archive_files_with_layout(
            &instance,
            &resource,
            &unpacked,
            &ctx,
            "koujou-kojo-123456",
            &cancel,
        )
        .unwrap();
        assert_eq!(skipped, 0);
        let keys: Vec<String> = mapped
            .iter()
            .map(|file| format!("{}/{}", file.root_id, file.relative))
            .collect();
        assert_eq!(keys.len(), 1, "{keys:?}");
        assert!(
            keys[0].starts_with("erb/口上・メッセージ関連/個人口上/"),
            "{keys:?}"
        );
        assert!(keys[0].ends_with("/装嫩萃香/装嫩萃香.erb"), "{keys:?}");
        let _ = std::fs::remove_dir_all(&app_data);
    }

    // 风险：把登录页/说明文档之类的文本当口上脚本装进 ERB 根，游戏起不来还查不到原因。
    #[test]
    fn non_script_payload_is_not_staged() {
        let dir = std::env::temp_dir().join(format!("baka-kojo-junk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let unpacked = dir.join("unpacked");
        let resource = sample_resource();

        let readme = dir.join("readme.zip");
        std::fs::write(&readme, "本资源已失效，请联系作者\n").unwrap();
        assert!(stage_single_payload(&readme, &unpacked, None, &resource)
            .unwrap()
            .is_none());
        // 网盘原名说是 `.erb`，内容却是说明文档：不能因为名字就装进 ERB 根。
        assert!(
            stage_single_payload(&readme, &unpacked, Some("kojo.erb"), &resource)
                .unwrap()
                .is_none()
        );

        let binary = dir.join("photo.zip");
        std::fs::write(&binary, [0xFF, 0xD8, 0xFF, 0x00, 0x10, 0x4A]).unwrap();
        assert!(stage_single_payload(&binary, &unpacked, None, &resource)
            .unwrap()
            .is_none());
        assert!(!unpacked.exists(), "没接管就不能留下半棵树");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：单文件表补丁（`_Rename.csv` 这类）被当成坏压缩包，只能整包手动安装。
    #[test]
    fn single_table_payload_lands_in_csv_root() {
        let dir = std::env::temp_dir().join(format!("baka-kojo-csv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("part-0.zip");
        std::fs::write(&archive, "10 , 萃香\n20 , 萃香\n").unwrap();
        let unpacked = dir.join("unpacked");
        let staged = stage_single_payload(
            &archive,
            &unpacked,
            Some("装嫩萃香_Rename.csv"),
            &sample_resource(),
        )
        .unwrap()
        .expect("单文件表补丁必须被接管");
        assert_eq!(staged, unpacked.join("装嫩萃香_Rename.csv"));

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
        let (mapped, _) = map_archive_files(&instance, &unpacked).unwrap();
        assert_eq!(
            mapped
                .iter()
                .map(|file| format!("{}/{}", file.root_id, file.relative))
                .collect::<Vec<_>>(),
            vec!["csv/装嫩萃香_Rename.csv".to_string()]
        );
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

    // 风险：已损坏的旧安装把口上放在 ERB 根；重装修复后旧副本残留仍会重复定义，且附件/CSV 不能被乱送根目录。
    #[test]
    fn layout_install_maps_character_dir_cleans_stale_root_and_keeps_assets() {
        let app_data =
            std::env::temp_dir().join(format!("baka-kojo-layout-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&app_data);
        let layout = LauncherLayout::new(&app_data);
        let instance_id = "11111111-1111-1111-1111-111111111111";
        let overlay = layout.overlay_dir(instance_id).unwrap();
        let overlay_erb = overlay.join("ERB");
        let variant_dir = overlay_erb.join("口上・メッセージ関連/個人口上/024 Chen [橙]/摩卡橙");
        std::fs::create_dir_all(&variant_dir).unwrap();
        std::fs::create_dir_all(overlay.join("CSV")).unwrap();
        std::fs::write(
            variant_dir.join("M_KOJO_K24_2_FOO.ERB"),
            b"@FOO_K24\n@BAR_K24\n@OLD_K24\n",
        )
        .unwrap();
        std::fs::write(overlay.join("CSV/_Rename.csv"), "24 , 橙\n").unwrap();
        let stale_bytes = b"@FOO_K24\n@BAR_K24\n";
        std::fs::write(overlay_erb.join("M_KOJO_K24_2_FOO.ERB"), stale_bytes).unwrap();
        std::fs::write(overlay_erb.join("M_KOJO_K24_2_EDITED.ERB"), b"user edited").unwrap();
        let pack_id = "koujou-kojo-123456";
        let pack_dir = layout.pack_dir(instance_id, pack_id).unwrap();
        std::fs::create_dir_all(&pack_dir).unwrap();
        let ownership = json!({
            "schemaVersion": 1,
            "packId": pack_id,
            "writtenAt": "2026-01-01T00:00:00Z",
            "files": [
                {
                    "rootId": "erb",
                    "path": "M_KOJO_K24_2_FOO.ERB",
                    "sha256": crate::engine::trust::sha256_bytes(stale_bytes),
                    "bytes": stale_bytes.len(),
                    "writtenAt": "2026-01-01T00:00:00Z"
                },
                {
                    "rootId": "erb",
                    "path": "M_KOJO_K24_2_EDITED.ERB",
                    "sha256": crate::engine::trust::sha256_bytes(b"original"),
                    "bytes": 8,
                    "writtenAt": "2026-01-01T00:00:00Z"
                }
            ]
        });
        std::fs::write(
            pack_dir.join(crate::engine::paths::OWNERSHIP_FILE),
            serde_json::to_vec(&ownership).unwrap(),
        )
        .unwrap();

        let unpacked = app_data.join("unpacked");
        let root = unpacked.join("口上更新 摩卡橙ver0.05");
        std::fs::create_dir_all(root.join("摩卡橙/附图")).unwrap();
        std::fs::create_dir_all(root.join("CSV")).unwrap();
        std::fs::write(
            root.join("摩卡橙/M_KOJO_K24_2_FOO.ERB"),
            b"@FOO_K24\n@BAR_K24\n@NEW_K24\n",
        )
        .unwrap();
        std::fs::write(root.join("摩卡橙/附图/a.csv"), b"id\n1\n").unwrap();
        std::fs::write(root.join("CSV/chara.csv"), b"a,b\n").unwrap();
        std::fs::write(root.join("README.txt"), b"readme").unwrap();

        let instance = StoredInstance {
            schema_version: crate::engine::store::INSTANCE_SCHEMA_VERSION,
            id: instance_id.to_string(),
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
        let mut resource = sample_resource();
        resource.name = "口上更新 摩卡橙ver0.05".to_string();
        resource.character = "橙".to_string();
        resource.author = "摩卡魔卡么么卡".to_string();
        let ctx = LayoutBuildCtx { layout: &layout };
        let cancel = AtomicBool::new(false);
        let (mapped, skipped) =
            map_archive_files_with_layout(&instance, &resource, &unpacked, &ctx, pack_id, &cancel)
                .unwrap();
        let keys: Vec<String> = mapped
            .iter()
            .map(|file| format!("{}/{}", file.root_id, file.relative))
            .collect();
        assert!(
            keys.contains(
                &"erb/口上・メッセージ関連/個人口上/024 Chen [橙]/摩卡橙/M_KOJO_K24_2_FOO.ERB"
                    .to_string()
            ),
            "{keys:?}"
        );
        assert!(keys.contains(
            &"erb/口上・メッセージ関連/個人口上/024 Chen [橙]/摩卡橙/附图/a.csv".to_string()
        ));
        assert!(keys.contains(&"csv/chara.csv".to_string()), "{keys:?}");
        let cleanup = mapped
            .iter()
            .find(|file| file.root_id == "erb" && file.relative == "M_KOJO_K24_2_FOO.ERB")
            .expect("旧根副本应写入占位清理");
        assert!(std::fs::read_to_string(&cleanup.source_path)
            .unwrap()
            .contains("superseded"));
        assert!(!mapped
            .iter()
            .any(|file| file.relative == "M_KOJO_K24_2_EDITED.ERB"));
        assert!(skipped >= 1);
        let _ = std::fs::remove_dir_all(&app_data);
    }

    // 风险：补丁套娃压缩包没展开导致整包被拒；手动兜底时压缩包/解压内容丢失，玩家无处可取。
    #[test]
    fn patch_nested_archive_expands_and_manual_dir_keeps_files() {
        let dir =
            std::env::temp_dir().join(format!("baka-patch-nested-manual-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let unpacked = dir.join("unpacked");
        std::fs::create_dir_all(&unpacked).unwrap();
        let nested = unpacked.join("内容.zip");
        {
            let file = std::fs::File::create(&nested).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file("ERB/patch.ERB", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"@PATCH\n").unwrap();
            zip.finish().unwrap();
        }
        let cancel = AtomicBool::new(false);
        let reason = expand_patch_nested_archives(&unpacked, &[], &cancel, 0).unwrap();
        assert!(reason.is_none(), "{reason:?}");
        assert!(!nested.exists());
        assert!(unpacked.join("内容/ERB/patch.ERB").is_file());

        let archive = dir.join("archive.bin");
        std::fs::write(&archive, b"PK\x03\x04dummy-archive").unwrap();
        let layout = LauncherLayout::new(&dir.join("app-data"));
        let instance_id = "11111111-1111-1111-1111-111111111111";
        let pack_id = pack_id_for("patch:1");
        let manual = prepare_manual_install(
            &layout,
            instance_id,
            &pack_id,
            Some(&archive),
            Some(&unpacked),
        )
        .unwrap();
        assert!(manual.join("原始压缩包.zip").is_file());
        assert!(manual.join("unpacked/内容/ERB/patch.ERB").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
