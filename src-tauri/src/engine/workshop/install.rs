//! 工坊安装（`DESIGN.md` §10.3）：解析结果 → 取包 → 过闸 → 交给内容链路 → 写锁。
//!
//! **所有"装不了"的判断都在返回 `TaskDto` 之前做完**：源没登记、索引没同步、依赖缺、
//! 版本不满足、包冲突、游戏不匹配——这些都不该占用一个后台任务的位置，也不该让玩家
//! 在任务中心里等一条注定失败的任务。任务一旦建出来，就只剩"搬字节"。
//!
//! 落盘链路一条都不复制：解包 / 冲突 / ownership / 回滚全在 `engine::content`，
//! 这里只负责"选哪个包、验没验过、装完把锁写对"。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::json;

use super::index::{CachedWorkshopIndex, IndexPackageDto};
use super::resolve::{self, ContentLockDto, LockPackageDto};
use super::source::WorkshopSourceDto;
use super::verify::{self, PackageGate};
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::{self, LauncherLayout};
use crate::engine::tasks::{self, TaskDto, TaskProgressDto};
use crate::engine::{content, sched, store, trust, LauncherHost};

const DOWNLOADS_DIR: &str = "downloads";

/// 远端索引的保鲜期。过了就不许再拿它当安装依据。
///
/// 为什么是 7 天：工坊索引是玩家点「同步」才更新的，正常用一个星期怎么也会同步一次；
/// 连着七天没同步成功，说明这个源已经不对劲（域名过期、签名轮换、作者跑路），
/// 此时索引里"还挂着"的包很可能早已下架——按旧的装下去，要么 404，要么下到
/// 一个哈希对不上的包，玩家在一整轮下载之后才看见失败。
///
/// 只对远端源（`https` / `git`）生效：本地目录源就是作者自己的盘，没有"同步"这回事。
pub(crate) const STALE_INDEX_AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstalledPackReportDto {
    pub id: String,
    pub version: String,
    pub files: usize,
    pub bytes: u64,
    pub signer: String,
}

/// 装完的凭据：任务 `result` 里就是这一份（UI 只需要"装了哪些、多大"）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkshopInstallReportDto {
    pub instance_id: String,
    pub source_id: String,
    pub packages: Vec<InstalledPackReportDto>,
    pub lock_path: String,
}

fn downloads_dir(layout: &LauncherLayout, source_id: &str) -> LauncherResult<PathBuf> {
    let dir = layout
        .workshop_cache_dir(source_id)?
        .parent()
        .map(|parent| parent.join(DOWNLOADS_DIR).join(source_id))
        .ok_or_else(|| internal("工坊缓存路径无效").detail(source_id.to_string()))?;
    std::fs::create_dir_all(&dir).map_err(|err| io_failure("创建工坊下载目录", &dir, &err))?;
    Ok(dir)
}

/// 单个包的本地件落点（`<source>/<id>-<version>.zip`；id/version 已过名字闸）。
fn archive_path(
    layout: &LauncherLayout,
    source_id: &str,
    entry: &LockPackageDto,
) -> LauncherResult<PathBuf> {
    Ok(downloads_dir(layout, source_id)?.join(format!("{}-{}.zip", entry.id, entry.version)))
}

fn entry_with_url(index: &[IndexPackageDto], entry: &LockPackageDto) -> LauncherResult<String> {
    super::search::find(index, &entry.id, Some(&entry.version))
        .map(|package| package.download_url.clone())
        .ok_or_else(|| {
            internal("索引里找不到要装的包").detail(format!("{}@{}", entry.id, entry.version))
        })
}

/// 解析结果与**盘上已装锁**的声明冲突。
///
/// `resolve` 只查同批 `selected` 之间的冲突；玩家先装 y、再单独装 x 时，
/// 同批里没有 y，必须在这里补查已装锁，否则两个声明冲突的包会静默共存。
/// 同 id 升级（锁里旧版本就是候选自己）不算冲突。返回第一条可读原因。
fn installed_conflict(
    index: &[IndexPackageDto],
    resolved: &[LockPackageDto],
    installed: &[LockPackageDto],
) -> Option<String> {
    for candidate in resolved {
        let Some(entry) = super::search::find(index, &candidate.id, Some(&candidate.version))
        else {
            continue;
        };
        for conflict_id in &entry.conflicts {
            if conflict_id != &candidate.id && installed.iter().any(|p| &p.id == conflict_id) {
                return Some(format!(
                    "{} 与已安装的 {} 声明冲突",
                    candidate.id, conflict_id
                ));
            }
        }
        for old in installed {
            if old.id == candidate.id {
                continue;
            }
            let Some(old_entry) = super::search::find(index, &old.id, Some(&old.version)) else {
                continue;
            };
            if old_entry.conflicts.iter().any(|c| c == &candidate.id) {
                return Some(format!("已安装的 {} 与 {} 声明冲突", old.id, candidate.id));
            }
        }
    }
    None
}

/// 把索引条目的 `requires`/`conflicts` 写进暂存里的内容包 `pack.json` 快照。
///
/// 工坊解析以索引为准；内容链路的反向依赖守卫（卸载/停用）与 `scan_issues` 诊断
/// 只读 `content/{id}/pack.json`，不物化就看不到工坊依赖边。
/// 必须在 `content::apply` 之前改写暂存清单，让依赖边随内容事务一起提交/回滚；
/// 若先 apply 再补写已装 `pack.json`，补写失败会留下「包已装却没进工坊锁」的分叉。
fn materialize_index_edges(
    manifest_path: &Path,
    index_entry: &IndexPackageDto,
) -> LauncherResult<()> {
    let mut manifest: content::PackManifestDto = store::read_json(manifest_path, "内容包清单")?
        .ok_or_else(|| {
            internal("暂存内容包清单缺失").detail(manifest_path.display().to_string())
        })?;
    manifest.requires = if index_entry.requires.is_empty() {
        None
    } else {
        Some(
            index_entry
                .requires
                .iter()
                .map(|requirement| content::ManifestRequirementDto {
                    id: requirement.id.clone(),
                    version: requirement.version.clone(),
                })
                .collect(),
        )
    };
    manifest.conflicts = if index_entry.conflicts.is_empty() {
        None
    } else {
        Some(index_entry.conflicts.clone())
    };
    store::write_json(manifest_path, &manifest)?;
    Ok(())
}

/// 索引还配不配当安装依据。
///
/// 纯函数（源类型 + 索引年龄），所以它能被单测直接钉住，不需要起宿主、也不用造任务。
/// `age == None` 表示盘上没有缓存索引——那是"还没同步过"，由调用方在前面就拒了。
pub(crate) fn index_freshness(kind: &str, age: Option<Duration>) -> Option<LauncherErrorDto> {
    if kind == "dir" {
        return None;
    }
    let age = age?;
    if age <= STALE_INDEX_AFTER {
        return None;
    }
    let days = age.as_secs() / (24 * 60 * 60);
    Some(
        LauncherErrorDto::new(
            ErrorCode::WorkshopIndexStale,
            "工坊索引已过期，先同步这个源",
        )
        .detail(format!(
            "上次成功同步在 {days} 天前（上限 {} 天）",
            STALE_INDEX_AFTER.as_secs() / (24 * 60 * 60)
        )),
    )
}

/// 与已装锁合并：这次装的覆盖同 id，其余原样保留（不替玩家卸载别的东西）。
fn merge_lock(
    instance_id: &str,
    existing: Option<ContentLockDto>,
    resolved: &[LockPackageDto],
    now: &str,
    index_generated_at: Option<&str>,
) -> ContentLockDto {
    let mut packages: Vec<LockPackageDto> = existing
        .map(|lock| {
            lock.packages
                .into_iter()
                .filter(|old| !resolved.iter().any(|new| new.id == old.id))
                .collect()
        })
        .unwrap_or_default();
    packages.extend(resolved.iter().cloned());
    packages.sort_by(|left, right| {
        left.load_order
            .cmp(&right.load_order)
            .then_with(|| left.id.cmp(&right.id))
    });
    ContentLockDto {
        schema_version: super::resolve::LOCK_SCHEMA,
        instance_id: instance_id.to_string(),
        resolved_at: now.to_string(),
        // 这里记的是**本次解析**用的索引版本；只装了一半也照记，因为已装的那部分
        // 确实是从这份清单里挑出来的。
        index_generated_at: index_generated_at.map(str::to_string),
        packages,
    }
}

/// 装：前置校验全在这里，通过后落一条后台任务。
pub(crate) fn enqueue_install(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    source_id: &str,
    package_ids: Vec<String>,
) -> LauncherResult<TaskDto> {
    let layout = &host.layout;
    let source = super::source::get(layout, source_id)?;
    let instance = store::load_instance(layout, instance_id)?;
    let index = super::index::read_cached_arc(layout, &source)?.ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::SourceNotApproved, "这个源还没有同步过索引")
            .detail(format!("sourceId={source_id}"))
    })?;
    // 索引过期就前置拒：拿着几天前的清单去装"已经下架"的包，玩家要等一整轮下载
    // 才看见失败，中间还白占一个安装位。这条必须在建任务之前。
    if let Some(problem) =
        index_freshness(&source.kind, super::index::cache_age(layout, &source.id)?)
    {
        return Err(problem);
    }
    let game_id = instance.game_id.clone();
    let mismatched: Vec<&IndexPackageDto> = index
        .packages
        .iter()
        .filter(|package| {
            package_ids.iter().any(|id| id == &package.id)
                && !package.game_id.is_empty()
                && !game_id.is_empty()
                && package.game_id != game_id
        })
        .collect();
    if let Some(first) = mismatched.first() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ContentConflict,
            "这个包不是给本实例的游戏用的",
        )
        .detail(format!(
            "{} 是 {} 的包，实例是 {}",
            first.id, first.game_id, game_id
        )));
    }
    let resolved = resolve::resolve(&index.packages, &package_ids)?;

    // 与盘上已装包的声明冲突也要在建任务前拒（解析器只看同批，见 installed_conflict）。
    let installed_lock = resolve::read_lock(&host.layout, &instance_id)
        .ok()
        .flatten();
    let installed_packages = installed_lock
        .as_ref()
        .map(|lock| lock.packages.as_slice())
        .unwrap_or(&[]);
    if let Some(reason) = installed_conflict(&index.packages, &resolved, installed_packages) {
        return Err(LauncherErrorDto::new(
            ErrorCode::PluginDependency,
            "包与已安装的内容冲突，已拒绝",
        )
        .detail(reason));
    }

    let (task, cancel) = tasks::enqueue(host, Some(instance_id), "workshop-install");

    let worker = host.clone();
    let task_id = task.id.clone();
    let source_clone = source.clone();
    let instance_clone = instance_id.to_string();
    let guard_host = host.clone();
    let guard_task = task.clone();
    // 安装走 Install 闸（上限 1）：下载 + 解包 + 物化不与第二份安装抢盘。
    match sched::submit(
        sched::Lane::Install,
        sched::Priority::UserVisible,
        tasks::guard_worker(guard_host, guard_task, move || {
            run_install(
                worker,
                task_id,
                source_clone,
                index,
                instance_clone,
                resolved,
                cancel,
            )
        }),
    ) {
        Ok(()) => Ok(task),
        Err(err) => Ok(tasks::fail(host, task, err)),
    }
}

/// 把「已经装好的包」写进内容锁，返回锁路径。
///
/// 只接受**真的装完了的**前缀：传进来的每一条都会被当成"磁盘上已有"，
/// 所以调用方只能传 `locked[..index_at]`，不能传整份 `resolved`。
fn commit_lock(
    host: &LauncherHost,
    instance_id: &str,
    resolved: &[LockPackageDto],
    index_generated_at: Option<&str>,
) -> LauncherResult<PathBuf> {
    let existing = resolve::read_lock(&host.layout, instance_id).ok().flatten();
    let lock = merge_lock(
        instance_id,
        existing,
        resolved,
        &crate::engine::iso_now(),
        index_generated_at,
    );
    resolve::write_lock(&host.layout, instance_id, &lock)?;
    resolve::lock_path(&host.layout, instance_id)
}

fn run_install(
    host: Arc<LauncherHost>,
    task_id: String,
    source: WorkshopSourceDto,
    index: Arc<CachedWorkshopIndex>,
    instance_id: String,
    resolved: Vec<LockPackageDto>,
    cancel: Arc<AtomicBool>,
) {
    let mut dto = {
        let tasks = host
            .tasks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match tasks.get(&task_id) {
            Some(slot) => slot.dto.clone(),
            None => return,
        }
    };
    // 排队期间就被取消的：`tasks::cancel` 已经替它落了终态，这里一步都不做。
    if dto.state == "cancelled" || cancel.load(Ordering::SeqCst) {
        return;
    }
    dto.state = "running".to_string();
    dto.started_at = Some(crate::engine::iso_now());
    let total = resolved.len() as u64;
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total,
        unit: "packages".to_string(),
        message: "正在准备工坊包".to_string(),
        message_key: "workshopPreparing".to_string(),
    });
    let mut reports: Vec<InstalledPackReportDto> = Vec::new();
    // 锁条目要记「从哪来、谁签的」：来源与签名者只有装完、验完签才成立，
    // 所以在 resolved 上补齐，再交给 merge_lock 落盘。
    let mut locked = resolved.clone();

    for (index_at, entry) in resolved.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            tasks::cancel_task(&host, dto, "已取消");
            return;
        }
        let step = format!("正在安装 {}（{}/{total}）", entry.id, index_at + 1);
        tasks::report_progress(&host, &mut dto, index_at as u64, total, &step);

        let outcome =
            (|| -> LauncherResult<InstalledPackReportDto> {
                let url = entry_with_url(&index.packages, entry)?;
                let archive = obtain_with_url(&host, &source, entry, &url, &cancel)?;
                // 验签要整包解一遍，是这一段里最费时的一步；进门先看一眼，别让"取消"
                // 等它跑完。
                if cancel.load(Ordering::SeqCst) {
                    return Err(LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消"));
                }
                let keys = super::source::keys_of(&host.layout, &source.id)?;
                let verified = verify::verify_package(&archive, &keys, PackageGate::default())?;
                if verified.manifest.id != entry.id || verified.manifest.version != entry.version {
                    return Err(LauncherErrorDto::new(
                        ErrorCode::ArchiveInvalid,
                        "包清单与索引不一致",
                    )
                    .detail(format!(
                        "索引 {}@{} / 清单 {}@{}",
                        entry.id, entry.version, verified.manifest.id, verified.manifest.version
                    )));
                }
                let plan = content::plan(&host, &instance_id, &archive.to_string_lossy(), None)?;
                // 先物化索引依赖边到暂存 pack.json，再交给 content::apply 原子应用。
                if let Some(index_entry) =
                    super::search::find(&index.packages, &entry.id, Some(&entry.version))
                {
                    let staged_manifest = host
                        .layout
                        .staging_plan_dir(&instance_id, &plan.plan_id)?
                        .join("unpacked")
                        .join(paths::PACK_MANIFEST_FILE);
                    materialize_index_edges(&staged_manifest, index_entry)?;
                }
                let applied = content::apply(&host, &plan.plan_id, None)?;
                if applied.state != "succeeded" {
                    return Err(applied.error.unwrap_or_else(|| {
                        internal("内容包应用未完成").detail(format!("task={}", applied.id))
                    }));
                }
                Ok(InstalledPackReportDto {
                    id: entry.id.clone(),
                    version: entry.version.clone(),
                    files: verified.entry_count,
                    bytes: verified.payload_bytes,
                    signer: verified.signer_id().to_string(),
                })
            })();

        match outcome {
            Ok(report) => {
                if let Some(slot) = locked.get_mut(index_at) {
                    slot.source_id = source.id.clone();
                    slot.signer = report.signer.clone();
                }
                reports.push(report);
            }
            Err(err) => {
                // 已装好的包先落锁，再报失败。锁是"这件事已经做过"的唯一记录：
                // 不写它，玩家点重试就要把装好的包再装一遍，而界面上只会看到
                // 一句"安装失败"，不知道装到第几个。
                let _ = commit_lock(
                    &host,
                    &instance_id,
                    &locked[..index_at],
                    index.generated_at.as_deref(),
                );
                if err.code == ErrorCode::TaskCancelled.as_str() {
                    tasks::cancel_task(&host, dto, &err.message);
                } else {
                    let partial = json!({
                        "installed": reports,
                        "failed": { "id": entry.id, "code": err.code, "message": err.message },
                    });
                    tasks::fail_partial(&host, dto, err, partial);
                }
                return;
            }
        }
    }

    let lock_file = match commit_lock(&host, &instance_id, &locked, index.generated_at.as_deref()) {
        Ok(path) => path,
        Err(err) => {
            tasks::fail(&host, dto, err);
            return;
        }
    };

    let report = WorkshopInstallReportDto {
        instance_id: instance_id.clone(),
        source_id: source.id.clone(),
        packages: reports,
        lock_path: lock_file.to_string_lossy().to_string(),
    };
    tasks::report_progress(&host, &mut dto, total, total, "已安装");
    host.emit_instance_change("updated", &instance_id);
    tasks::succeed(
        &host,
        dto,
        json!(report),
        &format!("已安装 {} 个包", report.packages.len()),
    );
}

/// 带 URL 的取包（`obtain_archive` 按索引地址取，而不是回推惯例名）。
fn obtain_with_url(
    host: &Arc<LauncherHost>,
    source: &WorkshopSourceDto,
    entry: &LockPackageDto,
    url: &str,
    cancel: &AtomicBool,
) -> LauncherResult<PathBuf> {
    let layout = &host.layout;
    let dest = archive_path(layout, &source.id, entry)?;
    if dest.is_file() {
        let digest = trust::sha256_file_labeled(&dest, "工坊包")?;
        if digest.sha256.eq_ignore_ascii_case(&entry.sha256) {
            return Ok(dest);
        }
        std::fs::remove_file(&dest).map_err(|err| io_failure("清理旧缓存包", &dest, &err))?;
    }
    // 取包的口径按「源类型 + 地址形状」一次说清：远端源只认 https 下载，
    // git 源的相对路径落在同步出来的 worktree 里（同一份签名索引指向同一批文件）。
    match (source.kind.as_str(), url.starts_with("https://")) {
        ("dir", _) => {
            let relative = paths::normalize_relative(url)?;
            let from = paths::resolve_relative(Path::new(&source.location), &relative)?;
            std::fs::copy(&from, &dest).map_err(|err| io_failure("复制本地工坊包", &from, &err))?;
        }
        ("https", true) | ("git", true) => {
            let spec = crate::engine::fetch::FetchSpec::File(crate::engine::fetch::FileFetch {
                url: url.to_string(),
                headers: Vec::new(),
                expected_sha1: None,
                segments: None,
            });
            crate::engine::fetch::fetch(&spec, &dest, cancel, &|_| {})?;
        }
        ("git", false) => {
            let workdir = super::cache::worktree_dir(layout, &source.id)?;
            let relative = paths::normalize_relative(url)?;
            let from = paths::resolve_relative(&workdir, &relative)?;
            std::fs::copy(&from, &dest)
                .map_err(|err| io_failure("复制 git 源工坊包", &from, &err))?;
        }
        ("https", false) => {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceNotApproved,
                "远端源只接受 https 下载",
            )
            .detail(url.to_string()))
        }
        (other, _) => {
            return Err(
                LauncherErrorDto::new(ErrorCode::SourceNotApproved, "这个源类型不支持安装")
                    .detail(other.to_string()),
            )
        }
    }
    if cancel.load(Ordering::SeqCst) {
        // 不删已下完的包：它已经过哈希校验，下次进这里会先验 sha 再复用。
        // 删掉只保证"干净"，代价是让玩家重下几十 MB。
        return Err(LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消"));
    }
    let digest = trust::sha256_file_labeled(&dest, "工坊包")?;
    if !digest.sha256.eq_ignore_ascii_case(&entry.sha256) {
        let _ = std::fs::remove_file(&dest);
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "工坊包与索引哈希不符").detail(
                format!(
                    "{}：索引 {} / 实收 {}",
                    entry.id, entry.sha256, digest.sha256
                ),
            ),
        );
    }
    Ok(dest)
}

/// 更新检查：锁里的版本 vs 索引里的最高版本（只看同 id，不 chase 依赖）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkshopUpdateDto {
    pub id: String,
    pub installed_version: String,
    pub available_version: String,
    pub sha256: String,
}

pub(crate) fn updates(
    layout: &LauncherLayout,
    instance_id: &str,
    index: &[IndexPackageDto],
) -> LauncherResult<Vec<WorkshopUpdateDto>> {
    let Some(lock) = super::resolve::read_lock(layout, instance_id)? else {
        return Ok(Vec::new());
    };
    let mut updates = Vec::new();
    for entry in &lock.packages {
        let Some(newest) = super::search::find(index, &entry.id, None) else {
            continue;
        };
        let (Some(installed), Some(available)) = (
            resolve::Version::parse(&entry.version),
            resolve::Version::parse(&newest.version),
        ) else {
            continue;
        };
        if available > installed {
            updates.push(WorkshopUpdateDto {
                id: entry.id.clone(),
                installed_version: entry.version.clone(),
                available_version: newest.version.clone(),
                sha256: newest.sha256.clone(),
            });
        }
    }
    Ok(updates)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, version: &str, order: i64) -> LockPackageDto {
        LockPackageDto {
            id: id.to_string(),
            version: version.to_string(),
            sha256: "d".repeat(64),
            load_order: order,
            enabled: true,
            source_id: "src".to_string(),
            signer: "signer".to_string(),
        }
    }

    /// 风险：装一个新包把别的已装包从锁里挤掉，下次重建 overlay 就少东西。
    #[test]
    fn merge_keeps_other_packs_and_sorts_by_load_order() {
        let existing = ContentLockDto {
            schema_version: resolve::LOCK_SCHEMA,
            instance_id: "inst".to_string(),
            resolved_at: "t0".to_string(),
            index_generated_at: None,
            packages: vec![entry("old", "1.0.0", 5), entry("voices", "1.0.0", 30)],
        };
        let merged = merge_lock(
            "inst",
            Some(existing),
            &[entry("voices", "1.1.0", 20), entry("extra", "2.0.0", 1)],
            "t1",
            Some("2026-12-11T00:00:00Z"),
        );
        let ids: Vec<&str> = merged.packages.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["extra", "old", "voices"], "按 loadOrder 排，old 保留");
        let voices = merged
            .packages
            .iter()
            .find(|p| p.id == "voices")
            .expect("更新覆盖同 id");
        assert_eq!(voices.version, "1.1.0");
        assert_eq!(
            merged.index_generated_at.as_deref(),
            Some("2026-12-11T00:00:00Z"),
            "锁必须记下这次用的是哪版索引"
        );
    }

    /// 风险：源连着几周同步失败，界面还拿旧缓存装包——玩家下载到一个已下架的包，
    /// 白等一整轮才看见 404 或哈希不符。
    #[test]
    fn stale_remote_index_is_refused_before_install() {
        let fresh = index_freshness("https", Some(Duration::from_secs(3600)));
        assert!(fresh.is_none(), "刚同步过的远端源不该被拦");

        let stale = index_freshness("https", Some(STALE_INDEX_AFTER + Duration::from_secs(1)))
            .expect("过期索引必须前置拒");
        assert_eq!(stale.code, ErrorCode::WorkshopIndexStale.as_str());
        assert!(stale.retryable, "重新同步一次就能继续装");
        assert!(stale.message.contains("过期"), "{}", stale.message);

        let dir = index_freshness("dir", Some(Duration::from_secs(365 * 24 * 60 * 60)));
        assert!(dir.is_none(), "本地源不该按年龄拦");
    }

    fn index_package(id: &str, version: &str, order: i64, conflicts: &[&str]) -> IndexPackageDto {
        IndexPackageDto {
            id: id.to_string(),
            name: id.to_string(),
            version: version.to_string(),
            kind: "mod".to_string(),
            game_id: "eratw".to_string(),
            description: String::new(),
            author: None,
            license: None,
            homepage: None,
            tags: Vec::new(),
            capabilities: Vec::new(),
            download_url: format!("https://example.invalid/{id}-{version}.zip"),
            sha256: "b".repeat(64),
            size: 1,
            load_order: order,
            requires: Vec::new(),
            conflicts: conflicts.iter().map(|c| c.to_string()).collect(),
            updated_at: None,
            extra: serde_json::Map::new(),
        }
    }

    /// 风险：先装 y（声明冲突 x），再单独装 x 时解析器只看同批，静默共存两个冲突包。
    #[test]
    fn installed_conflict_is_checked_before_task() {
        let index = vec![
            index_package("w63-x", "1.0.0", 1, &[]),
            index_package("w63-x", "1.1.0", 1, &[]),
            index_package("w63-y", "1.0.0", 2, &["w63-x"]),
        ];
        let resolved = vec![entry("w63-x", "1.0.0", 1)];
        let installed = vec![entry("w63-y", "1.0.0", 2)];
        let reason = installed_conflict(&index, &resolved, &installed).expect("已装冲突必须检出");
        assert!(
            reason.contains("w63-y") && reason.contains("w63-x"),
            "{reason}"
        );

        let resolved_upgrade = vec![entry("w63-x", "1.1.0", 1)];
        let installed_same = vec![entry("w63-x", "1.0.0", 1)];
        assert!(
            installed_conflict(&index, &resolved_upgrade, &installed_same).is_none(),
            "升级同 id 不应被自身冲突拦住"
        );
    }
}
