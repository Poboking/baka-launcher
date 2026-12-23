//! 启动器自更新命令面：检查 / 状态 / 下载 / 取消 / 跳过 / 安装 / 回滚。
//!
//! 命令层只做参数转换与转发，状态机在 `engine::update`；
//! 安装与回滚的 live 实例闸门在引擎侧（`prepare_install` / `prepare_rollback`），
//! 被拦下时返回稳定码 `update.blocked_running`，不会走到退出进程那一步。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, State};

use crate::core::error::{internal, LauncherResult};
use crate::engine::update::{UpdateCheckDto, UpdateStateDto};
use crate::engine::LauncherHost;

type HostState<'a> = State<'a, Arc<LauncherHost>>;

/// 安装器只拉起一次：连点 / 安装与回滚并发都会起第二个安装器，两个 NSIS 互相抢 exe。
static INSTALLER_LAUNCHED: AtomicBool = AtomicBool::new(false);

/// 拉起安装器并退出本进程；失败时释放闸门，让玩家能重试。
fn launch_installer(app: &AppHandle, installer: &Path) -> LauncherResult<()> {
    if INSTALLER_LAUNCHED.swap(true, Ordering::SeqCst) {
        return Err(internal("安装器已拉起，正在替换启动器"));
    }
    if let Err(err) = crate::platform::process::spawn_installer(installer) {
        INSTALLER_LAUNCHED.store(false, Ordering::SeqCst);
        return Err(err);
    }
    // 安装器已独立拉起；放行关窗守卫后退出本进程，由 NSIS 完成替换并用 /R 拉起新版本。
    crate::allow_close();
    // 安装器必须等本进程释放 exe 才能替换；`exit` 走事件循环，正常毫秒级退出。
    // 兜底 5s 强退：任何收尾阻塞都会让安装器空等，新实例还会撞上单实例互斥。
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(5));
        eprintln!("[launcher] 更新安装器已拉起，exit(0) 超时，强制退出");
        std::process::exit(0);
    });
    app.exit(0);
    Ok(())
}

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
    if INSTALLER_LAUNCHED.load(Ordering::SeqCst) {
        return Err(internal("安装器已拉起，正在替换启动器"));
    }
    // 闸门在引擎侧：有游戏实例在跑时这里直接 Err，不会拉起安装器、不会退出。
    let installer = host.update.prepare_install(&host)?;
    launch_installer(&app, &installer)?;
    Ok(host.update.snapshot())
}

#[tauri::command]
pub async fn launcher_update_rollback(
    state: HostState<'_>,
    app: AppHandle,
) -> LauncherResult<UpdateStateDto> {
    let host = state.inner().clone();
    if INSTALLER_LAUNCHED.load(Ordering::SeqCst) {
        return Err(internal("安装器已拉起，正在替换启动器"));
    }
    let installer = host.update.prepare_rollback(&host)?;
    launch_installer(&app, &installer)?;
    Ok(host.update.snapshot())
}
