//! 创意工坊（`DESIGN.md` §10）：源 → 索引 → 解析 → 装进实例。
//!
//! 与内容包的分工：内容包是"玩家自己选的 ZIP"，工坊是"从签名索引里挑的包"。
//! 两者最终都走同一条落盘链路（`engine::content::{plan, apply}`），本模块只负责
//! **在进链路之前**把来源、签名、依赖与载荷类型钉死。
//!
//! - `verify`：包闸（签名 + 载荷类型 + 条目逃逸）。
//! - `source` / `index`：源与签名索引快照。
//! - `resolve`：依赖 / 冲突 / 加载顺序 → `content.lock.json`。
//! - `search`：本地索引（懒加载，启动零成本）。

pub(crate) mod index;
pub(crate) mod install;
pub(crate) mod resolve;
pub(crate) mod search;
pub(crate) mod source;
pub(crate) mod verify;

#[cfg(test)]
mod tests;
