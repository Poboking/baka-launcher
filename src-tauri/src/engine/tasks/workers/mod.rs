//! 各任务工作流：复制、导入 overlay、复制实例、切版本、修复、在线安装。

mod base_switch;
mod copy;
mod duplicate;
mod install;
mod overlay;
mod remove;
mod repair;

pub use base_switch::enqueue_base_switch;
pub use copy::enqueue_copy;
pub use duplicate::enqueue_duplicate;
pub use install::enqueue_install;
pub use overlay::enqueue_overlay;
pub use remove::enqueue_remove;
pub use repair::enqueue_repair;
