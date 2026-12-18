//! 数据根：把实例、基座、缓存这些 GB 级文件挪出 Roaming AppData。
//!
//! 两棵根的分工：
//! - `config_root`（`%APPDATA%\<bundle>\launcher`）：只放 `storage.json` 与 `window.json`；
//! - 数据根：`instances/`、`games/`、`install/`、`cache/`……全部大件。
//!
//! 首次启动的决策只有三条：
//! 1. `storage.json` 指向哪里就用哪里（坏指针 fail-closed，不静默退回 C 盘）；
//! 2. 旧布局已有数据 → 原地采纳为数据根，只补指针，不搬文件；
//! 3. 全新安装 → 选系统盘之外剩余空间最大的固定盘下的 `BakaLauncher`。
//!
//! 迁移（`migrate`）只做一件事：逐个顶层条目 `rename`；跨卷时复制到 `.baka-moving`
//! 并校验文件数/字节数，成功后才删源目录。指针最后写——中途失败，旧根仍然完整。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use super::lease;
use super::paths::{self, LauncherLayout};
use super::store;
use super::LauncherHost;
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};

/// 数据根指针；只写在配置根，永远不跟着数据搬家。
pub const STORAGE_FILE: &str = "storage.json";
/// 迁移台账：进程在搬家中途被杀时，下次启动靠它把已经搬走的条目搬回去。
const MIGRATION_FILE: &str = "storage-migration.json";
const STORAGE_SCHEMA_VERSION: u32 = 2;
/// 盘点缓存：库页反复挂载不该把 5 GB 目录重扫一遍。15 s 足够新鲜，
/// 清理/迁移后立即失效，不靠轮询。
const STATE_TTL: Duration = Duration::from_secs(15);

/// 会跟着数据根走的顶层条目。`window.json` 与 `storage.json` 不在其中。
/// `updates/` 是自更新状态与安装包归档（状态里只存相对文件名，路径按新根重推），
/// 不跟着走会在旧根留下整包、新根丢掉更新记忆。
const MOVABLE: [&str; 13] = [
    paths::INSTANCES_DIR,
    paths::GAMES_DIR,
    paths::INSTALL_DIR,
    paths::TRASH_DIR,
    paths::CACHE_DIR,
    "catalog",
    paths::RUNTIME_DIR,
    paths::PROJECT_STAGING_DIR,
    paths::WORKSHOP_DIR,
    paths::UPDATES_DIR,
    paths::REGISTRY_FILE,
    paths::APPROVALS_FILE,
    "task-history.json",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StorageConfig {
    schema_version: u32,
    data_root: String,
    /// 首次自动选盘为 false；玩家点过迁移后为 true，界面据此收起“自动选择”提示。
    #[serde(default)]
    chosen_by_user: bool,
}

#[derive(Clone)]
struct CachedState {
    data_root: PathBuf,
    config_root: PathBuf,
    chosen_by_user: bool,
    at: Instant,
    dto: StorageStateDto,
}

static STATE_CACHE: OnceLock<Mutex<Option<CachedState>>> = OnceLock::new();

fn state_cache() -> &'static Mutex<Option<CachedState>> {
    STATE_CACHE.get_or_init(|| Mutex::new(None))
}

/// 本次进程启动时处理掉的上次迁移中断结论；`state()` 把它带进盘点 DTO，
/// 库页据此显示可操作横幅，而不是让自动回滚静默发生。
static RECOVERY: OnceLock<Mutex<Option<StorageRecoveryDto>>> = OnceLock::new();

fn recovery_slot() -> &'static Mutex<Option<StorageRecoveryDto>> {
    RECOVERY.get_or_init(|| Mutex::new(None))
}

fn set_recovery(value: Option<StorageRecoveryDto>) {
    *recovery_slot()
        .lock()
        .unwrap_or_else(|err| err.into_inner()) = value;
}

fn recovery_snapshot() -> Option<StorageRecoveryDto> {
    recovery_slot()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clone()
}

/// 测试隔离：每个用例开始前清掉进程级恢复结论。
#[cfg(test)]
pub(crate) fn reset_recovery_for_tests() {
    set_recovery(None);
}

/// 清理/迁移改过盘之后调用；下次盘点必须重扫。
pub fn invalidate_state() {
    *state_cache().lock().unwrap_or_else(|err| err.into_inner()) = None;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MigrationJournal {
    schema_version: u32,
    from: String,
    to: String,
    entries: Vec<String>,
}

/// 解析结果：布局 + 是否仍沿用旧布局（数据根 == 配置根）。
pub struct ResolvedRoot {
    pub layout: LauncherLayout,
    pub legacy: bool,
    /// 本次启动处理掉的上次迁移中断（已回滚 / 已提交）；无台账时为 `None`。
    pub recovery: Option<StorageRecoveryDto>,
}

/// 一块落点的体积读数（逻辑字节；硬链接会重复计，只用于展示）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageAreaDto {
    pub id: String,
    pub bytes: u64,
    pub files: u64,
}

/// 启动时发现上次迁移没走完后的恢复结论，给库页一条可操作提示。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageRecoveryDto {
    /// `rolledBack`：中断的迁移已自动搬回原根；`committed`：指针已切到新根，仅清理残留台账。
    pub kind: String,
    pub from: String,
    pub to: String,
    pub entries: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStateDto {
    pub data_root: String,
    pub config_root: String,
    /// 数据根仍与配置根同处 AppData（旧布局，需要迁移）。
    pub legacy: bool,
    /// 数据根是玩家自己选的（否则是首次启动自动选盘）。
    pub chosen_by_user: bool,
    pub on_system_drive: bool,
    pub total_bytes: u64,
    pub total_files: u64,
    pub areas: Vec<StorageAreaDto>,
    /// 本次启动处理掉的上次迁移中断（已回滚 / 已提交）；无则为 `None`。
    pub recovery: Option<StorageRecoveryDto>,
}

/// 首屏存储条元数据：只读指针与内存恢复结论，**不含占用字节**。
/// 占用统计是全树 WalkDir，首屏不自动跑；玩家显式点开「查看占用」才走 [`state`]。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageMetaDto {
    pub data_root: String,
    pub config_root: String,
    pub legacy: bool,
    pub chosen_by_user: bool,
    pub on_system_drive: bool,
    pub recovery: Option<StorageRecoveryDto>,
}

/// 清理回执里的一条：删掉了什么、多大。
///
/// `kind` 只用来分组（`orphan` / `transaction` / `staging`），`name` 是相对数据根的
/// 展示名——回执的用处就是让玩家能对着目录核对，所以名字必须是真名字，不是序号。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanEntryDto {
    pub kind: String,
    pub name: String,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanReportDto {
    pub bytes: u64,
    pub files: u64,
    pub orphans: u32,
    pub snapshots: u32,
    pub staging: u32,
    /// 逐条明细，按删的顺序；界面拿它给玩家核对。
    pub entries: Vec<CleanEntryDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationReportDto {
    pub data_root: String,
    pub bytes: u64,
    pub files: u64,
    pub entries: u32,
}

/* ------------------------------- 根解析 ------------------------------- */

pub fn resolve(config_root: &Path) -> LauncherResult<ResolvedRoot> {
    std::fs::create_dir_all(config_root)
        .map_err(|err| io_failure("创建配置目录", config_root, &err))?;
    let recovery = recover_migration(config_root)?;

    let pointer = config_root.join(STORAGE_FILE);
    if let Some(config) = store::read_json::<StorageConfig>(&pointer, "数据目录")? {
        // 未来版本指针不能当当前配置使用：它可能指向本机不认识的根布局，静默接受会把
        // 玩家数据当空库；明确拒绝启动，且绝不回写降级。
        if config.schema_version > STORAGE_SCHEMA_VERSION {
            return Err(unsupported_schema(
                "数据目录指针",
                &pointer,
                config.schema_version,
                STORAGE_SCHEMA_VERSION,
            ));
        }
        let data_root = validate_absolute_root(&config.data_root)?;
        // 旧指针只缺 `chosenByUser`，原地升版；不重写数据根，也不把玩家选择误判成自动。
        if config.schema_version < STORAGE_SCHEMA_VERSION {
            write_pointer(config_root, &data_root, config.chosen_by_user)?;
        }
        let legacy = same_path(&data_root, config_root);
        return Ok(ResolvedRoot {
            layout: LauncherLayout::with_roots(config_root, &data_root),
            legacy,
            recovery,
        });
    }

    let legacy = config_root.join(paths::REGISTRY_FILE).exists()
        || config_root.join(paths::INSTANCES_DIR).is_dir();
    let data_root = if legacy {
        config_root.to_path_buf()
    } else {
        crate::platform::fs::suggested_data_root()
    };
    write_pointer(config_root, &data_root, false)?;
    Ok(ResolvedRoot {
        layout: LauncherLayout::with_roots(config_root, &data_root),
        legacy,
        recovery,
    })
}

/// 上次迁移没走完：指针已经指向新根 = 已提交，只差删台账；否则把搬走的条目搬回。
///
/// 成功恢复时返回结论并写入进程级槽位，供 `state()` 带给库页横幅；
/// 没有台账返回 `None`（同时清掉上一进程/测试残留的结论）。
fn recover_migration(config_root: &Path) -> LauncherResult<Option<StorageRecoveryDto>> {
    let journal_path = config_root.join(MIGRATION_FILE);
    let Some(journal) = store::read_json::<MigrationJournal>(&journal_path, "迁移台账")? else {
        set_recovery(None);
        return Ok(None);
    };
    // 未来台账的 from/to/entries 形状本机无法证明：误判成「已提交」会删台账，误判成
    // 「未完成」会按未知条目回滚。fail-closed，不自动提交也不自动回滚。
    if journal.schema_version > STORAGE_SCHEMA_VERSION {
        return Err(unsupported_schema(
            "迁移台账",
            &journal_path,
            journal.schema_version,
            STORAGE_SCHEMA_VERSION,
        ));
    }
    let pointer = store::read_json::<StorageConfig>(&config_root.join(STORAGE_FILE), "数据目录")?
        .map(|config| PathBuf::from(config.data_root));
    if pointer
        .as_deref()
        .map_or(false, |root| same_path(root, &PathBuf::from(&journal.to)))
    {
        let _ = std::fs::remove_file(&journal_path);
        let recovery = StorageRecoveryDto {
            kind: "committed".to_string(),
            from: journal.from.clone(),
            to: journal.to.clone(),
            entries: journal.entries.len() as u32,
        };
        set_recovery(Some(recovery.clone()));
        return Ok(Some(recovery));
    }

    let problems = rollback_migration(
        &PathBuf::from(&journal.from),
        &PathBuf::from(&journal.to),
        &journal.entries,
    );
    if problems.is_empty() {
        let _ = std::fs::remove_file(&journal_path);
        let recovery = StorageRecoveryDto {
            kind: "rolledBack".to_string(),
            from: journal.from.clone(),
            to: journal.to.clone(),
            entries: journal.entries.len() as u32,
        };
        set_recovery(Some(recovery.clone()));
        return Ok(Some(recovery));
    }
    Err(internal("上次数据迁移未完成，自动回滚失败").detail(problems.join("；")))
}

/// 未来版本持久化对象的统一拒绝：稳定错误码 + 路径/版本细节，不把未来数据当默认值。
fn unsupported_schema(what: &str, path: &Path, found: u32, supported: u32) -> LauncherErrorDto {
    LauncherErrorDto::new(
        ErrorCode::SchemaUnsupported,
        format!("{what}版本高于本应用支持的版本，请升级应用"),
    )
    .detail(format!(
        "{}：schemaVersion={}（本机支持 {}）",
        path.display(),
        found,
        supported
    ))
}

fn write_pointer(config_root: &Path, data_root: &Path, chosen_by_user: bool) -> LauncherResult<()> {
    store::write_json(
        &config_root.join(STORAGE_FILE),
        &StorageConfig {
            schema_version: STORAGE_SCHEMA_VERSION,
            data_root: data_root.to_string_lossy().to_string(),
            chosen_by_user,
        },
    )
}

fn validate_absolute_root(raw: &str) -> LauncherResult<PathBuf> {
    let path = normalize_root(&PathBuf::from(raw));
    let shown = path.to_string_lossy();
    if raw.trim().is_empty() || !path.is_absolute() {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "数据目录不是绝对路径")
                .detail(raw.to_string()),
        );
    }
    if shown.starts_with(r"\\") {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "数据目录不能是网络路径")
                .detail(raw.to_string()),
        );
    }
    if path.parent().is_none() {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "数据目录不能是盘符根目录")
                .detail(raw.to_string()),
        );
    }
    if path.exists() && !path.is_dir() {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "数据目录不是文件夹")
                .detail(raw.to_string()),
        );
    }
    Ok(path)
}

/// 去掉 Windows verbatim 前缀的实现在 `platform::fs`：这是平台事实，不是存储逻辑。
fn normalize_root(path: &Path) -> PathBuf {
    crate::platform::fs::normalize_root(path)
}

fn same_path(left: &Path, right: &Path) -> bool {
    paths::path_has_prefix(left, right) && paths::path_has_prefix(right, left)
}

/* ------------------------------- 盘点 ------------------------------- */

pub fn state(layout: &LauncherLayout) -> StorageStateDto {
    // 指针只有几十字节，读它比缓存失效漏判便宜：玩家改过盘但数据根本身没变时，
    // 也要让「自动选择」提示立刻消失。
    let chosen_by_user =
        store::read_json::<StorageConfig>(&layout.config_root().join(STORAGE_FILE), "数据目录")
            .ok()
            .flatten()
            .map(|config| config.chosen_by_user)
            .unwrap_or(false);
    {
        let cache = state_cache().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(hit) = cache.as_ref() {
            if hit.data_root == layout.root()
                && hit.config_root == layout.config_root()
                && hit.chosen_by_user == chosen_by_user
                && hit.at.elapsed() < STATE_TTL
            {
                return hit.dto.clone();
            }
        }
    }
    let dto = compute_state(layout, chosen_by_user);
    *state_cache().lock().unwrap_or_else(|err| err.into_inner()) = Some(CachedState {
        data_root: layout.root().to_path_buf(),
        config_root: layout.config_root().to_path_buf(),
        chosen_by_user,
        at: Instant::now(),
        dto: dto.clone(),
    });
    dto
}

/// 首屏存储条元数据：只读几十字节指针 + 内存恢复结论，不做任何目录遍历。
/// 占用字节/文件数由玩家显式触发 [`state`] 全树盘点，避免首屏随文件数线性扫盘。
pub fn meta(layout: &LauncherLayout) -> StorageMetaDto {
    let chosen_by_user =
        store::read_json::<StorageConfig>(&layout.config_root().join(STORAGE_FILE), "数据目录")
            .ok()
            .flatten()
            .map(|config| config.chosen_by_user)
            .unwrap_or(false);
    StorageMetaDto {
        data_root: layout.root().to_string_lossy().to_string(),
        config_root: layout.config_root().to_string_lossy().to_string(),
        legacy: same_path(layout.root(), layout.config_root()),
        chosen_by_user,
        on_system_drive: is_on_system_drive(layout.root()),
        recovery: recovery_snapshot(),
    }
}

fn compute_state(layout: &LauncherLayout, chosen_by_user: bool) -> StorageStateDto {
    let mut areas = Vec::new();
    let covered = [
        paths::INSTANCES_DIR,
        paths::GAMES_DIR,
        paths::TRASH_DIR,
        paths::CACHE_DIR,
    ];
    // webview/ 是 WebView2 渲染进程自己的 profile/缓存（bootstrap 用 data_directory 指入）：
    // 迁移 MOVABLE 不含它、storage::clean 也不清理它，属可再生成的浏览器缓存而非启动器数据。
    // 把它算进「启动器占用」会给出一个既不能迁移、也不能清理的误导性数字；webview-assets/
    // 是签名热更资源，仍属启动器管理数据，照常统计。
    const SKIP_TOP_LEVEL: &[&str] = &["webview"];
    for (id, name) in [
        ("instances", paths::INSTANCES_DIR),
        ("games", paths::GAMES_DIR),
        ("trash", paths::TRASH_DIR),
        ("cache", paths::CACHE_DIR),
    ] {
        let (bytes, files) = scan_bytes(&layout.root().join(name));
        areas.push(StorageAreaDto {
            id: id.to_string(),
            bytes,
            files,
        });
    }
    let mut other = (0u64, 0u64);
    if let Ok(entries) = std::fs::read_dir(layout.root()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if covered.contains(&name.as_str()) || SKIP_TOP_LEVEL.contains(&name.as_str()) {
                continue;
            }
            let (bytes, files) = scan_bytes(&entry.path());
            other.0 = other.0.saturating_add(bytes);
            other.1 = other.1.saturating_add(files);
        }
    }
    areas.push(StorageAreaDto {
        id: "other".to_string(),
        bytes: other.0,
        files: other.1,
    });
    let total_bytes = areas.iter().map(|area| area.bytes).sum();
    let total_files = areas.iter().map(|area| area.files).sum();
    StorageStateDto {
        data_root: layout.root().to_string_lossy().to_string(),
        config_root: layout.config_root().to_string_lossy().to_string(),
        legacy: same_path(layout.root(), layout.config_root()),
        chosen_by_user,
        on_system_drive: is_on_system_drive(layout.root()),
        total_bytes,
        total_files,
        areas,
        recovery: recovery_snapshot(),
    }
}

pub(crate) fn scan_bytes(root: &Path) -> (u64, u64) {
    // 根可能是顶层散文件（other 区逐项扫）：WalkDir 会把它当一条记录，这里同样处理。
    match std::fs::symlink_metadata(root) {
        Ok(meta) if meta.is_file() => return (meta.len(), 1),
        Ok(meta) if !meta.is_dir() => return (0, 0),
        _ => {}
    }
    // 目录级并行遍历 + 复用 DirEntry 元数据：71k 文件的全盘盘点从 7 s 级压到亚秒级。
    let tree = crate::core::walk::walk_tree_lenient(root);
    let files = tree.files.len() as u64;
    let bytes = tree.files.iter().fold(0u64, |total, file| {
        total.saturating_add(file.metadata.len())
    });
    (bytes, files)
}

/// 系统盘判定在 `platform::fs`：盘符是 Windows 概念，非 Windows 恒 false。
fn is_on_system_drive(path: &Path) -> bool {
    crate::platform::fs::is_on_system_drive(path)
}

/* ------------------------------- 迁移 ------------------------------- */

/// 迁移前闸：没有实例在跑、没有别的任务在排队/执行。
///
/// `ignore` 给迁移任务自己用——它已经在任务表里，不能把自己判成忙。
pub fn ensure_idle(host: &LauncherHost) -> LauncherResult<()> {
    ensure_idle_except(host, None)
}

pub(crate) fn ensure_idle_except(host: &LauncherHost, ignore: Option<&str>) -> LauncherResult<()> {
    if !host.running_map().is_empty() {
        return Err(
            LauncherErrorDto::new(ErrorCode::InstanceBusy, "还有实例在运行，不能迁移")
                .detail("先停止所有游戏再试"),
        );
    }
    let tasks = host.tasks.lock().unwrap_or_else(|err| err.into_inner());
    if tasks.iter().any(|(id, slot)| {
        Some(id.as_str()) != ignore && matches!(slot.dto.state.as_str(), "queued" | "running")
    }) {
        return Err(
            LauncherErrorDto::new(ErrorCode::TaskBusy, "还有任务在执行，不能迁移")
                .detail("等任务结束后再试"),
        );
    }
    Ok(())
}

/// 把当前数据根整体搬到 `target`。调用方必须先确认没有实例在跑、没有活跃任务。
///
/// `progress(done_bytes, total_bytes)` 只做展示：跨卷复制按文件累加，同卷 rename
/// 按顶层条目一次性累加；不参与任何判定。
pub fn migrate<F>(
    host: &LauncherHost,
    target: &Path,
    mut progress: F,
) -> LauncherResult<MigrationReportDto>
where
    F: FnMut(u64, u64),
{
    let from = host.layout.root().to_path_buf();
    let target = normalize_root(target);
    validate_target(&from, host.layout.config_root(), &target)?;
    // 迁移要搬走整棵数据根，任何持共享租约的任务都必须先结束。
    let _exclusive = lease::exclusive(&host.layout)?.ok_or_else(lease::busy)?;
    std::fs::create_dir_all(&target).map_err(|err| io_failure("创建数据目录", &target, &err))?;
    // 上次跨卷复制留下的半成品可以安全丢弃：源目录在提交前一直没动。
    if let Ok(entries) = std::fs::read_dir(&target) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .ends_with(".baka-moving")
            {
                let _ = remove_path(&entry.path());
            }
        }
    }
    if let Ok(mut entries) = std::fs::read_dir(&target) {
        if entries.next().is_some() {
            return Err(
                LauncherErrorDto::new(ErrorCode::PathEscape, "目标目录不是空的")
                    .detail(target.display().to_string()),
            );
        }
    }

    let mut entries: Vec<(String, u64, u64)> = Vec::new();
    for name in MOVABLE {
        let path = from.join(name);
        if !path.exists() {
            continue;
        }
        let (bytes, files) = scan_bytes(&path);
        entries.push((name.to_string(), bytes, files));
    }
    let names: Vec<String> = entries.iter().map(|(name, _, _)| name.clone()).collect();
    let total_bytes: u64 = entries.iter().map(|(_, bytes, _)| *bytes).sum();
    let total_files: u64 = entries.iter().map(|(_, _, files)| *files).sum();
    progress(0, total_bytes);
    let journal = MigrationJournal {
        schema_version: STORAGE_SCHEMA_VERSION,
        from: from.to_string_lossy().to_string(),
        to: target.to_string_lossy().to_string(),
        entries: names.clone(),
    };
    store::write_json(&host.layout.config_root().join(MIGRATION_FILE), &journal)?;

    let mut moved = 0u32;
    let mut done = 0u64;
    for (name, bytes, _) in &entries {
        let mut advance = |copied: u64| {
            done = done.saturating_add(copied);
            progress(done.min(total_bytes), total_bytes);
        };
        if let Err(err) =
            move_entry_with(&from.join(name), &target.join(name), *bytes, &mut advance)
        {
            let problems = rollback_migration(&from, &target, &names);
            let detail = if problems.is_empty() {
                format!("已回滚 {} 项", moved)
            } else {
                format!("回滚未完成：{}", problems.join("；"))
            };
            return Err(err.detail(detail));
        }
        moved += 1;
    }
    if let Err(err) = write_pointer(host.layout.config_root(), &target, true) {
        let problems = rollback_migration(&from, &target, &names);
        let detail = if problems.is_empty() {
            "指针写入失败，已回滚".to_string()
        } else {
            format!("指针写入失败，回滚未完成：{}", problems.join("；"))
        };
        return Err(err.detail(detail));
    }
    let _ = std::fs::remove_file(host.layout.config_root().join(MIGRATION_FILE));
    invalidate_state();
    Ok(MigrationReportDto {
        data_root: target.to_string_lossy().to_string(),
        bytes: total_bytes,
        files: total_files,
        entries: moved,
    })
}

/// 尽力回滚到原数据根：按条目在「复制暂存 / 已提交 / 删源」三个中断点分别恢复，再清掉未提交暂存。
/// 返回没恢复成的条目说明。
fn rollback_migration(from: &Path, to: &Path, entries: &[String]) -> Vec<String> {
    let mut problems = Vec::new();
    for name in entries {
        let source = from.join(name);
        let committed = to.join(name);
        if !committed.exists() {
            // 目标没有正式副本：复制阶段被杀（源未动），或该条目尚未处理（源也在），都无需搬回。
            continue;
        }
        if !source.exists() {
            // 已提交到目标、源已整体删除：把完整副本搬回原根。
            if let Err(err) = move_entry(&committed, &source) {
                problems.push(format!("{name}：{}", err.message));
            }
            continue;
        }
        // 目标有校验过的完整副本、源仍在（可能在删源阶段被删了一部分）：
        // 只把源缺失的文件合并回来，绝不覆盖源里现存文件，再删掉目标副本。
        if let Err(err) = merge_missing_tree(&committed, &source) {
            problems.push(format!("{name}：{}", err.message));
        } else if let Err(err) = remove_path(&committed) {
            problems.push(format!("{name}：合并后清理目标副本失败（{err}）"));
        }
    }
    cleanup_orphan_staging(to, &mut problems);
    problems
}

/// 把已提交目标副本里、源目录缺失的文件补回源；源已存在的文件一律不覆盖。
/// 用于「rename 提交完成、删源途中被杀」的分裂脑恢复：目标是校验过的完整副本，源可能被删了一部分。
fn merge_missing_tree(target: &Path, source: &Path) -> LauncherResult<()> {
    if target.is_file() {
        if source.exists() {
            return Ok(());
        }
        if let Some(parent) = source.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| io_failure("创建恢复文件父目录", parent, &err))?;
        }
        std::fs::copy(target, source).map_err(|err| io_failure("恢复迁移文件", source, &err))?;
        return Ok(());
    }
    std::fs::create_dir_all(source).map_err(|err| io_failure("创建恢复目录", source, &err))?;
    for entry in WalkDir::new(target).follow_links(false) {
        let entry = entry.map_err(|err| {
            internal("遍历恢复副本失败").detail(format!("{}：{err}", target.display()))
        })?;
        let relative = match entry.path().strip_prefix(target) {
            Ok(relative) => relative,
            Err(_) => continue,
        };
        if relative.as_os_str().is_empty() {
            continue;
        }
        if entry.file_type().is_symlink() {
            return Err(LauncherErrorDto::new(
                ErrorCode::PathEscape,
                "数据目录含符号链接，无法恢复",
            )
            .detail(entry.path().display().to_string()));
        }
        let dest = source.join(relative);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&dest)
                .map_err(|err| io_failure("创建恢复子目录", &dest, &err))?;
        } else if entry.file_type().is_file() {
            if dest.exists() {
                continue; // 删源阶段只删不改；现存源文件保留，避免覆盖迁移期间的更新。
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| io_failure("创建恢复文件父目录", parent, &err))?;
            }
            std::fs::copy(entry.path(), &dest)
                .map_err(|err| io_failure("恢复迁移文件", &dest, &err))?;
        }
    }
    Ok(())
}

/// 进程在跨卷复制中途被杀：目标根会残留 `.{条目}.baka-moving` 未提交暂存目录。
/// 它们从不参与提交（提交是 rename 成正式条目），回滚时直接清掉，避免在玩家选定的目标盘留下 GB 级孤儿。
fn cleanup_orphan_staging(target_root: &Path, problems: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(target_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with('.') || !name.ends_with(".baka-moving") {
            continue;
        }
        if let Err(err) = remove_path(&entry.path()) {
            problems.push(format!("{name}：清理未完成暂存失败（{err}）"));
        }
    }
}

fn validate_target(from: &Path, config_root: &Path, target: &Path) -> LauncherResult<()> {
    // 先归一：对话框/canonical 给的 `\\?\D:\…` 与数据根的 `D:\…` 是同一目录，
    // 不归一的话不只判 UNC 会误报，下面的「同一目录」「互相嵌套」两道闸会双双失效。
    let target = crate::platform::fs::normalize_root(target);
    let target = target.as_path();
    if !target.is_absolute() {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "目标目录不是绝对路径")
                .detail(target.display().to_string()),
        );
    }
    if paths::is_network_path(target) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "目标目录不能是网络路径")
                .detail(target.display().to_string()),
        );
    }
    if target.parent().is_none() {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "不能把盘符根目录当数据目录")
                .detail(target.display().to_string()),
        );
    }
    if same_path(from, target) || same_path(config_root, target) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "目标目录就是当前数据目录")
                .detail(target.display().to_string()),
        );
    }
    if paths::path_has_prefix(from, target) || paths::path_has_prefix(target, from) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "目标目录不能互相嵌套").detail(format!(
                "from={} target={}",
                from.display(),
                target.display()
            )),
        );
    }
    paths::assert_not_reparse(target)?;
    Ok(())
}

fn move_entry(from: &Path, to: &Path) -> LauncherResult<()> {
    move_entry_with(from, to, 0, &mut |_| {})
}

fn move_entry_with(
    from: &Path,
    to: &Path,
    entry_bytes: u64,
    on_bytes: &mut dyn FnMut(u64),
) -> LauncherResult<()> {
    if to.exists() {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "目标位置已有同名数据")
                .detail(to.display().to_string()),
        );
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| io_failure("创建目标父目录", parent, &err))?;
    }
    // 跨卷时不试 `rename`：Windows 对目录跨卷可能返回 ERROR_ACCESS_DENIED 而不是
    // ERROR_NOT_SAME_DEVICE（本机 C: → D: 实测 os error 5），只认错误码会误报成"拒绝访问"。
    if crate::platform::fs::same_volume(from, to) {
        match std::fs::rename(from, to) {
            Ok(()) => {
                on_bytes(entry_bytes);
                return Ok(());
            }
            Err(err) if crate::platform::fs::is_cross_device(&err) => {}
            Err(err) => return Err(io_failure("移动数据目录", from, &err)),
        }
    }
    move_across_volumes(from, to, on_bytes)
}

fn move_across_volumes(
    from: &Path,
    to: &Path,
    on_bytes: &mut dyn FnMut(u64),
) -> LauncherResult<()> {
    let staging = to.with_file_name(format!(
        ".{}.baka-moving",
        to.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "data".to_string())
    ));
    let _ = remove_path(&staging);

    // 顶层文件条目（registry.json 等）：copy_tree 按目录遍历会跳过根文件本身，
    // 暂存会是空目录、长度校验必失败。文件走单文件复制 + 长度校验 + 改名提交。
    if from.is_file() {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| io_failure("创建目标父目录", parent, &err))?;
        }
        std::fs::copy(from, &staging).map_err(|err| io_failure("复制迁移文件", &staging, &err))?;
        let source_len = std::fs::metadata(from).map(|meta| meta.len()).unwrap_or(0);
        let copied_len = std::fs::metadata(&staging)
            .map(|meta| meta.len())
            .unwrap_or(0);
        if source_len != copied_len {
            let _ = remove_path(&staging);
            return Err(
                LauncherErrorDto::new(ErrorCode::Internal, "复制校验失败，原文件未动")
                    .detail(format!("src={source_len}B dst={copied_len}B")),
            );
        }
        std::fs::rename(&staging, to).map_err(|err| io_failure("提交迁移文件", to, &err))?;
        std::fs::remove_file(from).map_err(|err| io_failure("删除旧数据文件", from, &err))?;
        on_bytes(source_len);
        return Ok(());
    }

    copy_tree(from, &staging, on_bytes)?;
    let source = scan_bytes(from);
    let copied = scan_bytes(&staging);
    if source != copied {
        let _ = remove_path(&staging);
        return Err(
            LauncherErrorDto::new(ErrorCode::Internal, "复制校验失败，原目录未动").detail(format!(
                "src={}B/{}f dst={}B/{}f",
                source.0, source.1, copied.0, copied.1
            )),
        );
    }
    std::fs::rename(&staging, to).map_err(|err| io_failure("提交迁移目录", to, &err))?;
    remove_path(from).map_err(|err| io_failure("删除旧数据目录", from, &err))?;
    Ok(())
}

fn copy_tree(from: &Path, to: &Path, on_bytes: &mut dyn FnMut(u64)) -> LauncherResult<()> {
    std::fs::create_dir_all(to).map_err(|err| io_failure("创建迁移暂存目录", to, &err))?;
    for entry in WalkDir::new(from).follow_links(false) {
        let entry = entry.map_err(|err| {
            internal("遍历迁移源目录失败").detail(format!("{}：{err}", from.display()))
        })?;
        let relative = match entry.path().strip_prefix(from) {
            Ok(relative) => relative,
            Err(_) => continue,
        };
        if relative.as_os_str().is_empty() {
            continue;
        }
        if entry.file_type().is_symlink() {
            return Err(LauncherErrorDto::new(
                ErrorCode::PathEscape,
                "数据目录含符号链接，无法迁移",
            )
            .detail(entry.path().display().to_string()));
        }
        let target = to.join(relative);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|err| io_failure("创建迁移子目录", &target, &err))?;
            continue;
        }
        if entry.file_type().is_file() {
            std::fs::copy(entry.path(), &target)
                .map_err(|err| io_failure("复制迁移文件", &target, &err))?;
            on_bytes(entry.metadata().map(|meta| meta.len()).unwrap_or(0));
        }
    }
    Ok(())
}

/* ------------------------------- 清理 ------------------------------- */

/// 清掉「没人认领」的实例目录、无主事务目录、过期暂存与多余回收站。
///
/// 判据比 UI 更保守：带清单的、在注册表里的、一小时内的目录一律不动；
/// 只有无主且已经放够一小时的才删——正在安装的实例不会中招。
pub fn clean(host: &LauncherHost) -> LauncherResult<CleanReportDto> {
    invalidate_state();
    let layout = host.layout.clone();
    // 一次装完的前置：有任务在写数据目录时，这里删的任何东西都可能是它的暂存。
    let _exclusive = lease::exclusive(&layout)?.ok_or_else(lease::busy)?;
    let mut report = CleanReportDto {
        bytes: 0,
        files: 0,
        orphans: 0,
        snapshots: 0,
        staging: 0,
        entries: Vec::new(),
    };
    let registry = store::load_registry(&layout)?;
    let known: HashSet<String> = registry
        .instances
        .iter()
        .map(|entry| entry.id.clone())
        .collect();

    let mut instance_ids: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(layout.instances_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            if !paths::valid_instance_id(&id) {
                continue;
            }
            instance_ids.push(id.clone());
            if known.contains(&id) {
                continue;
            }
            let manifest = layout
                .manifest_file(&id)
                .map(|path| path.exists())
                .unwrap_or(false);
            if manifest {
                continue;
            }
            if !older_than(&path, Duration::from_secs(3600)) {
                continue;
            }
            let (bytes, files) = scan_bytes(&path);
            remove_path(&path).map_err(|err| io_failure("删除无主实例目录", &path, &err))?;
            report.bytes = report.bytes.saturating_add(bytes);
            report.files = report.files.saturating_add(files);
            report.orphans += 1;
            report.entries.push(CleanEntryDto {
                kind: "orphan".to_string(),
                name: format!("instances/{id}"),
                bytes,
                files,
            });
            instance_ids.retain(|item| item != &id);
        }
    }

    for id in &instance_ids {
        let Ok(txns) = layout.transactions_dir(id) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&txns) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if path.join(paths::TRANSACTION_JOURNAL_FILE).exists() {
                continue;
            }
            if !older_than(&path, Duration::from_secs(24 * 60 * 60)) {
                continue;
            }
            let (bytes, files) = scan_bytes(&path);
            let name = entry.file_name().to_string_lossy().to_string();
            let _ = remove_path(&path);
            report.bytes = report.bytes.saturating_add(bytes);
            report.files = report.files.saturating_add(files);
            report.snapshots += 1;
            report.entries.push(CleanEntryDto {
                kind: "transaction".to_string(),
                name: format!("instances/{id}/transactions/{name}"),
                bytes,
                files,
            });
        }
        let _ = super::transaction::prune_instance(&layout, id);
    }

    if let Ok(gc) = super::gc::gc_stale_report(&layout, Duration::from_secs(24 * 60 * 60)) {
        report.staging = gc.entries.len() as u32;
        for entry in gc.entries {
            report.bytes = report.bytes.saturating_add(entry.bytes);
            report.files = report.files.saturating_add(entry.files);
            report.entries.push(CleanEntryDto {
                kind: "staging".to_string(),
                name: entry.name,
                bytes: entry.bytes,
                files: entry.files,
            });
        }
    }
    super::instance::prune_trash(&layout);
    invalidate_state();
    Ok(report)
}

fn older_than(path: &Path, age: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .map_or(false, |elapsed| elapsed > age)
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::Mutex;

    use crate::engine::tests::TestDir;

    /// 盘点缓存是进程级单例；这几个测试都会 `invalidate_state` 或读同一份缓存，
    /// 并行跑会互相把对方的 15 s 命中打掉（曾表现为全量套件偶发 2 ≠ 1）。
    static STATE_LOCK: Mutex<()> = Mutex::new(());

    fn state_guard() -> std::sync::MutexGuard<'static, ()> {
        STATE_LOCK.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// 风险：旧布局被当成"全新安装"重新选盘，已有实例留在 AppData 没人认领。
    #[test]
    fn legacy_root_is_adopted_and_pointer_wins_afterwards() {
        let _state = state_guard();
        let app = TestDir::new("storage-resolve");
        let config = app.join("launcher");
        std::fs::create_dir_all(&config).expect("建配置根");
        std::fs::write(config.join(paths::REGISTRY_FILE), b"{}").expect("写注册表");

        let resolved = resolve(&config).expect("解析旧布局");
        assert!(resolved.legacy, "有注册表就必须原地采纳");
        assert_eq!(resolved.layout.root(), config.as_path());
        assert!(config.join(STORAGE_FILE).exists(), "采纳后要落指针");

        let moved = app.join("moved");
        std::fs::create_dir_all(&moved).expect("建新根");
        write_pointer(&config, &moved, true).expect("写指针");
        let again = resolve(&config).expect("再解析");
        assert_eq!(again.layout.root(), moved.as_path());
        assert!(!again.legacy);
        assert!(state(&again.layout).chosen_by_user, "玩家选过的根要带标记");
    }

    /// 风险：旧版 `storage.json` 不升版，`chosenByUser` 永远读不到，界面一直说「自动选择」。
    #[test]
    fn schema_one_pointer_is_upgraded_without_moving_data() {
        let _state = state_guard();
        let app = TestDir::new("storage-upgrade");
        let config = app.join("launcher");
        let data = app.join("data");
        std::fs::create_dir_all(&config).expect("建配置根");
        store::write_json(
            &config.join(STORAGE_FILE),
            &StorageConfig {
                schema_version: 1,
                data_root: data.to_string_lossy().to_string(),
                chosen_by_user: true,
            },
        )
        .expect("写旧指针");

        let resolved = resolve(&config).expect("解析旧指针");
        assert_eq!(resolved.layout.root(), data.as_path());
        let upgraded: StorageConfig = store::read_json(&config.join(STORAGE_FILE), "数据目录")
            .expect("读回")
            .expect("指针必须存在");
        assert_eq!(upgraded.schema_version, STORAGE_SCHEMA_VERSION);
        assert!(upgraded.chosen_by_user, "玩家选择不能被升版抹掉");
    }

    /// 风险：未来版本 storage.json 被静默接受，启动器按未知指针选根，可能把玩家数据当空库。
    #[test]
    fn future_storage_pointer_is_rejected_and_not_downgraded() {
        let _state = state_guard();
        let app = TestDir::new("storage-future-pointer");
        let config = app.join("launcher");
        let data = app.join("data");
        std::fs::create_dir_all(&config).expect("建配置根");
        std::fs::create_dir_all(&data).expect("建数据根");
        store::write_json(
            &config.join(STORAGE_FILE),
            &StorageConfig {
                schema_version: STORAGE_SCHEMA_VERSION + 1,
                data_root: data.to_string_lossy().to_string(),
                chosen_by_user: true,
            },
        )
        .expect("写未来指针");

        let err = match resolve(&config) {
            Ok(_) => panic!("未来指针必须拒绝启动"),
            Err(err) => err,
        };
        assert_eq!(err.code.as_str(), ErrorCode::SchemaUnsupported.as_str());
        // 拒绝时不得回写降级，未来文件原文保留。
        let raw = std::fs::read_to_string(config.join(STORAGE_FILE)).expect("指针仍在");
        assert!(raw.contains(&format!(
            "\"schemaVersion\": {}",
            STORAGE_SCHEMA_VERSION + 1
        )));
    }

    /// 风险：未来迁移台账被误判成「已提交」删台账，或按未知条目自动回滚搬动数据根。
    #[test]
    fn future_migration_journal_is_rejected_before_commit_or_rollback() {
        let _state = state_guard();
        let app = TestDir::new("storage-future-journal");
        let config = app.join("launcher");
        std::fs::create_dir_all(&config).expect("建配置根");
        let target = app.join("moved");
        let journal = MigrationJournal {
            schema_version: STORAGE_SCHEMA_VERSION + 1,
            from: config.to_string_lossy().to_string(),
            to: target.to_string_lossy().to_string(),
            entries: vec!["instances".to_string()],
        };
        store::write_json(&config.join(MIGRATION_FILE), &journal).expect("写未来台账");

        let err = match resolve(&config) {
            Ok(_) => panic!("未来台账必须拒绝"),
            Err(err) => err,
        };
        assert_eq!(err.code.as_str(), ErrorCode::SchemaUnsupported.as_str());
        assert!(
            config.join(MIGRATION_FILE).exists(),
            "台账不得被删除或自动回滚"
        );
    }

    /// 风险：库页每次挂载都重扫 5 GB；或清理/迁移之后仍拿旧读数。
    #[test]
    fn state_is_cached_until_invalidated() {
        let _state = state_guard();
        let app = TestDir::new("storage-cache");
        let layout = LauncherLayout::with_roots(app.path(), app.path());
        std::fs::write(app.join("first.bin"), vec![1u8; 64]).expect("写文件");
        let first = state(&layout);
        assert_eq!(first.total_files, 1);

        std::fs::write(app.join("second.bin"), vec![2u8; 64]).expect("写文件");
        let cached = state(&layout);
        assert_eq!(cached.total_files, 1, "15 s 内应命中缓存");

        invalidate_state();
        let refreshed = state(&layout);
        assert_eq!(refreshed.total_files, 2, "失效后必须重扫");
    }

    /// 风险：WebView2 浏览器 profile（webview/）被算进「启动器占用」，但迁移不搬它、
    /// 清理不删它，数字会误导玩家；它是可再生成的渲染缓存，必须排除在盘点之外。
    #[test]
    fn webview_profile_is_excluded_from_storage_inventory() {
        let _state = state_guard();
        let app = TestDir::new("storage-webview-exclude");
        let layout = LauncherLayout::with_roots(app.path(), app.path());
        std::fs::create_dir_all(app.join("webview/EBWebView/Default/Cache"))
            .expect("建 webview profile");
        std::fs::write(
            app.join("webview/EBWebView/Default/Cache/x.bin"),
            vec![7u8; 4096],
        )
        .expect("写浏览器缓存");
        std::fs::create_dir_all(app.join("runtime/emuera/1.0.0")).expect("建受管运行时目录");
        std::fs::write(app.join("runtime/emuera/1.0.0/r.bin"), vec![1u8; 1024])
            .expect("写运行时文件");

        let dto = state(&layout);
        let other = dto
            .areas
            .iter()
            .find(|area| area.id == "other")
            .expect("other 区");
        assert_eq!(other.files, 1, "webview 不计入，runtime 计入 other");
        assert_eq!(other.bytes, 1024);
        assert_eq!(dto.total_files, 1);
        assert_eq!(dto.total_bytes, 1024);
    }

    /// 风险：迁移只搬了一半却写了指针；或进度条永远停在 0，玩家以为卡死。
    #[test]
    fn migrate_moves_entries_reports_progress_and_switches_pointer() {
        let _state = state_guard();
        let app = TestDir::new("storage-migrate");
        let data = app.join("data");
        let root = data.join("launcher");
        std::fs::create_dir_all(root.join(paths::INSTANCES_DIR).join("abc")).expect("建实例目录");
        std::fs::write(
            root.join(paths::INSTANCES_DIR).join("abc/save.dat"),
            vec![3u8; 1024],
        )
        .expect("写存档");

        crate::games::register_drivers();
        let host = LauncherHost::new(
            &data,
            Arc::new(|_: &str, _: serde_json::Value| {}),
            crate::games::registry(),
            crate::platform::job::containment(),
        );
        let target = app.join("moved");
        let mut last = (0u64, 0u64);
        let report = migrate(&host, &target, |done, total| last = (done, total)).expect("迁移");

        assert_eq!(report.entries, 1);
        assert_eq!(last.0, last.1, "终态进度必须走到 100%");
        assert!(last.1 >= 1024);
        assert!(target
            .join(paths::INSTANCES_DIR)
            .join("abc/save.dat")
            .exists());
        assert!(
            !root.join(paths::INSTANCES_DIR).exists(),
            "成功后旧条目必须消失"
        );

        let pointer: StorageConfig = store::read_json(&root.join(STORAGE_FILE), "数据目录")
            .expect("读指针")
            .expect("指针必须存在");
        assert_eq!(PathBuf::from(pointer.data_root), target);
        assert!(pointer.chosen_by_user);
        assert!(state(&LauncherLayout::with_roots(&root, &target)).chosen_by_user);
    }

    /// 风险：迁移覆盖已有目录，或复制校验失败后把源删了。
    #[test]
    fn move_entry_never_overwrites_and_keeps_tree_intact() {
        let app = TestDir::new("storage-move");
        let from = app.join("a");
        std::fs::create_dir_all(from.join("nested")).expect("建源树");
        std::fs::write(from.join("nested/file.txt"), b"hello").expect("写文件");

        let to = app.join("b");
        move_entry(&from, &to).expect("移动");
        assert!(!from.exists());
        assert_eq!(
            std::fs::read(to.join("nested/file.txt")).expect("读回"),
            b"hello"
        );

        std::fs::create_dir_all(&from).expect("重建源");
        std::fs::write(from.join("keep.txt"), b"keep").expect("写文件");
        assert!(move_entry(&from, &to).is_err(), "目标已存在必须拒绝");
        assert!(from.join("keep.txt").exists(), "拒绝时源目录不能动");
    }

    /// 风险：Windows 目录跨卷 `rename` 会返回 ERROR_ACCESS_DENIED（不是 EXDEV），
    /// 只认错误码会把正常迁移误判成权限失败；或复制校验失败后把源目录删了。
    ///
    /// 真机跑：`$env:BAKA_TEST_OTHER_VOLUME='D:\'`，再 `--ignored`。
    #[test]
    #[ignore = "需要第二块固定盘：设置 BAKA_TEST_OTHER_VOLUME 后手动跑"]
    fn cross_volume_move_copies_verifies_and_removes_source() {
        let Some(other) = std::env::var_os("BAKA_TEST_OTHER_VOLUME") else {
            return;
        };
        let from = TestDir::new("cross-volume");
        std::fs::create_dir_all(from.join("nested")).expect("建源树");
        std::fs::write(from.join("nested/big.bin"), vec![7u8; 3 * 1024 * 1024]).expect("写大文件");
        std::fs::write(from.join("note.txt"), b"hello").expect("写小文件");
        let to = PathBuf::from(other).join(format!("baka-move-test-{}", std::process::id()));
        let _ = remove_path(&to);

        move_entry(from.path(), &to).expect("跨卷移动必须成功");
        assert!(!from.path().exists(), "提交后源目录必须删掉");
        assert_eq!(
            std::fs::metadata(to.join("nested/big.bin"))
                .expect("读回大文件")
                .len(),
            3 * 1024 * 1024
        );
        assert_eq!(
            std::fs::read(to.join("note.txt")).expect("读回小文件"),
            b"hello"
        );
        remove_path(&to).expect("清理目标");
    }

    /// 风险：顶层文件条目（registry.json 等）跨卷迁移时 copy_tree 跳过根文件，
    /// 暂存为空导致校验失败，整个跨卷迁移在文件条目处静默中止（真机 D:→C: 复现：已回滚 8 项后失败）。
    #[test]
    fn cross_volume_move_top_level_file_preserves_content() {
        let app = TestDir::new("storage-file-move");
        let from = app.join("registry.json");
        std::fs::write(&from, b"{\"ok\":true}").expect("写源文件");
        let to = app.join("moved").join("registry.json");

        move_across_volumes(&from, &to, &mut |_| {}).expect("文件条目跨卷移动必须成功");

        assert!(!from.exists(), "提交后源文件应删除");
        assert_eq!(std::fs::read(&to).expect("读回目标文件"), b"{\"ok\":true}");
    }

    /// 风险：迁移到一半进程被杀，下次启动既找不到旧实例、也不知道它们在新根。
    #[test]
    fn pending_migration_is_rolled_back_on_next_start() {
        let app = TestDir::new("storage-journal");
        let config = app.join("launcher");
        std::fs::create_dir_all(&config).expect("建配置根");
        let target = app.join("moved");
        std::fs::create_dir_all(target.join("instances/abc")).expect("建目标");
        std::fs::write(target.join("instances/abc/instance.json"), b"{}").expect("写文件");

        let journal = MigrationJournal {
            schema_version: STORAGE_SCHEMA_VERSION,
            from: config.to_string_lossy().to_string(),
            to: target.to_string_lossy().to_string(),
            entries: vec!["instances".to_string()],
        };
        store::write_json(&config.join(MIGRATION_FILE), &journal).expect("写台账");

        let resolved = resolve(&config).expect("启动恢复");
        assert!(resolved.legacy, "回滚后仍按旧布局启动");
        assert!(
            config.join("instances/abc/instance.json").exists(),
            "实例必须搬回旧根"
        );
        assert!(!target.join("instances").exists());
        assert!(!config.join(MIGRATION_FILE).exists(), "回滚完要删台账");
    }

    /// 风险：kill 发生在跨卷复制中途，目标根残留 `.games.baka-moving` 暂存、已提交的 instances 已搬到目标；
    /// 重启回滚必须把 instances 搬回源、并清掉未提交暂存，否则玩家选定的目标盘留下 GB 级孤儿。
    #[test]
    fn rollback_restores_committed_entry_and_cleans_orphan_staging() {
        let app = TestDir::new("storage-rollback-staging");
        let from = app.join("data-root");
        let to = app.join("target");
        std::fs::create_dir_all(to.join("instances/abc")).expect("建目标 instances");
        std::fs::write(to.join("instances/abc/instance.json"), b"{}").expect("写文件");
        std::fs::create_dir_all(to.join(".games.baka-moving/chunk")).expect("建 kill 残留暂存");
        std::fs::write(to.join(".games.baka-moving/chunk/x.bin"), vec![7u8; 2048]).expect("写暂存");

        let problems =
            rollback_migration(&from, &to, &["instances".to_string(), "games".to_string()]);
        assert!(problems.is_empty(), "回滚不应有问题：{problems:?}");
        assert!(
            from.join("instances/abc/instance.json").exists(),
            "已提交条目必须搬回源"
        );
        assert!(!to.join("instances").exists(), "搬回后目标正式条目应消失");
        assert!(
            !to.join(".games.baka-moving").exists(),
            "未提交暂存必须清理"
        );
    }

    /// 风险：跨卷提交完成、删源途中被杀，目标是完整副本而源被删了一部分；
    /// 旧逻辑见源目录存在就跳过，活动根（指针未切）永久缺文件，横幅却声称已恢复。
    #[test]
    fn rollback_merges_committed_target_into_partial_source() {
        let app = TestDir::new("storage-rollback-merge");
        let from = app.join("data-root");
        let to = app.join("target");
        std::fs::create_dir_all(to.join("games")).expect("建目标完整副本");
        std::fs::write(to.join("games/a.bin"), b"a".repeat(100)).expect("写 a");
        std::fs::write(to.join("games/b.bin"), b"b".repeat(200)).expect("写 b");
        std::fs::create_dir_all(from.join("games")).expect("建残缺源");
        std::fs::write(from.join("games/a.bin"), b"a".repeat(100)).expect("源只剩 a");

        let problems = rollback_migration(&from, &to, &["games".to_string()]);
        assert!(problems.is_empty(), "回滚不应有问题：{problems:?}");
        assert_eq!(
            std::fs::read(from.join("games/a.bin")).expect("读 a"),
            b"a".repeat(100)
        );
        assert_eq!(
            std::fs::read(from.join("games/b.bin")).expect("读补回的 b"),
            b"b".repeat(200),
            "源缺失文件必须从目标完整副本补回"
        );
        assert!(!to.join("games").exists(), "合并后目标副本应删除");
    }

    /// 风险：源里现存文件可能是迁移期间的更新，合并补缺时绝不能被目标旧副本覆盖。
    #[test]
    fn rollback_does_not_overwrite_existing_source_files() {
        let app = TestDir::new("storage-rollback-keep");
        let from = app.join("data-root");
        let to = app.join("target");
        std::fs::create_dir_all(to.join("games")).expect("建目标副本");
        std::fs::write(to.join("games/x.bin"), b"target-old").expect("写目标旧文件");
        std::fs::create_dir_all(from.join("games")).expect("建源");
        std::fs::write(from.join("games/x.bin"), b"source-newer").expect("写源新文件");

        let problems = rollback_migration(&from, &to, &["games".to_string()]);
        assert!(problems.is_empty(), "回滚不应有问题：{problems:?}");
        assert_eq!(
            std::fs::read(from.join("games/x.bin")).expect("读源文件"),
            b"source-newer",
            "现存源文件不得被目标副本覆盖"
        );
        assert!(!to.join("games").exists(), "目标重复副本应清理");
    }

    /// 风险：中断回滚成功后界面没有任何结果，玩家不知道数据已回到原目录、也无法重新迁移。
    #[test]
    fn interrupted_migration_recovery_is_reported_to_storage_state() {
        let _state = state_guard();
        reset_recovery_for_tests();
        let app = TestDir::new("storage-recovery");
        let config = app.join("launcher");
        std::fs::create_dir_all(&config).expect("建配置根");
        let target = app.join("moved");
        std::fs::create_dir_all(target.join("instances/abc")).expect("建目标");
        std::fs::write(target.join("instances/abc/instance.json"), b"{}").expect("写文件");

        let journal = MigrationJournal {
            schema_version: STORAGE_SCHEMA_VERSION,
            from: config.to_string_lossy().to_string(),
            to: target.to_string_lossy().to_string(),
            entries: vec!["instances".to_string()],
        };
        store::write_json(&config.join(MIGRATION_FILE), &journal).expect("写台账");

        let resolved = resolve(&config).expect("启动恢复");
        let recovery = resolved.recovery.expect("回滚结论必须随解析返回");
        assert_eq!(recovery.kind, "rolledBack");
        assert_eq!(recovery.entries, 1);
        assert_eq!(recovery.to, target.to_string_lossy());
        assert!(
            config.join("instances/abc/instance.json").exists(),
            "数据必须已搬回旧根"
        );
        reset_recovery_for_tests();
    }

    /// 风险：自更新状态与安装包归档留在旧根，迁移后新根丢更新记忆、旧根残留整包。
    #[test]
    fn migrate_moves_update_archive_and_state() {
        let _state = state_guard();
        let app = TestDir::new("storage-updates");
        let data = app.join("data");
        let root = data.join("launcher");
        std::fs::create_dir_all(root.join(paths::UPDATES_DIR).join("1.2.3")).expect("建更新归档");
        std::fs::write(
            root.join(paths::UPDATES_DIR).join("1.2.3/setup.exe"),
            b"pkg",
        )
        .expect("写归档");
        std::fs::write(
            root.join(paths::UPDATES_DIR).join(paths::UPDATE_STATE_FILE),
            b"{}",
        )
        .expect("写更新状态");

        crate::games::register_drivers();
        let host = LauncherHost::new(
            &data,
            Arc::new(|_: &str, _: serde_json::Value| {}),
            crate::games::registry(),
            crate::platform::job::containment(),
        );
        let target = app.join("moved");
        migrate(&host, &target, |_, _| {}).expect("迁移");

        assert!(target
            .join(paths::UPDATES_DIR)
            .join("1.2.3/setup.exe")
            .exists());
        assert!(target
            .join(paths::UPDATES_DIR)
            .join(paths::UPDATE_STATE_FILE)
            .exists());
        assert!(
            !root.join(paths::UPDATES_DIR).exists(),
            "旧根更新目录必须搬走"
        );
    }

    /// 把 DOS 形态的临时目录包成 `\\?\…`：模拟对话框/canonical 交回来的写法。
    #[cfg(windows)]
    fn verbatim_form(path: &Path) -> PathBuf {
        PathBuf::from(format!(r"\\?\{}", path.display()))
    }

    /// 风险：`canonical`/对话框给的目标目录是 `\\?\D:\…`，被"看 `\\` 就拒"的闸判成网络
    /// 路径 —— 玩家本机任何目录都不能当数据根（迁移与首次选盘同时失效）。
    #[cfg(windows)]
    #[test]
    fn verbatim_local_target_passes_the_network_gate() {
        let _state = state_guard();
        let app = TestDir::new("storage-verbatim-target");
        let from = app.join("data");
        let config = app.join("launcher");
        std::fs::create_dir_all(&from).expect("建当前数据根");
        std::fs::create_dir_all(&config).expect("建配置根");
        let target = verbatim_form(&app.join("moved"));

        validate_target(&from, &config, &target).expect("本机盘的目标目录不该被判成网络路径");
        // 真正要拒的 UNC 仍然拒。
        let unc = Path::new(r"\\?\UNC\server\share\data");
        let err = validate_target(&from, &config, unc).expect_err("UNC 必须拒绝");
        assert!(err.message.contains("网络路径"), "{}", err.message);
    }

    /// 风险：目标目录用 `\\?\` 形态给出时，"同一目录 / 互相嵌套"两道闸因 `Prefix` 组件
    /// 不等而失效 —— 迁移会把数据根复制进它自己的子目录，边搬边长。
    #[cfg(windows)]
    #[test]
    fn verbatim_nested_or_same_target_is_still_rejected() {
        let _state = state_guard();
        let app = TestDir::new("storage-verbatim-nested");
        let from = app.join("data");
        let config = app.join("launcher");
        std::fs::create_dir_all(&from).expect("建当前数据根");
        std::fs::create_dir_all(&config).expect("建配置根");

        let same =
            validate_target(&from, &config, &verbatim_form(&from)).expect_err("同一个目录必须拒绝");
        assert!(same.message.contains("当前数据目录"), "{}", same.message);

        let nested = validate_target(&from, &config, &verbatim_form(&from.join("inner")))
            .expect_err("自身子目录必须拒绝");
        assert!(nested.message.contains("嵌套"), "{}", nested.message);
    }
}
