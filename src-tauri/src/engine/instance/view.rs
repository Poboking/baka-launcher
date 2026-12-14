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
    pub instance_root: String,
    pub game_root: String,
}

pub fn instance_dto(
    layout: &LauncherLayout,
    instance: &StoredInstance,
) -> LauncherResult<InstanceDto> {
    Ok(InstanceDto {
        instance_root: layout
            .instance_root(&instance.id)?
            .to_string_lossy()
            .to_string(),
        game_root: instance.game_root(layout)?.to_string_lossy().to_string(),
        instance: instance.clone(),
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
