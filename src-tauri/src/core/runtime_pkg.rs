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

    /// 宿主形态：**由 `kind` 派生**，不额外占字段。
    ///
    /// 这样 `schemaVersion=1` 的老包（`jar` / `exe`）不需要迁移就落在进程形态；
    /// 新包用 `lib`（C ABI 动态库）或 `framework`（平台包入口）声明进程内形态。
    /// 老启动器读到未知 `kind` 会直接拒装（`manifest_problem`），不会误当 exe 起。
    pub fn host_kind(&self) -> RuntimeHostKind {
        match self.kind.as_str() {
            "lib" | "framework" => RuntimeHostKind::InProcess,
            _ => RuntimeHostKind::Process,
        }
    }

    /// `id@version`：装到盘上的目录名与驱动 id 都从这里来。
    pub fn tag(&self) -> String {
        format!("{}@{}", self.id, self.version)
    }
}

/// 运行时包的宿主形态（与 `core::runtime::RuntimePlan` 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeHostKind {
    Process,
    InProcess,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 风险：给能力位加字段后，旧清单（只写了四个位）被判成坏包，已装运行时全部变不可用。
    #[test]
    fn old_manifest_with_partial_capabilities_still_parses() {
        let raw = r#"{
            "schemaVersion": 1,
            "id": "kotera",
            "version": "0.4.2",
            "kind": "jar",
            "entry": "kotera-host.jar",
            "capabilities": { "nativeMods": true, "compiledCache": true }
        }"#;
        let package: RuntimePackage = serde_json::from_str(raw).expect("旧清单必须能读");
        assert!(package.capabilities.native_mods);
        assert!(package.capabilities.compiled_cache);
        // 新增位按缺省补齐，不是解析失败。
        assert!(!package.capabilities.input_forwarding);
        assert!(!package.capabilities.save_write_set);
        assert!(!package.capabilities.native_window);
        assert_eq!(package.host_kind(), RuntimeHostKind::Process);
    }

    /// 风险：`kind` 与宿主形态脱钩——进程内包被当进程起，或反之。
    #[test]
    fn host_kind_follows_payload_kind() {
        let mut package = RuntimePackage {
            schema_version: 1,
            id: "libera".to_string(),
            version: "1.0.0".to_string(),
            kind: "lib".to_string(),
            entry: "libera.so".to_string(),
            args: Vec::new(),
            capabilities: RuntimeCapabilities::default(),
            files: Vec::new(),
            requires: RuntimeRequires::default(),
        };
        assert_eq!(package.host_kind(), RuntimeHostKind::InProcess);
        package.kind = "framework".to_string();
        assert_eq!(package.host_kind(), RuntimeHostKind::InProcess);
        package.kind = "exe".to_string();
        assert_eq!(package.host_kind(), RuntimeHostKind::Process);
    }
}
