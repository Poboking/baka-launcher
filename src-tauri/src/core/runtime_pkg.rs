//! 运行时包清单（`DESIGN.md` §9.3）：**纯数据**，不读盘、不验签、不解释参数。
//!
//! 一个运行时包 = ZIP：根 `runtime.json` + `runtime.sig` + 清单里列的全部文件。
//! 签名覆盖 `runtime.json` 的**字节原样**（见 §9.3 裁定），清单里的 `files[].sha256`
//! 锁住包内其余一切——不引入 JCS 规范化，少一处跨语言 bug 温床。

use serde::{Deserialize, Serialize};

use super::runtime::RuntimeCapabilities;

pub const RUNTIME_PKG_SCHEMA: u32 = 1;
pub const MANIFEST_NAME: &str = "runtime.json";
pub const SIGNATURE_NAME: &str = "runtime.sig";

/// 参数模板里**唯一**认可的占位符。拼参时逐字替换，不认识的一律拒绝。
pub const PLACEHOLDERS: [&str; 4] = ["{entry}", "{gameRoot}", "{runtimeDir}", "{instanceId}"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RuntimePackage {
    pub schema_version: u32,
    pub id: String,
    pub version: String,
    /// `jar`（要 JDK）或 `exe`（自带二进制）。
    pub kind: String,
    /// 入口文件，相对包根。
    pub entry: String,
    /// 参数模板；`entry` 未出现在这里时由驱动补在最前面。
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub capabilities: RuntimeCapabilities,
    #[serde(default)]
    pub files: Vec<RuntimeFile>,
    #[serde(default)]
    pub requires: RuntimeRequires,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeFile {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeRequires {
    /// JDK 主版本下限（`"17"`）；`None` = 不要求。
    #[serde(default)]
    pub jdk: Option<String>,
}

impl RuntimePackage {
    /// 入口在包内的相对路径（清单口径，posix 分隔）。
    pub fn entry_relative(&self) -> &str {
        &self.entry
    }

    /// `id@version`：装到盘上的目录名与驱动 id 都从这里来。
    pub fn tag(&self) -> String {
        format!("{}@{}", self.id, self.version)
    }
}
