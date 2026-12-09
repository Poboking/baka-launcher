//! `launcher_*` 命令面（`docs/LAUNCHER-ARCHITECTURE.md` §7.2 逐条）。
//!
//! 形状纪律：
//! - **每个命令的参数里都没有"目标程序路径"**：启动只认 `instanceId`（ADR-0008 决策 1）；
//! - **写落点全部由 `paths::LauncherLayout` 拼**，命令不接受任意写路径；
//! - 唯一"写到域外"的命令是 `launcher_log_export`：先弹原生保存对话框，落点由对话框
//!   当场选定，**写盘与对话框在同一个命令内**（铁律 6 的形态，`exportFile` 的同款）；
//! - `launcher_pick_source_root` / `launcher_pick_write_root` 同样把"登记"放在同一命令内：
//!   对话框即授权，前端拿不到可编程的授权接口。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tauri::State;
use tauri_plugin_opener::OpenerExt;

use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::manifest::{Finding, Manifest, VerifyCache};
use crate::engine::base;
use crate::engine::catalog::CatalogPageDto;
use crate::engine::content::{
    ContentPlanDto, DiagnosisDto, FileRefDto, InstalledContentDto, PlanOptionsDto, ResolutionDto,
};
use crate::engine::logs::{self, LogPageDto, LogQuery, LogSessionDto};
use crate::engine::paths::{self, LauncherLayout};
use crate::engine::process::ProcessStatusDto;
pub use crate::engine::request::{CreateInstanceRequest, LaunchProfileDto};
use crate::engine::rollback;
use crate::engine::saves::{
    RestoreOptionsDto, SaveBackupDto, SaveBackupRequestDto, SaveExportRequestDto,
    SaveImportPlanDto, SaveListingDto, SaveResolutionDto, SourceAdoptDto,
};
use crate::engine::store::{self, StoredExecutable, StoredInstance};
use crate::engine::tasks::{self, TaskDto};
use crate::engine::transaction;
use crate::engine::trust;
use crate::engine::{iso_now, LauncherHost};

mod catalog;
mod content;
mod games;
mod instance;
mod process;
mod runtime;
mod saves;
mod snapshot;
mod window;
mod workshop;

pub use catalog::*;
pub use content::*;
pub use games::*;
pub use instance::*;
pub use process::*;
pub use runtime::*;
pub use saves::*;
pub use snapshot::*;
pub use window::*;
pub use workshop::*;

type HostState<'a> = State<'a, Arc<LauncherHost>>;

/// 阻塞活挪到工作线程（`CreateProcessW` / 大目录复制 / 哈希都不能占 IPC 线程）。
async fn block<T, F>(op: &str, work: F) -> LauncherResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> LauncherResult<T> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|err| internal(format!("{op} 宿主线程池失败")).detail(err.to_string()))?
}

/* ------------------------------- DTO ------------------------------- */

/// `LauncherInstance` + 两个**现算**的派生字段（不落盘）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceDto {
    #[serde(flatten)]
    pub instance: StoredInstance,
    pub instance_root: String,
    pub game_root: String,
}

fn instance_dto(layout: &LauncherLayout, instance: &StoredInstance) -> LauncherResult<InstanceDto> {
    Ok(InstanceDto {
        instance_root: layout
            .instance_root(&instance.id)?
            .to_string_lossy()
            .to_string(),
        game_root: instance.game_root(layout)?.to_string_lossy().to_string(),
        instance: instance.clone(),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutableInspectionDto {
    pub absolute_path: String,
    pub exists: bool,
    pub sha256: Option<String>,
    pub trusted: bool,
    pub changed_since_trust: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeInspectionDto {
    pub required: Option<Value>,
    pub resolved: Option<Value>,
    /// 驱动能力位；`None` = 本机没有这个运行时（启动会 fail-closed）。
    pub capabilities: Option<crate::core::runtime::RuntimeCapabilities>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathsDto {
    pub instance_root: String,
    pub game_root: String,
    pub save_roots: Vec<String>,
    pub log_dir: String,
    pub backup_dir: String,
}

/// `InstanceInspection`（详情页一次取全；`warnings` 是人话行）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionDto {
    pub instance: InstanceDto,
    pub executable: ExecutableInspectionDto,
    pub runtime: RuntimeInspectionDto,
    pub paths: PathsDto,
    pub warnings: Vec<String>,
}

/// 实例占用（单独一条命令：详情页不该为了一个展示字段去遍历整棵树）。
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskUsageDto {
    pub bytes: u64,
    pub files: u64,
}

/// 基座只读校验结果。`ok` 只表示「清单内文件全部匹配且无额外文件」，不触发修复。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyDto {
    pub ok: bool,
    pub identity: String,
    pub recorded_identity: String,
    pub identity_matches: bool,
    pub checked_at: String,
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreationDto {
    pub instance: InstanceDto,
    pub task: Option<TaskDto>,
}

/// `launcher_instance_create` 的 `request`（`CreateInstanceRequest` 的宿主子集）。
///
/// `sourceRoot` 必须是**已批准的源根**（只由 `launcher_pick_source_root` 登记）。
///
/// `candidateId` 收而不存：它是 adapter 侧的候选标识，契约里的 `LauncherInstance` 没有这个
/// 字段（落库会多出一个契约外字段），宿主也从不解释它。
#[allow(dead_code)]
/// `InstancePatch`：**结构性不可改的字段根本不在这个结构体里**
/// （`id` / `sourceRoot` / `isolation` / `gameId`）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InstancePatch {
    pub name: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<BTreeMap<String, String>>,
    pub locale: Option<Value>,
    pub encoding: Option<Value>,
    pub executable_relative_path: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub runtime_id: Option<Option<String>>,
    pub notes: Option<String>,
    pub tags: Option<Vec<String>>,
}

/// 三态字段（缺席 = 不动；`null` = 清空；字符串 = 设置）。
fn double_option<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(deserializer)?))
}

/* ------------------------------- 工具 ------------------------------- */

fn is_unc(path: &Path) -> bool {
    path.to_string_lossy().starts_with(r"\\")
}

/// 实例 id：由引擎统一生成（时间 + pid + 计数器，UUID 形态）。
use crate::engine::new_instance_id;

fn now() -> String {
    iso_now()
}

fn clamp_name(raw: &str) -> LauncherResult<String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(internal("实例名称不能为空"));
    }
    if name.chars().count() > 200 {
        return Err(internal("实例名称过长（最多 200 字）"));
    }
    Ok(name.to_string())
}

/// 存档根的绝对落点（copy 时决定跳不跳 `includeSaves`）。
fn save_root_paths(instance: &StoredInstance, root: &Path) -> Vec<PathBuf> {
    instance
        .save_roots
        .iter()
        .filter_map(store::root_spec_relative_path)
        .filter_map(|rel| paths::resolve_relative(root, rel).ok())
        .collect()
}

/// 实例独占占用：只数「自己多吃掉的盘」，不是目录里所有文件尺寸之和。
///
/// `overlay` / `game` 故意不算：overlay 里的文件是基座的硬链接，尺寸早被基座付过账，
/// 累加一遍只会得到一个吓人的假数字，还得为此扫 16k 个条目（实测 3–6 s）。
/// 剩余几处目录条目极少（几十个），逐个查链接数也不慢；链接数 > 1 的一律跳过。
///
/// 读不动就跳过：它是展示字段，不是判据，静默少算比一条报错更有用。
pub(crate) fn owned_usage(root: &Path) -> DiskUsageDto {
    let (mut bytes, mut files) = (0u64, 0u64);
    for part in ["saves", "backups", "content", "logs", "staging"] {
        for entry in walkdir::WalkDir::new(root.join(part)).follow_links(false) {
            let Ok(entry) = entry else {
                continue;
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if crate::platform::fs::link_count(entry.path()).unwrap_or(1) > 1 {
                continue;
            }
            files += 1;
            bytes = bytes.saturating_add(meta.len());
        }
    }
    DiskUsageDto { bytes, files }
}

/// 命令名的唯一清单（测试拿它钉 `lib.rs` 的注册表：双向断言，多一条少一条都红）。
#[allow(dead_code)]
pub const COMMAND_NAMES: [&str; 71] = [
    "launcher_game_probe",
    "launcher_game_define",
    "launcher_runtime_list",
    "launcher_runtime_probe",
    "launcher_runtime_install",
    "launcher_runtime_remove",
    "launcher_runtime_keys",
    "launcher_runtime_add_key",
    "launcher_workshop_sources",
    "launcher_workshop_source_add",
    "launcher_workshop_source_remove",
    "launcher_workshop_sync",
    "launcher_workshop_search",
    "launcher_workshop_package",
    "launcher_workshop_install",
    "launcher_workshop_uninstall",
    "launcher_workshop_updates",
    "launcher_workshop_lock",
    "launcher_pick_source_root",
    "launcher_catalog_touhou",
    "launcher_catalog_install",
    "launcher_pick_write_root",
    "launcher_pick_archive",
    "launcher_window_ready",
    "launcher_window_background",
    "launcher_snapshot",
    "launcher_instance_list",
    "launcher_instance_get",
    "launcher_instance_verify",
    "launcher_instance_verify_deep",
    "launcher_instance_usage",
    "launcher_instance_create",
    "launcher_instance_update",
    "launcher_instance_remove",
    "launcher_instance_repair",
    "launcher_instance_duplicate",
    "launcher_instance_open_folder",
    "launcher_base_list",
    "launcher_base_switch",
    "launcher_restore_points",
    "launcher_restore_last",
    "launcher_start",
    "launcher_stop",
    "launcher_process_status",
    "launcher_process_list",
    "launcher_app_close",
    "launcher_app_show",
    "launcher_log_tail",
    "launcher_log_sessions",
    "launcher_log_read",
    "launcher_log_export",
    "launcher_log_game",
    "launcher_task_list",
    "launcher_task_cancel",
    "launcher_task_clear_finished",
    "launcher_content_list",
    "launcher_content_plan",
    "launcher_content_apply",
    "launcher_content_uninstall",
    "launcher_content_set_enabled",
    "launcher_content_set_order",
    "launcher_content_diagnose",
    "launcher_save_list",
    "launcher_save_adopt_source",
    "launcher_save_backups",
    "launcher_save_backup",
    "launcher_save_restore",
    "launcher_save_delete_backup",
    "launcher_save_import",
    "launcher_save_apply_import",
    "launcher_save_export",
];
