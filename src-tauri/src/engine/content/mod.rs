//! 内容包 / 游戏插件的落盘面（§9.1 / §9.2 / §10；命令面 `launcher_content_*`）。
//!
//! ## 这个模块负责什么
//!
//! 1. **两阶段**：`plan` 只把选中的 ZIP 抄进 `instances/{id}/staging/{planId}/`、用
//!    `archive::extract_staging` 解开、与清单逐条对账，产出带 `expiresAt` 的计划文件；
//!    **一个字节都不写游戏根**。`apply` 才写，且每实例单飞（第二发 `LAUNCHER_TASK_BUSY`）。
//! 2. **ownership 是唯一删改凭据**：每包写 `content/{packId}/ownership.json`（根 id + 相对
//!    路径 + sha256 + 写入时刻）。卸载 / 停用只动这张清单里的文件，且**与别的包同名的一律
//!    不碰**（§10.2「目标文件属于另一个已安装包 ⇒ abort」）。
//! 3. **可回滚**：apply 中途失败（或取消）⇒ 逆序逐个收：本包这次新写的删掉、被覆盖的按
//!    `backups/packs/{packId}/{timestamp}/` 的当次快照放回；`original/`（首装基础快照）
//!    **只在首装时写一次，升级不覆盖**（§10.1 第 [7] 步）。
//! 4. **ZIP 守卫不复制**：解包一律走 `archive::extract_staging`（EOCD 预检 / 中央目录核 /
//!    逐字节累计 / 失败清扫都在那里）。本模块**没有**自己的 `ZipArchive` 解包路径。
//!
//! ## 包内布局（宿主约定，`pack.json` 是唯一清单）
//!
//! ```text
//! pack.json                  ← ContentPackManifest（与 TS 契约同形）
//! {rootId}/{path}            ← 载荷：目标根 id + 相对该根的 posix 路径
//! ```
//!
//! 载荷条目名与清单条目 `{ rootId, path }` 逐字对应：宿主只做**字符串对账**，从不拿
//! `rootId` 拼路径（拼路径的只有 `paths::resolve_relative` + 根的落点）。
//!
//! ## 写落点（§9.1；第三条特权写路径）
//!
//! - `copy` 实例：`instances/{id}/game/{root.relativePath}`；
//! - `shared` 实例：只认 `approvals.json` 里**实例 × rootId** 那条授权（原生目录对话框写入），
//!   没有就 `LAUNCHER_SOURCE_NOT_APPROVED`——不静默跳过、不"先建目录再说"。

mod apply;
mod csv;
mod manage;
mod model;
mod plan;
mod state;

#[cfg(test)]
use std::path::Path;

#[cfg(test)]
use serde_json::Value;

pub(crate) use crate::core::error::{
    internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult,
};
pub(crate) use crate::engine::archive::{self, StagingLimits};
pub(crate) use crate::engine::paths::{self, LauncherLayout};
pub(crate) use crate::engine::process;
pub(crate) use crate::engine::store::{self, StoredInstance};
pub(crate) use crate::engine::tasks::{self, TaskDto};
pub(crate) use crate::engine::transaction;
pub(crate) use crate::engine::trust;
pub(crate) use crate::engine::{iso_from_unix_ms, iso_now, unix_ms, LauncherHost};

pub(crate) use apply::*;
pub(crate) use csv::*;
pub(crate) use manage::*;
pub(crate) use model::*;
pub(crate) use plan::*;
pub(crate) use state::*;

/* ------------------------------- 测试辅助 ------------------------------- */

/// 测试用的最小实例（只写 `instance.json` + 注册表，不碰真游戏目录）。
#[cfg(test)]
pub(crate) fn install_test_instance(
    layout: &LauncherLayout,
    id: &str,
    game_root: &Path,
    isolation: &str,
    content_roots: Vec<Value>,
) -> LauncherResult<StoredInstance> {
    layout.ensure_root()?;
    let instance = StoredInstance {
        schema_version: store::INSTANCE_SCHEMA_VERSION,
        id: id.to_string(),
        name: format!("测试实例 {id}"),
        adapter_id: "test-adapter".to_string(),
        game_id: "test-game".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        source_root: Some(game_root.to_string_lossy().to_string()),
        isolation: isolation.to_string(),
        state: "ready".to_string(),
        base_id: None,
        overlay_mode: "legacy".to_string(),
        save_policy: "legacy".to_string(),
        executable: store::StoredExecutable::default(),
        runtime: None,
        content: Default::default(),
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots,
        executable_trust: None,
        launch_count: 0,
        last_launched_at: None,
        last_exit: None,
        notes: None,
        tags: None,
    };
    layout.ensure_instance_dirs(id)?;
    if isolation == "copy" {
        std::fs::create_dir_all(layout.game_dir(id)?).ok();
    }
    store::save_instance(layout, &instance)?;
    let mut registry = store::load_registry(layout)?;
    registry.upsert(instance.registry_entry());
    store::save_registry(layout, &mut registry)?;
    Ok(instance)
}
