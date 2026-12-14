//! 自更新持久化：`updates/update-state.json`。
//!
//! 所有持久化对象带 `schemaVersion`（铁律 6）；读失败 fail-closed 由 `engine::store` 统一。
//! 内容：跳过版本、上次命中源、稳定 cohort、清单缓存（带 TTL）、已归档安装包台账。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::engine::paths::LauncherLayout;
use crate::engine::store::{read_json, write_json};

use super::manifest::UpdateManifest;

/// 持久化结构版本；字段语义变化时递增并在读取侧做迁移。
pub const UPDATE_SCHEMA_VERSION: u32 = 1;

/// 清单缓存保鲜期：冷启动不敲网，过期后非 force 检查才重新拉取。
pub const MANIFEST_CACHE_TTL_MS: u128 = 6 * 60 * 60 * 1000;

/// 一个已归档安装包的台账（`updates/<version>/` 下的文件）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ArchivedPackage {
    /// 目录内文件名（不含版本目录）。
    pub file: String,
    /// 清单里的签名原文（验签通过后留档，回滚前可复验）。
    #[serde(default)]
    pub signature: Option<String>,
    /// 是否通过 keyring 验签；未验过的包禁止安装 / 回滚。
    pub verified: bool,
    pub size: u64,
    pub downloaded_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStoreData {
    pub schema_version: u32,
    #[serde(default)]
    pub skip_version: Option<String>,
    #[serde(default)]
    pub last_source: Option<String>,
    /// 本机稳定灰度 cohort id（首次检查生成，之后不变）。
    #[serde(default)]
    pub cohort_id: Option<String>,
    #[serde(default)]
    pub last_check_at: Option<u64>,
    /// 最近一次成功拉取的清单（缓存兜底离线 / 冷启动）。
    #[serde(default)]
    pub manifest: Option<UpdateManifest>,
    #[serde(default)]
    pub manifest_fetched_at: Option<u64>,
    /// version → 归档包。
    #[serde(default)]
    pub archived: BTreeMap<String, ArchivedPackage>,
}

impl UpdateStoreData {
    pub fn fresh() -> Self {
        Self {
            schema_version: UPDATE_SCHEMA_VERSION,
            ..Self::default()
        }
    }
}

/// 读取更新状态；文件不存在 = 首次运行（合法空态），其余解析失败向上抛。
pub fn load(layout: &LauncherLayout) -> crate::core::error::LauncherResult<UpdateStoreData> {
    match read_json::<UpdateStoreData>(&layout.update_state_file(), "更新状态")? {
        Some(mut data) => {
            // 旧版本文件：当前只有 v1，保留版本号供未来迁移分支。
            data.schema_version = UPDATE_SCHEMA_VERSION;
            Ok(data)
        }
        None => Ok(UpdateStoreData::fresh()),
    }
}

pub fn save(
    layout: &LauncherLayout,
    data: &UpdateStoreData,
) -> crate::core::error::LauncherResult<()> {
    let mut data = data.clone();
    data.schema_version = UPDATE_SCHEMA_VERSION;
    write_json(&layout.update_state_file(), &data)
}

/// 取稳定 cohort id；没有就生成并由调用方落盘。
pub fn ensure_cohort_id(data: &mut UpdateStoreData) -> String {
    if let Some(id) = data.cohort_id.clone().filter(|id| !id.is_empty()) {
        return id;
    }
    let id = crate::engine::new_instance_id();
    data.cohort_id = Some(id.clone());
    id
}

/// 清单缓存是否仍在 TTL 内。
pub fn manifest_cache_fresh(data: &UpdateStoreData, now_ms: u128) -> bool {
    match (data.manifest.as_ref(), data.manifest_fetched_at) {
        (Some(_), Some(fetched_at)) => {
            now_ms.saturating_sub(u128::from(fetched_at)) < MANIFEST_CACHE_TTL_MS
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_layout(tag: &str) -> LauncherLayout {
        let dir = std::env::temp_dir().join(format!(
            "baka-update-store-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        LauncherLayout::new(&dir)
    }

    /// 风险：跳过版本没持久化，重启后又对同一版本弹更新。
    #[test]
    fn skip_version_round_trips_with_schema() {
        let layout = temp_layout("skip");
        let mut data = load(&layout).unwrap();
        assert_eq!(data.schema_version, UPDATE_SCHEMA_VERSION);
        data.skip_version = Some("0.2.0".to_string());
        save(&layout, &data).unwrap();

        let reloaded = load(&layout).unwrap();
        assert_eq!(reloaded.skip_version.as_deref(), Some("0.2.0"));
        assert_eq!(reloaded.schema_version, UPDATE_SCHEMA_VERSION);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：cohort 每次检查都变，灰度判定不稳定。
    #[test]
    fn cohort_id_is_stable_after_first_generation() {
        let mut data = UpdateStoreData::fresh();
        let first = ensure_cohort_id(&mut data);
        let second = ensure_cohort_id(&mut data);
        assert_eq!(first, second);
        assert!(!first.is_empty());
    }

    /// 风险：缓存 TTL 判定把过期清单当新鲜，冷启动永远不敲网。
    #[test]
    fn manifest_cache_ttl() {
        let mut data = UpdateStoreData::fresh();
        assert!(!manifest_cache_fresh(&data, 1_000));
        data.manifest = Some(UpdateManifest {
            version: "0.2.0".to_string(),
            notes: None,
            pub_date: None,
            platforms: Default::default(),
            rollout_percent: None,
            min_version: None,
            blocked_versions: Vec::new(),
        });
        data.manifest_fetched_at = Some(1_000);
        assert!(manifest_cache_fresh(
            &data,
            1_000 + MANIFEST_CACHE_TTL_MS - 1
        ));
        assert!(!manifest_cache_fresh(&data, 1_000 + MANIFEST_CACHE_TTL_MS));
    }
}
