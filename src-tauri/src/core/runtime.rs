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
use super::error::ErrorCode;

/// 宿主形态：驱动只描述"以什么形态跑起来"，**怎么跑**归 `engine`。
///
/// 多平台的分叉点就在这里：桌面三平台是 `Process`，移动端（W^X 禁止从可写目录
/// `execve`）只能是 `InProcess`。`engine` 只 match 一次，不认识平台名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimePlan {
    Process(LaunchSpec),
    InProcess(InProcessSpec),
}

impl RuntimePlan {
    /// 诊断与 UI 用的稳定标签（不与错误码混用）。
    pub fn host_kind(&self) -> &'static str {
        match self {
            Self::Process(_) => "process",
            Self::InProcess(_) => "inprocess",
        }
    }
}

/// 进程内形态：宿主与运行时共处一个地址空间，没有 argv / stdout / Job Object。
///
/// 交付方（如 eratw-android 的多平台运行时）只承诺"库 + C ABI 入口符号"，
/// 不承诺它是哪个平台的产物：`.so` / `.dylib` / framework 入口都由驱动解析。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InProcessSpec {
    /// 运行根：引擎唯一允许读写的目录（等价于进程形态的 `cwd`）。
    pub data_root: PathBuf,
    /// 已解析成绝对路径的运行时库。
    pub library: PathBuf,
    /// 入口符号（C ABI）。缺省符号见 [`INPROCESS_ENTRY_SYMBOL`]。
    pub symbol: String,
    /// 位置参数：占位符已在驱动侧展开，宿主不拼 shell、不做变量展开。
    pub args: Vec<String>,
}

/// 进程内运行时的缺省入口符号。第三方可以在清单里改写，但不建议。
pub const INPROCESS_ENTRY_SYMBOL: &str = "baka_runtime_entry";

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
///
/// `default` 挂在容器上：旧清单只写了一部分字段时按缺省补齐，**不因为多一个能力位
/// 就把已装好的运行时判成坏包**（向后兼容的唯一入口）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RuntimeCapabilities {
    /// 原生 Mod（不物化进 overlay，由运行时自己装载）。
    pub native_mods: bool,
    /// 存档旁挂（不写游戏根的 `sav/`）。
    pub sidecar_saves: bool,
    /// headless 屏幕表（`RT2SCREENS/1`）。
    pub display_list: bool,
    /// 预编译缓存（`compiled/<runtimeId>/...`）。
    pub compiled_cache: bool,
    /// 能接收宿主转发的输入（进程内形态必须有，否则只能黑屏跑）。
    pub input_forwarding: bool,
    /// 每回合/退出时能声明写过的路径：决定存档快照是"整目录"还是"写集合"。
    pub save_write_set: bool,
    /// 自带原生窗口；为假时宿主必须提供画面承载面。
    pub native_window: bool,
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

/// 驱动拒绝启动的原因。缺省的错误码由调用方（`engine::process`）按"启动程序无效"填，
/// 驱动只有在**确实知道原因**时才指定：例如机器上根本没有它要的运行库。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareError {
    pub message: String,
    pub detail: Option<String>,
    /// 玩家看到的稳定错误面；`None` = 由调用方填默认值。
    pub code: Option<ErrorCode>,
}

impl PrepareError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            detail: None,
            code: None,
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn code(mut self, code: ErrorCode) -> Self {
        self.code = Some(code);
        self
    }
}

/// 运行时的唯一入口。实现者不持有宿主状态，也不 spawn：起进程归 `engine::process`。
///
/// 两种形态只需实现其一，也可以两者都实现（同一个运行时在桌面起进程、在移动端内嵌）：
/// - 进程形态：实现 [`RuntimeDriver::prepare`]；
/// - 进程内形态：实现 [`RuntimeDriver::plan`]。
///
/// `engine` 只调 `plan`，所以"驱动怎么跑"与"宿主怎么承载"之间只有这一个分叉点。
pub trait RuntimeDriver: Send + Sync {
    /// 稳定 id（与 `instance.runtime.id` 对齐）。动态装载的运行时（第三方签名包）
    /// 也要能给出自己的 id，所以这里是 `&str` 而不是 `&'static str`。
    fn id(&self) -> &str;

    fn capabilities(&self) -> RuntimeCapabilities;

    /// 启动前预检。返回空表示没有可展示的问题；**不改变**启动结果。
    fn probe(&self, ctx: &PrepareContext) -> Vec<ProbeIssue>;

    /// 组装进程形态的 `LaunchSpec`。
    ///
    /// 进程内形态的驱动不实现它：缺省实现明确报"没有进程形态"，不静默返回假路径。
    fn prepare(&self, _ctx: &PrepareContext) -> Result<LaunchSpec, PrepareError> {
        Err(PrepareError::new("这个运行时没有进程形态").detail(format!(
            "driver={}；进程内运行时需要实现 RuntimeDriver::plan",
            self.id()
        )))
    }

    /// 组装宿主形态。缺省把 `prepare` 的结果包成进程形态，既有驱动不用改一行。
    ///
    /// 拒绝必须给出人话原因，不静默降级。
    fn plan(&self, ctx: &PrepareContext) -> Result<RuntimePlan, PrepareError> {
        self.prepare(ctx).map(RuntimePlan::Process)
    }

    /// 运行时是否使用游戏根里的配置/引擎注入（宿主会补字体、传递用 Emuera 引擎）。
    /// 外部 Electron 运行时返回 `false`：它自己管理 `ere.config.json` 与 userData。
    fn uses_game_root_config(&self) -> bool {
        true
    }
}
