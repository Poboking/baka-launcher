//! 来源契约（`DESIGN.md` §20 / §21）：**纯数据**，不认识具体网盘实现或进程。
//!
//! 统一定义清单里的 `sources[]` 与两种获取模式：
//! - **Resolve**：来源先出「直链 + 请求头」，下载仍交给 `engine/download.rs`；
//! - **Materialize**：来源把文件直接解密/落盘到调用方给的暂存路径（MEGA）。
//!
//! 这里只做形状校验与不变量，不读盘、不联网、不 import 任何宿主模块。

use serde::{Deserialize, Serialize};

use super::error::{LauncherErrorDto, LauncherResult};

/// 持久化来源结构的版本；字段语义变化时必须递增并做迁移。
pub const SOURCE_SCHEMA_VERSION: u32 = 1;
const MAX_URL_LEN: usize = 4096;
const MAX_TOKEN_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    Http,
    Netdisk,
    Mega,
}

impl<'de> Deserialize<'de> for SourceKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let lower = raw.trim().to_ascii_lowercase();
        Ok(match lower.as_str() {
            "http" | "direct" => SourceKind::Http,
            "mega" => SourceKind::Mega,
            // 网盘目录可能直接写 provider 作为 kind（baidu_pan / 139yun…）；
            // 未知网盘保留为 Netdisk，由引擎按 provider 拒绝自动下载并引导打开来源。
            _ => SourceKind::Netdisk,
        })
    }
}

/// 网盘 provider 别名收敛为稳定 id；与口上目录 `source_for_link` 的映射保持一致。
/// `None` = 不认识的网盘（调用方应保留原值，最终由引擎给出 NetdiskUnsupported）。
pub fn canonical_netdisk_provider(raw: &str) -> Option<&'static str> {
    let value = raw.trim().to_ascii_lowercase();
    match value.as_str() {
        "" => return None,
        "baidu" | "baidu_pan" | "baiduyun" => return Some("baidu"),
        "quark" | "quark_pan" => return Some("quark"),
        "uc" | "uc_pan" | "uc_drive" => return Some("uc"),
        "pan123" | "123pan" | "123pan_pan" | "123" => return Some("pan123"),
        "xunlei" | "xunlei_pan" | "xl" => return Some("xunlei"),
        "c139" | "139" | "139pan" | "139yun" | "m139" => return Some("c139"),
        "pan115" | "115" | "115pan" | "115_pan" | "115cloud" => return Some("pan115"),
        "guangya" | "guangyapan" | "guangya_pan" => return Some("guangya"),
        "ilanzou" | "ilanzou_pan" | "lanzouy" | "lanzou_y" => return Some("ilanzou"),
        "lanzou" | "lanzou_pan" | "lanzouyun" => return Some("lanzou"),
        "mega" => return Some("mega"),
        _ => {}
    }
    if value.contains("百度") {
        Some("baidu")
    } else if value.contains("夸克") {
        Some("quark")
    } else if value.contains("uc") {
        Some("uc")
    } else if value.contains("123") {
        Some("pan123")
    } else if value.contains("139") || value.contains("和彩云") || value.contains("移动云盘")
    {
        Some("c139")
    } else if value.contains("115") {
        Some("pan115")
    } else if value.contains("迅雷") {
        Some("xunlei")
    } else if value.contains("光鸭") {
        Some("guangya")
    } else if value.contains("蓝奏") && (value.contains("优享") || value.contains("ilanzou")) {
        Some("ilanzou")
    } else if value.contains("蓝奏") {
        Some("lanzou")
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceAccess {
    Resolve,
    Materialize,
}

/// 清单条目上的一条来源。`kind` 决定走 Resolve 还是 Materialize；
/// `provider` 是稳定标识（`lanzou` / `quark` / `mega` / `http`…），具体解析归 engine。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRef {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub kind: SourceKind,
    pub provider: String,
    /// 分享页 / 直链 / MEGA 链接（MEGA 的 `#key` 只在内存与请求中使用，不写日志）。
    pub url: String,
    #[serde(default)]
    pub passcode: Option<String>,
    /// 网盘内文件/条目 id；文件夹分享必须指定，单文件分享可缺省。
    #[serde(default)]
    pub file_id: Option<String>,
    #[serde(default)]
    pub sha1: Option<String>,
    /// 解到游戏根下的子目录；`None` = 游戏根（与 `parts[].into` 同口径）。
    #[serde(default)]
    pub into: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
}

fn default_schema_version() -> u32 {
    SOURCE_SCHEMA_VERSION
}

impl SourceRef {
    /// 把目录里的网盘 provider 别名（baidu_pan 等）收敛为引擎认识的稳定 id。
    pub fn normalize_provider(&mut self) {
        match self.kind {
            SourceKind::Http => self.provider = "http".to_string(),
            SourceKind::Mega => self.provider = "mega".to_string(),
            SourceKind::Netdisk => {
                if let Some(provider) = canonical_netdisk_provider(&self.provider) {
                    self.provider = provider.to_string();
                }
            }
        }
    }

    pub fn access(&self) -> SourceAccess {
        match self.kind {
            SourceKind::Http | SourceKind::Netdisk => SourceAccess::Resolve,
            SourceKind::Mega => SourceAccess::Materialize,
        }
    }

    /// 形状闸：URL 协议、id/provider 字符集、相对落点。坏来源 fail-closed。
    pub fn validate(&self) -> LauncherResult<()> {
        if self.schema_version != SOURCE_SCHEMA_VERSION {
            return Err(LauncherErrorDto::new(
                super::error::ErrorCode::SchemaUnsupported,
                "来源记录版本不受支持",
            )
            .detail(format!(
                "source={} schemaVersion={}（本机支持 {}）",
                self.id, self.schema_version, SOURCE_SCHEMA_VERSION
            )));
        }
        if !valid_token(&self.id) {
            return Err(bad_source("来源 id 形状非法", &self.id));
        }
        if !valid_token(&self.provider) {
            return Err(bad_source("来源标识形状非法", &self.provider));
        }
        if self.url.len() > MAX_URL_LEN
            || self
                .url
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            || !(self.url.starts_with("https://") || self.url.starts_with("http://"))
        {
            return Err(bad_source(
                "来源地址必须是 http(s) 链接",
                &redacted_url(&self.url),
            ));
        }
        if let Some(passcode) = self.passcode.as_deref() {
            if passcode.len() > MAX_TOKEN_LEN || passcode.chars().any(|c| c.is_control()) {
                return Err(bad_source("提取码形状非法", &self.id));
            }
        }
        if let Some(file_id) = self.file_id.as_deref() {
            if file_id.is_empty()
                || file_id.len() > 512
                || file_id.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(bad_source("来源文件 id 非法", &self.id));
            }
        }
        if let Some(sha1) = self.sha1.as_deref() {
            if sha1.len() != 40 || !sha1.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(bad_source("来源 SHA-1 形状非法", &self.id));
            }
        }
        if let Some(into) = self.into.as_deref() {
            validate_relative(into).map_err(|detail| bad_source("来源落点路径非法", &detail))?;
        }
        match self.kind {
            SourceKind::Mega if self.provider != "mega" => {
                return Err(bad_source(
                    "MEGA 来源的 provider 必须是 mega",
                    &self.provider,
                ));
            }
            SourceKind::Http if self.provider != "http" => {
                return Err(bad_source(
                    "直链来源的 provider 必须是 http",
                    &self.provider,
                ));
            }
            _ => {}
        }
        Ok(())
    }

    /// 给日志/错误详情用的脱敏地址：去掉 `#key`、query 与 userinfo。
    pub fn redacted_url(&self) -> String {
        redacted_url(&self.url)
    }
}

fn valid_token(raw: &str) -> bool {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    raw.len() <= MAX_TOKEN_LEN
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

fn validate_relative(raw: &str) -> Result<(), String> {
    if raw.is_empty() || raw.len() > 512 || raw.contains('\0') || raw.contains('\\') {
        return Err(format!("into={raw:?}"));
    }
    if raw.starts_with('/') || raw.contains(':') {
        return Err(format!("into={raw}"));
    }
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("into={raw}"));
        }
        if segment.ends_with('.')
            || segment.ends_with(' ')
            || segment.chars().any(|c| c.is_control())
        {
            return Err(format!("into={raw}"));
        }
    }
    Ok(())
}

/// 脱敏 URL：保留 scheme + host + path，丢弃 query / fragment / userinfo。
pub fn redacted_url(raw: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(raw) else {
        return "(invalid-url)".to_string();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteEntry {
    pub entry_id: String,
    pub name: String,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub is_dir: bool,
}

/// Resolve 模式的产物：直链 + 下载时必须携带的请求头。
///
/// `headers` 可能包含 Cookie / Authorization 这类凭据：**禁止写日志、禁止进错误 DTO**。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLink {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub expires_at_ms: Option<u64>,
    /// 网盘里那个文件的真实名字；网盘直链不带扩展名时，安装侧只能靠它判断载荷类型。
    pub name: Option<String>,
}

fn bad_source(message: &str, detail: &str) -> LauncherErrorDto {
    LauncherErrorDto::new(super::error::ErrorCode::SourceLinkInvalid, message)
        .detail(detail.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SourceRef {
        SourceRef {
            schema_version: SOURCE_SCHEMA_VERSION,
            id: "primary".to_string(),
            kind: SourceKind::Netdisk,
            provider: "lanzou".to_string(),
            url: "https://wwaxl.lanzouc.com/ia62a4fl9qwd".to_string(),
            passcode: Some("fwn9".to_string()),
            file_id: None,
            sha1: Some("a".repeat(40)),
            into: None,
            label: None,
            size: None,
        }
    }

    // 风险：来源里的相对落点允许 `..` 或盘符，解包后把文件写到游戏根之外。
    #[test]
    fn escape_path_in_source_is_rejected() {
        let mut source = sample();
        source.into = Some("../escape".to_string());
        assert_eq!(
            source.validate().unwrap_err().code,
            "LAUNCHER_SOURCE_LINK_INVALID"
        );
        source.into = Some("C:/Windows".to_string());
        assert!(source.validate().is_err());
        source.into = Some("game/res".to_string());
        assert!(source.validate().is_ok());
    }

    // 风险：MEGA 链接的 `#key` 原样进日志/错误，等于把解密密钥写到诊断包。
    #[test]
    fn redacted_url_removes_fragment_query_and_userinfo() {
        let url = "https://mega.nz/folder/ABC#secretKey?x=1";
        let redacted = redacted_url(url);
        assert!(!redacted.contains("secretKey"), "{redacted}");
        assert!(!redacted.contains("x=1"), "{redacted}");
        assert!(redacted.contains("mega.nz/folder/ABC"), "{redacted}");

        let mut source = sample();
        source.kind = SourceKind::Mega;
        source.provider = "mega".to_string();
        source.url = "https://mega.nz/file/XYZ#topsecret".to_string();
        assert!(!source.redacted_url().contains("topsecret"));
    }

    // 风险：未知 schemaVersion 的来源被静默当当前版解析，未来字段含义变化后装错包。
    #[test]
    fn future_source_schema_is_rejected() {
        let mut source = sample();
        source.schema_version = SOURCE_SCHEMA_VERSION + 1;
        assert_eq!(
            source.validate().unwrap_err().code,
            "LAUNCHER_SCHEMA_UNSUPPORTED"
        );
    }

    // 风险：目录写 provider=baidu_pan 或把 kind 直接写成网盘名时被当成未知网盘，在线安装误失败。
    #[test]
    fn provider_alias_and_netdisk_kind_are_normalized() {
        assert_eq!(canonical_netdisk_provider("baidu_pan"), Some("baidu"));
        assert_eq!(canonical_netdisk_provider("123pan"), Some("pan123"));
        assert_eq!(canonical_netdisk_provider("139yun"), Some("c139"));
        assert_eq!(canonical_netdisk_provider("115pan"), Some("pan115"));
        assert_eq!(canonical_netdisk_provider("lanzouy"), Some("ilanzou"));
        assert_eq!(canonical_netdisk_provider("unknown_drive"), None);

        let mut source: SourceRef = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "kind": "baidu_pan",
            "provider": "baidu_pan",
            "url": "https://pan.baidu.com/s/1abc"
        }))
        .unwrap();
        assert_eq!(source.kind, SourceKind::Netdisk);
        source.normalize_provider();
        assert_eq!(source.provider, "baidu");

        let unknown: SourceRef = serde_json::from_value(serde_json::json!({
            "id": "s2",
            "kind": "unknown_drive",
            "provider": "unknown_drive",
            "url": "https://example.com/share/abc"
        }))
        .unwrap();
        assert_eq!(unknown.kind, SourceKind::Netdisk);
        assert_eq!(unknown.provider, "unknown_drive");
        assert_eq!(
            crate::engine::source::required_helper_for(&unknown)
                .unwrap_err()
                .code,
            "LAUNCHER_NETDISK_UNSUPPORTED"
        );
    }
}
