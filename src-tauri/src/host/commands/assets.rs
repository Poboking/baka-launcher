//! 前端资源热更的命令面。
//!
//! 命令实体必须落在 `host::commands::*` 里：`generate_handler!` 会为每个命令生成
//! 同名的隐藏项（`__cmd__*`），`pub use` 转发不过去。协议处理器留在
//! [`crate::host::assets`]，这里只做 Tauri → engine 的搬运。

use std::sync::Arc;

use tauri::State;

use crate::core::error::{internal, LauncherResult};
use crate::engine::assets::{self, AssetsState, InstallReport};
use crate::engine::assets_autoupdate;
use crate::engine::LauncherHost;

#[tauri::command]
pub async fn launcher_assets_state(
    state: State<'_, Arc<LauncherHost>>,
) -> LauncherResult<AssetsState> {
    let host = state.inner().clone();
    let root = host.layout.root().to_path_buf();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let mut dto = assets::state(&root);
        // 台账只读、fail-safe；启动快照来自本进程 setup 时的 resolve_active。
        dto.pending_version = assets_autoupdate::pending_version(
            &root,
            dto.current_version.as_deref(),
            host.boot_assets_version(),
        );
        Ok(dto)
    })
    .await
    .map_err(|e| internal("读取前端资源状态失败").detail(e.to_string()))?;
    result
}

#[tauri::command]
pub async fn launcher_assets_apply(
    state: State<'_, Arc<LauncherHost>>,
    package_path: String,
) -> LauncherResult<InstallReport> {
    let root = state.inner().layout.root().to_path_buf();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let keys = assets::load_trusted_keys(&root)?;
        assets::install_package(&root, std::path::Path::new(&package_path), &keys)
    })
    .await
    .map_err(|e| internal("安装前端资源失败").detail(e.to_string()))?;
    result
}

#[tauri::command]
pub async fn launcher_assets_rollback(
    state: State<'_, Arc<LauncherHost>>,
) -> LauncherResult<AssetsState> {
    let root = state.inner().layout.root().to_path_buf();
    let result = tauri::async_runtime::spawn_blocking(move || assets::rollback(&root))
        .await
        .map_err(|e| internal("回滚前端资源失败").detail(e.to_string()))?;
    result
}