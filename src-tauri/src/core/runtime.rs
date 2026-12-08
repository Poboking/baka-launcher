//! 运行时契约（`DESIGN.md` §9）：**纯数据**，不认识任何具体游戏或运行时。
//!
//! 这里只有三样东西：解析出来的 `LaunchSpec`（一次启动的完整描述）、
//! `PrepareContext`（驱动需要的输入快照）、`RuntimeDriver`（驱动的唯一入口）。
//! 宿主不许在别处拼 program/args/cwd；Emuera、Kotera、第三方运行时都是这个 trait 的实现。
//!
//! 边界：本模块不读盘、不探窗口、不认识 `tauri` / `windows-sys`。

use std::collections::BTreeMap;
use std::path::PathBuf;

/// 实例声明的运行时（`instance.json` 里的 `runtime`，形状见 `core::model`）。
pub use super::model::RuntimeRef;

/// 一次启动的完整描述：**唯一**允许跨层传递的启动形态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    /// `auto` / `hidden`（窗口模式由实例声明，驱动不改写）。
    pub window_mode: String,
    /// 进程树策略：Job Object 是否在句柄关闭时杀整棵树。
    pub kill_tree_on_close: bool,
}

/// 运行时能力位（UI 与安装器只读它，不猜运行时身份）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeCapabilities {
    /// 原生 Mod（不物化进 overlay，由运行时自己装载）。
    pub native_mods: bool,
    /// 存档旁挂（不写游戏根的 `sav/`）。
    pub sidecar_saves: bool,
    /// headless 屏幕表（`RT2SCREENS/1`）。
    pub display_list: bool,
    /// 预编译缓存（`compiled/<runtimeId>/...`）。
    pub compiled_cache: bool,
}

/// 驱动输入：**只有已解析的绝对路径与实例字段**，不含宿主状态。
#[derive(Debug, Clone)]
pub struct PrepareContext {
    pub instance_id: String,
    /// 实例的运行根（overlay 物化后就是 `overlay/`）。
    pub game_root: PathBuf,
    pub executable_relative_path: String,
    pub executable_args: Vec<String>,
    pub executable_env: BTreeMap<String, String>,
    pub window_mode: String,
    /// 已声明的存档根绝对路径（驱动只读，用来做可写预检）。
    pub save_roots: Vec<PathBuf>,
    pub content_roots: Vec<PathBuf>,
    pub runtime: Option<RuntimeRef>,
}

/// 预检结果：可展示的问题，不是错误（错误走 `prepare` 的 `Result`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeIssue {
    pub code: String,
    pub message: String,
    pub detail: Option<String>,
}

/// 驱动拒绝启动的原因。错误码由调用方映射成稳定 `LAUNCHER_*` 码，驱动不自造错误面。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareError {
    pub message: String,
    pub detail: Option<String>,
}

impl PrepareError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            detail: None,
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// 运行时的唯一入口。实现者不持有宿主状态，也不 spawn：起进程归 `engine::process`。
pub trait RuntimeDriver: Send + Sync {
    /// 稳定 id（与 `instance.runtime.id` 对齐）。动态装载的运行时（第三方签名包）
    /// 也要能给出自己的 id，所以这里是 `&str` 而不是 `&'static str`。
    fn id(&self) -> &str;

    fn capabilities(&self) -> RuntimeCapabilities;

    /// 启动前预检。返回空表示没有可展示的问题；**不改变**启动结果。
    fn probe(&self, ctx: &PrepareContext) -> Vec<ProbeIssue>;

    /// 组装 `LaunchSpec`。拒绝必须给出人话原因，不静默降级。
    fn prepare(&self, ctx: &PrepareContext) -> Result<LaunchSpec, PrepareError>;
}
