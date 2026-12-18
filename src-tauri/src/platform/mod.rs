//! 平台差异：Job Object、Shell 唤起等只在这里落地；领域层不写 `#[cfg(windows)]` 分支。
//!
//! 多平台口径（`DESIGN.md` §19）：平台差异只有两种合法出口——
//! 1. **能力位**（`caps`）：回答"本机能不能"，UI 与安装器只读它；
//! 2. **函数**（`fs` / `job` / `shell`）：回答"怎么做"，调用方不关心实现。
//!
//! 领域层（`core` / `engine`）出现 `#[cfg(windows)]` 即视为越界。

pub mod assets;
pub mod caps;
pub mod dotnet;
pub mod fonts;
pub mod fs;
pub mod job;
pub mod overlay;
pub mod pe;
pub mod process;
pub mod proxy;
pub mod screen;
pub mod shell;
pub mod single_instance;
pub mod window;
