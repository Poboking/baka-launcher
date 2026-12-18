//! 可执行体探测的注册点。
//!
//! 为什么需要注册而不是直接调用：`engine` 不认识具体游戏（`DESIGN.md` §1.2），
//! 而"这个包里哪个 exe 是引擎"恰恰是游戏知识。装载方向与运行时驱动一致——
//! 组合根（`lib.rs` → `games::register_drivers`）把实现登记进来，`engine` 只问结果。
//!
//! 没登记时返回 `None`：宁可报"找不到可执行体"，也不猜一个 exe 去启动。

use std::path::Path;
use std::sync::{Arc, OnceLock};

/// 在解开的安装目录里找出该作为启动目标的可执行体（相对游戏根，`/` 分隔）。
pub trait ExecutableProbe: Send + Sync {
    fn probe(&self, root: &Path) -> Option<String>;
}

static PROBE: OnceLock<Arc<dyn ExecutableProbe>> = OnceLock::new();

/// 登记实现。重复登记保留先到的那个：组合根只该调用一次，重复说明装配有问题。
pub fn register(probe: Arc<dyn ExecutableProbe>) {
    if PROBE.set(probe).is_err() {
        eprintln!("[launcher] 可执行体探测器重复登记，已忽略后到的实现");
    }
}

/// 问当前登记的实现。`engine` 侧唯一入口。
pub fn probe(root: &Path) -> Option<String> {
    PROBE.get().and_then(|probe| probe.probe(root))
}
