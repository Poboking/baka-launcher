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
        let mut dto = assets::state_for_version(&root, assets::native_version());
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
) -> LauncherResult<Option<InstallReport>> {
    // 本地资源包只能由原生对话框选入：选文件与安装在同一命令内完成，
    // 前端拿不到任意路径入口（AGENTS §1.5）。玩家取消选择时返回 None。
    let Some(picked) = rfd::AsyncFileDialog::new()
        .set_title("选择本地资源包")
        .add_filter("ZIP 压缩包", &["zip"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };
    let package_path = picked.path().to_path_buf();
    let root = state.inner().layout.root().to_path_buf();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let keys = assets::load_trusted_keys(&root)?;
        assets::install_package_for_native_line(
            &root,
            &package_path,
            &keys,
            assets::native_version(),
        )
    })
    .await
    .map_err(|e| internal("安装前端资源失败").detail(e.to_string()))?;
    Ok(Some(result?))
}

#[tauri::command]
pub async fn launcher_assets_rollback(
    state: State<'_, Arc<LauncherHost>>,
) -> LauncherResult<AssetsState> {
    let root = state.inner().layout.root().to_path_buf();
    let result = tauri::async_runtime::spawn_blocking(move || {
        assets::rollback(&root)?;
        Ok(assets::state_for_version(&root, assets::native_version()))
    })
    .await
    .map_err(|e| internal("回滚前端资源失败").detail(e.to_string()))?;
    result
}
