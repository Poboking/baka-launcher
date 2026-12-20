//! 口上目录命令：只读目录（缓存/内置种子/后台刷新），不做网盘下载。
//!
//! 命令只认 `instanceId`；`force` 仅跳过 TTL 前台刷新目录，不接受 URL 或落点。

use super::*;
use crate::engine::koujou::{self, KoujouCatalogDto};
use crate::engine::koujou_install;

#[tauri::command]
pub async fn launcher_koujou_list(
    state: HostState<'_>,
    instance_id: String,
    force: Option<bool>,
) -> LauncherResult<KoujouCatalogDto> {
    let host = state.inner().clone();
    let layout = host.layout.clone();
    let id = instance_id.clone();
    let supported = block("launcher_koujou_list", move || {
        let instance = store::load_instance(&layout, &id)?;
        Ok(crate::engine::instance::instance_supports_koujou(
            &layout, &instance,
        ))
    })
    .await?;
    if !supported {
        return Ok(KoujouCatalogDto::unsupported());
    }
    let host_emit = host.clone();
    let emit: crate::engine::EmitFn = std::sync::Arc::new(move |event, payload| {
        host_emit.emit_event(event, payload);
    });
    koujou::load_for_ui(
        &host.layout,
        force.unwrap_or(false),
        Some(emit),
        host.koujou_refresh.clone(),
    )
    .await
}

/// `launcher_koujou_install`：按目录资源 + 所选链接启动下载安装任务。
///
/// 只接受 `instanceId`、目录里的 `resourceId` 与链接序号；URL / 提取码 / 落点都由宿主从目录取，
/// 网盘 Resolve / Materialize、暂存、内容包事务均由宿主完成。
#[tauri::command]
pub async fn launcher_koujou_install(
    state: HostState<'_>,
    instance_id: String,
    resource_id: String,
    link_indices: Vec<usize>,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_koujou_install", move || {
        koujou_install::enqueue_koujou_install(&host, &instance_id, &resource_id, &link_indices)
    })
    .await
}

/// `launcher_koujou_manual`：只下载并把压缩包/解压目录保留到实例手动安装目录，不改游戏文件。
#[tauri::command]
pub async fn launcher_koujou_manual(
    state: HostState<'_>,
    instance_id: String,
    resource_id: String,
    link_indices: Vec<usize>,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_koujou_manual", move || {
        koujou_install::enqueue_koujou_manual(&host, &instance_id, &resource_id, &link_indices)
    })
    .await
}

/// `launcher_koujou_open_manual`：打开该资源对应的手动安装目录（没有则创建）。
#[tauri::command]
pub async fn launcher_koujou_open_manual(
    app: tauri::AppHandle,
    state: HostState<'_>,
    instance_id: String,
    resource_id: String,
) -> LauncherResult<()> {
    let host = state.inner().clone();
    block("launcher_koujou_open_manual", move || {
        let _instance = store::load_instance(&host.layout, &instance_id)?;
        let pack_id = koujou_install::pack_id_for(&resource_id);
        let dir = host.layout.manual_install_dir(&instance_id, &pack_id)?;
        std::fs::create_dir_all(&dir)
            .map_err(|err| crate::core::error::io_failure("创建手动安装目录", &dir, &err))?;
        let shown = dir.display().to_string();
        if let Some(problem) = crate::platform::shell::unc_path_problem(&shown) {
            return Err(internal(problem));
        }
        app.opener()
            .open_path(shown, None::<&str>)
            .map_err(|err| internal("无法打开系统资源管理器").detail(err.to_string()))
    })
    .await
}
