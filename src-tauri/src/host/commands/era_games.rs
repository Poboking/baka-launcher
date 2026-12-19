//! Era 网盘游戏目录命令：只读目录（缓存/内置种子/后台刷新）。
//!
//! 目录不绑定实例——47 款游戏跨 emuera / eratw / erauma 等引擎；`force` 仅跳过 TTL 前台刷新。

use super::*;
use crate::engine::era_games::{self, EraGamesCatalogDto};

#[tauri::command]
pub async fn launcher_era_games_list(
    state: HostState<'_>,
    force: Option<bool>,
) -> LauncherResult<EraGamesCatalogDto> {
    let host = state.inner().clone();
    let host_emit = host.clone();
    let emit: crate::engine::EmitFn = std::sync::Arc::new(move |event, payload| {
        host_emit.emit_event(event, payload);
    });
    era_games::load_for_ui(
        &host.layout,
        force.unwrap_or(false),
        Some(emit),
        host.era_games_refresh.clone(),
    )
    .await
}