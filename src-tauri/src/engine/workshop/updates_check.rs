//! 工坊包更新提醒：跨实例汇总「已装包 vs 源索引最高版」，结论持久化 + TTL。
//!
//! 与单实例的 [`super::install::updates`] 共用同一套版本语义（[`resolve::Version`]
//! + [`super::search::find`]），区别只在：
//! - 入口遍历所有实例的内容锁，按包 id 去重，输出三态结论；
//! - 结论落 `<数据根>/workshop-updates.json`（带 `schemaVersion`/`checkedAt`），
//!   TTL 内零网络直接回旧结论；
//! - 检查只在玩家进入工坊界面或显式 `force` 时发生，**不挂冷启动**（AGENTS §3）。
//!
//! 失败口径（断网 / 源签名失败 / 刷新失败）：保留上一次成功结论，只把 `stale` 置真，
//! 不清空、不把已装包改标成异常；没有旧结论时才用本地缓存索引给中性的 `unknown`。
//! 源被玩家删除不算刷新失败：直接重算，对应包落 `unknown`（source_missing），不保留旧红点。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::index;
use super::resolve::{self, LockPackageDto, Version};
use super::search;
use super::source::{self, WorkshopSourceDto};
use crate::core::error::{internal, io_failure, LauncherResult};
use crate::engine::paths::LauncherLayout;
use crate::engine::{store, EmitFn};

/// 结论文件：数据根下一个固定文件（与 `catalog/` 缓存同级，不进工坊缓存目录）。
const UPDATES_FILE: &str = "workshop-updates.json";
/// 持久化信封版本：结构升级时 +1；旧文件缺字段靠 serde 默认值补齐，不静默清空。
const CHECK_SCHEMA_VERSION: u32 = 1;
/// 结论保鲜期：6 小时。TTL 内进工坊不重复联网刷新源索引。
const CHECK_TTL_MS: u64 = 6 * 60 * 60 * 1000;

pub(crate) const STATUS_LATEST: &str = "latest";
pub(crate) const STATUS_UPDATE_AVAILABLE: &str = "update_available";
pub(crate) const STATUS_UNKNOWN: &str = "unknown";

/// 单个包的检查结论。`latestVersion` 在 `unknown` 时为 `None`。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkshopPackageUpdateDto {
    pub package_id: String,
    pub installed_version: String,
    pub latest_version: Option<String>,
    /// `latest` | `update_available` | `unknown`
    pub status: String,
    /// 稳定机器码（如 `index_missing`），不进玩家文案；`latest`/`update_available` 为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 落盘信封 + 命令返回体。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkshopUpdatesStateDto {
    pub schema_version: u32,
    /// Unix 毫秒；失败保留旧结论时不刷新它，TTL 不被一次失败重置。
    pub checked_at: u64,
    /// 上一次检查是否失败/过期：旧结论仍可回显，只是不保证新鲜。
    pub stale: bool,
    pub updates: Vec<WorkshopPackageUpdateDto>,
}

fn state_path(layout: &LauncherLayout) -> PathBuf {
    layout.root().join(UPDATES_FILE)
}

fn read_state(layout: &LauncherLayout) -> Option<WorkshopUpdatesStateDto> {
    let bytes = std::fs::read(state_path(layout)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// 原子写：同目录临时文件写完再 rename，并发检查或写盘失败都不会截坏旧结论。
fn write_state(layout: &LauncherLayout, state: &WorkshopUpdatesStateDto) -> LauncherResult<()> {
    let path = state_path(layout);
    let dir = path
        .parent()
        .ok_or_else(|| internal("工坊更新结论路径无效"))?;
    std::fs::create_dir_all(dir).map_err(|err| io_failure("创建工坊更新目录", dir, &err))?;
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|err| internal("序列化工坊更新结论失败").detail(err.to_string()))?;
    static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(format!(
        ".{UPDATES_FILE}.tmp-{}-{}",
        std::process::id(),
        WRITE_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::write(&tmp, &bytes).map_err(|err| io_failure("写入工坊更新结论", &tmp, &err))?;
    if let Err(err) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io_failure("替换工坊更新结论", &path, &err));
    }
    Ok(())
}

/// 缓存是否仍在 TTL 内。`now_ms` 由调用方注入，判定不依赖真实时钟（测试可钉边界）。
fn cache_is_fresh(checked_at: u64, now_ms: u128) -> bool {
    now_ms >= u128::from(checked_at) && now_ms - u128::from(checked_at) < u128::from(CHECK_TTL_MS)
}

/// 要不要联网重查：`force` 跳过 TTL；无结论或结论过期才刷新。
/// 失败保留旧结论时 `checkedAt` 不前进，TTL 过后自然重试，TTL 内不重复联网。
fn should_refresh(cached: Option<&WorkshopUpdatesStateDto>, force: bool, now_ms: u128) -> bool {
    if force {
        return true;
    }
    match cached {
        Some(state) => !cache_is_fresh(state.checked_at, now_ms),
        None => true,
    }
}

/// 三态判定纯函数：只在版本可解析且索引更高时给 `update_available`；
/// 索引缺失/版本不可比一律 `unknown`，绝不把 `unknown` 当可更新。
fn classify_versions(package_id: &str, installed: &str, latest: &str) -> WorkshopPackageUpdateDto {
    let (Some(installed_version), Some(latest_version)) =
        (Version::parse(installed), Version::parse(latest))
    else {
        return unknown(package_id, installed, Some(latest), "version_unparsable");
    };
    if latest_version > installed_version {
        WorkshopPackageUpdateDto {
            package_id: package_id.to_string(),
            installed_version: installed.to_string(),
            latest_version: Some(latest.to_string()),
            status: STATUS_UPDATE_AVAILABLE.to_string(),
            reason: None,
        }
    } else {
        // 本地版本等于或高于索引（本地目录源、预发布等）都算最新，不谎报更新。
        WorkshopPackageUpdateDto {
            package_id: package_id.to_string(),
            installed_version: installed.to_string(),
            latest_version: Some(latest.to_string()),
            status: STATUS_LATEST.to_string(),
            reason: None,
        }
    }
}

fn unknown(
    package_id: &str,
    installed: &str,
    latest: Option<&str>,
    reason: &str,
) -> WorkshopPackageUpdateDto {
    WorkshopPackageUpdateDto {
        package_id: package_id.to_string(),
        installed_version: installed.to_string(),
        latest_version: latest.map(str::to_string),
        status: STATUS_UNKNOWN.to_string(),
        reason: Some(reason.to_string()),
    }
}

/// 一条锁记录 → 结论。来源/索引缺失都落 `unknown`（中性，不是包异常）。
fn classify_entry(layout: &LauncherLayout, entry: &LockPackageDto) -> WorkshopPackageUpdateDto {
    if entry.source_id.is_empty() {
        return unknown(&entry.id, &entry.version, None, "missing_source");
    }
    let source = match source::get(layout, &entry.source_id) {
        Ok(source) => source,
        Err(_) => return unknown(&entry.id, &entry.version, None, "source_missing"),
    };
    let index = match index::read_cached_arc(layout, &source) {
        Ok(Some(index)) => index,
        Ok(None) => return unknown(&entry.id, &entry.version, None, "index_missing"),
        Err(_) => return unknown(&entry.id, &entry.version, None, "index_unreadable"),
    };
    let Some(newest) = search::find(&index.packages, &entry.id, None) else {
        return unknown(&entry.id, &entry.version, None, "not_in_index");
    };
    classify_versions(&entry.id, &entry.version, &newest.version)
}

/// 跨实例按包 id 合并：任一实例可更新就报可更新；否则已知最新优先于 unknown。
fn merge_update(
    merged: &mut BTreeMap<String, WorkshopPackageUpdateDto>,
    dto: WorkshopPackageUpdateDto,
) {
    let rank = |status: &str| match status {
        STATUS_UPDATE_AVAILABLE => 3,
        STATUS_LATEST => 2,
        _ => 1,
    };
    match merged.get(&dto.package_id) {
        Some(existing) if rank(&existing.status) >= rank(&dto.status) => {}
        _ => {
            merged.insert(dto.package_id.clone(), dto);
        }
    }
}

/// 遍历所有实例的内容锁，汇总全部已装包结论（只读本地锁与缓存索引，不联网）。
pub(crate) fn collect_updates(
    layout: &LauncherLayout,
) -> LauncherResult<Vec<WorkshopPackageUpdateDto>> {
    let instances = store::load_all_instances(layout)?;
    let mut merged: BTreeMap<String, WorkshopPackageUpdateDto> = BTreeMap::new();
    for instance in &instances {
        let Some(lock) = resolve::read_lock(layout, &instance.id)? else {
            continue;
        };
        for entry in &lock.packages {
            merge_update(&mut merged, classify_entry(layout, entry));
        }
    }
    Ok(merged.into_values().collect())
}

/// 所有实例锁里出现过的源 id（去重）；只刷新「确实装了包」的源。
fn installed_source_ids(layout: &LauncherLayout) -> LauncherResult<Vec<String>> {
    let instances = store::load_all_instances(layout)?;
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for instance in &instances {
        let Some(lock) = resolve::read_lock(layout, &instance.id)? else {
            continue;
        };
        for entry in &lock.packages {
            if !entry.source_id.is_empty() {
                ids.insert(entry.source_id.clone());
            }
        }
    }
    Ok(ids.into_iter().collect())
}

/// 刷新单个源的签名索引：传输层复用工坊同步同一条链路，验签红线不放宽。
async fn refresh_source(layout: &LauncherLayout, source: &WorkshopSourceDto) -> LauncherResult<()> {
    let (bytes, signature) = match source.kind.as_str() {
        "dir" => index::read_dir_source(&source.location)?,
        "https" => {
            let client = crate::engine::install::client()?;
            index::fetch_https(&client, &source.location).await?
        }
        "git" => {
            let layout = layout.clone();
            let source = source.clone();
            tauri::async_runtime::spawn_blocking(move || super::git::sync(&layout, &source))
                .await
                .map_err(|err| internal("工坊源同步线程失败").detail(err.to_string()))??
        }
        other => {
            return Err(internal("不支持的工坊源类型").detail(other.to_string()));
        }
    };
    // 先验签再解析再落缓存：与 `launcher_workshop_sync` 完全一致。
    let parsed = index::accept(layout, source, &bytes, &signature)?;
    source::mark_synced(
        layout,
        &source.id,
        &crate::engine::iso_now(),
        parsed.packages.len(),
    )?;
    Ok(())
}

/// 失败收口：有旧结论就原样保留（只置 `stale`，`checkedAt` 不前进）；
/// 无旧结论才落一份空的 stale 信封。绝不清空、绝不把已装包标成异常。
fn persist_failure(
    layout: &LauncherLayout,
    old: Option<&WorkshopUpdatesStateDto>,
    now_ms: u64,
) -> LauncherResult<WorkshopUpdatesStateDto> {
    let mut state = match old {
        Some(old) => old.clone(),
        None => WorkshopUpdatesStateDto {
            schema_version: CHECK_SCHEMA_VERSION,
            checked_at: now_ms,
            stale: true,
            updates: Vec::new(),
        },
    };
    state.stale = true;
    write_state(layout, &state)?;
    Ok(state)
}

fn emit_updates_event(emit: &Option<EmitFn>, state: &WorkshopUpdatesStateDto) {
    let Some(emit) = emit else {
        return;
    };
    let count = state
        .updates
        .iter()
        .filter(|update| update.status == STATUS_UPDATE_AVAILABLE)
        .count();
    emit(
        crate::engine::EVENT_WORKSHOP_UPDATES,
        json!({
            "count": count,
            "checkedAt": state.checked_at,
            "stale": state.stale,
        }),
    );
}

/// 检查入口：TTL 内零网络回旧结论；过期/force 才刷新已装包涉及的源索引并重算。
///
/// 全部源刷新失败时保留旧结论并标 `stale`；至少一个源成功（或没有已装包）则落新结论。
pub(crate) async fn check_all(
    layout: &LauncherLayout,
    force: bool,
    emit: Option<EmitFn>,
) -> LauncherResult<WorkshopUpdatesStateDto> {
    let old = read_state(layout);
    let now_ms = crate::engine::unix_ms() as u64;
    if !should_refresh(old.as_ref(), force, u128::from(now_ms)) {
        // TTL 内：不联网、不重算，直接回持久化结论。无缓存时 should_refresh 必为 true，
        // 这里的 None 分支只是防御性兜底，落到下面的刷新流程。
        if let Some(state) = old {
            return Ok(state);
        }
    }

    let source_ids = installed_source_ids(layout)?;
    let mut refreshable = 0usize;
    let mut failures = 0usize;
    for source_id in &source_ids {
        let source = match source::get(layout, source_id) {
            Ok(source) => source,
            Err(_) => {
                // 源已被删除：不是刷新失败，不计入 failures；
                // 下面 collect_updates 会按 source_missing 落 neutral 的 unknown。
                continue;
            }
        };
        refreshable += 1;
        if let Err(err) = refresh_source(layout, &source).await {
            failures += 1;
            eprintln!(
                "[workshop-updates] 源 {source_id} 刷新失败：{}",
                err.message
            );
        }
    }

    // 只按仍然存在的源判「全部失败」：锁里残留的已删除源不能把全失败稀释成成功，
    // 否则会把旧缓存结论误标成新鲜并推进 checkedAt。
    if refreshable > 0 && failures == refreshable {
        let state = persist_failure(layout, old.as_ref(), now_ms)?;
        emit_updates_event(&emit, &state);
        return Ok(state);
    }

    let updates = collect_updates(layout)?;
    let state = WorkshopUpdatesStateDto {
        schema_version: CHECK_SCHEMA_VERSION,
        checked_at: now_ms,
        stale: false,
        updates,
    };
    write_state(layout, &state)?;
    emit_updates_event(&emit, &state);
    Ok(state)
}

/// 零网络读已持久化结论（启动回显用）；文件缺失/损坏返回 `None`。
pub(crate) fn state(layout: &LauncherLayout) -> LauncherResult<Option<WorkshopUpdatesStateDto>> {
    Ok(read_state(layout))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_layout(tag: &str) -> LauncherLayout {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "baka-workshop-updates-{tag}-{}-{n}",
            std::process::id()
        ));
        LauncherLayout::new(&dir)
    }

    fn state_at(
        checked_at: u64,
        updates: Vec<WorkshopPackageUpdateDto>,
    ) -> WorkshopUpdatesStateDto {
        WorkshopUpdatesStateDto {
            schema_version: CHECK_SCHEMA_VERSION,
            checked_at,
            stale: false,
            updates,
        }
    }

    fn update_row(id: &str, status: &str) -> WorkshopPackageUpdateDto {
        WorkshopPackageUpdateDto {
            package_id: id.to_string(),
            installed_version: "1.0.0".to_string(),
            latest_version: Some("2.0.0".to_string()),
            status: status.to_string(),
            reason: None,
        }
    }

    /// 风险：TTL 边界/force 判错会让每次进工坊都全量联网，或过期结论永不重试。
    #[test]
    fn ttl_fresh_skips_refresh_force_and_missing_bypass() {
        // 基值要大于 TTL（6h = 21_600_000ms），否则构造过期时间戳会下溢。
        let now = 10_000_000_000u128;
        let fresh = state_at((now - 1000) as u64, vec![]);
        assert!(!should_refresh(Some(&fresh), false, now), "TTL 内零网络");
        let boundary = state_at((now - u128::from(CHECK_TTL_MS)) as u64, vec![]);
        assert!(should_refresh(Some(&boundary), false, now), "满 TTL 即过期");
        let stale = state_at((now - u128::from(CHECK_TTL_MS) - 1) as u64, vec![]);
        assert!(should_refresh(Some(&stale), false, now));
        assert!(should_refresh(Some(&fresh), true, now), "force 跳过 TTL");
        assert!(should_refresh(None, false, now), "无结论必须检查");
    }

    /// 风险：断网/刷新失败时把旧的「有更新」结论清空，或把已装包标成异常。
    #[test]
    fn failure_keeps_old_conclusion_and_marks_stale() {
        let layout = temp_layout("fail");
        layout.ensure_root().unwrap();
        let old = state_at(123_456, vec![update_row("pkg-a", STATUS_UPDATE_AVAILABLE)]);
        write_state(&layout, &old).unwrap();

        let kept = persist_failure(&layout, Some(&old), 999_999).unwrap();
        assert!(kept.stale, "失败必须标 stale");
        assert_eq!(
            kept.checked_at, 123_456,
            "失败不推进 checkedAt，TTL 不被重置"
        );
        assert_eq!(kept.updates.len(), 1, "旧结论一条都不能丢");
        assert_eq!(kept.updates[0].status, STATUS_UPDATE_AVAILABLE);

        let on_disk: WorkshopUpdatesStateDto =
            serde_json::from_slice(&std::fs::read(state_path(&layout)).unwrap()).unwrap();
        assert!(on_disk.stale);
        assert_eq!(on_disk.updates.len(), 1);
        assert_eq!(on_disk.updates[0].package_id, "pkg-a");

        // 没有旧结论时落一份空 stale 信封，而不是报错或编造更新。
        let empty = persist_failure(&layout, None, 5_000).unwrap();
        assert!(empty.stale && empty.updates.is_empty() && empty.checked_at == 5_000);

        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：三态判定把 unknown（索引缺失/版本不可比）误报成 update_available。
    #[test]
    fn status_classification_is_three_way() {
        let newer = classify_versions("p", "1.0.0", "1.1.0");
        assert_eq!(newer.status, STATUS_UPDATE_AVAILABLE);
        assert_eq!(newer.latest_version.as_deref(), Some("1.1.0"));

        let equal = classify_versions("p", "1.1.0", "1.1.0");
        assert_eq!(equal.status, STATUS_LATEST);

        // 本地版本比索引新（本地源/预发布）也算最新，不谎报。
        let newer_installed = classify_versions("p", "2.0.0", "1.0.0");
        assert_eq!(newer_installed.status, STATUS_LATEST);

        let unparsable = classify_versions("p", "1.0.0", "not-a-version");
        assert_eq!(unparsable.status, STATUS_UNKNOWN);
        assert_ne!(unparsable.status, STATUS_UPDATE_AVAILABLE);

        let absent = unknown("p", "1.0.0", None, "not_in_index");
        assert_eq!(absent.status, STATUS_UNKNOWN);
        assert!(absent.latest_version.is_none());
        assert_eq!(absent.reason.as_deref(), Some("not_in_index"));
    }
}
