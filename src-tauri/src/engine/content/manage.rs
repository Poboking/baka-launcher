use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde_json::{json, Value};

use super::*;

/// 反向依赖：清单里声明依赖 `target_id` 的其他已装包 id。
/// `enabled_only` 时只算当前启用的包（停用守卫用）；卸载守卫看全部已装包。
fn dependents_of(packs: &[InstalledPack], target_id: &str, enabled_only: bool) -> Vec<String> {
    packs
        .iter()
        .filter(|p| p.pack_id != target_id)
        .filter(|p| !enabled_only || p.state.as_ref().map(|s| s.enabled).unwrap_or(false))
        .filter(|p| {
            p.manifest
                .as_ref()
                .and_then(|m| m.requires.as_ref())
                .map(|reqs| reqs.iter().any(|r| r.id == target_id))
                .unwrap_or(false)
        })
        .map(|p| p.pack_id.clone())
        .collect()
}

/// 把本包写过的文件撤下（**只动 ownership 里的**；与别的包同名的一律不碰）。
/// 返回 (撤下的条数, 保留的说明行)。
fn withdraw_files(
    layout: &LauncherLayout,
    instance: &StoredInstance,
    pack_id: &str,
    ownership: &OwnershipDoc,
    only: Option<&BTreeSet<String>>,
) -> LauncherResult<(usize, Vec<String>)> {
    let packs = load_installed(layout, &instance.id)?;
    let mut removed = 0usize;
    let mut notes: Vec<String> = Vec::new();
    for file in &ownership.files {
        let key = ref_key(&file.root_id, &file.path);
        if let Some(only) = only {
            if !only.contains(&key) {
                continue;
            }
        }
        if file.merge {
            let bytes = compose_csv(
                layout,
                &instance.id,
                &file.root_id,
                &file.path,
                &packs,
                Some(pack_id),
                None,
            )?;
            let Ok(root) = write_root(instance, layout, &file.root_id, false) else {
                notes.push(format!(
                    "{}/{}：目标根已不可用，未撤下",
                    file.root_id, file.path
                ));
                continue;
            };
            let target = paths::resolve_relative(&root, &file.path)?;
            if bytes.is_empty() {
                if target.is_file() {
                    std::fs::remove_file(&target)
                        .map_err(|e| io_failure("移除空的合并 CSV", &target, &e))?;
                    removed += 1;
                }
            } else {
                store::atomic_write(&target, &bytes)?;
                removed += 1;
            }
            continue;
        }
        let other = owners_for(&packs, &file.root_id, &file.path)
            .into_iter()
            .find(|(id, _)| id != pack_id);
        if let Some((other, _)) = other {
            notes.push(format!(
                "{}/{}：与 {other} 共有，未删除",
                file.root_id, file.path
            ));
            continue;
        }
        let Ok(root) = write_root(instance, layout, &file.root_id, false) else {
            notes.push(format!(
                "{}/{}：目标根已不可用，未撤下",
                file.root_id, file.path
            ));
            continue;
        };
        let Ok(target) = paths::resolve_relative(&root, &file.path) else {
            continue;
        };
        if target.is_file() {
            match trust::sha256_file(&target) {
                Ok(digest) if digest.sha256 != file.sha256 => {
                    // 用户改过包内文件：不静默覆盖用户改动（§10.3），保留并如实报
                    notes.push(format!(
                        "{}/{}：文件已被改动，保留你的改动",
                        file.root_id, file.path
                    ));
                    continue;
                }
                _ => {}
            }
            crate::platform::fs::remove_path_force(&target)
                .map_err(|e| io_failure("撤下内容包文件", &target, &e))?;
            removed += 1;
        }
        // 基础快照复位：卸载后回到"装之前"（不是最近一次操作的快照）
        let original = layout
            .pack_backups_dir(&instance.id, pack_id)?
            .join(paths::ORIGINAL_SNAPSHOT_DIR)
            .join(&file.root_id)
            .join(&file.path);
        if original.is_file() {
            let bytes =
                std::fs::read(&original).map_err(|e| io_failure("读取基础快照", &original, &e))?;
            store::atomic_write(&target, &bytes)?;
        }
    }
    Ok((removed, notes))
}

/// 把 ownership 里的文件按「写落点相对实例根」的目录分成几组，喂给定点事务。
///
/// 一个包可能散在多个内容根里（各自的 `relativePath` 不同），而事务只认
/// 相对实例根的目录名，所以这里先换算、再按目录去重。
fn squash_by_root(
    layout: &LauncherLayout,
    instance: &StoredInstance,
    ownership: &OwnershipDoc,
) -> LauncherResult<Vec<(String, Vec<String>)>> {
    let refs: Vec<(String, String)> = ownership
        .files
        .iter()
        .map(|file| (file.root_id.clone(), file.path.clone()))
        .collect();
    squash_refs_by_root(layout, instance, &refs)
}

/// 与 `squash_by_root` 同口径：按每个 `rootId` 的真实落点根换算成相对实例根目录再分组，
/// 内容根带二级目录（如 `overlay/ERB`）时不能用顶层 `overlay` 配裸文件名去快照。
pub(super) fn squash_refs_by_root(
    layout: &LauncherLayout,
    instance: &StoredInstance,
    refs: &[(String, String)],
) -> LauncherResult<Vec<(String, Vec<String>)>> {
    let instance_root = layout.instance_root(&instance.id)?;
    let mut sets: std::collections::BTreeMap<String, BTreeSet<String>> = Default::default();
    for (root_id, file_path) in refs {
        // 根已不可用的文件 withdraw_files 也不会动它，别往事务里塞。
        let Ok(root) = write_root(instance, layout, root_id, false) else {
            continue;
        };
        let Ok(relative) = root.strip_prefix(&instance_root) else {
            continue;
        };
        let name = relative.to_string_lossy().replace('\\', "/");
        if name.is_empty() {
            continue;
        }
        sets.entry(name).or_default().insert(file_path.clone());
    }
    Ok(sets
        .into_iter()
        .map(|(name, files)| (name, files.into_iter().collect()))
        .collect())
}

/// 从内容锁里摘掉一个包（没锁 / 没这条都算成功：不拿缺省当错误）。
fn drop_lock_entry(
    layout: &LauncherLayout,
    instance_id: &str,
    pack_id: &str,
) -> LauncherResult<()> {
    let Some(mut lock) = crate::engine::workshop::resolve::read_lock(layout, instance_id)? else {
        return Ok(());
    };
    let before = lock.packages.len();
    lock.packages.retain(|item| item.id != pack_id);
    if lock.packages.len() == before {
        return Ok(());
    }
    lock.resolved_at = crate::engine::iso_now();
    crate::engine::workshop::resolve::write_lock(layout, instance_id, &lock)
}

/// `launcher_content_uninstall`：撤下 → 删 `content/{packId}/` → 清 `original/`（§10.3）。
pub fn uninstall(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    pack_id: &str,
    files: Option<Vec<FileRefDto>>,
) -> LauncherResult<TaskDto> {
    let layout = host.layout.clone();
    if !paths::valid_component(pack_id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "包 id 形状非法")
                .detail(format!("packId={pack_id}")),
        );
    }
    let _instance_flight = instance_mutation_flight(&layout, instance_id)?;
    let _flight = flight_enter(
        &format!("content:{instance_id}"),
        "该实例已有内容变更正在进行中，请等它结束",
        format!("instance={instance_id} packId={pack_id}"),
    )?;
    let _lease = crate::engine::lease::shared(&layout);
    ensure_stopped(host, instance_id)?;
    let instance = store::load_instance(&layout, instance_id)?;
    let ownership = load_ownership(&layout, instance_id, pack_id)?.ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::ContentBroken, "该内容包未安装，或安装记录已损坏")
            .detail(format!("packId={pack_id}"))
    })?;
    // 被依赖守卫：还有别的包声明依赖它时，卸载会让依赖方缺件，先给确定指引。
    let installed = load_installed(&layout, instance_id)?;
    let dependents = dependents_of(&installed, pack_id, false);
    if !dependents.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::PluginDependency,
            "该内容包被其他包依赖，不能卸载",
        )
        .detail(format!("请先卸载依赖它的包：{}", dependents.join("、"))));
    }
    // 定点事务：只快照 ownership 里列出的文件。整根快照要给 16k 个文件建硬链接
    // （155 s），卸一个 1 KB 的包也等两分半。
    let mut txn = transaction::Transaction::begin_scoped_sets(
        host,
        &instance,
        "content-uninstall",
        &format!("卸载 {pack_id}"),
        &squash_by_root(&layout, &instance, &ownership)?,
    )?;
    let task = tasks::begin(host, Some(instance_id), "content-uninstall");
    let cancel = task.cancel.clone();
    let mut trash_parent: Option<PathBuf> = None;
    let outcome = (|| -> LauncherResult<Value> {
        let instance = store::load_instance(&layout, instance_id)?;
        // TS 传进来的 `files` 只作**筛选**：ownership 仍是权威（纵深防御）。
        // 部分卸载若直接删整个包目录和锁，剩余文件会彻底失去归属与台账，故拒绝子集请求。
        if let Some(list) = files.as_ref() {
            let wanted: BTreeSet<String> = list
                .iter()
                .map(|file| ref_key(&file.root_id, &file.path))
                .collect();
            if ownership
                .files
                .iter()
                .any(|file| !wanted.contains(&ref_key(&file.root_id, &file.path)))
            {
                return Err(LauncherErrorDto::new(
                    ErrorCode::ContentConflict,
                    "不支持部分文件卸载，请卸载整个内容包",
                )
                .detail(format!("packId={pack_id}")));
            }
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(LauncherErrorDto::new(
                ErrorCode::TaskCancelled,
                "已取消：未做任何改动",
            ));
        }
        let (removed, notes) =
            withdraw_files(&layout, &instance, pack_id, &ownership, None)?;
        // 清单就在包目录里，必须在删除目录前读取，否则 saveImpact 永远是 null。
        let manifest = load_manifest(&layout, instance_id, pack_id).ok().flatten();
        let pack_dir = layout.pack_dir(instance_id, pack_id)?;
        let backups = layout.pack_backups_dir(instance_id, pack_id)?;
        // 包目录/备份先挪到 staging 下的暂存位置（不进 content/ 列表），最后一步改锁失败可原样搬回；
        // 旧做法先删 pack_dir 再改锁，改锁失败后 tx.rollback 只恢复游戏文件，包目录已永久丢失。
        let trash = layout
            .staging_dir(instance_id)?
            .join(format!("uninstall-trash-{}", host.next_seq()));
        crate::platform::fs::remove_path_force(&trash)
            .map_err(|e| io_failure("清理卸载暂存目录", &trash, &e))?;
        std::fs::create_dir_all(&trash)
            .map_err(|e| io_failure("创建卸载暂存目录", &trash, &e))?;
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let move_result = (|| -> LauncherResult<()> {
            for (src, name) in [(pack_dir.clone(), "pack"), (backups.clone(), "backups")] {
                if src.exists() {
                    let dest = trash.join(name);
                    std::fs::rename(&src, &dest)
                        .map_err(|e| io_failure("暂存内容包元数据", &src, &e))?;
                    moved.push((src, dest));
                }
            }
            Ok(())
        })();
        if let Err(err) = move_result {
            for (src, dest) in moved.into_iter().rev() {
                let _ = std::fs::rename(&dest, &src);
            }
            let _ = crate::platform::fs::remove_path_force(&trash);
            return Err(err);
        }
        if let Err(err) = drop_lock_entry(&layout, instance_id, pack_id) {
            for (src, dest) in moved.into_iter().rev() {
                let _ = std::fs::rename(&dest, &src);
            }
            let _ = crate::platform::fs::remove_path_force(&trash);
            return Err(err);
        }
        trash_parent = Some(trash);
        host.emit_instance_change("updated", instance_id);
        Ok(json!({
            "packId": pack_id,
            "instanceId": instance_id,
            "removed": removed,
            "kept": notes,
            "saveImpact": manifest.and_then(|m| m.save_impact),
        }))
    })();
    match outcome {
        Ok(result) => {
            if let Some(tx) = txn.as_mut() {
                if let Err(err) = tx.commit(&layout) {
                    tx.rollback(&layout);
                    return Err(err);
                }
            }
            if let Some(trash) = trash_parent {
                let _ = crate::platform::fs::remove_path_force(&trash);
            }
            Ok(tasks::succeed(host, task.dto, result, "内容包已卸载"))
        }
        Err(err) if err.code == ErrorCode::TaskCancelled.as_str() => {
            if let Some(tx) = txn.as_mut() {
                let _ = tx.rollback(&layout);
            }
            Err(lost_task(tasks::cancel_task(host, task.dto, &err.message)))
        }
        Err(err) => {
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
    }
}

/// `launcher_content_set_enabled`：撤下 / 重放（payload 是重放的唯一来源）。
pub fn set_enabled(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    pack_id: &str,
    enabled: bool,
) -> LauncherResult<TaskDto> {
    let layout = host.layout.clone();
    if !paths::valid_component(pack_id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "包 id 形状非法")
                .detail(format!("packId={pack_id}")),
        );
    }
    let _instance_flight = instance_mutation_flight(&layout, instance_id)?;
    let _flight = flight_enter(
        &format!("content:{instance_id}"),
        "该实例已有内容变更正在进行中，请等它结束",
        format!("instance={instance_id} packId={pack_id}"),
    )?;
    let _lease = crate::engine::lease::shared(&layout);
    ensure_stopped(host, instance_id)?;
    let instance = store::load_instance(&layout, instance_id)?;
    let label = if enabled {
        format!("启用 {pack_id}")
    } else {
        format!("停用 {pack_id}")
    };
    let mut txn = transaction::Transaction::begin(host, &instance, "content-toggle", &label)?;
    let task = tasks::begin(host, Some(instance_id), "content-toggle");
    let cancel = task.cancel.clone();
    let outcome = (|| -> LauncherResult<Value> {
        let instance = store::load_instance(&layout, instance_id)?;
        let packs = load_installed(&layout, instance_id)?;
        let ownership = load_ownership(&layout, instance_id, pack_id)?.ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::ContentBroken, "该内容包未安装，无法切换启停")
                .detail(format!("packId={pack_id}"))
        })?;
        let mut state = load_state(&layout, instance_id, pack_id)?.unwrap_or(PackStateDoc {
            schema_version: CONTENT_SCHEMA_VERSION,
            pack_id: pack_id.to_string(),
            enabled: !enabled,
            order: 0,
            installed_at: iso_now(),
            updated_at: iso_now(),
            kind: String::new(),
        });
        if cancel.load(Ordering::SeqCst) {
            return Err(LauncherErrorDto::new(
                ErrorCode::TaskCancelled,
                "已取消：未做任何改动",
            ));
        }
        if state.enabled == enabled {
            return Ok(json!({
                "packId": pack_id,
                "instanceId": instance_id,
                "enabled": enabled,
                "changed": false,
            }));
        }
        // 依赖方向守卫：停用被启用包依赖的包、启用依赖未就绪的包，都给确定指引，
        // 不把残缺组合留到启动（DESIGN §10.2：依赖在安装/启停前解析）。
        if !enabled {
            let dependents = dependents_of(&packs, pack_id, true);
            if !dependents.is_empty() {
                return Err(LauncherErrorDto::new(
                    ErrorCode::PluginDependency,
                    "该内容包正被启用的其他包依赖，不能停用",
                )
                .detail(format!("请先停用依赖它的包：{}", dependents.join("、"))));
            }
        } else if let Some(self_manifest) = packs
            .iter()
            .find(|p| p.pack_id == pack_id)
            .and_then(|p| p.manifest.as_ref())
        {
            let mut blocked: Vec<String> = Vec::new();
            for requirement in self_manifest.requires.iter().flatten() {
                if requirement.id == pack_id {
                    continue;
                }
                match packs.iter().find(|p| p.pack_id == requirement.id) {
                    None => blocked.push(format!("{}（未安装）", requirement.id)),
                    Some(dep) => {
                        if !dep.state.as_ref().map(|s| s.enabled).unwrap_or(false) {
                            blocked.push(format!("{}（未启用）", requirement.id));
                        } else if let Some(dep_manifest) = dep.manifest.as_ref() {
                            if let Err(reason) =
                                check_requirement_version(requirement, Some(dep_manifest))
                            {
                                blocked.push(reason);
                            }
                        }
                    }
                }
            }
            if !blocked.is_empty() {
                return Err(LauncherErrorDto::new(
                    ErrorCode::PluginDependency,
                    "启用前请先启用依赖包",
                )
                .detail(blocked.join("、")));
            }
        }
        let payload = layout.pack_payload_dir(instance_id, pack_id)?;
        if enabled && !payload.is_dir() {
            return Err(LauncherErrorDto::new(
                ErrorCode::ContentBroken,
                "内容包副本已丢失，无法重新启用（请卸载后重装）",
            )
            .detail(payload.display().to_string()));
        }
        if enabled {
            let mut record = OpRecord {
                pack_id: pack_id.to_string(),
                pack_dir_existed: true,
                ..OpRecord::default()
            };
            let stamp = format!(
                "{}-{:04}",
                crate::engine::session_stamp(),
                host.next_seq() % 10_000
            );
            let op_dir = layout.pack_backups_dir(instance_id, pack_id)?.join(&stamp);
            record.op_dir = Some(op_dir.clone());
            let attempt = (|| -> LauncherResult<()> {
                for file in &ownership.files {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(LauncherErrorDto::new(
                            ErrorCode::TaskCancelled,
                            "已取消：本次重放已回滚",
                        ));
                    }
                    let source = paths::resolve_relative(
                        &payload,
                        &format!("{}/{}", file.root_id, file.path),
                    )?;
                    let bytes = std::fs::read(&source)
                        .map_err(|e| io_failure("读取内容包副本", &source, &e))?;
                    let root = write_root(&instance, &layout, &file.root_id, false)?;
                    let target = paths::resolve_relative(&root, &file.path)?;
                    if target.is_file() {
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
                    }
                    if file.merge {
                        let merged = compose_csv(
                            &layout,
                            instance_id,
                            &file.root_id,
                            &file.path,
                            &packs,
                            Some(pack_id),
                            Some((pack_id, state.order, bytes.as_slice())),
                        )?;
                        if merged.is_empty() {
                            if target.exists() {
                                std::fs::remove_file(&target)
                                    .map_err(|e| io_failure("移除空的合并 CSV", &target, &e))?;
                            }
                        } else {
                            store::atomic_write(&target, &merged)?;
                        }
                    } else {
                        store::atomic_write(&target, &bytes)?;
                    }
                    record.written.push(FileRefDto {
                        root_id: file.root_id.clone(),
                        path: file.path.clone(),
                    });
                }
                Ok(())
            })();
            if let Err(err) = attempt {
                let problems = rollback(&layout, &instance, &record);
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
                    if err.code == ErrorCode::TaskCancelled.as_str() {
                        ErrorCode::TaskCancelled
                    } else {
                        ErrorCode::ContentBroken
                    },
                    err.message,
                )
                .detail(detail));
            }
        } else {
            let (removed, notes) = withdraw_files(&layout, &instance, pack_id, &ownership, None)?;
            if removed == 0 && !notes.is_empty() {
                let _ = notes;
            }
        }
        state.enabled = enabled;
        state.updated_at = iso_now();
        store::write_json(
            &layout
                .pack_dir(instance_id, pack_id)?
                .join(paths::PACK_STATE_FILE),
            &state,
        )?;
        host.emit_instance_change("updated", instance_id);
        Ok(json!({
            "packId": pack_id,
            "instanceId": instance_id,
            "enabled": enabled,
            "changed": true,
        }))
    })();
    match outcome {
        Ok(result) => {
            if let Some(tx) = txn.as_mut() {
                tx.commit(&layout)?;
            }
            Ok(tasks::succeed(host, task.dto, result, "内容包启停已切换"))
        }
        Err(err) if err.code == ErrorCode::TaskCancelled.as_str() => {
            if let Some(tx) = txn.as_mut() {
                let _ = tx.rollback(&layout);
            }
            Err(lost_task(tasks::cancel_task(host, task.dto, &err.message)))
        }
        Err(err) => {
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
    }
}

/// `launcher_content_set_order`：只接受已安装 id 的**排列**（不多、不少、不重）。
pub fn set_order(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    pack_ids: &[String],
) -> LauncherResult<()> {
    let layout = host.layout.clone();
    let _instance_flight = instance_mutation_flight(&layout, instance_id)?;
    let _flight = flight_enter(
        &format!("content:{instance_id}"),
        "该实例已有内容变更正在进行中，请等它结束",
        format!("instance={instance_id}"),
    )?;
    let _lease = crate::engine::lease::shared(&layout);
    let installed = installed_pack_ids(&layout, instance_id)?;
    let mut wanted: BTreeSet<&str> = BTreeSet::new();
    for id in pack_ids {
        if !paths::valid_component(id) {
            return Err(
                LauncherErrorDto::new(ErrorCode::PathEscape, "包 id 形状非法")
                    .detail(format!("packId={id}")),
            );
        }
        if !wanted.insert(id.as_str()) {
            return Err(LauncherErrorDto::new(
                ErrorCode::ContentConflict,
                "加载顺序里同一个包出现了两次，已拒绝",
            )
            .detail(id.clone()));
        }
        if !installed.iter().any(|candidate| candidate == id) {
            return Err(LauncherErrorDto::new(
                ErrorCode::ContentConflict,
                "加载顺序里有未安装的包，已拒绝",
            )
            .detail(id.clone()));
        }
    }
    let missing: Vec<&str> = installed
        .iter()
        .map(|id| id.as_str())
        .filter(|id| !wanted.contains(id))
        .collect();
    if !missing.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ContentConflict,
            "加载顺序漏掉了已安装的包，已拒绝",
        )
        .detail(missing.join("、")));
    }
    let instance = store::load_instance(&layout, instance_id)?;
    // 只改包 state.json，不碰游戏文件：只定点快照 content/ 下的 state.json，
    // 不为调个顺序给整个 overlay（16k 硬链接）建整根快照。
    let state_paths: Vec<String> = pack_ids
        .iter()
        .map(|id| format!("{id}/{}", paths::PACK_STATE_FILE))
        .collect();
    let mut txn = transaction::Transaction::begin_scoped(
        host,
        &instance,
        "content-order",
        "调整内容包顺序",
        paths::CONTENT_SUBDIR,
        &state_paths,
    )?;
    let outcome = (|| -> LauncherResult<()> {
        let now = iso_now();
        for (index, id) in pack_ids.iter().enumerate() {
            let mut state = load_state(&layout, instance_id, id)?.unwrap_or(PackStateDoc {
                schema_version: CONTENT_SCHEMA_VERSION,
                pack_id: id.clone(),
                enabled: true,
                order: index as i64,
                installed_at: now.clone(),
                updated_at: now.clone(),
                kind: String::new(),
            });
            state.order = index as i64;
            state.updated_at = now.clone();
            store::write_json(
                &layout
                    .pack_dir(instance_id, id)?
                    .join(paths::PACK_STATE_FILE),
                &state,
            )?;
        }
        Ok(())
    })();
    match outcome {
        Ok(()) => {
            if let Some(tx) = txn.as_mut() {
                if let Err(err) = tx.commit(&layout) {
                    tx.rollback(&layout);
                    return Err(err);
                }
            }
            host.emit_instance_change("updated", instance_id);
            Ok(())
        }
        Err(err) => {
            if let Some(tx) = txn.as_mut() {
                let problems = tx.rollback(&layout);
                if !problems.is_empty() {
                    let detail = err.detail.clone().unwrap_or_default();
                    return Err(err.detail(format!(
                        "{detail} · 回滚未完全成功：{}",
                        problems.join("；")
                    )));
                }
            }
            Err(err)
        }
    }
}
