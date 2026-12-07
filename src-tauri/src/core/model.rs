//! 跨宿主/运行时共享的领域值对象。
//!
//! 这些类型只描述数据形状，不含 I/O、路径解析或游戏知识；`store` 直接复用。

use serde::{Deserialize, Serialize};

fn default_channel() -> String {
    "bundled".to_string()
}

/// 实例声明的运行时。`version` / `channel` 允许为空，解析由 `RuntimeDriver` 负责。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeRef {
    pub id: String,
    #[serde(default)]
    pub version: String,
    #[serde(default = "default_channel")]
    pub channel: String,
}

impl RuntimeRef {
    pub fn from_id(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            version: String::new(),
            channel: default_channel(),
        }
    }
}

/// 内容包引用：只记录锁定身份，不存包体或安装状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentPackageRef {
    pub id: String,
    pub version: String,
    pub hash: String,
}

/// `content.lock.json` 的实例内副本。P0 只建立空锁定；包解析在 P5。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentLock {
    #[serde(default)]
    pub packages: Vec<ContentPackageRef>,
    #[serde(default)]
    pub load_order: Vec<String>,
}
