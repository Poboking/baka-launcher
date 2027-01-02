//! 存档与备份的宿主面（§11；命令面 `launcher_save_*`）。
//!
//! ## 边界（与 `save-manager.ts` 的分工）
//!
//! TS 侧只"点菜"：`rootId` + 相对名 / `backupId` / `planId`，没有一条命令接受
//! "写到这里的绝对路径"。本模块负责**所有**落盘动作：
//!
//! 1. **备份只写 `backups/saves/`**：`{backupId}.zip`（条目名 = `{rootId}/{相对路径}`）+
//!    `{backupId}.json`（实例、时间、根、逐文件 sha256/字节、理由）。游戏目录一个字节都不动。
//! 2. **恢复**：解包（同一套 ZIP 守卫）→ 逐文件核哈希 → **先自动备份当前**（`backupCurrent`
//!    默认 true）→ 停游戏（未运行则继续）→ 逐文件「临时 + rename」。失败按 pre-restore 备份
//!    逆序写回（§11.3），写回也失败时在错误 detail 里明说"存档可能处于中间状态"。
//! 3. **导入两阶段**：`import` 只解到暂存 + 预检 + 做一份可回滚备份并返回计划；
//!    `apply_import` 才写。计划带有效期，用掉即作废。
//! 4. **导出**：落点只由原生保存对话框给（对话框即授权），写盘与对话框同在一条命令内。
//!
//! ## 写落点（§9.1）
//!
//! - `copy` 实例：`instances/{id}/game/{root.relativePath}`；
//! - `shared`：只认 `approvals.json` 里 `(instanceId, rootId)` 那条授权（`content::write_root`），
//!   没有 ⇒ `LAUNCHER_SOURCE_NOT_APPROVED`（不静默跳过）。
//!
//! ## 备份保留策略（§11.2）
//!
//! `manual` / `auto` 两类按创建时间**最旧先删**、只保留 `DEFAULT_SAVE_BACKUP_KEEP` 份；
//! `pre-restore` / `pre-plugin`（安全回退点）不占用户配额、永不自动删。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::archive::{self, StagingLimits};
use super::content::{self, parse_iso_ms};
use super::overlay;
use super::paths::{self, LauncherLayout};
use super::store::{self, StoredInstance};
use super::tasks::{self, TaskDto};
use super::trust;
use super::{iso_from_unix_ms, iso_now, unix_ms, LauncherHost};
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};

mod backup;
mod import;

use backup::create_backup;

#[cfg(test)]
pub use backup::prune_backups;
pub use backup::{backup, backups, delete_backup, restore, snapshot_before_launch};
pub use import::{apply_import, plan_import};

pub const SAVE_SCHEMA_VERSION: u32 = 1;
/// 用户配额：`manual` / `auto` 备份最多保留多少份（§11.2 的 20 份）。
pub const DEFAULT_SAVE_BACKUP_KEEP: usize = 20;
/// 导入计划有效期（与内容包同一档：预检与确认之间不持有实例锁）。
pub const IMPORT_PLAN_TTL_MS: u128 = 10 * 60 * 1000;

const PLAN_FILE: &str = "plan.json";
const STAGING_CONTAINER: &str = "save.zip";
const STAGING_UNPACKED: &str = "unpacked";
const META_SUFFIX: &str = ".json";
const ZIP_SUFFIX: &str = ".zip";
/// 只在保留策略里豁免的安全回退理由。
const SAFETY_REASONS: [&str; 2] = ["pre-restore", "pre-plugin"];
/// 启动前快照：最近多少份 + 最近多少个自然日各留一份。
pub const PRELAUNCH_KEEP: usize = 10;
pub const PRELAUNCH_DAILY_KEEP: usize = 7;

/// `SaveEntry`（`path` 相对对应 saveRoot）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveEntryDto {
    pub path: String,
    pub root_id: String,
    pub name: String,
    pub bytes: u64,
    pub mtime_ms: u64,
}

/// 一个 saveRoot 的宿主读数（`approved` = 是否已在 `approvals.json` 里授权写入）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveRootStateDto {
    pub root_id: String,
    pub approved: bool,
    pub exists: bool,
}

/// `launcher_save_list` 的返回：条目 + 逐根授权读数（TS `HostSaveListing`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveListingDto {
    /// 当前页条目（文件列表分页，单次 IPC ≤256 KB）。
    pub entries: Vec<SaveEntryDto>,
    pub roots: Vec<SaveRootStateDto>,
    pub warnings: Vec<String>,
    /// 源目录里还躺着的存档数（`0` = 没什么可取的，UI 不显示那个动作）。
    pub source_pending: u64,
    /// 全部条目数（分页前）。
    pub total: u64,
    pub offset: u64,
    pub limit: u64,
    pub has_more: bool,
    /// 全部条目字节和（分页前，供工具栏汇总）。
    pub total_bytes: u64,
}

/// 存档文件列表默认页大小：200 条 × 约 110 B ≈ 22 KB，远在 256 KB 预算内。
const SAVE_LIST_DEFAULT_LIMIT: u64 = 200;
const SAVE_LIST_MAX_LIMIT: u64 = 1000;

/// `launcher_save_adopt_source` 的返回：搬了几个、跳过几个、搬之前留的备份。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceAdoptDto {
    pub adopted: u64,
    pub skipped: u64,
    pub backup_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveBackupDto {
    pub id: String,
    pub instance_id: String,
    pub created_at: String,
    pub label: String,
    pub bytes: u64,
    pub entry_count: u64,
    pub reason: String,
}

/// 根内的一条文件引用（`SaveBackupRequest.entries` / `SaveExportRequest.entries`）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveFileRefDto {
    pub root_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SaveBackupRequestDto {
    pub label: Option<String>,
    pub reason: Option<String>,
    pub entries: Option<Vec<SaveFileRefDto>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SaveExportRequestDto {
    pub label: Option<String>,
    pub entries: Option<Vec<SaveFileRefDto>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RestoreOptionsDto {
    pub backup_current: Option<bool>,
}

/// `SaveImportPlan` + 宿主可选读数（条目数 / 总字节 / 过期时刻）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveImportPlanDto {
    pub plan_id: String,
    pub backup_id: String,
    pub overwrites: Vec<String>,
    pub warnings: Vec<String>,
    pub entry_count: u64,
    pub total_bytes: u64,
    pub expires_at: String,
}

/// `ConflictResolution`（导入只用 `skip` / `overwrite`；`replace` 在存档面没有对象）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResolutionDto {
    pub root_id: String,
    pub path: String,
    pub action: String,
}

/// `backups/saves/{backupId}.json`：备份的元数据（ZIP 里放不下的东西都在这里）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveBackupMeta {
    schema_version: u32,
    id: String,
    instance_id: String,
    created_at: String,
    label: String,
    reason: String,
    bytes: u64,
    entry_count: u64,
    files: Vec<BackupFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupFileEntry {
    root_id: String,
    path: String,
    sha256: String,
    bytes: u64,
}

/// 导入计划（`staging/{planId}/plan.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredImportPlan {
    schema_version: u32,
    instance_id: String,
    created_at: String,
    expires_at: String,
    backup_id: String,
    overwrites: Vec<String>,
    warnings: Vec<String>,
    files: Vec<BackupFileEntry>,
}

fn new_plan_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "plan-s-{}-{}",
        super::session_stamp().to_lowercase(),
        COUNTER.fetch_add(1, Ordering::SeqCst) % 1000
    )
}

fn new_backup_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "bk-{}-{}",
        super::session_stamp().to_lowercase(),
        COUNTER.fetch_add(1, Ordering::SeqCst) % 1000
    )
}

fn default_staging_limits() -> LauncherResult<StagingLimits> {
    let contract = archive::zip_roundtrip_contract()
        .map_err(|e| internal("ZIP 往返契约表不可用").detail(e))?;
    Ok(StagingLimits {
        max_entries: contract.limits.max_entries,
        max_depth: contract.limits.max_depth,
        max_unpacked_bytes: contract.limits.max_unpacked_bytes,
    })
}

fn archive_error(err: archive::ExtractFailure) -> LauncherErrorDto {
    err.into_launcher_error(|detail| {
        let lower = detail.to_lowercase();
        if lower.contains("entries-limit")
            || lower.contains("bytes-limit")
            || lower.contains("path-depth")
        {
            return LauncherErrorDto::new(ErrorCode::ArchiveLimit, "导入包超出解包限额，已中止")
                .detail(detail);
        }
        if lower.contains("path-dotdot")
            || lower.contains("path-absolute")
            || lower.contains("path-drive")
        {
            return LauncherErrorDto::new(ErrorCode::PathEscape, "导入包内的路径越出了存档根，已拒绝")
                .detail(detail);
        }
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "导入包不是可安全解开的 ZIP")
            .detail(detail)
    })
}

fn backup_meta_path(
    layout: &LauncherLayout,
    instance_id: &str,
    backup_id: &str,
) -> LauncherResult<PathBuf> {
    if !paths::valid_component(backup_id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "备份 id 形状非法")
                .detail(format!("backupId={backup_id}")),
        );
    }
    Ok(layout
        .save_backups_dir(instance_id)?
        .join(format!("{backup_id}{META_SUFFIX}")))
}

fn backup_zip_path(
    layout: &LauncherLayout,
    instance_id: &str,
    backup_id: &str,
) -> LauncherResult<PathBuf> {
    if !paths::valid_component(backup_id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "备份 id 形状非法")
                .detail(format!("backupId={backup_id}")),
        );
    }
    Ok(layout
        .save_backups_dir(instance_id)?
        .join(format!("{backup_id}{ZIP_SUFFIX}")))
}

fn read_backup_meta(
    layout: &LauncherLayout,
    instance_id: &str,
    backup_id: &str,
) -> LauncherResult<Option<SaveBackupMeta>> {
    let meta = store::read_json::<SaveBackupMeta>(
        &backup_meta_path(layout, instance_id, backup_id)?,
        "存档备份元数据",
    )?;
    if let Some(meta) = meta.as_ref() {
        for file in &meta.files {
            content::guard_file_ref(&file.root_id, &file.path, "备份元数据")?;
        }
    }
    Ok(meta)
}

/// 一个根的**声明落点**（`game/{relativePath}`；不要求授权——列目录要用它）。
fn declared_root(
    instance: &StoredInstance,
    layout: &LauncherLayout,
    root_id: &str,
) -> LauncherResult<PathBuf> {
    let spec = instance
        .save_roots
        .iter()
        .find_map(|spec| {
            let parsed: content::ContentRootSpecDto = serde_json::from_value(spec.clone()).ok()?;
            (parsed.id == root_id).then_some(parsed)
        })
        .ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "实例里没有这个存档根")
                .detail(format!("rootId={root_id}"))
        })?;
    let relative = spec.relative_path.trim();
    let game_root = instance.game_root(layout)?;
    if relative.is_empty() {
        return Ok(game_root);
    }
    paths::resolve_relative(&game_root, relative)
}

/// 一个根在**本实例上**的真实落点：已授权就用授权目录，否则退回声明目录（只读用）。
fn read_root(
    instance: &StoredInstance,
    layout: &LauncherLayout,
    root_id: &str,
) -> LauncherResult<(PathBuf, bool)> {
    let approved = store::approved_write_root(layout, &instance.id, root_id)?;
    if instance.isolation == "copy" {
        return Ok((declared_root(instance, layout, root_id)?, true));
    }
    match approved {
        Some(path) => Ok((path, true)),
        None => Ok((declared_root(instance, layout, root_id)?, false)),
    }
}

/// 根下所有普通文件（posix 相对名 + 绝对路径 + 字节 + mtime；reparse point 不跟随）。
struct RootFile {
    relative: String,
    absolute: PathBuf,
    bytes: u64,
    mtime_ms: u64,
}

/// 存档根声明的 `format`。
fn save_root_format(spec: &serde_json::Value) -> Option<&str> {
    spec.get("format").and_then(serde_json::Value::as_str)
}

/// 该根里"什么算存档"（只用于存档列表展示）。
///
/// Emuera / EraUma 的 `sav/` 里混着游戏自己写的 `img*.png` 等附属文件（存档画面、
/// 运行产物），它们不是存档；只认 `.sav`。未声明格式的根不筛（整根都是存档）。
/// 备份 / 恢复 / 导出仍按整根处理，附属文件随存档一起保留。
fn is_save_entry(format: Option<&str>, relative: &str) -> bool {
    match format {
        Some("emuera") | Some("erauma") => relative
            .rsplit('/')
            .next()
            .map(|name| name.to_ascii_lowercase().ends_with(".sav"))
            .unwrap_or(false),
        _ => true,
    }
}

fn walk_root(root: &Path, warnings: &mut Vec<String>) -> Vec<RootFile> {
    let walked = crate::core::walk::walk_tree_lenient(root);
    let mut out = Vec::with_capacity(walked.files.len());
    let mut skipped = walked.skipped;
    for file in walked.files {
        let relative = file.relative.to_string_lossy().replace('\\', "/");
        if paths::normalize_relative(&relative).is_err() {
            skipped += 1;
            continue;
        }
        let mtime_ms = file
            .metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        out.push(RootFile {
            relative,
            absolute: file.absolute,
            bytes: file.metadata.len(),
            mtime_ms,
        });
    }
    if skipped > 0 {
        warnings.push(format!(
            "有 {skipped} 个文件无法纳入存档视图（路径非法 / 读不动），已跳过"
        ));
    }
    out.sort_by(|a, b| a.relative.cmp(&b.relative));
    out
}

/// 一条选择（`{rootId, path}`）→ (根落点, 目标绝对路径, posix 相对名)。
/// **只做相对名 + 根内前缀**，不接受绝对路径输入。
fn resolve_selection(
    instance: &StoredInstance,
    layout: &LauncherLayout,
    file: &SaveFileRefDto,
) -> LauncherResult<(PathBuf, PathBuf, String)> {
    let (root_path, _) = read_root(instance, layout, &file.root_id)?;
    let relative = paths::normalize_relative(&file.path)?;
    let target = paths::resolve_relative(&root_path, &relative)?;
    paths::assert_no_reparse_between(&root_path, &target)?;
    Ok((root_path, target, relative))
}

/// 选择集：空 = 全部根下全部文件。
fn collect_selection(
    instance: &StoredInstance,
    layout: &LauncherLayout,
    entries: Option<&Vec<SaveFileRefDto>>,
    warnings: &mut Vec<String>,
) -> LauncherResult<Vec<(String, String, PathBuf, u64)>> {
    let mut out: Vec<(String, String, PathBuf, u64)> = Vec::new();
    match entries {
        Some(list) if !list.is_empty() => {
            for file in list {
                let (_, target, relative) = resolve_selection(instance, layout, file)?;
                if !target.is_file() {
                    warnings.push(format!(
                        "选中的存档已不存在：{}/{}",
                        file.root_id, file.path
                    ));
                    continue;
                }
                let bytes = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
                out.push((file.root_id.clone(), relative, target, bytes));
            }
        }
        _ => {
            for spec in &instance.save_roots {
                let Some(root_id) = store::root_spec_id(spec) else {
                    continue;
                };
                // 备份 / 导出只**读**存档根：授权管的是写，读不受它约束（未授权也能备份）
                let (root_path, _) = read_root(instance, layout, root_id)?;
                if !root_path.is_dir() {
                    continue;
                }
                for file in walk_root(&root_path, warnings) {
                    out.push((
                        root_id.to_string(),
                        file.relative,
                        file.absolute,
                        file.bytes,
                    ));
                }
            }
        }
    }
    Ok(out)
}

/// 我们自己的备份 / 导出条目名也必须是**能再解回来**的名字（同一套条目闸）。
fn assert_entry_name(name: &str, limits: &StagingLimits) -> LauncherResult<()> {
    let problem = archive::entry_contract_problem(
        name,
        name.as_bytes(),
        Some(0x0800), // 我们写 UTF-8 名（bit 11 恒置位）
        limits.max_depth,
    );
    match problem {
        None => Ok(()),
        Some(code) => Err(LauncherErrorDto::new(
            ErrorCode::PathEscape,
            "这个存档文件的路径无法安全地打进备份 / 导出包",
        )
        .detail(format!("{name}（{code}）"))),
    }
}

/// 写一个 ZIP（条目名 → 源文件）。先写临时文件再 rename（不留半截包）。
fn write_zip(dest: &Path, entries: &[(String, PathBuf)]) -> LauncherResult<u64> {
    let parent = dest
        .parent()
        .ok_or_else(|| internal("导出落点没有父目录").detail(dest.display().to_string()))?;
    std::fs::create_dir_all(parent).map_err(|e| io_failure("创建导出目录", parent, &e))?;
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "saves".to_string());
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = parent.join(format!(
        ".{name}.{}-{}-{}.tmp",
        std::process::id(),
        unix_ms(),
        TMP_SEQ.fetch_add(1, Ordering::SeqCst) % 1000
    ));
    let outcome = (|| -> std::io::Result<u64> {
        let file = std::fs::File::create(&tmp)?;
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);
        for (entry, source) in entries {
            writer.start_file(entry.as_str(), options)?;
            let mut input = std::fs::File::open(source)?;
            std::io::copy(&mut input, &mut writer)?;
        }
        let file = writer.finish()?;
        file.sync_all()?;
        Ok(std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0))
    })();
    match outcome {
        Ok(bytes) => {
            std::fs::rename(&tmp, dest).map_err(|e| io_failure("落盘 ZIP", dest, &e))?;
            Ok(bytes)
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(io_failure("写 ZIP 临时文件", &tmp, &err))
        }
    }
}

pub fn list(host: &Arc<LauncherHost>, instance_id: &str) -> LauncherResult<SaveListingDto> {
    list_paged(host, instance_id, None, None)
}

/// 分页存档列表（IPC 命令入口；`list` 为不分页的内部/测试入口）。
pub fn list_paged(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    offset: Option<u64>,
    limit: Option<u64>,
) -> LauncherResult<SaveListingDto> {
    let layout = host.layout.clone();
    let instance = store::load_instance(&layout, instance_id)?;
    let mut warnings: Vec<String> = Vec::new();
    let mut entries: Vec<SaveEntryDto> = Vec::new();
    let mut roots: Vec<SaveRootStateDto> = Vec::new();
    for spec in &instance.save_roots {
        let Some(root_id) = store::root_spec_id(spec) else {
            continue;
        };
        let (root_path, approved) = read_root(&instance, &layout, root_id)?;
        roots.push(SaveRootStateDto {
            root_id: root_id.to_string(),
            approved,
            exists: root_path.is_dir(),
        });
        if !root_path.is_dir() {
            continue;
        }
        let format = save_root_format(spec);
        for file in walk_root(&root_path, &mut warnings) {
            if !is_save_entry(format, &file.relative) {
                continue;
            }
            let name = file
                .absolute
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            entries.push(SaveEntryDto {
                path: file.relative,
                root_id: root_id.to_string(),
                name,
                bytes: file.bytes,
                mtime_ms: file.mtime_ms,
            });
        }
    }
    entries.sort_by(|a, b| a.root_id.cmp(&b.root_id).then_with(|| a.path.cmp(&b.path)));
    let total = entries.len() as u64;
    let total_bytes = entries.iter().map(|entry| entry.bytes).sum();
    let limit = limit
        .unwrap_or(SAVE_LIST_DEFAULT_LIMIT)
        .clamp(1, SAVE_LIST_MAX_LIMIT);
    let offset = offset.unwrap_or(0).min(total);
    let page_end = (offset + limit).min(total);
    let page: Vec<SaveEntryDto> = entries
        .into_iter()
        .skip(offset as usize)
        .take((page_end - offset) as usize)
        .collect();
    Ok(SaveListingDto {
        entries: page,
        roots,
        warnings,
        source_pending: plan_source_changes(host, &instance)?.1.len() as u64,
        total,
        offset,
        limit,
        has_more: page_end < total,
        total_bytes,
    })
}

/// 源目录里、按实例声明的存档根收集到的文件（源根必须已批准）。
///
/// 导入实例时**故意不搬存档**（`overlay` 里一硬链接就把写回源目录的路打开了），
/// 所以玩家的存档还留在原目录。这条路径是显式动作：玩家要，才搬。
fn source_saves(
    host: &Arc<LauncherHost>,
    instance: &StoredInstance,
) -> LauncherResult<Vec<(String, RootFile)>> {
    let Some(raw) = instance.source_root.as_deref() else {
        return Ok(Vec::new());
    };
    let source_root = std::path::PathBuf::from(raw);
    if !source_root.is_dir() || !store::is_source_approved(&host.layout, &source_root)? {
        return Ok(Vec::new());
    }
    let limits = default_staging_limits()?;
    let mut out: Vec<(String, RootFile)> = Vec::new();
    for spec in &instance.save_roots {
        let Some(root_id) = store::root_spec_id(spec) else {
            continue;
        };
        let Some(relative) = store::root_spec_relative_path(spec) else {
            continue;
        };
        let relative = relative.trim();
        if relative.is_empty() {
            // 存档根落在游戏根上：整棵树都算存档，那是误配，不做批量搬运。
            continue;
        }
        let root = match paths::resolve_relative(&source_root, relative) {
            Ok(path) => path,
            Err(_) => continue,
        };
        if !root.is_dir() {
            continue;
        }
        let mut warnings = Vec::new();
        for file in walk_root(&root, &mut warnings) {
            let entry = format!("{root_id}/{}", file.relative);
            if assert_entry_name(&entry, &limits).is_err() {
                continue;
            }
            out.push((root_id.to_string(), file));
        }
    }
    Ok(out)
}

/// 源存档搬进来时真正要写的那些（跟实例里一模一样的不算）。
///
/// `list` 只用它的条数当好读数：搬完就归零，按钮自己消失。
fn plan_source_changes(
    host: &Arc<LauncherHost>,
    instance: &StoredInstance,
) -> LauncherResult<(u64, Vec<(PathBuf, RootFile)>)> {
    let mut skipped = 0u64;
    let mut changes: Vec<(PathBuf, RootFile)> = Vec::new();
    for (root_id, file) in source_saves(host, instance)? {
        let (target_root, _) = read_root(instance, &host.layout, &root_id)?;
        let relative = paths::normalize_relative(&file.relative)?;
        let target = paths::resolve_relative(&target_root, &relative)?;
        if target.is_file() {
            // 只比 size + mtime：存档页每次刷新都跑这里，不该为了「显示几个能取回」
            // 把两侧文件全哈希一遍。存档一写 mtime 必变，够判。
            let same = std::fs::metadata(&target)
                .map(|meta| {
                    meta.len() == file.bytes
                        && meta
                            .modified()
                            .ok()
                            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as u64)
                            == Some(file.mtime_ms)
                })
                .unwrap_or(false);
            if same {
                skipped += 1;
                continue;
            }
        }
        changes.push((target, file));
    }
    Ok((skipped, changes))
}

/// 把源目录的存档搬进实例（先给当前存档留一份 `pre-restore` 备份）。
///
/// 写就写实例自己的那份：`overlay/`（或 `copy/` 的 `game/`），绝不落源目录。
/// 覆盖前先 unlink —— 目标若是硬链接，原地写会改到基座/源目录那份上（§1.4）。
pub fn adopt_source_saves(
    host: &Arc<LauncherHost>,
    instance_id: &str,
) -> LauncherResult<SourceAdoptDto> {
    let layout = host.layout.clone();
    let instance = store::load_instance(&layout, instance_id)?;
    if instance.isolation == "shared" {
        return Err(LauncherErrorDto::new(
            ErrorCode::SourceNotApproved,
            "这个实例直接跑在源目录上，不能把存档再搬进去",
        )
        .detail(format!("isolation={}", instance.isolation)));
    }
    // 写入实例的存档根之前先停稳游戏：运行中覆盖/换硬链会撞上游戏自己的写句柄。
    content::ensure_stopped(host, instance_id)?;
    let (skipped, changes) = plan_source_changes(host, &instance)?;
    if changes.is_empty() {
        return Ok(SourceAdoptDto {
            adopted: 0,
            skipped,
            backup_id: None,
        });
    }
    // 覆盖别人的存档之前，先把现在这份收起来：恢复永远有退路。
    let backup_id = match list(host, instance_id) {
        Ok(listing) if !listing.entries.is_empty() => create_backup(
            host,
            &instance,
            Some("取回源存档之前".to_string()),
            "pre-restore",
            None,
        )
        .ok()
        .map(|backup| backup.id),
        _ => None,
    };

    let mut adopted = 0u64;
    for (target, file) in changes {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| crate::core::error::io_failure("创建存档目录", parent, &err))?;
        }
        if target.is_file() {
            // 覆盖前先 unlink：目标可能是指向基座的硬链接，原地写会改到别人的文件。
            std::fs::remove_file(&target)
                .map_err(|err| crate::core::error::io_failure("替换存档文件", &target, &err))?;
        }
        std::fs::copy(&file.absolute, &target)
            .map_err(|err| crate::core::error::io_failure("复制存档文件", &file.absolute, &err))?;
        adopted += 1;
    }
    host.emit_instance_change("state", instance_id);
    Ok(SourceAdoptDto {
        adopted,
        skipped,
        backup_id,
    })
}

/// 导出（落点由原生对话框给；`dest` 是对话框返回值，这里只写、不再当参数传回来）。
pub fn export_to(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    req: SaveExportRequestDto,
    dest: &Path,
) -> LauncherResult<()> {
    let layout = host.layout.clone();
    let instance = store::load_instance(&layout, instance_id)?;
    let limits = default_staging_limits()?;
    let mut warnings: Vec<String> = Vec::new();
    let selection = collect_selection(&instance, &layout, req.entries.as_ref(), &mut warnings)?;
    if selection.is_empty() {
        return Err(
            LauncherErrorDto::new(ErrorCode::Internal, "没有可导出的存档文件")
                .detail(format!("instance={instance_id}")),
        );
    }
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for (root_id, relative, absolute, _) in selection {
        let name = format!("{root_id}/{relative}");
        assert_entry_name(&name, &limits)?;
        entries.push((name, absolute));
    }
    write_zip(dest, &entries)?;
    Ok(())
}

pub fn suggested_export_name(host: &Arc<LauncherHost>, instance_id: &str) -> String {
    let name = store::load_instance(&host.layout, instance_id)
        .map(|instance| instance.name)
        .unwrap_or_else(|_| instance_id.to_string());
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    format!(
        "{}-saves-{}.zip",
        safe.trim(),
        super::session_stamp().to_lowercase()
    )
}

/// 测试用：给实例登记一个存档根（只写清单，不碰批准表）。
#[cfg(test)]
pub(crate) fn set_save_roots(
    layout: &LauncherLayout,
    instance_id: &str,
    roots: Vec<serde_json::Value>,
) -> LauncherResult<()> {
    let mut instance = store::load_instance(layout, instance_id)?;
    instance.save_roots = roots;
    store::save_instance(layout, &instance)
}
