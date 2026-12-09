//! Ports：业务需要、而由平台/游戏侧提供的能力。
//!
//! 只抽象**有替换价值**的东西——进程容器、游戏定义。路径拼接、字符串处理这类
//! 纯函数不套 Trait：多一层间接不会让它们更可测，只会让调用点更长。
//!
//! 方向：`platform`/`games` 实现这里的 Trait，`engine`/`host` 只依赖 Trait。
//! 因此本模块只允许依赖 `core::error`，不出现任何平台或游戏类型。

pub mod games;
pub mod process;
