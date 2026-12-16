//! `launcher_*` 命令面（`docs/LAUNCHER-ARCHITECTURE.md` §7.2 逐条）。
//!
//! 形状纪律：
//! - **每个命令的参数里都没有"目标程序路径"**：启动只认 `instanceId`（ADR-0008 决策 1）；
//! - **写落点全部由 `paths::LauncherLayout` 拼**，命令不接受任意写路径；
//! - 唯一"写到域外"的命令是 `launcher_log_export`：先弹原生保存对话框，落点由对话框
//!   当场选定，**写盘与对话框在同一个命令内**（铁律 6 的形态，`exportFile` 的同款）；
//! - `launcher_pick_source_root` / `launcher_pick_write_root` 同样把"登记"放在同一命令内：
//!   对话框即授权，前端拿不到可编程的授权接口。

use std::path::Path;
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use tauri::State;
use tauri_plugin_opener::OpenerExt;

use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::catalog::CatalogPageDto;
use crate::engine::content::{
    ContentPlanDto, DiagnosisDto, FileRefDto, InstalledContentDto, PlanOptionsDto, ResolutionDto,
};
use crate::engine::logs::{self, LogPageDto, LogQuery, LogSessionDto};
use crate::engine::paths;
use crate::engine::process::ProcessStatusDto;
pub use crate::engine::request::{CreateInstanceRequest, LaunchProfileDto};
use crate::engine::rollback;
use crate::engine::saves::{
    RestoreOptionsDto, SaveBackupDto, SaveBackupRequestDto, SaveExportRequestDto,
    SaveImportPlanDto, SaveListingDto, SaveResolutionDto, SourceAdoptDto,
};
use crate::engine::store;
use crate::engine::tasks::{self, TaskDto};
use crate::engine::transaction;
use crate::engine::trust;
use crate::engine::{iso_now, LauncherHost};

mod about;
mod assets;
mod catalog;
mod content;
mod games;
mod genie;
mod instance;
mod platform;
mod process;
mod runtime;
mod runtime_pack;
mod saves;
mod snapshot;
mod source;
mod storage;
mod update;
mod window;
mod workshop;

pub use about::*;
pub use assets::*;
pub use catalog::*;
pub use content::*;
pub use games::*;
pub use genie::*;
pub use instance::*;
pub use platform::*;
pub use process::*;
pub use runtime::*;
pub use runtime_pack::*;
pub use saves::*;
pub use snapshot::*;
pub use source::*;
pub use storage::*;
pub use update::*;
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

// 实例的投影与请求形状住在引擎侧：应用服务与测试都用同一份，宿主只做转发。
pub use crate::engine::instance::{instance_summary_dto, InstanceDto, InstanceSummaryDto};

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

/// 实例独占占用：只数「自己多吃掉的盘」，不是目录里所有文件尺寸之和。
///
/// overlay 里与基座共享 inode 的硬链接（链接数 > 1）尺寸早被基座付过账，一律跳过；
/// 但 overlay 内的独占文件（采纳的存档、分离的顶层配置、Mod 等，链接数 = 1）必须计入，
/// 否则隔离实例的占用恒为 0。`game` 目录不属于实例写域，不扫。
///
/// 读不动就跳过：它是展示字段，不是判据，静默少算比一条报错更有用。
pub(crate) fn owned_usage(root: &Path) -> DiskUsageDto {
    let (mut bytes, mut files) = (0u64, 0u64);
    for part in ["overlay", "saves", "backups", "content", "logs", "staging"] {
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

/* ------------------------------- 工具 ------------------------------- */

fn now() -> String {
    iso_now()
}

/// 命令名的唯一清单（测试拿它钉 `lib.rs` 的注册表：双向断言，多一条少一条都红）。
#[allow(dead_code)]
pub const COMMAND_NAMES: [&str; 110] = [
    "launcher_platform_caps",
    "launcher_game_probe",
    "launcher_game_define",
    "launcher_runtime_list",
    "launcher_runtime_download",
    "launcher_runtime_probe",
    "launcher_runtime_install",
    "launcher_runtime_remove",
    "launcher_runtime_keys",
    "launcher_runtime_add_key",
    "launcher_runtime_pack_state",
    "launcher_runtime_pack_refresh",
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
    "launcher_workshop_update_check",
    "launcher_workshop_update_state",
    "launcher_pick_source_root",
    "launcher_catalog_touhou",
    "launcher_catalog_install",
    "launcher_source_status",
    "launcher_source_connect",
    "launcher_source_helpers_state",
    "launcher_source_helpers_download",
    "launcher_changelog_sources",
    "launcher_changelog_entry",
    "launcher_instance_check_update",
    "launcher_instance_set_origin",
    "launcher_instance_check_all",
    "launcher_task_retry",
    "launcher_pick_write_root",
    "launcher_pick_archive",
    "launcher_window_ready",
    "launcher_window_state",
    "launcher_window_action",
    "launcher_window_background",
    "launcher_genie_arm",
    "launcher_genie_minimize",
    "launcher_genie_abandon",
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
    "launcher_instance_display",
    "launcher_instance_display_fix",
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
    "launcher_task_dismiss",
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
    "launcher_storage_state",
    "launcher_storage_meta",
    "launcher_storage_clean",
    "launcher_storage_migrate",
    "launcher_update_check",
    "launcher_update_state",
    "launcher_update_download",
    "launcher_update_cancel",
    "launcher_update_skip",
    "launcher_update_install",
    "launcher_update_rollback",
    "launcher_assets_state",
    "launcher_assets_apply",
    "launcher_assets_rollback",
    "launcher_repo_stars",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn unique_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "baka-w52-usage-{tag}-{nanos}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn owned_usage_counts_overlay_exclusive_but_skips_shared_hardlinks() {
        // 风险：overlay 独占文件（采纳存档/分离配置）被漏算成 0，或把共享硬链接尺寸重复计入。
        let root = unique_root("overlay");
        std::fs::create_dir_all(root.join("overlay").join("sav")).unwrap();
        let shared = root.join("overlay").join("shared.ERB");
        std::fs::write(&shared, b"x".repeat(100)).unwrap();
        // 同一 inode 的硬链接：链接数 > 1，必须跳过。
        std::fs::hard_link(&shared, root.join("overlay").join("link.ERB")).unwrap();
        // 独占文件：链接数 = 1，必须计入。
        std::fs::write(root.join("overlay").join("sav").join("a.sav"), b"y".repeat(50)).unwrap();

        let usage = owned_usage(&root);
        assert_eq!(usage.files, 1);
        assert_eq!(usage.bytes, 50);

        let _ = std::fs::remove_dir_all(&root);
    }
}
