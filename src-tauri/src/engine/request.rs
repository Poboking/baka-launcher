//! 实例创建/启动请求的宿主输入形状。
//!
//! TS adapter 编译好 `request + profile` 再传进来；引擎只按形状校验，不解释游戏语义。
//! 这些类型放在 engine 侧，避免 `tasks` 等后台执行体反向依赖 `host::commands`。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

fn default_include_saves() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateInstanceRequest {
    pub name: String,
    pub source_root: String,
    pub adapter_id: String,
    pub game_id: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub candidate_id: String,
    pub isolation: String,
    /// 把源目录的存档根一并带进实例。默认带：玩家从本地目录导入，多半是想接着玩。
    #[serde(default = "default_include_saves")]
    pub include_saves: bool,
    #[serde(default)]
    pub runtime_id: Option<String>,
    #[serde(default)]
    pub locale: Option<Value>,
    #[serde(default)]
    pub encoding: Option<Value>,
    #[serde(default)]
    pub notes: Option<String>,
}

/// `LaunchExecutable`（`sha256` 从 JS 传进来也不收：本结构体没有这个字段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutableInputDto {
    pub relative_path: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_window_mode")]
    pub window_mode: String,
}

fn default_window_mode() -> String {
    "auto".to_string()
}

/// `LaunchProfile`（adapter 在 TS 侧编译好，宿主不认识内容语义）。
///
/// 收而不用的四格（`candidateId` / `cwdRelative` / `runtime` / `warnings`）是**契约缺口**的
/// 直接后果：`LauncherInstance`（§5.1）里没有 cwd / 运行时需求的存放位置，宿主当前以
/// `gameRoot` 作为工作目录并把运行时需求判为未解析（见 `process::prepare_and_spawn`）。
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchProfileDto {
    #[serde(default)]
    pub candidate_id: String,
    pub executable: ExecutableInputDto,
    #[serde(default = "default_cwd_relative")]
    pub cwd_relative: String,
    #[serde(default)]
    pub runtime: Option<Value>,
    #[serde(default)]
    pub locale: Option<Value>,
    #[serde(default)]
    pub encoding: Option<Value>,
    #[serde(default)]
    pub save_roots: Vec<Value>,
    #[serde(default)]
    pub content_roots: Vec<Value>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

fn default_cwd_relative() -> String {
    ".".to_string()
}
