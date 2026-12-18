//! 口上目录命令：只读目录（缓存/内置种子/后台刷新），不做网盘下载。
//!
//! 命令只认 `instanceId`；`force` 仅跳过 TTL 前台刷新目录，不接受 URL 或落点。

use super::*;
use crate::engine::koujou::{self, KoujouCatalogDto};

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
        Ok(koujou::instance_supports_koujou(
            &layout,
            &instance.game_id,
            &instance.id,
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