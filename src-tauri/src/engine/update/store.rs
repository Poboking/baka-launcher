//! 自更新持久化：`updates/update-state.json`。
//!
//! 所有持久化对象带 `schemaVersion`（铁律 6）；读失败 fail-closed 由 `engine::store` 统一。
//! 内容：跳过版本、上次命中源、稳定 cohort、清单缓存（带 TTL）、已归档安装包台账。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::{LauncherLayout, UPDATE_STATE_FILE};
use crate::engine::store::{read_json, write_json};

use super::manifest::UpdateManifest;

/// 持久化结构版本；字段语义变化时递增并在读取侧做迁移。
/// v2：新增下载中断恢复字段 phase/received/total/percent（v1 缺省为 None）。
pub const UPDATE_SCHEMA_VERSION: u32 = 2;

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
    /// 最近一次竞速实际命中的清单 URL（可能是镜像）；仅用于下次竞速把它排最前，
    /// 不是面向玩家的来源展示。同一次成功检查里它与 check/state DTO 的 `source` 同值。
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
    /// 最近一次下载阶段：仅 downloading/verifying 进行中落盘；完成 / 失败 / 取消 / 跳过清空。
    /// 重启后据此把中断的下载收敛为可续传 idle，而不是恢复成没有任务、进度冻结的 downloading。
    #[serde(default)]
    pub phase: Option<String>,
    #[serde(default)]
    pub received: Option<u64>,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub percent: Option<u32>,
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
/// 未来版本明确拒绝：不能把更高版本的状态当当前空态继续跑，更不能在后续 save 时降级覆盖。
pub fn load(layout: &LauncherLayout) -> LauncherResult<UpdateStoreData> {
    let path = layout.update_state_file();
    match read_json::<UpdateStoreData>(&path, "更新状态")? {
        Some(mut data) => {
            if data.schema_version > UPDATE_SCHEMA_VERSION {
                return Err(unsupported_update_schema(&path, data.schema_version));
            }
            migrate(&mut data);
            Ok(data)
        }
        None => Ok(UpdateStoreData::fresh()),
    }
}

fn unsupported_update_schema(path: &Path, found: u32) -> LauncherErrorDto {
    LauncherErrorDto::new(
        ErrorCode::SchemaUnsupported,
        "更新状态版本高于本应用支持的版本，请升级应用",
    )
    .detail(format!(
        "{}：schemaVersion={}（本机支持 {}）",
        path.display(),
        found,
        UPDATE_SCHEMA_VERSION
    ))
}

/// 幂等迁移：旧版（v1）缺少的进度字段由 `#[serde(default)]` 补成 None，这里只盖章当前版本。
/// 重复读取 v2 文件不产生变化；未来升版在此追加分支。
fn migrate(data: &mut UpdateStoreData) {
    if data.schema_version < UPDATE_SCHEMA_VERSION {
        data.schema_version = UPDATE_SCHEMA_VERSION;
    }
}

/// 清空进行中下载的持久化进度（完成 / 失败 / 取消 / 跳过 / 重启收敛后调用）。
pub fn clear_progress(data: &mut UpdateStoreData) {
    data.phase = None;
    data.received = None;
    data.total = None;
    data.percent = None;
}

pub fn save(layout: &LauncherLayout, data: &UpdateStoreData) -> LauncherResult<()> {
    let path = layout.update_state_file();
    // 防降级闸：盘上是更高版本（或无法解析）时绝不盖写。管理器在读取失败后会以空态启动，
    // 若这里无条件盖章当前版本，就会把未来状态/损坏账本静默降级成 v2。
    if let Some(on_disk) = read_json::<UpdateStoreData>(&path, "更新状态")? {
        if on_disk.schema_version > UPDATE_SCHEMA_VERSION {
            return Err(unsupported_update_schema(&path, on_disk.schema_version));
        }
    }
    let mut data = data.clone();
    data.schema_version = UPDATE_SCHEMA_VERSION;
    write_json(&path, &data)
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

/* ----------------------------- 残留归档回收 ----------------------------- */

/// 纯规划：只读枚举 `updates/` 直接子项，按台账算出应删清单，不做任何写删。
///
/// 只认 `updates/` 这一层（版本目录是直接子目录；下载半包在版本目录内或顶层 `*.part`）：
/// - `update-state.json` 永不列入；
/// - 台账 `archived` 登记的版本目录一律保留，不递归进其内部；
/// - `active_version`（本进程下载中 / 上一轮中断可续传的版本）即使尚未验签入台账也保留，
///   避免删掉还能 Range 续传的半包目录；
/// - 其余未登记目录视为旧版本归档，整目录回收；
/// - 顶层孤儿 `*.part` 半包及其断点信封（`.part.json` / `.part.origin` / `.part.sN`）回收；
/// - 其它顶层文件（散落 exe 等）不列入，避免越界删除。
///
/// 目录名再过一遍单段形状闸，杜绝路径逃逸；`read_dir` 失败按空清单处理（回收是尽力而为）。
pub fn plan_orphan_archive_cleanup(
    updates_dir: &Path,
    archived: &BTreeMap<String, ArchivedPackage>,
    active_version: Option<&str>,
) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(updates_dir) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == UPDATE_STATE_FILE {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            let registered =
                archived.contains_key(&name) || active_version.is_some_and(|active| active == name);
            if registered || !crate::engine::paths::valid_component(&name) {
                continue;
            }
            targets.push(entry.path());
        } else if file_type.is_file() && is_partial_download_artifact(&name) {
            targets.push(entry.path());
        }
    }
    targets
}

fn is_partial_download_artifact(name: &str) -> bool {
    if name.ends_with(".part") || name.ends_with(".part.json") || name.ends_with(".part.origin") {
        return true;
    }
    name.rsplit_once(".part.s").is_some_and(|(_, index)| {
        !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// 执行残留回收：按 [`plan_orphan_archive_cleanup`] 的清单逐项删除。
///
/// 删除域结构性限定在 `layout.updates_dir()` 之下（清单路径全部由该目录枚举拼接），
/// 绝不触碰 `update-state.json` 与 `runtime/`、`webview-assets/`、`overlay/`、`saves/`。
/// `active_version` 为下载中 / 中断可续传版本，其目录保留。
/// 单项删除失败（文件被占用 / 权限不足）只记日志并继续下一项，不 panic、不 `unwrap`、不上抛；
/// 返回实际删除条目数，供调用方记日志。
pub fn cleanup_orphan_archives(
    layout: &LauncherLayout,
    archived: &BTreeMap<String, ArchivedPackage>,
    active_version: Option<&str>,
) -> usize {
    let updates_dir = layout.updates_dir();
    let targets = plan_orphan_archive_cleanup(&updates_dir, archived, active_version);
    let mut removed = 0usize;
    for path in targets {
        let result = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match result {
            Ok(()) => removed += 1,
            Err(err) => eprintln!(
                "[launcher] 更新残留回收失败，跳过：{}：{err}",
                path.display()
            ),
        }
    }
    removed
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

    /// 风险：v1 旧状态文件（无 phase/received/percent）读取不炸、盖章 v2、写回后字段齐全。
    #[test]
    fn v1_file_migrates_to_v2_and_stamps_on_save() {
        let layout = temp_layout("v1mig");
        let file = layout.update_state_file();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let v1 = r#"{
            "schemaVersion": 1,
            "skipVersion": "0.1.1",
            "lastSource": "https://gh-proxy.com/x/latest.json",
            "cohortId": "c",
            "lastCheckAt": 1,
            "manifest": null,
            "manifestFetchedAt": null,
            "archived": {}
        }"#;
        std::fs::write(&file, v1).unwrap();

        let loaded = load(&layout).unwrap();
        assert_eq!(loaded.schema_version, UPDATE_SCHEMA_VERSION);
        assert_eq!(loaded.skip_version.as_deref(), Some("0.1.1"));
        assert_eq!(loaded.phase, None);
        assert_eq!(loaded.received, None);

        save(&layout, &loaded).unwrap();
        let raw = std::fs::read_to_string(&file).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            saved["schemaVersion"],
            serde_json::json!(UPDATE_SCHEMA_VERSION)
        );
        assert!(saved["phase"].is_null());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：未来版本 update-state 被静默接受，后续 save 把它降级盖成 v2，未知字段丢失。
    #[test]
    fn future_update_state_is_rejected_and_save_never_downgrades() {
        let layout = temp_layout("future");
        let file = layout.update_state_file();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            r#"{"schemaVersion":99,"phase":"idle","skipVersion":"9.9.9"}"#,
        )
        .unwrap();

        let err = load(&layout).expect_err("未来版本必须拒绝");
        assert_eq!(err.code.as_str(), ErrorCode::SchemaUnsupported.as_str());

        // 即使内存是当前空态，save 也不得覆盖盘上的未来文件。
        let save_err = save(&layout, &UpdateStoreData::fresh()).expect_err("降级写回必须拒绝");
        assert_eq!(
            save_err.code.as_str(),
            ErrorCode::SchemaUnsupported.as_str()
        );
        let raw = std::fs::read_to_string(&file).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            doc["schemaVersion"],
            serde_json::json!(99),
            "未来文件原文必须保留"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：完成 / 取消后残留 phase 会让重启误判为下载中；clear_progress 必须清空活动标记。
    #[test]
    fn clear_progress_resets_active_marker() {
        let mut data = UpdateStoreData::fresh();
        data.phase = Some("downloading".to_string());
        data.received = Some(1);
        data.total = Some(2);
        data.percent = Some(50);
        clear_progress(&mut data);
        assert_eq!(data.phase, None);
        assert_eq!(data.received, None);
        assert_eq!(data.total, None);
        assert_eq!(data.percent, None);
    }

    /// 风险：未验签残留包留在 updates/ 被当缓存续传，续出的文件 SHA 对不上却已进安装流程。
    /// 冷启动回收必须删掉台账未登记的版本目录与顶层孤儿 *.part，同时保留登记版本、
    /// update-state.json 以及 updates/ 之外的 runtime/overlay/saves。
    #[test]
    fn reclaims_unregistered_version_dirs_and_orphan_parts_idempotently() {
        let layout = temp_layout("orphan");
        let updates = layout.updates_dir();
        std::fs::create_dir_all(updates.join("0.1.1")).unwrap();
        std::fs::write(
            updates.join("0.1.1").join("setup.exe"),
            b"unsigned-residual",
        )
        .unwrap();
        std::fs::create_dir_all(updates.join("0.2.0")).unwrap();
        std::fs::write(updates.join("0.2.0").join("setup.exe"), b"verified").unwrap();
        // 未验签入台账、但属于中断可续传的活动版本：必须保留，不能当残留删掉。
        std::fs::create_dir_all(updates.join("0.3.0")).unwrap();
        std::fs::write(updates.join("0.3.0").join("setup.exe"), b"resumable").unwrap();
        std::fs::write(updates.join("orphan.part"), b"half-download").unwrap();
        std::fs::write(layout.update_state_file(), b"{}").unwrap();
        // updates/ 之外的写域一律不碰。
        for outside in ["runtime", "overlay", "saves"] {
            let dir = layout.root().join(outside);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("keep.txt"), b"keep").unwrap();
        }

        let mut archived = BTreeMap::new();
        archived.insert(
            "0.2.0".to_string(),
            ArchivedPackage {
                file: "setup.exe".to_string(),
                signature: Some("sig".to_string()),
                verified: true,
                size: 9,
                downloaded_at: 1,
            },
        );

        // 纯规划：清单只含未登记目录与孤儿半包，不碰盘；登记版本与活动版本都不在清单里。
        let planned = plan_orphan_archive_cleanup(&updates, &archived, Some("0.3.0"));
        assert!(planned.iter().any(|p| p == &updates.join("0.1.1")));
        assert!(planned.iter().any(|p| p == &updates.join("orphan.part")));
        assert!(!planned.iter().any(|p| p == &updates.join("0.2.0")));
        assert!(!planned.iter().any(|p| p == &updates.join("0.3.0")));
        assert!(!planned
            .iter()
            .any(|p| p == &updates.join(UPDATE_STATE_FILE)));

        let removed = cleanup_orphan_archives(&layout, &archived, Some("0.3.0"));
        assert_eq!(removed, 2);
        assert!(!updates.join("0.1.1").exists());
        assert!(!updates.join("orphan.part").exists());
        assert!(updates.join("0.2.0").join("setup.exe").is_file());
        assert!(updates.join("0.3.0").join("setup.exe").is_file());
        assert!(layout.update_state_file().is_file());
        for outside in ["runtime", "overlay", "saves"] {
            assert!(layout.root().join(outside).join("keep.txt").is_file());
        }

        // 幂等：再跑一次无项可删，登记版本、活动版本与状态文件仍在。
        assert_eq!(
            cleanup_orphan_archives(&layout, &archived, Some("0.3.0")),
            0
        );
        assert!(updates.join("0.2.0").join("setup.exe").is_file());
        assert!(updates.join("0.3.0").join("setup.exe").is_file());
        assert!(layout.update_state_file().is_file());

        let _ = std::fs::remove_dir_all(layout.root());
    }

    // 风险：只删顶层 `.part`，断点信封与分段文件成为永久垃圾；更糟的是版本目录重下时
    // 残留分段复活坏包。顶层孤儿产物必须全部回收。
    #[test]
    fn reclaims_orphan_partial_metadata_and_segments() {
        let layout = temp_layout("orphan-parts");
        let updates = layout.updates_dir();
        std::fs::create_dir_all(&updates).unwrap();
        for name in [
            "setup.part",
            "setup.part.json",
            "setup.part.origin",
            "setup.part.s0",
            "setup.part.s11",
        ] {
            std::fs::write(updates.join(name), b"x").unwrap();
        }
        // 非断点文件不能误删。
        std::fs::write(updates.join("setup.part.keep"), b"keep").unwrap();
        std::fs::write(updates.join("setup.part.sx"), b"keep").unwrap();

        let archived = BTreeMap::new();
        let removed = cleanup_orphan_archives(&layout, &archived, None);
        assert_eq!(removed, 5);
        assert!(!updates.join("setup.part").exists());
        assert!(!updates.join("setup.part.json").exists());
        assert!(!updates.join("setup.part.origin").exists());
        assert!(!updates.join("setup.part.s0").exists());
        assert!(!updates.join("setup.part.s11").exists());
        assert!(updates.join("setup.part.keep").is_file());
        assert!(updates.join("setup.part.sx").is_file());
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
