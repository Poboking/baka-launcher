//! 实例的对外投影：DTO 与投影函数。
//!
//! 这些类型只描述"给界面看什么"，不含任何 Tauri 依赖。放在引擎侧是为了让应用服务
//! 与测试共用同一套形状——测试不必为了一个视图结构反向依赖宿主命令模块。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::core::error::{internal, LauncherResult};
use crate::core::manifest::Finding;
use crate::engine::paths::LauncherLayout;
use crate::engine::store::{self, StoredInstance};
use crate::engine::tasks::TaskDto;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceDto {
    #[serde(flatten)]
    pub instance: StoredInstance,
    pub supports_koujou: bool,
    pub instance_root: String,
    pub game_root: String,
}

/// 实例来源记录里的清单条目 id；缺失 / 损坏 / 手动来源未命中时为空。
/// 读取失败只当无来源，列表摘要不能因为一条旁注损坏而整体失败。
fn origin_entry_id(layout: &LauncherLayout, instance: &StoredInstance) -> Option<String> {
    layout
        .instance_root(&instance.id)
        .ok()
        .and_then(|dir| crate::engine::origin::read_checked(&dir).ok().flatten())
        .map(|origin| origin.entry_id)
        .filter(|entry_id| !entry_id.is_empty())
}

fn effective_game_id_from_origin(
    layout: &LauncherLayout,
    instance: &StoredInstance,
    entry_id: Option<&str>,
) -> String {
    if instance.game_id != "eratw" {
        return instance.game_id.clone();
    }
    crate::engine::catalog::instance_catalog_game_id(
        layout,
        entry_id.unwrap_or_default(),
        instance.source_root.as_deref(),
        &instance.name,
    )
    .unwrap_or_else(|| instance.game_id.clone())
}

/// 实例的真实游戏定义 id。旧安装曾把非 eraTW 条目错误写成 `eratw`，
/// 这里用来源记录/来源目录/名称对照清单条目纠正；不写盘、不改基座路径。
pub fn effective_game_id(layout: &LauncherLayout, instance: &StoredInstance) -> String {
    let entry_id = origin_entry_id(layout, instance);
    effective_game_id_from_origin(layout, instance, entry_id.as_deref())
}

/// 口上资源只对 eraTW 游戏开放；非 eraTW（含被旧数据误标成 eratw 的实例）一律拒绝。
pub fn instance_supports_koujou(layout: &LauncherLayout, instance: &StoredInstance) -> bool {
    crate::engine::koujou::instance_supports_koujou(&effective_game_id(layout, instance))
}

pub fn instance_dto(
    layout: &LauncherLayout,
    instance: &StoredInstance,
) -> LauncherResult<InstanceDto> {
    Ok(InstanceDto {
        supports_koujou: instance_supports_koujou(layout, instance),
        instance_root: layout
            .instance_root(&instance.id)?
            .to_string_lossy()
            .to_string(),
        game_root: instance.game_root(layout)?.to_string_lossy().to_string(),
        instance: instance.clone(),
    })
}

/// 实例列表摘要：卡片、英雄区与任务名查找所需的小字段。完整实例（saveRoots、
/// contentRoots、executable 的 args/env/sha256、trust、notes、tags、locale 等）
/// 走 `launcher_instance_get`；列表 IPC 受 256 KB 预算约束。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceSummaryDto {
    pub id: String,
    pub name: String,
    pub adapter_id: String,
    pub game_id: String,
    /// 来源条目 id：界面用它把实例对回在线安装清单里的同一条目。
    pub catalog_entry_id: Option<String>,
    pub supports_koujou: bool,
    pub state: String,
    pub isolation: String,
    pub overlay_mode: String,
    pub source_root: Option<String>,
    pub base_id: Option<String>,
    pub launch_count: u64,
    pub last_launched_at: Option<String>,
    pub last_exit: Option<store::StoredExit>,
    pub created_at: String,
    pub updated_at: String,
    pub game_root: String,
    pub runtime: Option<store::RuntimeRef>,
    pub executable_relative_path: String,
}

pub fn instance_summary_dto(
    layout: &LauncherLayout,
    instance: &StoredInstance,
) -> LauncherResult<InstanceSummaryDto> {
    let catalog_entry_id = origin_entry_id(layout, instance);
    let effective_game_id =
        effective_game_id_from_origin(layout, instance, catalog_entry_id.as_deref());
    Ok(InstanceSummaryDto {
        id: instance.id.clone(),
        name: instance.name.clone(),
        adapter_id: instance.adapter_id.clone(),
        game_id: instance.game_id.clone(),
        catalog_entry_id,
        supports_koujou: crate::engine::koujou::instance_supports_koujou(&effective_game_id),
        state: instance.state.clone(),
        isolation: instance.isolation.clone(),
        overlay_mode: instance.overlay_mode.clone(),
        source_root: instance.source_root.clone(),
        base_id: instance.base_id.clone(),
        launch_count: instance.launch_count,
        last_launched_at: instance.last_launched_at.clone(),
        last_exit: instance.last_exit.clone(),
        created_at: instance.created_at.clone(),
        updated_at: instance.updated_at.clone(),
        game_root: instance.game_root(layout)?.to_string_lossy().to_string(),
        runtime: instance.runtime.clone(),
        executable_relative_path: instance.executable.relative_path.clone(),
    })
}

pub fn clamp_name(raw: &str) -> LauncherResult<String> {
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
pub fn save_root_paths(instance: &StoredInstance, root: &Path) -> Vec<PathBuf> {
    instance
        .save_roots
        .iter()
        .filter_map(store::root_spec_relative_path)
        .filter_map(|rel| crate::engine::paths::resolve_relative(root, rel).ok())
        .collect()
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

/// `InstancePatch`：**结构性不可改的字段根本不在这个结构体里**
/// （`id` / `sourceRoot` / `isolation` / `gameId`）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InstancePatch {
    pub name: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<BTreeMap<String, String>>,
    /// 缺席 = 不动；只接受 `auto` / `hidden`，非法值在服务层拒绝。
    pub window_mode: Option<String>,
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
