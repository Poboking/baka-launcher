
use super::backup::{
    extract_backup, rollback_writes, task_error, try_create_backup, write_backup_files,
};
use super::*;

/// `launcher_save_import`：解到暂存 + 预检 + 做一份可回滚备份（**不写存档根**）。
pub fn plan_import(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    archive_path: &str,
) -> LauncherResult<SaveImportPlanDto> {
    let layout = host.layout.clone();
    let _mutate = content::instance_mutation_flight(&layout, instance_id)?;
    let _flight = content::save_operation_flight(&layout, instance_id)?;
    let _lease = crate::engine::lease::shared(&layout);
    let instance = store::load_instance(&layout, instance_id)?;
    if instance.save_roots.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::PlatformUnsupported,
            "该游戏未声明存档目录，存档操作不可用",
        )
        .detail(format!("instance={instance_id}")));
    }
    layout.ensure_instance_dirs(instance_id)?;
    let archive = super::content::validate_archive_argument(archive_path)?;
    let limits = default_staging_limits()?;
    let plan_id = new_plan_id();
    let staging = layout.staging_plan_dir(instance_id, &plan_id)?;
    if staging.exists() {
        return Err(internal("暂存目录已存在，未复用").detail(staging.display().to_string()));
    }
    let outcome = (|| -> LauncherResult<SaveImportPlanDto> {
        let entries = extract_backup(&archive, &staging, &limits)?;
        let unpacked = staging.join(STAGING_UNPACKED);
        let mut files: Vec<BackupFileEntry> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        let mut overwrites: Vec<String> = Vec::new();
        let mut total: u64 = 0;
        let mut seen = std::collections::BTreeSet::new();
        for name in &entries {
            // 条目名 = `{rootId}/{path}`（与备份包同一约定）
            let (root_id, path) = name.split_once('/').ok_or_else(|| {
                LauncherErrorDto::new(
                    ErrorCode::ArchiveInvalid,
                    "导入包里的条目不是「存档根/相对路径」形态，已拒绝",
                )
                .detail(name.clone())
            })?;
            if !instance
                .save_roots
                .iter()
                .any(|spec| store::root_spec_id(spec) == Some(root_id))
            {
                return Err(LauncherErrorDto::new(
                    ErrorCode::SourceNotApproved,
                    "导入包要写进一个未声明的存档根，已拒绝",
                )
                .detail(format!("rootId={root_id}（{name}）")));
            }
            let normalized = paths::normalize_relative(path)?;
            if !seen.insert(format!(
                "{}/{}",
                root_id.to_lowercase(),
                normalized.to_lowercase()
            )) {
                return Err(LauncherErrorDto::new(
                    ErrorCode::ArchiveInvalid,
                    "导入包里有重复的存档路径，已拒绝",
                )
                .detail(name.clone()));
            }
            let source = paths::resolve_relative(&unpacked, name)?;
            let digest = trust::sha256_file(&source)?;
            total = total.saturating_add(digest.size);
            let (root_path, _) = read_root(&instance, &layout, root_id)?;
            let target = paths::resolve_relative(&root_path, &normalized)?;
            if target.is_file() {
                overwrites.push(normalized.clone());
            }
            files.push(BackupFileEntry {
                root_id: root_id.to_string(),
                path: normalized,
                sha256: digest.sha256,
                bytes: digest.size,
            });
        }
        if files.is_empty() {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "导入包里没有任何存档文件，已拒绝",
            )
            .detail(plan_id.clone()));
        }
        // 可回滚点：导入前把当前存档备一份（安全回退，不占用户配额）；
        // 新实例还没有任何存档，不把「没有旧存档」当成失败。
        let backup = try_create_backup(
            host,
            &instance,
            Some("导入前自动备份".to_string()),
            "pre-restore",
            None,
        )?;
        if !overwrites.is_empty() {
            warnings.push(format!("将覆盖 {} 个同名存档", overwrites.len()));
        }
        warnings.push(format!(
            "导入包包含 {} 个条目、合计 {total} 字节",
            files.len()
        ));
        let created = unix_ms();
        let stored = StoredImportPlan {
            schema_version: SAVE_SCHEMA_VERSION,
            instance_id: instance.id.clone(),
            created_at: iso_from_unix_ms(created),
            expires_at: iso_from_unix_ms(created + IMPORT_PLAN_TTL_MS),
            backup_id: backup.map(|item| item.id).unwrap_or_default(),
            overwrites: overwrites.clone(),
            warnings: warnings.clone(),
            files,
        };
        store::write_json(&staging.join(PLAN_FILE), &stored)?;
        Ok(SaveImportPlanDto {
            plan_id,
            backup_id: stored.backup_id.clone(),
            overwrites,
            warnings,
            entry_count: stored.files.len() as u64,
            total_bytes: total,
            expires_at: stored.expires_at,
        })
    })();
    if outcome.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    outcome
}

fn find_import_plan(
    layout: &LauncherLayout,
    plan_id: &str,
) -> LauncherResult<(String, StoredImportPlan, PathBuf)> {
    if !paths::valid_component(plan_id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "导入计划 id 形状非法")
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
                store::read_json::<StoredImportPlan>(&dir.join(PLAN_FILE), "存档导入计划")?
            else {
                continue;
            };
            for file in &stored.files {
                content::guard_file_ref(&file.root_id, &file.path, "导入计划")?;
            }
            hits.push((instance_id, stored, dir));
        }
    }
    match hits.len() {
        0 => Err(
            LauncherErrorDto::new(ErrorCode::Internal, "导入计划不存在或已使用，请重新预检")
                .detail(format!("planId={plan_id}"))
                .with_retryable(true),
        ),
        1 => Ok(hits.remove(0)),
        _ => Err(internal("同一个导入计划出现在多个实例的暂存区，已拒绝")
            .detail(format!("planId={plan_id}"))),
    }
}

fn import_skips(
    plan: &StoredImportPlan,
    resolutions: Option<Vec<SaveResolutionDto>>,
) -> LauncherResult<std::collections::BTreeSet<String>> {
    let mut skips = std::collections::BTreeSet::new();
    let mut seen = std::collections::BTreeSet::new();
    for resolution in resolutions.unwrap_or_default() {
        let key = format!("{}/{}", resolution.root_id, resolution.path);
        if !seen.insert(key.clone()) {
            continue;
        }
        match resolution.action.to_lowercase().as_str() {
            "skip" => {
                skips.insert(key);
            }
            "overwrite" => {}
            other => {
                return Err(LauncherErrorDto::new(
                    ErrorCode::SaveRestoreFailed,
                    "导入决议的动作不合法，已拒绝",
                )
                .detail(format!("{key}：{other}")));
            }
        }
    }
    for key in &skips {
        if !plan
            .files
            .iter()
            .any(|file| format!("{}/{}", file.root_id, file.path) == *key)
        {
            return Err(LauncherErrorDto::new(
                ErrorCode::SaveRestoreFailed,
                "决议里有导入包之外的文件，已拒绝",
            )
            .detail(key.clone()));
        }
    }
    Ok(skips)
}

pub fn apply_import(
    host: &Arc<LauncherHost>,
    plan_id: &str,
    resolutions: Option<Vec<SaveResolutionDto>>,
) -> LauncherResult<TaskDto> {
    let layout = host.layout.clone();
    let (instance_id, stored, staging) = find_import_plan(&layout, plan_id)?;
    let _mutate = content::instance_mutation_flight(&layout, &instance_id)?;
    let _flight = content::save_operation_flight(&layout, &instance_id)?;
    let _lease = crate::engine::lease::shared(&layout);
    let task = tasks::begin(host, Some(&instance_id), "save-import");
    let cancel = task.cancel.clone();
    let outcome = (|| -> LauncherResult<serde_json::Value> {
        let expires = parse_iso_ms(&stored.expires_at).ok_or_else(|| {
            LauncherErrorDto::new(
                ErrorCode::Internal,
                "导入计划缺少有效的过期时间，请重新预检",
            )
            .detail(format!("planId={plan_id}"))
            .with_retryable(true)
        })?;
        if expires <= unix_ms() {
            return Err(
                LauncherErrorDto::new(ErrorCode::Internal, "导入计划已过期，请重新预检")
                    .detail(format!("planId={plan_id} 过期于 {}", stored.expires_at))
                    .with_retryable(true),
            );
        }
        let instance = store::load_instance(&layout, &instance_id)?;
        if instance.id != stored.instance_id {
            return Err(internal("导入计划与实例不一致，已拒绝").detail(plan_id.to_string()));
        }
        let skips = import_skips(&stored, resolutions)?;
        let unpacked = staging.join(STAGING_UNPACKED);
        if !unpacked.is_dir() {
            return Err(
                LauncherErrorDto::new(ErrorCode::Internal, "导入暂存已失效，请重新预检")
                    .detail(unpacked.display().to_string()),
            );
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(LauncherErrorDto::new(
                ErrorCode::TaskCancelled,
                "已取消：未做任何改动",
            ));
        }
        content::ensure_stopped(host, &instance_id)?;

        let todo: Vec<BackupFileEntry> = stored
            .files
            .iter()
            .filter(|file| !skips.contains(&format!("{}/{}", file.root_id, file.path)))
            .cloned()
            .collect();
        let stamp = format!(
            "{}-{:04}",
            crate::engine::session_stamp(),
            host.next_seq() % 10_000
        );
        let op_dir = layout
            .save_backups_dir(&instance_id)?
            .join(format!("rollback-{stamp}"));
        let mut targets: Vec<(String, PathBuf)> = Vec::new();
        for file in &todo {
            let root = content::write_root(&instance, &layout, &file.root_id, true)?;
            let target = paths::resolve_relative(&root, &file.path)?;
            targets.push((format!("{}/{}", file.root_id, file.path), target));
        }
        let mut attempted = 0usize;
        let written = match write_backup_files(
            &instance,
            &layout,
            &unpacked,
            &todo,
            &op_dir,
            &mut attempted,
        ) {
            Ok(count) => count,
            Err(err) => {
                let problems = rollback_writes(&op_dir, &todo, &targets, attempted);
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
                    "导入失败，已按导入前的状态回滚",
                )
                .detail(detail));
            }
        };
        let _ = std::fs::remove_dir_all(&op_dir);
        host.emit_instance_change("updated", &instance_id);
        Ok(json!({
            "planId": plan_id,
            "instanceId": instance_id,
            "written": written,
            "skipped": skips.len(),
            "backupId": stored.backup_id,
        }))
    })();
    let _ = std::fs::remove_dir_all(&staging);
    match outcome {
        Ok(result) => Ok(tasks::succeed(host, task.dto, result, "存档已导入")),
        Err(err) if err.code == ErrorCode::TaskCancelled.as_str() => {
            Err(task_error(tasks::cancel_task(host, task.dto, &err.message)))
        }
        Err(err) => Err(task_error(tasks::fail(host, task.dto, err))),
    }
}
