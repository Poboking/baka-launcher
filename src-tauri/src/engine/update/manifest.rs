//! 自更新清单：兼容 tauri updater 的 `latest.json`，扩展字段全部可选、缺省即旧行为。
//!
//! 兼容面（tauri updater 原样）：
//! - `version` / `notes` / `pub_date`（注意下划线，serde 不能按 camelCase 猜）；
//! - `platforms["windows-x86_64"]{ url, signature }`。
//!
//! 扩展面（本启动器自建拉取层消费）：
//! - `rolloutPercent`：灰度比例，按本地稳定 cohort 决定是否提示；
//! - `minVersion`：当前版本低于它时不允许直接跳（缺中间升级路径），判 `blocked`；
//! - `blockedVersions`：被撤回 / 有问题的版本，命中即不提示。

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateManifest {
    pub version: String,
    #[serde(default)]
    pub notes: Option<String>,
    /// tauri 清单字段是 `pub_date`（snake_case），显式改名，不能走 camelCase。
    #[serde(rename = "pub_date", default)]
    pub pub_date: Option<String>,
    #[serde(default)]
    pub platforms: BTreeMap<String, PlatformManifest>,
    #[serde(default)]
    pub rollout_percent: Option<u32>,
    #[serde(default)]
    pub min_version: Option<String>,
    #[serde(default)]
    pub blocked_versions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformManifest {
    pub url: String,
    #[serde(default)]
    pub signature: Option<String>,
}

impl UpdateManifest {
    /// 选 Windows 条目。
    ///
    /// 优先级：tauri 规范键 `windows-x86_64`（发布脚本只校验它，CI 由 NSIS 产物生成）
    /// → 显式 NSIS 后缀 `windows-x86_64-nsis`（本仓只打 NSIS 包）→ 其它 `windows-x86_64-*` 兜底。
    /// 兜底必须同时满足两条：**x86_64 架构** + **不是 MSI**。精确键缺失时不能按 BTreeMap
    /// 字典序回退（`-msi` 会排在 `-nsis` 前），也不能接受 `windows-aarch64`：错架构 / 错格式
    /// 会先下几十 MB，最后卡在安装器的 `/S` 上，玩家只看到「安装失败」。
    pub fn windows_platform(&self) -> Option<(&str, &PlatformManifest)> {
        if let Some(platform) = self.platforms.get("windows-x86_64") {
            return Some(("windows-x86_64", platform));
        }
        if let Some(platform) = self.platforms.get("windows-x86_64-nsis") {
            return Some(("windows-x86_64-nsis", platform));
        }
        self.platforms
            .iter()
            .find(|(key, _)| {
                let key = key.as_str();
                key.starts_with("windows-x86_64") && !key.contains("-msi")
            })
            .map(|(key, platform)| (key.as_str(), platform))
    }
}

/// 版本号按数字段比较（`0.1.10` > `0.1.9`）；非数字后缀退化为字符串比较兜底。
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let segments = |raw: &str| -> Vec<u64> {
        raw.split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse::<u64>().ok())
            .collect()
    };
    let (aa, bb) = (segments(a), segments(b));
    let len = aa.len().max(bb.len());
    for index in 0..len {
        let x = aa.get(index).copied().unwrap_or(0);
        let y = bb.get(index).copied().unwrap_or(0);
        if x != y {
            return x.cmp(&y);
        }
    }
    a.cmp(b)
}

pub fn is_newer(remote: &str, current: &str) -> bool {
    compare_versions(remote, current) == Ordering::Greater
}

/// 稳定 cohort 桶（0..99）：同一 `cohortId + version` 永远落在同一桶，
/// 灰度比例调整时已命中的机器不会反复横跳。
pub fn cohort_bucket(cohort_id: &str, version: &str) -> u32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in cohort_id
        .as_bytes()
        .iter()
        .chain(b":".iter())
        .chain(version.as_bytes().iter())
    {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (hash % 100) as u32
}

/// 检查结论：`current` 无需提示 / `available` 可下载 / `blocked` 有新版本但策略扣留。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferDecision {
    Current,
    Available,
    Blocked,
}

/// 纯判定，不碰网络与盘：清单 + 当前版本 + 稳定 cohort + 跳过版本 → 该不该提示。
///
/// 顺序即优先级：版本不新 → 跳过 → 撤回名单 → 最低版本门槛 → 灰度比例。
pub fn decide(
    manifest: &UpdateManifest,
    current_version: &str,
    cohort_id: &str,
    skip_version: Option<&str>,
) -> OfferDecision {
    if !is_newer(&manifest.version, current_version) {
        return OfferDecision::Current;
    }
    if skip_version == Some(manifest.version.as_str()) {
        return OfferDecision::Current;
    }
    if manifest
        .blocked_versions
        .iter()
        .any(|blocked| blocked == &manifest.version)
    {
        return OfferDecision::Blocked;
    }
    if let Some(min_version) = manifest.min_version.as_deref() {
        if compare_versions(current_version, min_version) == Ordering::Less {
            return OfferDecision::Blocked;
        }
    }
    if let Some(rollout_percent) = manifest.rollout_percent {
        if rollout_percent < 100 && cohort_bucket(cohort_id, &manifest.version) >= rollout_percent {
            return OfferDecision::Blocked;
        }
    }
    OfferDecision::Available
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(version: &str) -> UpdateManifest {
        serde_json::from_value(serde_json::json!({
            "version": version,
            "notes": "fix",
            "pub_date": "2026-12-14T00:00:00Z",
            "platforms": {
                "windows-x86_64": { "url": "https://example.com/setup.exe", "signature": "sig" }
            }
        }))
        .expect("测试清单可解析")
    }

    /// 风险：tauri 清单的 `pub_date` 是下划线、平台键固定，解析错位会让整条更新链路空转。
    #[test]
    fn parses_tauri_style_manifest_and_platform() {
        let raw = r#"{
            "version": "0.2.0",
            "notes": "更新说明",
            "pub_date": "2026-12-14T00:00:00Z",
            "platforms": {
                "windows-x86_64": { "url": "https://example.com/a.exe", "signature": "abc" }
            },
            "rolloutPercent": 50,
            "minVersion": "0.1.0",
            "blockedVersions": ["0.1.9"]
        }"#;
        let parsed: UpdateManifest = serde_json::from_str(raw).expect("解析");
        assert_eq!(parsed.version, "0.2.0");
        assert_eq!(parsed.pub_date.as_deref(), Some("2026-12-14T00:00:00Z"));
        assert_eq!(parsed.rollout_percent, Some(50));
        assert_eq!(parsed.min_version.as_deref(), Some("0.1.0"));
        assert_eq!(parsed.blocked_versions, vec!["0.1.9"]);
        let (key, platform) = parsed.windows_platform().expect("有 Windows 条目");
        assert_eq!(key, "windows-x86_64");
        assert_eq!(platform.url, "https://example.com/a.exe");
        assert_eq!(platform.signature.as_deref(), Some("abc"));
    }

    /// 风险：精确 `windows-x86_64` 缺失时，回退不能按 BTreeMap 字典序把 `-msi` 排在
    /// `-nsis` 前面——本仓只发 NSIS，下成 MSI 后 `spawn_installer` 的 `/S` 静默参数不适用。
    #[test]
    fn fallback_prefers_nsis_suffix_over_lexicographic_windows_keys() {
        let parsed: UpdateManifest = serde_json::from_value(serde_json::json!({
            "version": "0.2.0",
            "platforms": {
                "windows-x86_64-msi": { "url": "https://example.com/setup.msi", "signature": "m" },
                "windows-x86_64-nsis": { "url": "https://example.com/setup.exe", "signature": "n" }
            }
        }))
        .expect("测试清单可解析");
        let (key, platform) = parsed.windows_platform().expect("有 Windows 条目");
        assert_eq!(key, "windows-x86_64-nsis");
        assert_eq!(platform.url, "https://example.com/setup.exe");

        let with_base: UpdateManifest = serde_json::from_value(serde_json::json!({
            "version": "0.2.0",
            "platforms": {
                "windows-x86_64": { "url": "https://example.com/base.exe", "signature": "b" },
                "windows-x86_64-nsis": { "url": "https://example.com/nsis.exe", "signature": "n" }
            }
        }))
        .expect("测试清单可解析");
        let (key, platform) = with_base.windows_platform().expect("有 Windows 条目");
        assert_eq!(key, "windows-x86_64");
        assert_eq!(platform.url, "https://example.com/base.exe");

        // 错架构 / 错格式：宁可不更新，也不能下错包。
        let arm_only: UpdateManifest = serde_json::from_value(serde_json::json!({
            "version": "0.2.0",
            "platforms": {
                "windows-aarch64": { "url": "https://example.com/arm.exe", "signature": "a" }
            }
        }))
        .expect("测试清单可解析");
        assert!(
            arm_only.windows_platform().is_none(),
            "ARM64 包不得当 x64 装"
        );

        let msi_only: UpdateManifest = serde_json::from_value(serde_json::json!({
            "version": "0.2.0",
            "platforms": {
                "windows-x86_64-msi": { "url": "https://example.com/setup.msi", "signature": "m" }
            }
        }))
        .expect("测试清单可解析");
        assert!(
            msi_only.windows_platform().is_none(),
            "MSI 不是本仓的安装包格式"
        );
    }

    #[test]
    fn compares_numeric_segments() {
        assert_eq!(compare_versions("0.1.10", "0.1.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.0.0", "0.9.9"), Ordering::Greater);
        assert_eq!(compare_versions("0.1.5", "0.1.5"), Ordering::Equal);
        assert!(is_newer("0.2.0", "0.1.5"));
        assert!(!is_newer("0.1.4", "0.1.5"));
    }

    /// 风险：灰度 cohort 不稳定会让同一台机器在「提示 / 不提示」之间反复横跳。
    #[test]
    fn cohort_bucket_is_stable_and_in_range() {
        let first = cohort_bucket("machine-id", "0.2.0");
        let second = cohort_bucket("machine-id", "0.2.0");
        assert_eq!(first, second);
        assert!(first < 100);
        let _ = cohort_bucket("machine-id", "0.3.0");
    }

    /// 风险：灰度 / 撤回 / 最低版本门槛任一失效，都会把不该提示的版本推给玩家。
    #[test]
    fn decide_applies_rollout_blocked_min_and_skip() {
        let mut m = manifest("0.2.0");
        assert_eq!(decide(&m, "0.1.5", "c", None), OfferDecision::Available);
        assert_eq!(decide(&m, "0.2.0", "c", None), OfferDecision::Current);
        assert_eq!(
            decide(&m, "0.1.5", "c", Some("0.2.0")),
            OfferDecision::Current
        );
        m.blocked_versions = vec!["0.2.0".to_string()];
        assert_eq!(decide(&m, "0.1.5", "c", None), OfferDecision::Blocked);
        m.blocked_versions.clear();
        m.min_version = Some("0.2.0".to_string());
        assert_eq!(decide(&m, "0.1.5", "c", None), OfferDecision::Blocked);
        m.min_version = None;
        m.rollout_percent = Some(0);
        assert_eq!(decide(&m, "0.1.5", "c", None), OfferDecision::Blocked);
        m.rollout_percent = Some(100);
        assert_eq!(decide(&m, "0.1.5", "c", None), OfferDecision::Available);
    }
}
