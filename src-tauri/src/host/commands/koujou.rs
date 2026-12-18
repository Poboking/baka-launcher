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
        Ok(koujou::instance_supports_koujou(&instance.game_id))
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
