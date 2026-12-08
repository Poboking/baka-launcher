//! 实例登记：把 adapter 编译好的 `request + profile` 落成 `preparing` 实例。
//!
//! 这里只写清单、注册表与实例目录骨架；真正的基座导入/overlay 物化由 `tasks` 后台执行。

use std::path::PathBuf;
use std::sync::Arc;

use super::error::LauncherResult;
use super::request::{CreateInstanceRequest, LaunchProfileDto};
use super::store::{self, StoredExecutable, StoredInstance};
use super::{base, iso_now, new_instance_id, paths, process, LauncherHost};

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
    process::resolve_executable(&instance, &source)?;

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
