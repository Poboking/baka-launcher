//! P4 基座版本与“恢复上次正常状态”的宿主面。
//!
//! 两个动作分开（DESIGN §8.3）：
//! - **切换版本**：换 `baseId`，用新基座重建 overlay，再把已启用的内容包按 loadOrder 重放；
//!   存档根不参与，`saves/` 一个字节不动。
//! - **恢复上次正常状态**：把最近一次已提交事务的操作前快照换回来。它不猜“哪次坏了”，
//!   只退一格；再点一次继续退到更早的恢复点。

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Serialize;

use super::paths::{self, LauncherLayout};
use super::store::{self, StoredInstance};
use super::{base, content, overlay, process, transaction, trust, LauncherHost};
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::manifest::Manifest;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BaseVersionDto {
    pub id: String,
    pub version: String,
    pub created_at: String,
    pub identity: String,
    pub current: bool,
    pub used_by: usize,
    /// `stable` / `dev`：这一份基座装的是发布树还是开发分支。
    pub channel: String,
    /// 装的时候钉住的 commit（分支归档才有）；界面显示前 8 位。
    pub sha: Option<String>,
}

fn base_dirs(layout: &LauncherLayout, game_id: &str) -> Vec<PathBuf> {
    if !paths::valid_component(game_id) {
        return Vec::new();
    }
    let dir = layout.games_dir().join(game_id);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.path())
        .collect()
}

pub fn list_bases(
    layout: &LauncherLayout,
    instance_id: &str,
) -> LauncherResult<Vec<BaseVersionDto>> {
    let instance = store::load_instance(layout, instance_id)?;
    let current = instance.base_id.clone();
    let instances = store::load_all_instances(layout).unwrap_or_default();
    let mut out = Vec::new();
    for dir in base_dirs(layout, &instance.game_id) {
        let Some(base_id) = dir
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
        else {
            continue;
        };
        let Ok(base) = store::load_base(layout, &instance.game_id, &base_id) else {
            continue;
        };
        out.push(BaseVersionDto {
            current: current.as_deref() == Some(base_id.as_str()),
            used_by: instances
                .iter()
                .filter(|item| item.base_id.as_deref() == Some(base_id.as_str()))
                .count(),
            id: base.id,
            channel: base
                .source
                .channel
                .clone()
                .unwrap_or_else(|| crate::engine::catalog::CHANNEL_STABLE.to_string()),
            sha: base.source.sha.clone(),
            version: base.version,
            created_at: base.created_at,
            identity: base.identity,
        });
    }
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(out)
}

/// 基座保留最近 `keep` 份；仍被实例引用的不删（引用优先于数量）。
pub fn prune_bases(layout: &LauncherLayout, game_id: &str, keep: usize) -> usize {
    let Ok(instances) = store::load_all_instances(layout) else {
        return 0;
    };
    let mut bases: Vec<(String, String)> = base_dirs(layout, game_id)
        .into_iter()
        .filter_map(|dir| {
            let id = dir.file_name()?.to_string_lossy().to_string();
            let base = store::load_base(layout, game_id, &id).ok()?;
            Some((base.created_at, base.id))
        })
        .collect();
    bases.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut removed = 0usize;
    for (_, base_id) in bases.into_iter().skip(keep) {
        let referenced = instances
            .iter()
            .any(|item| item.base_id.as_deref() == Some(base_id.as_str()));
        if !referenced {
            base::remove_dir(layout, game_id, &base_id);
            removed += 1;
        }
    }
    removed
}

fn resolve_rebuild_target(
    staging: &std::path::Path,
    instance: &StoredInstance,
    file: &content::FileRefDto,
) -> LauncherResult<PathBuf> {
    let prefix = content::content_root_relative(instance, &file.root_id).ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::ContentBroken, "内容包引用了未声明的目标根")
            .detail(format!("rootId={}", file.root_id))
    })?;
    let prefix = prefix.trim().trim_matches('/');
    let relative = if prefix.is_empty() || prefix == "." {
        file.path.clone()
    } else {
        format!("{prefix}/{}", file.path)
    };
    let relative = paths::normalize_relative(&relative)?;
    paths::resolve_relative(staging, &relative)
}

fn carry_overlay_saves(
    layout: &LauncherLayout,
    instance: &StoredInstance,
    staging: &std::path::Path,
) -> LauncherResult<usize> {
    let old_overlay = layout.overlay_dir(&instance.id)?;
    if !old_overlay.is_dir() {
        return Ok(0);
    }
    let mut copied = 0usize;
    for spec in &instance.save_roots {
        let Some(relative) = store::root_spec_relative_path(spec) else {
            continue;
        };
        if relative.trim().is_empty() || relative.trim() == "." {
            continue;
        }
        let source = paths::resolve_relative(&old_overlay, relative)?;
        let target = paths::resolve_relative(staging, relative)?;
        if source.is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| io_failure("创建存档迁移目录", parent, &err))?;
            }
            // staging 里同名文件可能是基座硬链接，必须先 unlink 再写，绝不能原地覆盖。
            crate::platform::fs::remove_path_force(&target)
                .map_err(|err| io_failure("替换存档迁移目标", &target, &err))?;
            std::fs::copy(&source, &target)
                .map_err(|err| io_failure("迁移存档文件", &target, &err))?;
            copied += 1;
            continue;
        }
        if !source.is_dir() {
            continue;
        }
        std::fs::create_dir_all(&target)
            .map_err(|err| io_failure("创建存档迁移目录", &target, &err))?;
        // 并行目录遍历；目录创建与拷贝走 bulk_pool。
        let tree = crate::core::walk::walk_tree_strict(&source, &|_, _| false).map_err(
            |(path, err)| {
                LauncherErrorDto::new(ErrorCode::Internal, "遍历存档目录失败")
                    .detail(format!("{}：{err}", path.display()))
            },
        )?;
        let dirs: Vec<PathBuf> = tree.dirs.iter().map(|rel| target.join(rel)).collect();
        crate::core::parallel::bulk_pool().install(|| -> LauncherResult<()> {
            use rayon::prelude::*;
            dirs.par_iter().try_for_each(|dir| {
                std::fs::create_dir_all(dir)
                    .map_err(|err| io_failure("创建存档迁移子目录", dir, &err))
            })
        })?;
        let files: Vec<(PathBuf, PathBuf)> = tree
            .files
            .into_iter()
            .map(|file| {
                let dest = target.join(&file.relative);
                (file.absolute, dest)
            })
            .collect();
        let batch = std::sync::atomic::AtomicU64::new(0);
        crate::core::parallel::bulk_pool().install(|| -> LauncherResult<()> {
            use rayon::prelude::*;
            files.par_iter().try_for_each(|(from, dest)| {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|err| io_failure("创建存档迁移子目录", parent, &err))?;
                }
                // dest 可能是基座硬链接：原地 std::fs::copy 会写穿基座，必须先 unlink。
                crate::platform::fs::remove_path_force(dest)
                    .map_err(|err| io_failure("替换存档迁移文件", dest, &err))?;
                std::fs::copy(from, dest).map_err(|err| io_failure("迁移存档文件", dest, &err))?;
                batch.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            })
        })?;
        copied += batch.load(std::sync::atomic::Ordering::Relaxed) as usize;
    }
    Ok(copied)
}

fn reapply_packs(
    layout: &LauncherLayout,
    instance: &StoredInstance,
    staging: &std::path::Path,
) -> LauncherResult<usize> {
    let mut written = 0usize;
    let mut merge_refs: BTreeSet<String> = BTreeSet::new();
    for pack in content::installed_packs_for_rebuild(layout, &instance.id)? {
        let payload = layout.pack_payload_dir(&instance.id, &pack.pack_id)?;
        for file in &pack.files {
            if file.merge {
                merge_refs.insert(format!("{}/{}", file.root_id, file.path));
                continue;
            }
            let source =
                paths::resolve_relative(&payload, &format!("{}/{}", file.root_id, file.path))?;
            if !source.is_file() {
                return Err(LauncherErrorDto::new(
                    ErrorCode::ContentBroken,
                    "内容包载荷缺失，无法重建实例",
                )
                .detail(format!(
                    "pack={} source={}",
                    pack.pack_id,
                    source.display()
                )));
            }
            let target = resolve_rebuild_target(
                staging,
                instance,
                &content::FileRefDto {
                    root_id: file.root_id.clone(),
                    path: file.path.clone(),
                },
            )?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| io_failure("创建重放目录", parent, &err))?;
            }
            if target.exists() {
                // 先断开基座硬链接，再写包内文件。
                std::fs::remove_file(&target)
                    .map_err(|err| io_failure("断开重放目标硬链接", &target, &err))?;
            }
            std::fs::copy(&source, &target)
                .map_err(|err| io_failure("重放内容包文件", &target, &err))?;
            written += 1;
        }
    }

    // CSV 合并目标不能逐个包复制（后一个包会覆盖前一个包的行）；按基线重算一次。
    for key in merge_refs {
        let Some((root_id, path)) = key.split_once('/') else {
            continue;
        };
        let file = content::FileRefDto {
            root_id: root_id.to_string(),
            path: path.to_string(),
        };
        let target = resolve_rebuild_target(staging, instance, &file)?;
        if target.exists() {
            std::fs::remove_file(&target)
                .map_err(|err| io_failure("断开合并目标", &target, &err))?;
        }
        let bytes = content::compose_csv_for_path(layout, &instance.id, root_id, path)?;
        if bytes.is_empty() {
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| io_failure("创建合并目录", parent, &err))?;
        }
        store::atomic_write(&target, &bytes)?;
        written += 1;
    }
    Ok(written)
}

fn cleanup_overlay_old(layout: &LauncherLayout, instance_id: &str) {
    let Ok(root) = layout.instance_root(instance_id) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(".overlay.old-") {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
pub fn switch_base(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    target_base_id: &str,
) -> LauncherResult<StoredInstance> {
    switch_base_with_progress(host, instance_id, target_base_id, None)
}

pub fn switch_base_with_progress(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    target_base_id: &str,
    progress: Option<&(dyn Fn(u64, u64) + Sync)>,
) -> LauncherResult<StoredInstance> {
    let layout = host.layout.clone();
    let _mutate = content::instance_mutation_flight(&layout, instance_id)?;
    let _lease = crate::engine::lease::shared(&layout);
    let mut instance = store::load_instance(&layout, instance_id)?;
    if instance.state != "ready" {
        return Err(LauncherErrorDto::new(
            ErrorCode::InstanceNotReady,
            "实例还没准备好，不能切换版本",
        )
        .detail(format!("state={}", instance.state)));
    }
    if instance.isolation != "overlay" {
        return Err(LauncherErrorDto::new(
            ErrorCode::PlatformUnsupported,
            "只有隔离实例支持切换版本",
        )
        .detail(format!("isolation={}", instance.isolation)));
    }
    if instance.base_id.as_deref() == Some(target_base_id) {
        return Ok(instance);
    }
    content::ensure_stopped(host, instance_id)?;
    let base = store::load_base(&layout, &instance.game_id, target_base_id)?;
    let base_files = layout.base_files_dir(&base.game_id, &base.id)?;
    if !base_files.is_dir() {
        return Err(
            LauncherErrorDto::new(ErrorCode::InstanceNotReady, "目标版本的基座文件缺失")
                .detail(base_files.display().to_string()),
        );
    }

    let mut txn = transaction::Transaction::begin(
        host,
        &instance,
        "base-switch",
        &format!("切换到 {}", base.version),
    )?
    .ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::PlatformUnsupported, "当前实例不支持版本切换")
            .detail(format!("isolation={}", instance.isolation))
    })?;

    let result = (|| -> LauncherResult<()> {
        let report = overlay::build_staging(&layout, instance_id, &base_files, progress)?;
        // exe 必须在提交前确认存在于新 overlay；不存在就整次回滚，不留下“看起来能启动”的实例。
        let staging_root = layout.overlay_staging_dir(instance_id)?;
        let exe = paths::resolve_relative(&staging_root, &instance.executable.relative_path)?;
        if !exe.is_file() {
            return Err(LauncherErrorDto::new(
                ErrorCode::ExecutableInvalid,
                "目标版本中没有游戏程序",
            )
            .detail(format!(
                "base={} exe={}",
                base.id, instance.executable.relative_path
            )));
        }
        reapply_packs(&layout, &instance, &staging_root)?;
        carry_overlay_saves(&layout, &instance, &staging_root)?;
        overlay::commit_staging(&layout, instance_id)?;

        let root = layout.overlay_dir(instance_id)?;
        let target = process::resolve_executable(&instance, &root)?;
        let digest = trust::sha256_file(&target)?;
        instance.base_id = Some(base.id.clone());
        instance.overlay_mode = if report.copied > report.detached {
            "copy".to_string()
        } else {
            "hardlink".to_string()
        };
        instance.executable.sha256 = Some(digest.sha256.clone());
        instance.executable_trust = Some(trust::make_auto_trust(&digest, &super::iso_now()));
        instance.updated_at = super::iso_now();
        host.with_manifest(|layout| {
            store::save_instance(layout, &instance)?;
            let mut registry = store::load_registry(layout)?;
            registry.upsert(instance.registry_entry());
            store::save_registry(layout, &mut registry)?;
            Ok(())
        })?;
        Ok(())
    })();

    if let Err(err) = result {
        overlay::discard_staging(&layout, instance_id);
        let problems = txn.rollback(&layout);
        cleanup_overlay_old(&layout, instance_id);
        let err = if problems.is_empty() {
            err
        } else {
            let detail = err.detail.clone().unwrap_or_default();
            err.detail(format!(
                "{} · 回滚未完全成功：{}",
                detail,
                problems.join("；")
            ))
        };
        return Err(err);
    }

    txn.commit(&layout)?;
    prune_bases(&layout, &instance.game_id, 3);
    host.emit_instance_change("updated", instance_id);
    Ok(instance)
}

pub fn restore_last(host: &Arc<LauncherHost>, instance_id: &str) -> LauncherResult<StoredInstance> {
    content::ensure_stopped(host, instance_id)?;
    let instance = transaction::restore_last(&host.layout, instance_id)?;
    host.emit_instance_change("updated", instance_id);
    Ok(instance)
}

/// 收口一个 `incomplete` 实例（上次创建/复制被打断，没有线程能替它收尾）。
///
/// 两种情形分开处理，因为代价差得很远：
/// - overlay 已经在且游戏程序在：只把状态改回 `ready`。文件是全的，重建没有意义。
/// - overlay 缺：从基座重新物化，再把已启用的内容包按 loadOrder 重放回去。
///   这条会丢掉玩家手工塞进 overlay 的文件，所以界面上必须先问一句。
pub fn repair_incomplete(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    progress: Option<&(dyn Fn(u64, u64) + Sync)>,
) -> LauncherResult<StoredInstance> {
    let layout = host.layout.clone();
    let mut instance = store::load_instance(&layout, instance_id)?;
    if instance.state != "incomplete" {
        return Err(LauncherErrorDto::new(
            ErrorCode::InstanceNotReady,
            "这个实例没有待修复的准备过程",
        )
        .detail(format!("state={}", instance.state)));
    }
    if instance.isolation != "overlay" {
        return Err(LauncherErrorDto::new(
            ErrorCode::PlatformUnsupported,
            "只有隔离实例支持重新准备",
        )
        .detail(format!("isolation={}", instance.isolation)));
    }
    content::ensure_stopped(host, instance_id)?;
    // 半截的 staging 一定不会有用了：repair 要么不用它，要么重建。
    overlay::discard_staging(&layout, instance_id);

    let overlay_root = layout.overlay_dir(instance_id)?;
    // 外部运行时（EraElectron）的 exe 不在游戏根里，relativePath 为空；不能拿它去
    // 游戏根解析或补 Emuera，否则 EraUma 的未完成实例永远修不好。
    let external_exe =
        instance.runtime.is_some() && instance.executable.relative_path.trim().is_empty();
    let exe_present = external_exe || process::resolve_executable(&instance, &overlay_root).is_ok();
    let needs_rebuild = !overlay_root.is_dir() || (!external_exe && !exe_present);

    if needs_rebuild {
        let base_id = instance.base_id.clone().ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::InstanceNotReady, "实例没有可用的基座")
                .detail(format!("instance={instance_id}"))
        })?;
        let base = store::load_base(&layout, &instance.game_id, &base_id)?;
        let base_files = layout.base_files_dir(&base.game_id, &base.id)?;
        if !base_files.is_dir() {
            return Err(LauncherErrorDto::new(
                ErrorCode::InstanceNotReady,
                "基座文件缺失，无法重新准备",
            )
            .detail(base_files.display().to_string()));
        }
        if overlay_root.exists() {
            // 残缺的 overlay 挪走而不是原地改：失败时还能放回来。用唯一名字，
            // 避免上一次失败留下的 .broken 让 rename 静默失败。
            let broken = layout
                .instance_root(instance_id)?
                .join(format!("overlay.broken-{}", super::session_stamp()));
            let _ = std::fs::rename(&overlay_root, &broken);
        }
        let report = overlay::build_staging(&layout, instance_id, &base_files, progress)?;
        let staging_root = layout.overlay_staging_dir(instance_id)?;
        // 基座里没有记录里那条启动程序（旧版装成了作者自带壳、或文件被删）：
        // 用内置引擎补位。写域是 staging，只读基座一个字都不动。外部运行时的游戏根
        // 本来就没有 exe，跳过，避免把 Emuera 注进 EraUma 的游戏目录。
        if !external_exe {
            let mut exe =
                paths::resolve_relative(&staging_root, &instance.executable.relative_path)?;
            if !exe.is_file() {
                instance.executable.relative_path =
                    crate::engine::runtime_pack::inject_silent(&layout, &staging_root)?;
                instance.executable.args.clear();
                exe = paths::resolve_relative(&staging_root, &instance.executable.relative_path)?;
            }
            if !exe.is_file() {
                overlay::discard_staging(&layout, instance_id);
                return Err(LauncherErrorDto::new(
                    ErrorCode::ExecutableInvalid,
                    "基座里没有这个游戏程序",
                )
                .detail(format!(
                    "base={} exe={}",
                    base.id, instance.executable.relative_path
                )));
            }
        }
        reapply_packs(&layout, &instance, &staging_root)?;
        overlay::commit_staging(&layout, instance_id)?;
        instance.overlay_mode = if report.copied > report.detached {
            "copy".to_string()
        } else {
            "hardlink".to_string()
        };
    }

    if !external_exe {
        let root = layout.overlay_dir(instance_id)?;
        let target = process::resolve_executable(&instance, &root)?;
        let digest = trust::sha256_file(&target)?;
        instance.executable.sha256 = Some(digest.sha256.clone());
        instance.executable_trust = Some(trust::make_auto_trust(&digest, &super::iso_now()));
    }
    instance.state = "ready".to_string();
    instance.updated_at = super::iso_now();
    host.with_manifest(|layout| {
        store::save_instance(layout, &instance)?;
        let mut registry = store::load_registry(layout)?;
        registry.upsert(instance.registry_entry());
        store::save_registry(layout, &mut registry)?;
        Ok(())
    })?;
    host.emit_instance_change("updated", instance_id);
    Ok(instance)
}

/// 修复 ready 的 overlay 实例里被篡改/损坏的清单文件。
///
/// 与 `repair_incomplete` 的区别：实例已就绪、overlay 完整，只做**定向恢复**——按基座
/// 清单找出 overlay 中缺失/尺寸/哈希不符的条目，先 unlink overlay 入口（断硬链，基座
/// 不动），再从基座硬链接/复制回来。绝不删除 overlay 内清单外文件（存档、日志、编译
/// 产物、Mod、分离配置），也绝不写只读基座。基座自身损坏时 fail-closed：不写基座，
/// 给一条确定指引。修完必须重验，仍有漂移就报错，不静默报 ok。
pub fn repair_overlay_drift(
    host: &Arc<LauncherHost>,
    instance_id: &str,
) -> LauncherResult<StoredInstance> {
    let layout = host.layout.clone();
    let mut instance = store::load_instance(&layout, instance_id)?;
    if instance.state != "ready" {
        return Err(
            LauncherErrorDto::new(ErrorCode::InstanceNotReady, "这个实例当前不能修复文件")
                .detail(format!("state={}", instance.state)),
        );
    }
    if instance.isolation != "overlay" {
        return Err(
            LauncherErrorDto::new(ErrorCode::PlatformUnsupported, "只有隔离实例支持修复")
                .detail(format!("isolation={}", instance.isolation)),
        );
    }
    content::ensure_stopped(host, instance_id)?;

    let base_id = instance.base_id.clone().ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::InstanceNotReady, "实例没有可用的基座")
            .detail(format!("instance={instance_id}"))
    })?;
    let base = store::load_base(&layout, &instance.game_id, &base_id)?;
    let base_files = layout.base_files_dir(&base.game_id, &base.id)?;
    let manifest_path = layout.base_manifest_file(&base.game_id, &base.id)?;
    let manifest_bytes = std::fs::read(&manifest_path).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::InstanceNotReady, "基座清单缺失")
            .detail(format!("{}：{err}", manifest_path.display()))
    })?;
    let manifest = Manifest::decode(&manifest_bytes).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::InstanceNotReady, "基座清单不可读").detail(err.to_string())
    })?;

    // 基座只读且是恢复来源：它自己坏了就不能修，fail-closed，绝不写基座。
    let base_findings = manifest
        .verify(&base_files)
        .map_err(|err| internal("校验基座失败").detail(err.to_string()))?;
    if !base_findings.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::InstanceNotReady,
            "基座文件已损坏，无法自动修复。请重新导入游戏或重建实例。",
        )
        .detail(format!("base findings={}", base_findings.len())));
    }

    let external_exe =
        instance.runtime.is_some() && instance.executable.relative_path.trim().is_empty();
    let overlay_root = layout.overlay_dir(instance_id)?;
    if !overlay_root.is_dir() {
        // overlay 被整目录删除 / 替换成文件：从已验证的基座重建，并重放已装内容包。
        if overlay_root.exists() {
            crate::platform::fs::remove_path_force(&overlay_root)
                .map_err(|err| io_failure("清理损坏的实例运行目录", &overlay_root, &err))?;
        }
        overlay::discard_staging(&layout, instance_id);
        let outcome = (|| -> LauncherResult<()> {
            let report = overlay::build_staging(&layout, instance_id, &base_files, None)?;
            let staging_root = layout.overlay_staging_dir(instance_id)?;
            if !external_exe {
                let usable =
                    paths::resolve_relative(&staging_root, &instance.executable.relative_path)
                        .ok()
                        .filter(|path| {
                            path.is_file()
                                && !crate::engine::runtime_pack::exe_needs_bundled_engine(path)
                        })
                        .is_some();
                if !usable {
                    instance.executable.relative_path =
                        crate::engine::runtime_pack::inject_silent(&layout, &staging_root)?;
                    instance.executable.args.clear();
                }
            }
            reapply_packs(&layout, &instance, &staging_root)?;
            overlay::commit_staging(&layout, instance_id)?;
            instance.overlay_mode = if report.copied > report.detached {
                "copy".to_string()
            } else {
                "hardlink".to_string()
            };
            Ok(())
        })();
        if let Err(err) = outcome {
            overlay::discard_staging(&layout, instance_id);
            return Err(err);
        }
    } else {
        // 只取清单内漂移条目；overlay 的存档/日志/Mod 等额外文件不参与恢复。
        let drift = manifest
            .verify_expected(&overlay_root)
            .map_err(|err| internal("校验实例运行目录失败").detail(err.to_string()))?;
        if drift.is_empty() {
            // 没有漂移：不做任何写盘，也不谎报已修。
            return Ok(instance);
        }

        for finding in &drift {
            let rel = std::path::Path::new(&finding.path);
            let source = base_files.join(rel);
            let target = overlay_root.join(rel);
            if !source.is_file() {
                return Err(LauncherErrorDto::new(
                    ErrorCode::InstanceNotReady,
                    "基座缺少恢复所需文件，无法修复",
                )
                .detail(format!("{}", source.display())));
            }
            // 先断目录项（含只读 / 被占成目录的目标），再硬链接或原子复制：
            // 绝不原地写硬链接改坏共享基座，也绝不留半截文件。
            crate::platform::fs::replace_file_from(&source, &target)
                .map_err(|err| io_failure("恢复实例文件", &target, &err))?;
        }

        // 修复后必须重验：仍有漂移就报错，绝不静默报 ok。
        let remaining = manifest
            .verify_expected(&overlay_root)
            .map_err(|err| internal("修复后校验失败").detail(err.to_string()))?;
        if !remaining.is_empty() {
            return Err(LauncherErrorDto::new(
                ErrorCode::InstanceNotReady,
                "部分文件修复后仍不一致，请重新导入游戏或重建实例。",
            )
            .detail(format!("remaining={}", remaining.len())));
        }
    }

    // 启动程序可能在重建 / 漂移修复里被恢复：重算信任，与 repair_incomplete 一致。
    if !external_exe {
        let root = layout.overlay_dir(instance_id)?;
        if let Ok(exe) = process::resolve_executable(&instance, &root) {
            if exe.is_file() {
                let digest = trust::sha256_file(&exe)?;
                instance.executable.sha256 = Some(digest.sha256.clone());
                instance.executable_trust =
                    Some(trust::make_auto_trust(&digest, &super::iso_now()));
            }
        }
    }
    instance.updated_at = super::iso_now();
    host.with_manifest(|layout| {
        store::save_instance(layout, &instance)?;
        let mut registry = store::load_registry(layout)?;
        registry.upsert(instance.registry_entry());
        store::save_registry(layout, &mut registry)?;
        Ok(())
    })?;
    host.emit_instance_change("updated", instance_id);
    Ok(instance)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::TestDir;

    fn base_fixture(layout: &LauncherLayout, game_id: &str, id: &str, marker: &str) {
        let files = layout.base_files_dir(game_id, id).unwrap();
        std::fs::create_dir_all(files.join("ERB")).unwrap();
        std::fs::write(files.join("ERB").join("main.ERB"), marker).unwrap();
        std::fs::write(files.join("game.exe"), b"fake exe").unwrap();
        std::fs::write(files.join("emuera.config"), b"config").unwrap();
        let base = store::BaseInstall::imported(
            id,
            game_id,
            format!("games/{game_id}/{id}/files"),
            "2026-01-01T00:00:00Z",
        );
        store::save_base(layout, &base).unwrap();
    }

    #[test]
    fn base_switch_rebuilds_overlay_and_keeps_saves() {
        // 风险：切基座时把 overlay 换成新基座却弄丢存档 / 旧基座。
        let app = TestDir::new("p4-base-switch");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let mut registry = store::load_registry(&layout).unwrap();
        base_fixture(&layout, "eratw", "base_old", "old");
        base_fixture(&layout, "eratw", "base_new", "new");
        let instance = StoredInstance {
            schema_version: store::INSTANCE_SCHEMA_VERSION,
            id: "inst-1".to_string(),
            name: "test".to_string(),
            adapter_id: "eratw".to_string(),
            game_id: "eratw".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            source_root: None,
            isolation: "overlay".to_string(),
            state: "ready".to_string(),
            base_id: Some("base_old".to_string()),
            overlay_mode: "hardlink".to_string(),
            save_policy: "overlay".to_string(),
            executable: store::StoredExecutable {
                relative_path: "game.exe".to_string(),
                ..Default::default()
            },
            runtime: None,
            content: Default::default(),
            locale: None,
            encoding: None,
            save_roots: vec![serde_json::json!({"id":"saves","relativePath":"sav"})],
            content_roots: vec![],
            executable_trust: None,
            launch_count: 0,
            last_launched_at: None,
            last_exit: None,
            notes: None,
            tags: None,
        };
        layout.ensure_instance_dirs(&instance.id).unwrap();
        store::save_instance(&layout, &instance).unwrap();
        registry.upsert(instance.registry_entry());
        store::save_registry(&layout, &mut registry).unwrap();
        let old_files = layout.base_files_dir("eratw", "base_old").unwrap();
        overlay::materialize(&layout, &instance.id, &old_files).unwrap();
        std::fs::create_dir_all(layout.overlay_dir(&instance.id).unwrap().join("sav")).unwrap();
        std::fs::write(
            layout
                .overlay_dir(&instance.id)
                .unwrap()
                .join("sav")
                .join("save.dat"),
            b"player-save",
        )
        .unwrap();

        let host = crate::engine::LauncherHost::new(
            app.path(),
            Arc::new(|_, _| {}),
            crate::games::registry(),
            crate::platform::job::containment(),
        );
        switch_base(&host, &instance.id, "base_new").unwrap();
        let overlay = layout.overlay_dir(&instance.id).unwrap();
        assert_eq!(
            std::fs::read(overlay.join("ERB").join("main.ERB")).unwrap(),
            b"new"
        );
        assert_eq!(
            std::fs::read(overlay.join("sav").join("save.dat")).unwrap(),
            b"player-save",
            "存档不能参与基座切换"
        );
        assert_eq!(
            store::load_instance(&layout, &instance.id)
                .unwrap()
                .base_id
                .as_deref(),
            Some("base_new")
        );
    }

    #[test]
    fn failed_base_switch_rolls_back_and_keeps_saves() {
        // 风险：目标基座缺 exe 时已经换了 overlay，留下一个启动不了的实例。
        let app = TestDir::new("p4-base-switch-fail");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let mut registry = store::load_registry(&layout).unwrap();
        base_fixture(&layout, "eratw", "base_old", "old");
        let bad = layout.base_files_dir("eratw", "base_bad").unwrap();
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("ERB.ERB"), b"no exe").unwrap();
        store::save_base(
            &layout,
            &store::BaseInstall::imported(
                "base_bad",
                "eratw",
                "games/eratw/base_bad/files",
                "2026-01-02T00:00:00Z",
            ),
        )
        .unwrap();
        let instance = StoredInstance {
            schema_version: store::INSTANCE_SCHEMA_VERSION,
            id: "inst-1".to_string(),
            name: "test".to_string(),
            adapter_id: "eratw".to_string(),
            game_id: "eratw".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            source_root: None,
            isolation: "overlay".to_string(),
            state: "ready".to_string(),
            base_id: Some("base_old".to_string()),
            overlay_mode: "hardlink".to_string(),
            save_policy: "overlay".to_string(),
            executable: store::StoredExecutable {
                relative_path: "game.exe".to_string(),
                ..Default::default()
            },
            runtime: None,
            content: Default::default(),
            locale: None,
            encoding: None,
            save_roots: vec![serde_json::json!({"id":"saves","relativePath":"sav"})],
            content_roots: vec![],
            executable_trust: None,
            launch_count: 0,
            last_launched_at: None,
            last_exit: None,
            notes: None,
            tags: None,
        };
        layout.ensure_instance_dirs(&instance.id).unwrap();
        store::save_instance(&layout, &instance).unwrap();
        registry.upsert(instance.registry_entry());
        store::save_registry(&layout, &mut registry).unwrap();
        let old_files = layout.base_files_dir("eratw", "base_old").unwrap();
        overlay::materialize(&layout, &instance.id, &old_files).unwrap();
        let overlay = layout.overlay_dir(&instance.id).unwrap();
        std::fs::create_dir_all(overlay.join("sav")).unwrap();
        std::fs::write(overlay.join("sav").join("save.dat"), b"keep").unwrap();

        let host = crate::engine::LauncherHost::new(
            app.path(),
            Arc::new(|_, _| {}),
            crate::games::registry(),
            crate::platform::job::containment(),
        );
        assert!(switch_base(&host, &instance.id, "base_bad").is_err());
        assert_eq!(
            std::fs::read(overlay.join("ERB").join("main.ERB")).unwrap(),
            b"old"
        );
        assert_eq!(
            std::fs::read(overlay.join("sav").join("save.dat")).unwrap(),
            b"keep"
        );
        assert_eq!(
            store::load_instance(&layout, &instance.id)
                .unwrap()
                .base_id
                .as_deref(),
            Some("base_old")
        );
    }

    fn build_base_with_manifest(layout: &LauncherLayout, game_id: &str, id: &str, marker: &str) {
        base_fixture(layout, game_id, id, marker);
        let files = layout.base_files_dir(game_id, id).unwrap();
        let manifest = Manifest::build(&files).unwrap();
        let path = layout.base_manifest_file(game_id, id).unwrap();
        std::fs::write(&path, manifest.encode().unwrap()).unwrap();
    }

    fn ready_overlay_instance(layout: &LauncherLayout, id: &str, base_id: &str) -> StoredInstance {
        let instance = StoredInstance {
            schema_version: store::INSTANCE_SCHEMA_VERSION,
            id: id.to_string(),
            name: "test".to_string(),
            adapter_id: "eratw".to_string(),
            game_id: "eratw".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            source_root: None,
            isolation: "overlay".to_string(),
            state: "ready".to_string(),
            base_id: Some(base_id.to_string()),
            overlay_mode: "hardlink".to_string(),
            save_policy: "overlay".to_string(),
            executable: store::StoredExecutable {
                relative_path: "game.exe".to_string(),
                ..Default::default()
            },
            runtime: None,
            content: Default::default(),
            locale: None,
            encoding: None,
            save_roots: vec![serde_json::json!({"id":"saves","relativePath":"sav"})],
            content_roots: vec![],
            executable_trust: None,
            launch_count: 0,
            last_launched_at: None,
            last_exit: None,
            notes: None,
            tags: None,
        };
        layout.ensure_instance_dirs(id).unwrap();
        store::save_instance(layout, &instance).unwrap();
        let mut registry = store::load_registry(layout).unwrap();
        registry.upsert(instance.registry_entry());
        store::save_registry(layout, &mut registry).unwrap();
        instance
    }

    fn test_host(app: &std::path::Path) -> Arc<crate::engine::LauncherHost> {
        crate::engine::LauncherHost::new(
            app,
            Arc::new(|_, _| {}),
            crate::games::registry(),
            crate::platform::job::containment(),
        )
    }

    #[test]
    fn ready_overlay_drift_repairs_only_overlay_and_keeps_extras() {
        // 风险：ready 实例被篡改后 repair 被通用文案拒掉或静默成功；或修复写穿只读基座、删掉玩家存档。
        let app = TestDir::new("w52-drift-repair");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        build_base_with_manifest(&layout, "eratw", "base_old", "old");
        let instance = ready_overlay_instance(&layout, "inst-1", "base_old");
        let base_files = layout.base_files_dir("eratw", "base_old").unwrap();
        overlay::materialize(&layout, &instance.id, &base_files).unwrap();

        let overlay = layout.overlay_dir(&instance.id).unwrap();
        let target = overlay.join("ERB").join("main.ERB");
        std::fs::remove_file(&target).unwrap();
        std::fs::write(&target, b"tampered-longer-bytes").unwrap();
        std::fs::create_dir_all(overlay.join("sav")).unwrap();
        std::fs::write(overlay.join("sav").join("save.dat"), b"player-save").unwrap();
        let base_before = std::fs::read(base_files.join("ERB").join("main.ERB")).unwrap();

        let repaired = repair_overlay_drift(&test_host(app.path()), "inst-1").unwrap();
        assert_eq!(repaired.state, "ready");

        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"old",
            "overlay 漂移文件应恢复为基座内容"
        );
        assert_eq!(
            std::fs::read(base_files.join("ERB").join("main.ERB")).unwrap(),
            base_before,
            "修复不得写只读基座"
        );
        assert_eq!(
            std::fs::read(overlay.join("sav").join("save.dat")).unwrap(),
            b"player-save",
            "清单外存档不得被修复删除"
        );
        let manifest = Manifest::decode(
            &std::fs::read(layout.base_manifest_file("eratw", "base_old").unwrap()).unwrap(),
        )
        .unwrap();
        assert!(manifest.verify_expected(&overlay).unwrap().is_empty());
    }

    // 风险：玩家误删整个 overlay 目录后，启动前自动修复只报错或留下只有引擎的空壳；
    // 修复必须从只读基座重建完整文件树，且不动基座。
    #[test]
    fn missing_overlay_is_rebuilt_from_base() {
        let app = TestDir::new("overlay-missing-rebuild");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        build_base_with_manifest(&layout, "eratw", "base_old", "old");
        let instance = ready_overlay_instance(&layout, "inst-1", "base_old");
        let base_files = layout.base_files_dir("eratw", "base_old").unwrap();
        overlay::materialize(&layout, &instance.id, &base_files).unwrap();
        let overlay = layout.overlay_dir(&instance.id).unwrap();
        std::fs::remove_dir_all(&overlay).unwrap();

        let repaired = repair_overlay_drift(&test_host(app.path()), "inst-1").unwrap();
        assert_eq!(repaired.state, "ready");
        assert!(overlay.is_dir(), "overlay 必须被重建");
        assert_eq!(
            std::fs::read(overlay.join("ERB").join("main.ERB")).unwrap(),
            b"old"
        );
        assert_eq!(
            std::fs::read(base_files.join("ERB").join("main.ERB")).unwrap(),
            b"old",
            "重建不得写基座"
        );
    }

    #[test]
    fn ready_overlay_drift_fails_closed_when_base_corrupt() {
        // 风险：基座自身损坏时修复仍报 ok 或反向写基座；必须 fail-closed 且不碰 overlay。
        let app = TestDir::new("w52-drift-base-bad");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        build_base_with_manifest(&layout, "eratw", "base_old", "old");
        let instance = ready_overlay_instance(&layout, "inst-1", "base_old");
        let base_files = layout.base_files_dir("eratw", "base_old").unwrap();
        overlay::materialize(&layout, &instance.id, &base_files).unwrap();
        let overlay = layout.overlay_dir(&instance.id).unwrap();

        std::fs::remove_file(base_files.join("game.exe")).unwrap();

        assert!(repair_overlay_drift(&test_host(app.path()), "inst-1").is_err());
        assert!(
            overlay.join("game.exe").is_file(),
            "基座损坏时不得动 overlay"
        );
    }

    // 风险：staging 中存档文件若是新基座硬链接，迁移旧存档原地 copy 会写穿新 BaseInstall。
    #[test]
    fn switch_base_carry_saves_never_writes_through_base_hardlink() {
        let app = TestDir::new("switch-carry-hardlink");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        base_fixture(&layout, "eratw", "base_old", "old");
        base_fixture(&layout, "eratw", "base_new", "new");
        for (id, body) in [("base_old", "seed-old"), ("base_new", "seed-new")] {
            let dir = layout.base_files_dir("eratw", id).unwrap().join("sav");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("seed.dat"), body.as_bytes()).unwrap();
        }
        let instance = StoredInstance {
            schema_version: store::INSTANCE_SCHEMA_VERSION,
            id: "inst-carry-hl".to_string(),
            name: "test".to_string(),
            adapter_id: "eratw".to_string(),
            game_id: "eratw".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            source_root: None,
            isolation: "overlay".to_string(),
            state: "ready".to_string(),
            base_id: Some("base_old".to_string()),
            overlay_mode: "hardlink".to_string(),
            save_policy: "overlay".to_string(),
            executable: store::StoredExecutable {
                relative_path: "game.exe".to_string(),
                ..Default::default()
            },
            runtime: None,
            content: Default::default(),
            locale: None,
            encoding: None,
            save_roots: vec![serde_json::json!({"id":"saves","relativePath":"sav"})],
            content_roots: vec![],
            executable_trust: None,
            launch_count: 0,
            last_launched_at: None,
            last_exit: None,
            notes: None,
            tags: None,
        };
        layout.ensure_instance_dirs(&instance.id).unwrap();
        store::save_instance(&layout, &instance).unwrap();
        let mut registry = store::load_registry(&layout).unwrap();
        registry.upsert(instance.registry_entry());
        store::save_registry(&layout, &mut registry).unwrap();

        let old_files = layout.base_files_dir("eratw", "base_old").unwrap();
        overlay::materialize(&layout, &instance.id, &old_files).unwrap();
        let overlay_seed = layout.overlay_dir(&instance.id).unwrap().join("sav/seed.dat");
        std::fs::remove_file(&overlay_seed).unwrap();
        std::fs::write(&overlay_seed, b"player-save").unwrap();

        let host = test_host(app.path());
        switch_base(&host, &instance.id, "base_new").unwrap();

        let new_base_seed = layout.base_files_dir("eratw", "base_new").unwrap().join("sav/seed.dat");
        assert_eq!(std::fs::read(new_base_seed).unwrap(), b"seed-new", "新基座绝不能被写穿");
        assert_eq!(std::fs::read(overlay_seed).unwrap(), b"player-save", "玩家存档必须保留");
    }
}
