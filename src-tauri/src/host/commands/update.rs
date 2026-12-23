//! 启动器自更新命令面：检查 / 状态 / 下载 / 取消 / 跳过 / 安装 / 回滚。
//!
//! 命令层只做参数转换与转发，状态机在 `engine::update`；
//! 安装与回滚的 live 实例闸门在引擎侧（`prepare_install` / `prepare_rollback`），
//! 被拦下时返回稳定码 `update.blocked_running`，不会走到退出进程那一步。

use std::sync::Arc;

use tauri::{AppHandle, State};

use crate::core::error::LauncherResult;
use crate::engine::update::{UpdateCheckDto, UpdateStateDto};
use crate::engine::LauncherHost;

type HostState<'a> = State<'a, Arc<LauncherHost>>;

#[tauri::command]
pub async fn launcher_update_check(
    state: HostState<'_>,
    app: AppHandle,
    force: Option<bool>,
) -> LauncherResult<UpdateCheckDto> {
    let host = state.inner().clone();
    let current_version = app.package_info().version.to_string();
    host.update
        .check(force.unwrap_or(false), &current_version)
        .await
}

#[tauri::command]
pub async fn launcher_update_state(state: HostState<'_>) -> LauncherResult<UpdateStateDto> {
    let host = state.inner().clone();
    Ok(host.update.snapshot())
}

#[tauri::command]
pub async fn launcher_update_download(state: HostState<'_>) -> LauncherResult<UpdateStateDto> {
    let host = state.inner().clone();
    host.update.start_download()
}

#[tauri::command]
pub async fn launcher_update_cancel(state: HostState<'_>) -> LauncherResult<UpdateStateDto> {
    let host = state.inner().clone();
    Ok(host.update.cancel())
}

#[tauri::command]
pub async fn launcher_update_skip(
    state: HostState<'_>,
    version: String,
) -> LauncherResult<UpdateStateDto> {
    let host = state.inner().clone();
    host.update.skip(version)
}

#[tauri::command]
pub async fn launcher_update_install(
    state: HostState<'_>,
    app: AppHandle,
) -> LauncherResult<UpdateStateDto> {
    let host = state.inner().clone();
    // 闸门在引擎侧：有游戏实例在跑时这里直接 Err，不会拉起安装器、不会退出。
    let installer = host.update.prepare_install(&host)?;
    crate::platform::process::spawn_installer(&installer)?;
    // 安装器已独立拉起；放行关窗守卫后退出本进程，由 NSIS 完成替换并用 /R 拉起新版本。
    crate::allow_close();
    app.exit(0);
    Ok(host.update.snapshot())
}

#[tauri::command]
pub async fn launcher_update_rollback(
    state: HostState<'_>,
    app: AppHandle,
) -> LauncherResult<UpdateStateDto> {
    let host = state.inner().clone();
    let installer = host.update.prepare_rollback(&host)?;
    crate::platform::process::spawn_installer(&installer)?;
    crate::allow_close();
    app.exit(0);
    Ok(host.update.snapshot())
}
