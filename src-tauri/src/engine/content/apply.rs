use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use super::*;

/// `planId` 是唯一寻址方式（契约里 `apply` 没有 `instanceId`）⇒ 按实例扫暂存目录找它。
/// 找到多份 = 库不自洽，如实报错（不猜"最新那一个"）。
fn find_plan(
    layout: &LauncherLayout,
    plan_id: &str,
) -> LauncherResult<(String, StoredPlan, PathBuf)> {
    if !paths::valid_component(plan_id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "计划 id 形状非法")
                .detail(format!("planId={plan_id}")),
        );
    }
    let mut hits = Vec::new();
    if let Ok(entries) = std::fs::read_dir(layout.instances_dir()) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let instance_id = entry.file_name().to_string_lossy().to_string();
            let Ok(dir) = layout.staging_plan_dir(&instance_id, plan_id) else {
                continue;
            };
            if !dir.is_dir() {
                continue;
            }
            let Some(stored) =
                store::read_json::<StoredPlan>(&dir.join(PLAN_FILE), "内容安装计划")?
            else {
                continue;
            };
            hits.push((instance_id, stored, dir));
        }
    }
    match hits.len() {
        0 => Err(
            LauncherErrorDto::new(ErrorCode::Internal, "安装计划不存在或已失效，请重新预检")
                .detail(format!("planId={plan_id}"))
                .with_retryable(true),
        ),
        1 => Ok(hits.remove(0)),
        _ => Err(internal("同一个计划 id 出现在多个实例的暂存区，已拒绝")
            .detail(format!("planId={plan_id}"))),
    }
}

/// 取消 / 失败的回滚台账。
#[derive(Default)]
pub(super) struct OpRecord {
    pub(super) pack_id: String,
    /// 本次写过（或即将写入）的文件（逆序撤）。在写盘前登记，保证写 payload 失败时已写的 target 也回滚。
    pub(super) written: Vec<FileRefDto>,
    /// 本次覆盖前的当次快照（`opDir/{rootId}/{path}`）
    pub(super) snapshots: Vec<(FileRefDto, PathBuf)>,
    pub(super) op_dir: Option<PathBuf>,
    /// 本次**新写**的基础快照（只删这些，旧快照一条不动）
    pub(super) created_originals: Vec<PathBuf>,
    /// 本次新建的 CSV 合并基线（失败/取消时删掉；已存在的基线不动）
    pub(super) created_merge_bases: Vec<PathBuf>,
    pub(super) pack_dir_existed: bool,
    /// 被 `replace` 拿走归属的 (包 id, 文件)
    pub(super) transfers: Vec<(String, FileRefDto)>,
    /// 本次写之前存在的 pack.json / ownership.json / state.json 备份：(备份位置, 原位置)
    pub(super) metadata_backups: Vec<(PathBuf, PathBuf)>,
    /// 本次写之前不存在的元数据文件（回滚时删除）
    pub(super) created_metadata: Vec<PathBuf>,
    /// 本次覆盖前的 payload 副本：(备份位置, 原位置)
    pub(super) payload_backups: Vec<(PathBuf, PathBuf)>,
    /// 本次写过的 payload 路径（未备份过的为本次新建，回滚时删除）
    pub(super) written_payloads: Vec<PathBuf>,
    /// transfers 中被改动的其他包 ownership.json 备份：(备份位置, 原位置)
    pub(super) other_ownership_backups: Vec<(PathBuf, PathBuf)>,
}

/// 回滚：**逆序**把这次做过的事收回去；每步失败都记下但继续收（"失败也要把已做的部分收干净"）。
pub(super) fn rollback(
    layout: &LauncherLayout,
    instance: &StoredInstance,
    record: &OpRecord,
) -> Vec<String> {
    let mut problems = Vec::new();
    for file in record.written.iter().rev() {
        let snapshot = record
            .snapshots
            .iter()
            .find(|(item, _)| item == file)
            .map(|(_, path)| path.clone());
        let target = write_root(instance, layout, &file.root_id, false)
            .and_then(|root| paths::resolve_relative(&root, &file.path));
        let Ok(target) = target else {
            problems.push(format!(
                "{}/{}：目标根已不可用，未能撤回",
                file.root_id, file.path
            ));
            continue;
        };
        match snapshot {
            Some(snapshot) if snapshot.is_file() => {
                match std::fs::read(&snapshot).map_err(|e| e.to_string()) {
                    Ok(bytes) => {
                        if let Err(err) = store::atomic_write(&target, &bytes) {
                            problems.push(format!(
                                "{}/{}：从快照恢复失败（{}）",
                                file.root_id, file.path, err.message
                            ));
                        }
                    }
                    Err(err) => problems.push(format!(
                        "{}/{}：读快照失败（{err}）",
                        file.root_id, file.path
                    )),
                }
            }
            _ => {
                if target.exists() {
                    if let Err(err) = crate::platform::fs::remove_path_force(&target) {
                        problems.push(format!("{}/{}：删除失败（{err}）", file.root_id, file.path));
                    }
                }
            }
        }
    }
    // 恢复备份元数据 / payload / 其他包 ownership，必须在删 op_dir 之前完成。
    for (backups, label) in [
        (&record.other_ownership_backups, "其他包归属"),
        (&record.metadata_backups, "包清单/台账"),
    ] {
        restore_backup_list(backups, label, &mut problems);
    }
    if record.pack_dir_existed {
        for path in &record.written_payloads {
            let has_backup = record
                .payload_backups
                .iter()
                .any(|(_, original)| original == path);
            if !has_backup && path.exists() {
                if let Err(err) = crate::platform::fs::remove_path_force(path) {
                    problems.push(format!("清理本次新建 payload 失败（{err}）：{}", path.display()));
                }
            }
        }
        restore_backup_list(&record.payload_backups, "包 payload", &mut problems);
        for path in &record.created_metadata {
            if path.exists() {
                if let Err(err) = crate::platform::fs::remove_path_force(path) {
                    problems.push(format!("清理本次新建元数据失败（{err}）：{}", path.display()));
                }
            }
        }
    }
    if let Some(op_dir) = record.op_dir.as_ref() {
        if let Err(err) = crate::platform::fs::remove_path_force(op_dir) {
            problems.push(format!("清理回滚快照目录失败（{err}）"));
        }
    }
    for original in &record.created_originals {
        let _ = crate::platform::fs::remove_path_force(original);
    }
    for base in &record.created_merge_bases {
        let _ = crate::platform::fs::remove_path_force(base);
    }
    if !record.created_originals.is_empty() {
        // 只清空目录（`remove_dir` 遇非空会失败，正好保留旧快照）
        if let Ok(dir) = layout.pack_backups_dir(&instance.id, &record.pack_id) {
            let mut current = dir.join(paths::ORIGINAL_SNAPSHOT_DIR);
            while let Some(parent) = current.parent() {
                if std::fs::remove_dir(&current).is_err() || parent == dir {
                    break;
                }
                current = parent.to_path_buf();
            }
        }
    }
    if !record.pack_dir_existed && !record.pack_id.is_empty() {
        if let Ok(dir) = layout.pack_dir(&instance.id, &record.pack_id) {
            if let Err(err) = crate::platform::fs::remove_path_force(&dir) {
                problems.push(format!("清理本次新建包目录失败（{err}）"));
            }
        }
    }
    problems
}

fn restore_backup_list(
    backups: &[(PathBuf, PathBuf)],
    label: &str,
    problems: &mut Vec<String>,
) {
    for (backup, original) in backups {
        match std::fs::read(backup)
            .map_err(|e| e.to_string())
            .and_then(|bytes| store::atomic_write(original, &bytes).map_err(|e| e.message))
        {
            Ok(()) => {}
            Err(err) => problems.push(format!("{label}恢复失败（{err}）：{}", original.display())),
        }
    }
}

/// 取消信号集合：任务槽里那个标志（`launcher_task_cancel` 置它）+ 可选的预置标志
/// （只有测试用：先置位再跑，等价于"在第一个检查点就被取消"）。
pub(crate) type CancelFlags = Vec<Arc<AtomicBool>>;

pub(crate) fn is_cancelled(flags: &[Arc<AtomicBool>]) -> bool {
    flags.iter().any(|flag| flag.load(Ordering::SeqCst))
}

/// `launcher_content_apply`：真落盘（两阶段的第二半）。
pub fn apply(
    host: &Arc<LauncherHost>,
    plan_id: &str,
    resolutions: Option<Vec<ResolutionDto>>,
) -> LauncherResult<TaskDto> {
    apply_with(host, plan_id, resolutions, None)
}

/// `apply` 的实现（`extra_cancel` 只给测试用来预置取消；生产恒 `None`）。
pub(crate) fn apply_with(
    host: &Arc<LauncherHost>,
    plan_id: &str,
    resolutions: Option<Vec<ResolutionDto>>,
    extra_cancel: Option<Arc<AtomicBool>>,
) -> LauncherResult<TaskDto> {
    let layout = host.layout.clone();
    let (instance_id, stored, staging) = find_plan(&layout, plan_id)?;
    let _flight = flight_enter(
        &format!("content:{instance_id}"),
        "该实例已有内容变更正在进行中，请等它结束",
        format!("instance={instance_id} planId={plan_id}"),
    )?;
    let _instance_flight = instance_mutation_flight(&layout, &instance_id)?;
    let _lease = crate::engine::lease::shared(&layout);
    // 事务必须在拿到单飞锁之后、停稳游戏之后拍：快照不能拍到运行中的半棵树。
    ensure_stopped(host, &instance_id)?;
    let instance = store::load_instance(&layout, &instance_id)?;
    // 定点事务：按每个文件所属内容根（rootId）的真实相对目录分组快照，不能只按顶层
    // overlay/game 配裸 file.path——次级内容根（如 overlay/ERB）会拍错位置导致回滚错文件。
    let refs: Vec<(String, String)> = stored
        .staged
        .iter()
        .map(|file| (file.root_id.clone(), file.path.clone()))
        .collect();
    let sets = manage::squash_refs_by_root(&layout, &instance, &refs)?;
    let mut txn = transaction::Transaction::begin_scoped_sets(
        host,
        &instance,
        "content-install",
        &format!("安装 {}", stored.manifest.id),
        &sets,
    )?;
    let mut task = tasks::begin(host, Some(&instance_id), "content-install");
    let mut flags: CancelFlags = vec![task.cancel.clone()];
    if let Some(extra) = extra_cancel {
        flags.push(extra);
    }
    let outcome = run_apply(
        host,
        &layout,
        &instance_id,
        plan_id,
        &stored,
        &staging,
        resolutions,
        &flags,
        &mut task.dto,
    );
    let _ = std::fs::remove_dir_all(&staging);
    match outcome {
        Ok(result) => {
            if let Some(tx) = txn.as_mut() {
                if let Err(err) = tx.commit(&layout) {
                    tx.rollback(&layout);
                    return Err(lost_task(tasks::fail(host, task.dto, err)));
                }
            }
            Ok(tasks::succeed(host, task.dto, result, "内容包已应用"))
        }
        Err(RunError::Failed(err)) => {
            if let Some(tx) = txn.as_mut() {
                let problems = tx.rollback(&layout);
                if !problems.is_empty() {
                    let detail = err.detail.clone().unwrap_or_default();
                    return Err(err.detail(format!(
                        "{} · 回滚未完全成功：{}",
                        detail,
                        problems.join("；")
                    )));
                }
            }
            Err(lost_task(tasks::fail(host, task.dto, err)))
        }
        Err(RunError::Cancelled(message)) => {
            if let Some(tx) = txn.as_mut() {
                let _ = tx.rollback(&layout);
            }
            Err(lost_task(tasks::cancel_task(host, task.dto, &message)))
        }
    }
}

/// 任务已经是终态了，不需要再"返回"一份——这里把错误带出去（命令失败以 reject 表达）。
pub(super) fn lost_task(dto: TaskDto) -> LauncherErrorDto {
    dto.error.unwrap_or_else(|| {
        LauncherErrorDto::new(ErrorCode::Internal, "内容包操作未完成")
            .detail(format!("task={}", dto.id))
    })
}

enum RunError {
    Failed(LauncherErrorDto),
    Cancelled(String),
}

impl From<LauncherErrorDto> for RunError {
    fn from(err: LauncherErrorDto) -> Self {
        RunError::Failed(err)
    }
}

#[allow(clippy::too_many_arguments)]
fn run_apply(
    host: &Arc<LauncherHost>,
    layout: &LauncherLayout,
    instance_id: &str,
    plan_id: &str,
    stored: &StoredPlan,
    staging: &Path,
    resolutions: Option<Vec<ResolutionDto>>,
    cancel: &[Arc<AtomicBool>],
    task: &mut TaskDto,
) -> Result<Value, RunError> {
    if stored.instance_id != instance_id {
        return Err(RunError::Failed(
            internal("计划与实例不一致，已拒绝").detail(format!(
                "planId={plan_id} 计划={} 请求={instance_id}",
                stored.instance_id
            )),
        ));
    }
    let expires = parse_iso_ms(&stored.expires_at).ok_or_else(|| {
        RunError::Failed(
            LauncherErrorDto::new(
                ErrorCode::Internal,
                "安装计划缺少有效的过期时间，请重新预检",
            )
            .detail(format!("planId={plan_id} expiresAt={}", stored.expires_at))
            .with_retryable(true),
        )
    })?;
    if expires <= unix_ms() {
        return Err(RunError::Failed(
            LauncherErrorDto::new(ErrorCode::Internal, "安装计划已过期，请重新预检")
                .detail(format!("planId={plan_id} 过期于 {}", stored.expires_at))
                .with_retryable(true),
        ));
    }
    if !stored.missing_requirements.is_empty() {
        return Err(RunError::Failed(
            LauncherErrorDto::new(
                ErrorCode::PluginDependency,
                "内容包声明的依赖未满足，已拒绝安装",
            )
            .detail(stored.missing_requirements.join("、")),
        ));
    }

    let instance = store::load_instance(layout, instance_id)?;
    // 计划文件读回来先过形状闸：它的 rootId / path 会拼进快照目录名
    for file in &stored.staged {
        guard_file_ref(&file.root_id, &file.path, "安装计划")?;
    }
    ensure_stopped(host, instance_id)?;

    // 冲突决议：计划里的每个冲突都必须有且只有一个决定（漏一条即整包拒绝）
    let decisions = match_decisions(&stored.conflicts, resolutions)?;
    let skipped: BTreeSet<String> = stored
        .conflicts
        .iter()
        .filter(|conflict| {
            decisions
                .get(&ref_key(&conflict.root_id, &conflict.path))
                .map(|action| action == "skip")
                .unwrap_or(false)
        })
        .map(|conflict| ref_key(&conflict.root_id, &conflict.path))
        .collect();
    let replacements: BTreeSet<String> = stored
        .conflicts
        .iter()
        .filter(|conflict| {
            decisions
                .get(&ref_key(&conflict.root_id, &conflict.path))
                .map(|action| action == "replace")
                .unwrap_or(false)
        })
        .map(|conflict| ref_key(&conflict.root_id, &conflict.path))
        .collect();

    let pack_id = stored.manifest.id.clone();
    let pack_dir = layout.pack_dir(instance_id, &pack_id)?;
    let unpacked = staging.join(STAGING_UNPACKED);
    let mut record = OpRecord {
        pack_id: pack_id.clone(),
        pack_dir_existed: pack_dir.exists(),
        ..OpRecord::default()
    };

    // 计划里"自己的旧文件"要保留在 ownership 里（升级后仍然可卸载）
    let previous = load_ownership(layout, instance_id, &pack_id)?.unwrap_or_default();
    let previous_state = load_state(layout, instance_id, &pack_id)?;
    let packs = load_installed(layout, instance_id)?;
    let merge_keys: BTreeSet<String> = stored
        .merges
        .iter()
        .map(|file| ref_key(&file.root_id, &file.path))
        .collect();
    let order = previous_state
        .as_ref()
        .map(|state| state.order)
        .unwrap_or_else(|| {
            packs
                .iter()
                .filter_map(|pack| pack.state.as_ref().map(|state| state.order))
                .max()
                .unwrap_or(-1)
                + 1
        });
    let merge_enabled = previous_state.as_ref().map(|s| s.enabled).unwrap_or(true);
    let total: u64 = stored.staged.iter().map(|file| file.bytes).sum();
    let mut done: u64 = 0;

    let stamp = format!(
        "{}-{:04}",
        crate::engine::session_stamp(),
        host.next_seq() % 10_000
    );
    let op_dir = layout.pack_backups_dir(instance_id, &pack_id)?.join(&stamp);
    // 当次快照目录也进台账：失败 / 取消时连它一起收（不留"看起来能回滚但其实没用"的空壳）
    record.op_dir = Some(op_dir.clone());

    let result = (|| -> Result<Vec<OwnedFile>, RunError> {
        // 先把本次可能被改写的包元数据备份进 op_dir：升级包在 commit 段失败时可还原旧版本台账。
        for meta_name in [
            paths::PACK_MANIFEST_FILE,
            paths::OWNERSHIP_FILE,
            paths::PACK_STATE_FILE,
        ] {
            let original = pack_dir.join(meta_name);
            if original.is_file() {
                let backup = op_dir.join("metadata").join(meta_name);
                if let Some(parent) = backup.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| io_failure("创建元数据备份目录", parent, &e))?;
                }
                std::fs::copy(&original, &backup)
                    .map_err(|e| io_failure("备份包元数据", &backup, &e))?;
                record.metadata_backups.push((backup, original));
            } else {
                record.created_metadata.push(original);
            }
        }
        for file in &stored.staged {
            let key = ref_key(&file.root_id, &file.path);
            if skipped.contains(&key) {
                continue;
            }
            let root = write_root(&instance, layout, &file.root_id, false)?;
            let target = paths::resolve_relative(&root, &file.path)?;
            if target.exists() && !target.is_file() {
                return Err(RunError::Failed(
                    LauncherErrorDto::new(
                        ErrorCode::ContentConflict,
                        "目标路径已被目录占用，无法写入文件",
                    )
                    .detail(target.display().to_string()),
                ));
            }
            let merge = merge_keys.contains(&key);
            if merge {
                let base = layout.merge_base_path(instance_id, &file.root_id, &file.path)?;
                if !base.is_file() {
                    let other_merge = owners_for(&packs, &file.root_id, &file.path)
                        .into_iter()
                        .any(|(id, is_merge)| id != pack_id && is_merge);
                    if other_merge {
                        return Err(RunError::Failed(
                            LauncherErrorDto::new(
                                ErrorCode::ContentBroken,
                                "CSV 合并基线丢失，无法安全地继续追加",
                            )
                            .detail(format!("{}/{}", file.root_id, file.path)),
                        ));
                    }
                    let bytes = if target.is_file() {
                        std::fs::read(&target)
                            .map_err(|e| io_failure("读取待合并 CSV", &target, &e))?
                    } else {
                        Vec::new()
                    };
                    store::atomic_write(&base, &bytes)?;
                    record.created_merge_bases.push(base);
                }
            }
            if !target.exists() {
                continue;
            }
            let snapshot = op_dir.join(&file.root_id).join(&file.path);
            if let Some(parent) = snapshot.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| io_failure("创建快照目录", parent, &e))?;
            }
            std::fs::copy(&target, &snapshot)
                .map_err(|e| io_failure("写入当次快照", &snapshot, &e))?;
            record.snapshots.push((
                FileRefDto {
                    root_id: file.root_id.clone(),
                    path: file.path.clone(),
                },
                snapshot,
            ));
            if merge {
                // 合并文件由基线 + 贡献重算，不再写单包 original（否则会拍到别的包的行）。
                continue;
            }
            // 首装基础快照：只写一次，升级不覆盖（§10.1 第 [7] 步）
            let owned_before = previous
                .files
                .iter()
                .any(|item| ref_key(&item.root_id, &item.path) == key);
            if !owned_before || replacements.contains(&key) {
                let original = layout
                    .pack_backups_dir(instance_id, &pack_id)?
                    .join(paths::ORIGINAL_SNAPSHOT_DIR)
                    .join(&file.root_id)
                    .join(&file.path);
                if !original.exists() {
                    if let Some(parent) = original.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| io_failure("创建基础快照目录", parent, &e))?;
                    }
                    std::fs::copy(&target, &original)
                        .map_err(|e| io_failure("写入基础快照", &original, &e))?;
                    record.created_originals.push(original);
                }
            }
            if replacements.contains(&key) {
                let other = decisions_owner(&stored.conflicts, &file.root_id, &file.path);
                if let Some(other) = other {
                    record.transfers.push((
                        other,
                        FileRefDto {
                            root_id: file.root_id.clone(),
                            path: file.path.clone(),
                        },
                    ));
                }
            }
        }

        let mut written: Vec<OwnedFile> = Vec::new();
        for file in &stored.staged {
            let key = ref_key(&file.root_id, &file.path);
            if skipped.contains(&key) {
                continue;
            }
            if is_cancelled(cancel) {
                return Err(RunError::Cancelled(
                    "已取消：本次写入已全部回滚，ownership 未落盘".to_string(),
                ));
            }
            let source =
                paths::resolve_relative(&unpacked, &format!("{}/{}", file.root_id, file.path))?;
            let bytes =
                std::fs::read(&source).map_err(|e| io_failure("读取包内条目", &source, &e))?;
            if trust::sha256_bytes(&bytes) != file.sha256 {
                return Err(RunError::Failed(
                    LauncherErrorDto::new(
                        ErrorCode::ContentBroken,
                        "暂存内容在确认前后发生变化，请重新预检",
                    )
                    .detail(format!("{}/{}", file.root_id, file.path)),
                ));
            }
            let root = write_root(&instance, layout, &file.root_id, false)?;
            let target = paths::resolve_relative(&root, &file.path)?;
            paths::assert_no_reparse_between(&root, &target)?;
            let merge = merge_keys.contains(&key);
            let payload = layout
                .pack_payload_dir(instance_id, &pack_id)?
                .join(&file.root_id)
                .join(&file.path);
            if payload.is_file()
                && !record
                    .payload_backups
                    .iter()
                    .any(|(_, original)| original == &payload)
            {
                let backup = op_dir
                    .join("payload-backup")
                    .join(&file.root_id)
                    .join(&file.path);
                if let Some(parent) = backup.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| io_failure("创建 payload 备份目录", parent, &e))?;
                }
                std::fs::copy(&payload, &backup)
                    .map_err(|e| io_failure("备份旧 payload", &backup, &e))?;
                record.payload_backups.push((backup, payload.clone()));
            }
            record.written_payloads.push(payload.clone());
            // 先登记 written 再动盘：target 写成功而 payload 写失败时，这个 target 也在回滚名单里。
            record.written.push(FileRefDto {
                root_id: file.root_id.clone(),
                path: file.path.clone(),
            });
            if merge {
                let merged = compose_csv(
                    layout,
                    instance_id,
                    &file.root_id,
                    &file.path,
                    &packs,
                    Some(&pack_id),
                    merge_enabled.then_some((pack_id.as_str(), order, bytes.as_slice())),
                )?;
                if merged.is_empty() {
                    if target.exists() {
                        crate::platform::fs::remove_path_force(&target)
                            .map_err(|e| io_failure("移除空的合并 CSV", &target, &e))?;
                    }
                } else {
                    store::atomic_write(&target, &merged)?;
                }
            } else {
                store::atomic_write(&target, &bytes)?;
            }
            store::atomic_write(&payload, &bytes)?;
            written.push(OwnedFile {
                root_id: file.root_id.clone(),
                path: file.path.clone(),
                sha256: file.sha256.clone(),
                bytes: file.bytes,
                written_at: iso_now(),
                merge,
            });
            done = done.saturating_add(file.bytes);
            tasks::report_progress(host, task, done, total, "正在写入内容包文件");
        }
        Ok(written)
    })();

    let written = match result {
        Ok(written) => written,
        Err(RunError::Failed(err)) => {
            let problems = rollback(layout, &instance, &record);
            let detail = err.detail.clone().unwrap_or_default();
            let err = if problems.is_empty() {
                err
            } else {
                err.detail(format!(
                    "{detail} · 回滚未完全成功：{}",
                    problems.join("；")
                ))
            };
            return Err(RunError::Failed(err));
        }
        Err(other) => {
            let problems = rollback(layout, &instance, &record);
            match other {
                RunError::Cancelled(_) if problems.is_empty() => {
                    return Err(RunError::Cancelled(
                        "已取消：本次写入已全部回滚，ownership 未落盘".to_string(),
                    ));
                }
                RunError::Cancelled(_) => {
                    return Err(RunError::Failed(
                        LauncherErrorDto::new(
                            ErrorCode::TaskCancelled,
                            "已取消，但回滚没有完全成功",
                        )
                        .detail(problems.join("；")),
                    ));
                }
                other => return Err(other),
            }
        }
    };

    let commit = (|| -> Result<(), RunError> {
        let manifest_snapshot = std::fs::read(unpacked.join(MANIFEST_FILE))
            .map_err(|e| io_failure("读取清单快照", &unpacked.join(MANIFEST_FILE), &e))?;
        store::atomic_write(
            &pack_dir.join(paths::PACK_MANIFEST_FILE),
            &manifest_snapshot,
        )?;

        // 旧版本写过、本次清单里已经没有的文件：仍归本包（卸载时一并撤下），但要报出来
        let mut files = written.clone();
        let current: BTreeSet<String> = files
            .iter()
            .map(|file| ref_key(&file.root_id, &file.path))
            .collect();
        for old in &previous.files {
            if current.contains(&ref_key(&old.root_id, &old.path)) {
                continue;
            }
            let Ok(root) = write_root(&instance, layout, &old.root_id, false) else {
                continue;
            };
            let Ok(target) = paths::resolve_relative(&root, &old.path) else {
                continue;
            };
            if target.is_file() {
                files.push(old.clone());
            }
        }
        let now = iso_now();
        let ownership = OwnershipDoc {
            schema_version: CONTENT_SCHEMA_VERSION,
            pack_id: pack_id.clone(),
            written_at: now.clone(),
            files,
        };
        store::write_json(&pack_dir.join(paths::OWNERSHIP_FILE), &ownership)?;

        let state = PackStateDoc {
            schema_version: CONTENT_SCHEMA_VERSION,
            pack_id: pack_id.clone(),
            enabled: previous_state.as_ref().map(|s| s.enabled).unwrap_or(true),
            order,
            installed_at: previous_state
                .as_ref()
                .map(|s| s.installed_at.clone())
                .unwrap_or_else(|| now.clone()),
            updated_at: now.clone(),
            kind: stored.manifest.kind.clone(),
        };
        store::write_json(&pack_dir.join(paths::PACK_STATE_FILE), &state)?;

        for (other, file) in &record.transfers {
            let Some(mut doc) = load_ownership(layout, instance_id, other)? else {
                continue;
            };
            let before = doc.files.len();
            doc.files.retain(|item| {
                ref_key(&item.root_id, &item.path) != ref_key(&file.root_id, &file.path)
            });
            if doc.files.len() != before {
                let other_ownership = layout
                    .pack_dir(instance_id, other)?
                    .join(paths::OWNERSHIP_FILE);
                if other_ownership.is_file()
                    && !record
                        .other_ownership_backups
                        .iter()
                        .any(|(_, original)| original == &other_ownership)
                {
                    let backup = op_dir.join("other-ownership").join(format!("{other}.json"));
                    if let Some(parent) = backup.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| io_failure("创建归属备份目录", parent, &e))?;
                    }
                    std::fs::copy(&other_ownership, &backup)
                        .map_err(|e| io_failure("备份其他包归属文件", &backup, &e))?;
                    record.other_ownership_backups.push((backup, other_ownership.clone()));
                }
                doc.written_at = now.clone();
                store::write_json(&other_ownership, &doc)?;
            }
        }
        Ok(())
    })();
    if let Err(err) = commit {
        let problems = rollback(layout, &instance, &record);
        let err = match err {
            RunError::Failed(err) if !problems.is_empty() => {
                let detail = err.detail.clone().unwrap_or_default();
                err.detail(format!(
                    "{detail} · 回滚未完全成功：{}",
                    problems.join("；")
                ))
            }
            RunError::Failed(err) => err,
            other => return Err(other),
        };
        return Err(RunError::Failed(err));
    }

    if is_cancelled(cancel) {
        // 提交已经完成：文件与 ownership 都在。取消来得太晚就不再回滚（撤销要走卸载路径），
        // 但要在结果里如实标出，UI 不会以为"取消了所以什么都没发生"。
        eprintln!("[launcher] 内容包 {pack_id} 已提交，取消请求晚到，未回滚");
    }

    host.emit_instance_change("updated", instance_id);
    Ok(json!({
        "planId": plan_id,
        "packId": pack_id,
        "instanceId": instance_id,
        "written": written.len(),
        "skipped": skipped.len(),
        "snapshot": op_dir.to_string_lossy(),
        "cancelledLate": is_cancelled(cancel),
    }))
}

fn decisions_owner(conflicts: &[ConflictDto], root_id: &str, path: &str) -> Option<String> {
    conflicts
        .iter()
        .find(|conflict| conflict.root_id == root_id && conflict.path == path)
        .and_then(|conflict| conflict.existing_pack_id.clone())
}

/// 逐条决议：漏一条 / 多一条 / 动作与冲突类型不配，全部整包拒绝。
fn match_decisions(
    conflicts: &[ConflictDto],
    resolutions: Option<Vec<ResolutionDto>>,
) -> LauncherResult<HashMap<String, String>> {
    let mut given: HashMap<String, String> = HashMap::new();
    for resolution in resolutions.unwrap_or_default() {
        let key = ref_key(&resolution.root_id, &resolution.path);
        if given.contains_key(&key) {
            return Err(LauncherErrorDto::new(
                ErrorCode::ContentConflict,
                "同一个文件给了多条冲突决议，已拒绝",
            )
            .detail(format!("{}/{}", resolution.root_id, resolution.path)));
        }
        given.insert(key, resolution.action.to_lowercase());
    }
    let mut out = HashMap::new();
    for conflict in conflicts {
        let key = ref_key(&conflict.root_id, &conflict.path);
        let Some(action) = given.get(&key) else {
            return Err(LauncherErrorDto::new(
                ErrorCode::ContentConflict,
                "还有冲突没有决断，已中止安装",
            )
            .detail(format!(
                "{}/{}（{}）",
                conflict.root_id, conflict.path, conflict.kind
            )));
        };
        match conflict.kind.as_str() {
            "other-pack" | "case-collision" if conflict.existing_pack_id.is_some() => {
                if action == "overwrite" {
                    return Err(LauncherErrorDto::new(
                        ErrorCode::ContentConflict,
                        "覆盖别的包写过的文件需用 replace（转移归属）",
                    )
                    .detail(format!("{}/{}", conflict.root_id, conflict.path)));
                }
            }
            _ => {
                if action == "replace" {
                    return Err(LauncherErrorDto::new(
                        ErrorCode::ContentConflict,
                        "基础游戏文件只能用 overwrite 或 skip",
                    )
                    .detail(format!("{}/{}", conflict.root_id, conflict.path)));
                }
            }
        }
        if !matches!(action.as_str(), "skip" | "overwrite" | "replace") {
            return Err(LauncherErrorDto::new(
                ErrorCode::ContentConflict,
                "冲突决议的动作不合法，已拒绝",
            )
            .detail(format!("{}/{}：{action}", conflict.root_id, conflict.path)));
        }
        out.insert(key, action.clone());
    }
    for key in given.keys() {
        if !out.contains_key(key) {
            return Err(LauncherErrorDto::new(
                ErrorCode::ContentConflict,
                "决议里有计划之外的冲突项，已拒绝",
            )
            .detail(key.clone()));
        }
    }
    Ok(out)
}
