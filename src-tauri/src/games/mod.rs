//! 游戏适配：只放具体游戏的探测规则与运行时驱动；宿主与引擎不得出现具体游戏名。
//!
//! 游戏知识的成文处是 `games/<id>.json`（见 `definition`）；本目录的代码只负责
//! "把定义解释成宿主能用的东西"：探测候选、登记驱动。
//!
//! 宿主只认本模块的两个出口：`register_drivers` 与 `probe`；具体引擎（era / 将来的
//! 其它系）留在子模块里，命令面不认识它们。

pub mod definition;
pub mod era;

use serde::Serialize;

/// 目录探测的结果：一个可启动候选。
///
/// 形状由契约定死（`launcher_game_probe` 的返回），各引擎都往这里填，不给每个引擎
/// 各开一个 DTO——前端只该看到一种候选。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateExecutable {
    pub id: String,
    pub relative_path: String,
    pub arch: Option<String>,
    pub recommended: bool,
}

/// 组合根（`lib.rs`）调用一次：把内置运行时驱动登记进引擎注册表。
///
/// 为什么注册而不是让引擎直接引用：`engine` 不许 import `games`，游戏知识只往这边沉。
pub fn register_drivers() {
    era::register_drivers();
}

/// 给定已授权目录，列出可启动候选。
///
/// 探测规则（前缀 / 后缀 / id 生成）留在 `games/<id>.rs`；这里只决定"用哪条规则"。
/// 选择依据是目录里命中的定义，而不是调用方指名游戏——`launcher_game_probe` 只有 `dir`。
pub fn probe(dir: &str) -> Result<Vec<CandidateExecutable>, String> {
    era::probe_candidates(dir)
}
