//! 平台差异：Job Object、Shell 唤起等只在这里落地；领域层不写 `#[cfg(windows)]` 分支。

pub mod fs;
pub mod job;
pub mod shell;
pub mod window;
