//! 进程容器端口。
//!
//! Engine 只关心一件事：这棵进程树能不能被**一次收干净**（停止、宿主退出、崩溃）。
//! Job Object / process group / 别的平台等价物是实现细节，不进业务流程。
//!
//! 句柄用 [`NativeProcess`] 不透明传递：Engine 拿得到、传得回，但不解释它。

use std::sync::Arc;

use crate::core::error::LauncherResult;

/// 平台进程句柄的不透明包装。只有适配器知道 `usize` 里装的是什么。
#[derive(Debug, Clone, Copy)]
pub struct NativeProcess(pub usize);

/// 一棵进程树的容器。
pub trait ProcessContainment: Send + Sync {
    /// 把刚创建（挂起态）的进程挂进容器。必须先于恢复线程执行。
    fn assign(&self, process: NativeProcess) -> LauncherResult<()>;

    /// 结束容器里的所有进程；`code` 写进它们收到的退出码。
    fn terminate(&self, code: u32) -> LauncherResult<()>;

    /// 容器里还活着的进程数；`None` = 该平台查不出读数。
    fn process_count(&self) -> Option<u32>;
}

/// 每次启动新建一个容器。
pub trait ContainmentFactory: Send + Sync {
    fn create(&self) -> LauncherResult<Arc<dyn ProcessContainment>>;
}

/// 强制收树时写进退出码的标记值（`LAUN`）。语义在 Engine，数值由适配器使用。
pub const STOP_EXIT_CODE: u32 = 0x4C41_554E;
