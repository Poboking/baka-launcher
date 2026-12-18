//! 存档备份、恢复与删除。
//!
//! 备份只写 `backups/saves/`；恢复先自动备份当前，再逐文件写回。

use super::*;

/* ------------------------------- 备份 ------------------------------- */

pub fn backups(host: &Arc<LauncherHost>, instance_id: &str) -> LauncherResult<Vec<SaveBackupDto>> {
    let layout = host.layout.clone();
    store::load_instance(&layout, instance_id)?;
    let dir = layout.save_backups_dir(instance_id)?;
    let mut out: Vec<SaveBackupDto> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().map(|ext| ext != "json").unwrap_or(true) {
                continue;
            }
            let Some(meta) = store::read_json::<SaveBackupMeta>(&path, "存档备份元数据")?
            else {
                continue;
            };
            out.push(SaveBackupDto {
                id: meta.id,
                instance_id: meta.instance_id,
                created_at: meta.created_at,
                label: meta.label,
                bytes: meta.bytes,
                entry_count: meta.entry_count,
                reason: meta.reason,
            });
        }
    }
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(out)
}

fn normalize_reason(reason: Option<&str>) -> String {
    match reason.unwrap_or("manual") {
        "manual" | "auto" | "pre-restore" | "pre-plugin" | "pre-launch" => {
            reason.unwrap_or("manual").to_string()
        }
        _ => "manual".to_string(),
    }
}

/// 建一份备份（**只写 `backups/saves/`**）。`reason` 由调用方给（命令面只受 `manual`/`auto`）。
pub(super) fn create_backup(
    host: &Arc<LauncherHost>,
    instance: &StoredInstance,
    label: Option<String>,
    reason: &str,
    entries: Option<&Vec<SaveFileRefDto>>,
) -> LauncherResult<SaveBackupDto> {
    let layout = host.layout.clone();
    let limits = default_staging_limits()?;
    let mut warnings: Vec<String> = Vec::new();
    let selection = collect_selection(instance, &layout, entries, &mut warnings)?;
    if selection.is_empty() {
        return Err(
            LauncherErrorDto::new(ErrorCode::Internal, "没有可备份的存档文件")
                .detail(format!("instance={}", instance.id)),
        );
    }
    write_backup(host, &layout, &limits, instance, label, reason, selection)
}

/// 当前没有任何存档文件时返回 `Ok(None)`：恢复/导入/启动快照共用，
/// 不把「还没有旧存档」当成失败（否则新实例永远无法恢复或导入）。
pub(super) fn try_create_backup(
    host: &Arc<LauncherHost>,
    instance: &StoredInstance,
    label: Option<String>,
    reason: &str,
    entries: Option<&Vec<SaveFileRefDto>>,
) -> LauncherResult<Option<SaveBackupDto>> {
    let layout = host.layout.clone();
    let limits = default_staging_limits()?;
    let mut warnings: Vec<String> = Vec::new();
    let selection = collect_selection(instance, &layout, entries, &mut warnings)?;
    if selection.is_empty() {
        return Ok(None);
    }
    write_backup(host, &layout, &limits, instance, label, reason, selection).map(Some)
}

fn write_backup(
    host: &Arc<LauncherHost>,
    layout: &LauncherLayout,
    limits: &StagingLimits,
    instance: &StoredInstance,
    label: Option<String>,
    reason: &str,
    selection: Vec<(String, String, PathBuf, u64)>,
) -> LauncherResult<SaveBackupDto> {
    let backup_id = new_backup_id();
    let created_at = iso_now();
    let mut zip_entries: Vec<(String, PathBuf)> = Vec::new();
    let mut files: Vec<BackupFileEntry> = Vec::new();
    let mut total: u64 = 0;
    for (root_id, relative, absolute, bytes) in selection {
        let name = format!("{root_id}/{relative}");
        assert_entry_name(&name, limits)?;
        let digest = trust::sha256_file(&absolute)?;
        total = total.saturating_add(digest.size);
        files.push(BackupFileEntry {
            root_id,
            path: relative,
            sha256: digest.sha256,
            bytes,
        });
        zip_entries.push((name, absolute));
    }
    let zip_path = backup_zip_path(layout, &instance.id, &backup_id)?;
    write_zip(&zip_path, &zip_entries)?;
    let meta = SaveBackupMeta {
        schema_version: SAVE_SCHEMA_VERSION,
        id: backup_id.clone(),
        instance_id: instance.id.clone(),
        created_at: created_at.clone(),
        label: label
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| format!("手动备份（{} 个文件）", files.len())),
        reason: reason.to_string(),
        bytes: total,
        entry_count: files.len() as u64,
        files,
    };
    if let Err(err) = store::write_json(&meta_path_for(&zip_path, &backup_id), &meta) {
        // 元数据写不出 ⇒ 这份 ZIP 不可用（不能让它"看起来能恢复"）
        let _ = std::fs::remove_file(&zip_path);
        return Err(err);
    }
    if reason == "pre-launch" {
        // 引擎只认 exe 同目录的 `emuera.config`；存档快照顺手留一份设置，避免回滚存档后
        // 配置与存档对不上。复制失败不阻断，存档 ZIP 仍是有效的回退点。
        if let Ok(root) = instance.game_root(layout) {
            let config = root.join("emuera.config");
            if config.is_file() {
                let target = config_path_for(layout, &instance.id, &backup_id)?;
                if let Err(err) = std::fs::copy(&config, &target) {
                    eprintln!(
                        "[launcher] 启动前配置快照失败：instance={} err={}",
                        instance.id, err
                    );
                }
            }
        }
    }
    prune_backups(layout, &instance.id, DEFAULT_SAVE_BACKUP_KEEP)?;
    host.emit_instance_change("updated", &instance.id);
    Ok(SaveBackupDto {
        id: meta.id,
        instance_id: meta.instance_id,
        created_at: meta.created_at,
        label: meta.label,
        bytes: meta.bytes,
        entry_count: meta.entry_count,
        reason: meta.reason,
    })
}

fn meta_path_for(zip_path: &Path, backup_id: &str) -> PathBuf {
    let parent = zip_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!("{backup_id}{META_SUFFIX}"))
}

fn config_path_for(
    layout: &LauncherLayout,
    instance_id: &str,
    backup_id: &str,
) -> LauncherResult<PathBuf> {
    Ok(layout
        .save_backups_dir(instance_id)?
        .join(format!("{backup_id}.config")))
}

fn remove_backup_artifacts(
    layout: &LauncherLayout,
    instance_id: &str,
    backup_id: &str,
) -> LauncherResult<()> {
    let _ = std::fs::remove_file(backup_zip_path(layout, instance_id, backup_id)?);
    let _ = std::fs::remove_file(backup_meta_path(layout, instance_id, backup_id)?);
    let _ = std::fs::remove_file(config_path_for(layout, instance_id, backup_id)?);
    Ok(())
}

/// 保留策略：`manual` / `auto` 超额时**从最旧删起**；安全回退点不占配额（§11.2）。
pub fn prune_backups(
    layout: &LauncherLayout,
    instance_id: &str,
    keep: usize,
) -> LauncherResult<usize> {
    if keep == 0 {
        return Ok(0);
    }
    let dir = layout.save_backups_dir(instance_id)?;
    let mut quota: Vec<SaveBackupMeta> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().map(|ext| ext != "json").unwrap_or(true) {
                continue;
            }
            let Some(meta) = store::read_json::<SaveBackupMeta>(&path, "存档备份元数据")?
            else {
                continue;
            };
            if SAFETY_REASONS.contains(&meta.reason.as_str()) || meta.reason == "pre-launch" {
                continue;
            }
            quota.push(meta);
        }
    }
    quota.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    if quota.len() <= keep {
        return Ok(0);
    }
    let excess = quota.len() - keep;
    let mut removed = 0;
    for victim in quota.into_iter().take(excess) {
        if !paths::valid_component(&victim.id) {
            continue;
        }
        remove_backup_artifacts(layout, instance_id, &victim.id)?;
        removed += 1;
    }
    Ok(removed)
}

/// 启动前快照的保留：最近 10 份 + 最近 7 个自然日各留最新一份。
///
/// 它不占用户手动备份的 20 份配额；也不能按“最旧先删”一刀切，否则一天内连续启动
/// 会把前几天的回退点全冲掉。
fn prune_prelaunch(layout: &LauncherLayout, instance_id: &str) -> LauncherResult<usize> {
    let dir = layout.save_backups_dir(instance_id)?;
    let mut prelaunch: Vec<SaveBackupMeta> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().map(|ext| ext != "json").unwrap_or(true) {
                continue;
            }
            let Some(meta) = store::read_json::<SaveBackupMeta>(&path, "存档备份元数据")?
            else {
                continue;
            };
            if meta.reason == "pre-launch" {
                prelaunch.push(meta);
            }
        }
    }
    prelaunch.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    let mut keep: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for meta in prelaunch.iter().take(PRELAUNCH_KEEP) {
        keep.insert(meta.id.clone());
    }
    let mut days: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for meta in &prelaunch {
        if meta.created_at.len() < 10 {
            continue;
        }
        let day = &meta.created_at[..10];
        if !days.contains(day) && days.len() < PRELAUNCH_DAILY_KEEP {
            days.insert(day.to_string());
            keep.insert(meta.id.clone());
        }
    }
    let mut removed = 0usize;
    for victim in prelaunch {
        if keep.contains(&victim.id) || !paths::valid_component(&victim.id) {
            continue;
        }
        remove_backup_artifacts(layout, instance_id, &victim.id)?;
        removed += 1;
    }
    Ok(removed)
}

/// 启动前自动快照。没有声明存档根 / 没有存档文件时返回 `Ok(None)`：
/// **快照失败不能阻断启动**，调用方只记日志。
pub fn snapshot_before_launch(
    host: &Arc<LauncherHost>,
    instance: &StoredInstance,
) -> LauncherResult<Option<SaveBackupDto>> {
    if instance.save_roots.is_empty() {
        return Ok(None);
    }
    match try_create_backup(
        host,
        instance,
        Some("启动前快照".to_string()),
        "pre-launch",
        None,
    )? {
        Some(backup) => {
            prune_prelaunch(&host.layout, &instance.id)?;
            Ok(Some(backup))
        }
        None => Ok(None),
    }
}

/// `launcher_save_backup`：备份（只写实例备份目录，不需要写授权）。
pub fn backup(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    req: SaveBackupRequestDto,
) -> LauncherResult<TaskDto> {
    let layout = host.layout.clone();
    let _flight = content::flight_enter(
        &format!("save:{instance_id}:backup"),
        "同一实例的存档备份正在进行",
        format!("instance={instance_id}"),
    )?;
    let task = tasks::begin(host, Some(instance_id), "save-backup");
    let cancel = task.cancel.clone();
    let outcome = (|| -> LauncherResult<SaveBackupDto> {
        let instance = store::load_instance(&layout, instance_id)?;
        if instance.save_roots.is_empty() {
            return Err(LauncherErrorDto::new(
                ErrorCode::PlatformUnsupported,
                "该游戏未声明存档目录，存档操作不可用",
            )
            .detail(format!("instance={instance_id}")));
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(LauncherErrorDto::new(
                ErrorCode::TaskCancelled,
                "已取消：未做任何改动",
            ));
        }
        // 游戏正在写档时取快照会拿到半截文件：先停稳再备。
        content::ensure_stopped(host, instance_id)?;
        create_backup(
            host,
            &instance,
            req.label,
            &normalize_reason(req.reason.as_deref()),
            req.entries.as_ref(),
        )
    })();
    match outcome {
        Ok(backup) => {
            let result = json!({ "backupId": backup.id, "backup": backup });
            Ok(tasks::succeed(host, task.dto, result, "存档已备份"))
        }
        Err(err) if err.code == ErrorCode::TaskCancelled.as_str() => {
            Err(task_error(tasks::cancel_task(host, task.dto, &err.message)))
        }
        Err(err) => Err(task_error(tasks::fail(host, task.dto, err))),
    }
}

pub(super) fn task_error(dto: TaskDto) -> LauncherErrorDto {
    dto.error.unwrap_or_else(|| {
        LauncherErrorDto::new(ErrorCode::Internal, "存档操作未完成")
            .detail(format!("task={}", dto.id))
    })
}

/* ------------------------------- 恢复 ------------------------------- */

/// 解一份备份到实例暂存并逐条核哈希（**恢复 / 导入共用的唯一解包路径**）。
pub(super) fn extract_backup(
    zip_path: &Path,
    into: &Path,
    limits: &StagingLimits,
) -> LauncherResult<Vec<String>> {
    std::fs::create_dir_all(into).map_err(|e| io_failure("创建暂存目录", into, &e))?;
    let container = into.join(STAGING_CONTAINER);
    std::fs::copy(zip_path, &container).map_err(|e| io_failure("抄入暂存区", &container, &e))?;
    let extracted = archive::extract_staging(into, STAGING_CONTAINER, STAGING_UNPACKED, limits)
        .map_err(archive_error)?;
    let _ = std::fs::remove_file(&container);
    Ok(extracted
        .entries
        .into_iter()
        .map(|entry| entry.path)
        .collect())
}

/// 把解出来的条目写回各自的存档根（先快照当前的，失败逆序放回）。
pub(super) fn write_backup_files(
    instance: &StoredInstance,
    layout: &LauncherLayout,
    unpacked: &Path,
    files: &[BackupFileEntry],
    op_dir: &Path,
    attempted: &mut usize,
) -> LauncherResult<usize> {
    // 先把每个根都解析出来：一个根没授权就整体不写（不留半截）
    *attempted = 0;
    let mut written: Vec<(String, PathBuf, Option<PathBuf>)> = Vec::new();
    for file in files {
        let root = content::write_root(instance, layout, &file.root_id, true)?;
        let target = paths::resolve_relative(&root, &file.path)?;
        paths::assert_no_reparse_between(&root, &target)?;
        written.push((format!("{}/{}", file.root_id, file.path), target, None));
    }
    for (index, file) in files.iter().enumerate() {
        let source = paths::resolve_relative(unpacked, &format!("{}/{}", file.root_id, file.path))?;
        let bytes = std::fs::read(&source).map_err(|e| io_failure("读取备份内容", &source, &e))?;
        if trust::sha256_bytes(&bytes) != file.sha256 {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "备份包内容与元数据对不上，已中止恢复",
            )
            .detail(format!("{}/{}", file.root_id, file.path)));
        }
        let target = written[index].1.clone();
        if target.is_file() {
            let snapshot = op_dir.join(&file.root_id).join(&file.path);
            if let Some(parent) = snapshot.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| io_failure("创建快照目录", parent, &e))?;
            }
            std::fs::copy(&target, &snapshot)
                .map_err(|e| io_failure("写入当次快照", &snapshot, &e))?;
            written[index].2 = Some(snapshot);
        }
        // atomic_write 失败时目标保持原样；只有成功替换的条目才纳入回滚范围。
        store::atomic_write(&target, &bytes)?;
        *attempted = index + 1;
    }
    Ok(*attempted)
}

/// 回滚：用 `op_dir` 里的当次快照把刚才写过的文件放回去（逆序）。
///
/// 只处理 `attempted` 以内的条目：失败点之后的存档根本没动过，
/// 遍历全集会把它们误当“本次新建”删掉。
pub(super) fn rollback_writes(
    op_dir: &Path,
    files: &[BackupFileEntry],
    targets: &[(String, PathBuf)],
    attempted: usize,
) -> Vec<String> {
    let mut problems = Vec::new();
    let limit = attempted.min(files.len()).min(targets.len());
    for index in (0..limit).rev() {
        let file = &files[index];
        let snapshot = op_dir.join(&file.root_id).join(&file.path);
        let Some((label, target)) = targets.get(index) else {
            continue;
        };
        if snapshot.is_file() {
            match std::fs::read(&snapshot) {
                Ok(bytes) => {
                    if let Err(err) = store::atomic_write(target, &bytes) {
                        problems.push(format!("{label}：从快照恢复失败（{}）", err.message));
                    }
                }
                Err(err) => problems.push(format!("{label}：读快照失败（{err}）")),
            }
        } else if target.is_file() {
            if let Err(err) = std::fs::remove_file(target) {
                problems.push(format!("{label}：删除失败（{err}）"));
            }
        }
    }
    problems
}

/// `launcher_save_restore`：停游戏 → 自动备份当前 → 解包 → 核哈希 → 写回（§11.3）。
pub fn restore(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    backup_id: &str,
    opts: RestoreOptionsDto,
) -> LauncherResult<TaskDto> {
    let layout = host.layout.clone();
    let _flight = content::flight_enter(
        &format!("save:{instance_id}:restore"),
        "同一实例的存档恢复正在进行",
        format!("instance={instance_id}"),
    )?;
    let task = tasks::begin(host, Some(instance_id), "save-restore");
    let cancel = task.cancel.clone();
    let outcome = (|| -> LauncherResult<serde_json::Value> {
        let instance = store::load_instance(&layout, instance_id)?;
        let meta = read_backup_meta(&layout, instance_id, backup_id)?.ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::SaveRestoreFailed, "找不到这份存档备份")
                .detail(format!("backupId={backup_id}"))
        })?;
        if meta.instance_id != instance.id {
            return Err(LauncherErrorDto::new(
                ErrorCode::PathEscape,
                "这份备份不属于该实例，恢复已拒绝",
            )
            .detail(format!("backupId={backup_id}")));
        }
        if meta.schema_version > SAVE_SCHEMA_VERSION {
            return Err(LauncherErrorDto::new(
                ErrorCode::SchemaUnsupported,
                "备份版本高于本应用支持的版本，请升级应用",
            )
            .detail(format!("schemaVersion={}", meta.schema_version)));
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(LauncherErrorDto::new(
                ErrorCode::TaskCancelled,
                "已取消：未做任何改动",
            ));
        }

        // [1] 停游戏（未运行则继续）；必须在自动备份之前，不能在游戏写档中途取快照
        content::ensure_stopped(host, instance_id)?;

        // [2] 自动备份当前；当前本来就没有存档时不阻断恢复
        let auto_backup = if opts.backup_current.unwrap_or(true) {
            try_create_backup(
                host,
                &instance,
                Some(format!("恢复前自动备份（{}）", meta.label)),
                "pre-restore",
                None,
            )?
        } else {
            None
        };

        // [3] 解包 + 逐条核哈希
        let limits = default_staging_limits()?;
        let stamp = format!(
            "{}-{:04}",
            crate::engine::session_stamp(),
            host.next_seq() % 10_000
        );
        let staging = layout.staging_plan_dir(instance_id, &format!("restore-{stamp}"))?;
        let result = (|| -> LauncherResult<serde_json::Value> {
            extract_backup(
                &backup_zip_path(&layout, instance_id, backup_id)?,
                &staging,
                &limits,
            )?;
            let unpacked = staging.join(STAGING_UNPACKED);
            let op_dir = layout
                .save_backups_dir(instance_id)?
                .join(format!("rollback-{stamp}"));
            let mut targets: Vec<(String, PathBuf)> = Vec::new();
            for file in &meta.files {
                let root = content::write_root(&instance, &layout, &file.root_id, true)?;
                let target = paths::resolve_relative(&root, &file.path)?;
                targets.push((format!("{}/{}", file.root_id, file.path), target));
            }
            let mut attempted = 0usize;
            let written = match write_backup_files(
                &instance,
                &layout,
                &unpacked,
                &meta.files,
                &op_dir,
                &mut attempted,
            ) {
                Ok(count) => count,
                Err(err) => {
                    let problems = rollback_writes(&op_dir, &meta.files, &targets, attempted);
                    let _ = std::fs::remove_dir_all(&op_dir);
                        let detail = if problems.is_empty() {
                            err.detail.unwrap_or_default()
                        } else {
                            format!(
                                "{} · 回滚未完全成功：{}",
                                err.detail.unwrap_or_default(),
                                problems.join("；")
                            )
                        };
                        return Err(LauncherErrorDto::new(
                            ErrorCode::SaveRestoreFailed,
                            "恢复存档失败，已按恢复前的状态回滚",
                        )
                        .detail(detail));
                    }
                };
            // 启动前快照连带存了 `emuera.config`：存档回退后设置也要对得上。
            // 配置是最后一步；写失败只影响设置，不回滚已经写回的存档。
            if let Ok(config) = config_path_for(&layout, instance_id, backup_id) {
                if config.is_file() {
                    match std::fs::read(&config) {
                        Ok(bytes) => {
                            let config_result = match instance.isolation.as_str() {
                                "overlay" => overlay::replace_file(
                                    &layout,
                                    instance_id,
                                    "emuera.config",
                                    &bytes,
                                ),
                                "copy" => layout.game_dir(instance_id).and_then(|root| {
                                    store::atomic_write(&root.join("emuera.config"), &bytes)
                                }),
                                // `shared` 的配置属于玩家原目录，不代写。
                                _ => Ok(()),
                            };
                            if let Err(err) = config_result {
                                eprintln!(
                                    "[launcher] 恢复配置快照失败：instance={} err={}",
                                    instance_id, err.message
                                );
                            }
                        }
                        Err(err) => eprintln!(
                            "[launcher] 读取配置快照失败：instance={} err={}",
                            instance_id, err
                        ),
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&op_dir);
            Ok(json!({
                "backupId": backup_id,
                "instanceId": instance_id,
                "restored": written,
                "autoBackupId": auto_backup.as_ref().map(|item| item.id.clone()),
            }))
        })();
        let _ = std::fs::remove_dir_all(&staging);
        result
    })();
    match outcome {
        Ok(result) => Ok(tasks::succeed(host, task.dto, result, "存档已恢复")),
        Err(err) if err.code == ErrorCode::TaskCancelled.as_str() => {
            Err(task_error(tasks::cancel_task(host, task.dto, &err.message)))
        }
        Err(err) => Err(task_error(tasks::fail(host, task.dto, err))),
    }
}

/* ------------------------------- 删除备份 ------------------------------- */

pub fn delete_backup(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    backup_id: &str,
) -> LauncherResult<()> {
    let layout = host.layout.clone();
    store::load_instance(&layout, instance_id)?;
    let meta = read_backup_meta(&layout, instance_id, backup_id)?.ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::PathEscape, "这份备份不属于该实例，删除已拒绝")
            .detail(format!("backupId={backup_id}"))
    })?;
    if meta.instance_id != instance_id {
        return Err(LauncherErrorDto::new(
            ErrorCode::PathEscape,
            "这份备份不属于该实例，删除已拒绝",
        )
        .detail(format!("backupId={backup_id}")));
    }
    remove_backup_artifacts(&layout, instance_id, backup_id)?;
    host.emit_instance_change("updated", instance_id);
    Ok(())
}
