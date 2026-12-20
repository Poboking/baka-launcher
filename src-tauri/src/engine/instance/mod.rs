//! 实例域：登记骨架、应用服务与对外投影。
//!
//! - `register_*` / `finish_*`：把 adapter 编译好的 `request + profile` 落成 `preparing` 实例；
//! - `service`：建、改、删、复制、校验这些业务流程（宿主只做参数搬运）；
//! - `view`：给界面看的 DTO 投影，不含 Tauri 依赖。
//!
//! 真正的基座导入 / overlay 物化由 `tasks` 后台执行，本模块不搬大文件。

mod service;
mod view;

#[cfg(test)]
pub use service::duplicate_instance;
pub(crate) use service::prune_trash;
#[cfg(test)]
pub use service::remove_instance;
pub use service::{
    create_instance, duplicate_instance_task, remove_instance_with_progress, update_instance,
    verify_instance, verify_instance_deep,
};
pub use view::{
    effective_game_id, instance_dto, instance_summary_dto, instance_supports_koujou, CreationDto,
    InstanceDto, InstancePatch, InstanceSummaryDto, VerifyDto,
};

use std::path::PathBuf;
use std::sync::Arc;

use super::request::{CreateInstanceRequest, LaunchProfileDto};
use super::store::{self, StoredExecutable, StoredInstance};
use super::{base, iso_now, new_instance_id, paths, process, LauncherHost};
use crate::core::error::LauncherResult;

/// 新建 overlay 实例：先落 `preparing` 清单并返回后台任务所需的三元组。
///
/// 建实例不复制文件；失败/取消的清理在 `tasks::run_overlay`。
pub(crate) fn register_overlay_instance(
    host: &Arc<LauncherHost>,
    request: CreateInstanceRequest,
    profile: LaunchProfileDto,
    source: PathBuf,
    name: String,
) -> LauncherResult<(StoredInstance, String, Vec<PathBuf>)> {
    let layout = host.layout.clone();
    let skip = profile
        .save_roots
        .iter()
        .filter_map(store::root_spec_relative_path)
        .filter_map(|rel| paths::resolve_relative(&source, rel).ok())
        .collect::<Vec<_>>();
    let base_id = base::new_base_id();
    let id = new_instance_id();
    let timestamp = iso_now();
    let instance = StoredInstance {
        schema_version: store::INSTANCE_SCHEMA_VERSION,
        id: id.clone(),
        name,
        adapter_id: request.adapter_id.clone(),
        game_id: request.game_id.clone(),
        created_at: timestamp.clone(),
        updated_at: timestamp,
        source_root: Some(source.to_string_lossy().to_string()),
        isolation: "overlay".to_string(),
        state: "preparing".to_string(),
        base_id: Some(base_id.clone()),
        overlay_mode: "hardlink".to_string(),
        save_policy: "overlay".to_string(),
        executable: StoredExecutable {
            relative_path: profile.executable.relative_path.clone(),
            args: profile.executable.args.clone(),
            env: profile.executable.env.clone(),
            window_mode: profile.executable.window_mode.clone(),
            sha256: None,
        },
        runtime: request.runtime_id.clone().map(store::RuntimeRef::from_id),
        content: Default::default(),
        locale: profile.locale.clone().or_else(|| request.locale.clone()),
        encoding: profile
            .encoding
            .clone()
            .or_else(|| request.encoding.clone()),
        save_roots: profile.save_roots.clone(),
        content_roots: profile.content_roots.clone(),
        executable_trust: None,
        launch_count: 0,
        last_launched_at: None,
        last_exit: None,
        notes: request.notes.clone(),
        tags: None,
    };

    // 先在只读源根上确认 exe 路径合法；真正登记信任要等 overlay 物化后再算。
    // 外部运行时（EraElectron）没有游戏根 exe，路径由运行时驱动负责。
    let external_exe =
        instance.runtime.is_some() && instance.executable.relative_path.trim().is_empty();
    if !external_exe {
        process::resolve_executable(&instance, &source)?;
    }

    let result = (|| -> LauncherResult<()> {
        layout.ensure_instance_dirs(&id)?;
        store::save_instance(&layout, &instance)?;
        let mut registry = store::load_registry(&layout)?;
        registry.upsert(instance.registry_entry());
        store::save_registry(&layout, &mut registry)?;
        Ok(())
    })();
    if let Err(err) = result {
        if let Ok(root) = layout.instance_root(&id) {
            if paths::path_has_prefix(&layout.instances_dir(), &root) {
                let _ = std::fs::remove_dir_all(root);
            }
        }
        base::remove_dir(&layout, &instance.game_id, &base_id);
        if let Ok(mut registry) = store::load_registry(&layout) {
            if registry.remove(&id) {
                let _ = store::save_registry(&layout, &mut registry);
            }
        }
        return Err(err);
    }
    host.emit_instance_change("created", &id);
    Ok((instance, base_id, skip))
}

/* ------------------------------- 复制实例 ------------------------------- */

/// 复制一份 overlay 实例要用的两个根：只读基座文件、源实例自己的 overlay。
pub(crate) struct DuplicateSpec {
    pub base_files: PathBuf,
    pub source_overlay: PathBuf,
    /// 源实例的 `content/`：内容锁与归属表在 overlay 之外，得单独带走。
    pub source_id: String,
}

/// 复制实例的登记：落一份 `preparing` 清单 + 建目录骨架。
///
/// 文件搬运**不在**这里做：16k 硬链接加自有文件真要几十秒，放在 IPC 线程上是纯空窗。
pub(crate) fn register_duplicate(
    host: &Arc<LauncherHost>,
    source: &StoredInstance,
    name: String,
) -> LauncherResult<(StoredInstance, DuplicateSpec)> {
    let layout = host.layout.clone();
    let base_id = source.base_id.as_deref().ok_or_else(|| {
        crate::core::error::internal("overlay 实例缺少 baseId").detail(source.id.clone())
    })?;
    let base = store::load_base(&layout, &source.game_id, base_id)?;
    let base_files = layout.base_files_dir(&base.game_id, &base.id)?;
    let source_overlay = layout.overlay_dir(&source.id)?;

    let id = new_instance_id();
    let timestamp = iso_now();
    let mut instance = source.clone();
    instance.id = id.clone();
    instance.name = name;
    instance.created_at = timestamp.clone();
    instance.updated_at = timestamp;
    instance.state = "preparing".to_string();
    // 哈希与信任都要等文件落地后重算；复制不继承「对某个具体文件的确认」。
    instance.executable.sha256 = None;
    instance.executable_trust = None;
    instance.launch_count = 0;
    instance.last_launched_at = None;
    instance.last_exit = None;

    let result = (|| -> LauncherResult<()> {
        layout.ensure_instance_dirs(&id)?;
        store::save_instance(&layout, &instance)?;
        let mut registry = store::load_registry(&layout)?;
        registry.upsert(instance.registry_entry());
        store::save_registry(&layout, &mut registry)?;
        Ok(())
    })();
    if let Err(err) = result {
        discard_duplicate(&layout, &id);
        return Err(err);
    }
    host.emit_instance_change("created", &id);
    Ok((
        instance,
        DuplicateSpec {
            base_files,
            source_overlay,
            source_id: source.id.clone(),
        },
    ))
}

/// 把登记好的副本铺完整：基座硬链接 → 实例自有文件 → 收尾（哈希/状态/注册表）。
///
/// `phase` 只用来推进度条（文案 key 由任务层定），不参与任何判定。
pub(crate) fn finish_duplicate(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    spec: &DuplicateSpec,
    phase: impl Fn(&str, &str),
    cancelled: impl Fn() -> bool,
) -> LauncherResult<()> {
    let layout = host.layout.clone();
    let cancelled_err = || {
        crate::core::error::LauncherErrorDto::new(
            crate::core::error::ErrorCode::TaskCancelled,
            "已取消",
        )
    };
    if cancelled() {
        return Err(cancelled_err());
    }
    phase("duplicateLinking", "正在铺实例文件");
    let report = super::overlay::materialize(&layout, instance_id, &spec.base_files)?;
    if cancelled() {
        return Err(cancelled_err());
    }
    phase("duplicateCopying", "正在复制实例自有文件");
    let new_overlay = layout.overlay_dir(instance_id)?;
    // 基座里没有的东西才是「这个实例自己的」：Mod 覆盖、工坊包、存档。
    // 副本必须把这些也带走，否则名字叫「副本」、跑起来却是干净实例。
    copy_own_files(&spec.source_overlay, &new_overlay)?;
    // `content/` 是 overlay 的兄弟目录，不在上面那遍扫描里：
    // 漏了它，副本的 `content.lock.json` 会说装了包，而归属表与文件都不在，
    // diagnose 会把每一个包都报成缺失。
    let source_content = layout.content_dir(&spec.source_id)?;
    if source_content.is_dir() {
        copy_own_files(&source_content, &layout.content_dir(instance_id)?)?;
    }

    host.with_manifest(|layout| {
        let mut instance = store::load_instance(layout, instance_id)?;
        if report.copied > report.detached {
            instance.overlay_mode = "copy".to_string();
        }
        let root = instance.game_root(layout)?;
        let target = process::resolve_executable(&instance, &root)?;
        let digest = super::trust::sha256_file(&target)?;
        instance.executable.sha256 = Some(digest.sha256.clone());
        instance.executable_trust = Some(super::trust::make_auto_trust(&digest, &iso_now()));
        instance.state = "ready".to_string();
        instance.updated_at = iso_now();
        store::save_instance(layout, &instance)?;
        let mut registry = store::load_registry(layout)?;
        registry.upsert(instance.registry_entry());
        store::save_registry(layout, &mut registry)?;
        Ok(())
    })?;
    host.emit_instance_change("state", instance_id);
    Ok(())
}

/// 复制失败/取消的收口：删副本目录与索引条目。**不碰基座**——它跟别的实例共用。
pub(crate) fn discard_duplicate(layout: &super::paths::LauncherLayout, instance_id: &str) {
    if let Ok(root) = layout.instance_root(instance_id) {
        if paths::path_has_prefix(&layout.instances_dir(), &root) {
            let _ = std::fs::remove_dir_all(root);
        }
    }
    if let Ok(mut registry) = store::load_registry(layout) {
        if registry.remove(instance_id) {
            let _ = store::save_registry(layout, &mut registry);
        }
    }
}

/// 把源 overlay 里「实例自有」的文件拷进新 overlay。
///
/// 新 overlay 已经用基座硬链接铺好了；同路径同大小同时间的直接跳过，
/// 剩下的（基座没有的、或与基座不同的实例自有版本）逐个**真复制**——
/// 绝不在副本里硬链接别的实例的文件，否则两个实例会共用同一份数据。
pub(crate) fn copy_own_files(from: &std::path::Path, to: &std::path::Path) -> LauncherResult<()> {
    fn walk(
        base: &std::path::Path,
        from: &std::path::Path,
        to: &std::path::Path,
        depth: usize,
    ) -> LauncherResult<()> {
        if depth > 32 {
            return Err(crate::core::error::internal("实例目录层级过深，已停止复制")
                .detail(from.display().to_string()));
        }
        let entries = std::fs::read_dir(from)
            .map_err(|err| crate::core::error::io_failure("读取实例 overlay", from, &err))?;
        for entry in entries {
            let entry = entry
                .map_err(|err| crate::core::error::io_failure("遍历实例 overlay", from, &err))?;
            let meta = entry.metadata().map_err(|err| {
                crate::core::error::io_failure("读取实例文件属性", &entry.path(), &err)
            })?;
            let source_path = entry.path();
            let relative = source_path
                .strip_prefix(base)
                .map_err(|_| {
                    crate::core::error::internal("overlay 路径无法相对化")
                        .detail(source_path.display().to_string())
                })?
                .to_path_buf();
            let target = to.join(&relative);
            if meta.is_dir() {
                std::fs::create_dir_all(&target)
                    .map_err(|err| crate::core::error::io_failure("创建副本目录", &target, &err))?;
                walk(base, &source_path, to, depth + 1)?;
                continue;
            }
            if !meta.is_file() {
                // 符号链接 / junction 一律不跟：那是逃逸面，不是实例自有内容
                continue;
            }
            if let Ok(existing) = std::fs::metadata(&target) {
                let same_size = existing.len() == meta.len();
                let same_mtime = existing
                    .modified()
                    .ok()
                    .zip(meta.modified().ok())
                    .map(|(left, right)| left == right)
                    .unwrap_or(false);
                if same_size && same_mtime {
                    continue;
                }
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| crate::core::error::io_failure("创建副本目录", parent, &err))?;
            }
            // 覆盖前必须先 unlink：新 overlay 已用基座硬链铺好，target 可能就是基座硬链，
            // 直接 fs::copy 会原地写穿共享基座（波及同一 base 的所有实例）。
            if target.exists() || target.is_symlink() {
                std::fs::remove_file(&target).map_err(|err| {
                    crate::core::error::io_failure("断开副本目标硬链接", &target, &err)
                })?;
            }
            std::fs::copy(&source_path, &target).map_err(|err| {
                crate::core::error::io_failure("复制实例自有文件", &source_path, &err)
            })?;
        }
        Ok(())
    }
    if !from.is_dir() {
        return Ok(());
    }
    walk(from, from, to, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：复制实例时新 overlay 已用基座硬链铺好，copy_own_files 若直接 fs::copy
    // 覆盖已存在的硬链目标，会把源实例的自有内容写穿到共享基座（波及同一 base 的所有实例）。
    #[test]
    fn copy_own_files_unlinks_base_hardlink_before_overwrite() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let root = tmp.path();
        let base = root.join("base");
        let source_overlay = root.join("source-overlay");
        let new_overlay = root.join("new-overlay");
        std::fs::create_dir_all(base.join("ERB")).unwrap();
        std::fs::create_dir_all(source_overlay.join("ERB")).unwrap();
        std::fs::create_dir_all(new_overlay.join("ERB")).unwrap();

        // 基座原文件；副本物化后同路径是指向它的硬链。
        let base_file = base.join("ERB/ALTER.ERB");
        std::fs::write(&base_file, b"BASE-ORIGINAL").unwrap();
        let new_target = new_overlay.join("ERB/ALTER.ERB");
        std::fs::hard_link(&base_file, &new_target).unwrap();

        // 源实例里该文件是被内容包替换的独立版本（长度不同，必进复制分支）。
        let source_file = source_overlay.join("ERB/ALTER.ERB");
        std::fs::write(&source_file, b"OWN-PAYLOAD-LONGER-CONTENT").unwrap();

        copy_own_files(&source_overlay, &new_overlay).expect("复制实例自有文件");

        // 副本拿到源实例内容。
        assert_eq!(
            std::fs::read(&new_target).unwrap(),
            b"OWN-PAYLOAD-LONGER-CONTENT"
        );
        // 基座必须原样：覆盖前已 unlink，写入落在新 inode，没有写穿共享基座。
        assert_eq!(std::fs::read(&base_file).unwrap(), b"BASE-ORIGINAL");
    }
}
