//! 游戏适配：只放具体游戏的探测规则与运行时驱动；宿主与引擎不得出现具体游戏名。

pub mod era;

/// 组合根（`lib.rs`）调用一次：把内置运行时驱动登记进引擎注册表。
///
/// 为什么注册而不是让引擎直接引用：`engine` 不许 import `games`，游戏知识只往这边沉。
pub fn register_drivers() {
    era::register_drivers();
}
