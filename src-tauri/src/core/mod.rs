//! 纯领域层：不依赖 Tauri、Windows API 或宿主状态。
//!
//! P0 只落 `schema` 与最小 `model`；后续 manifest、hash、catalog 解析、迁移都进这里。

pub mod base;
pub mod error;
pub mod fetch;
pub mod manifest;
pub mod model;
pub mod parallel;
pub mod ports;
pub mod runtime;
pub mod runtime_pkg;
pub mod schema;
pub mod source;
pub mod walk;
