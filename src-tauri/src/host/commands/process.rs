//! 进程、日志与任务命令。

use super::*;
use crate::engine::process;

/* ------------------------------- 进程 ------------------------------- */

#[tauri::command]
pub async fn launcher_start(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<ProcessStatusDto> {
    let host = state.inner().clone();
    block("launcher_start", move || {
        process::start_blocking(&host, &instance_id)
    })
    .await
}

#[tauri::command]
pub async fn launcher_stop(
    state: HostState<'_>,
    instance_id: String,
    force: Option<bool>,
    timeout_ms: Option<u64>,
) -> LauncherResult<ProcessStatusDto> {
    let host = state.inner().clone();
    block("launcher_stop", move || {
        process::stop_blocking(&host, &instance_id, force.unwrap_or(false), timeout_ms)
    })
    .await
}

#[tauri::command]
pub async fn launcher_process_status(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<ProcessStatusDto> {
    let host = state.inner().clone();
    Ok(process::status(&host, &instance_id))
}

#[tauri::command]
pub async fn launcher_process_list(state: HostState<'_>) -> LauncherResult<Vec<ProcessStatusDto>> {
    let host = state.inner().clone();
    Ok(process::list(&host))
}

/// 玩家已经确认「游戏还在跑也要关」：放行关窗，然后退出整个宿主。
///
/// 退出会把 Job 一起关掉，游戏进程随之结束——这正是确认框说清楚的那件事。
#[tauri::command]
pub fn launcher_app_close(app: tauri::AppHandle) {
    crate::allow_close();
    app.exit(0);
}

/// 前端首帧已经画出来了：这一刻才亮窗口。
///
/// 窗口以 `visible:false` 起步，`lib.rs` 里 1 秒的兜底只是为了「前端挂了也要看得见」；
/// 正常路径走这里，别让玩家对着任务栏白等那一秒。
#[tauri::command]
pub fn launcher_app_show(app: tauri::AppHandle) {
    crate::perf::mark("app_show");
    if let Some(window) = tauri::Manager::get_webview_window(&app, "main") {
        let _ = window.show();
    }
}

/* ------------------------------- 日志 ------------------------------- */

#[tauri::command]
pub async fn launcher_log_tail(
    state: HostState<'_>,
    instance_id: String,
    query: Option<LogQuery>,
) -> LauncherResult<LogPageDto> {
    let host = state.inner().clone();
    block("launcher_log_tail", move || {
        logs::tail(&host.layout, &instance_id, &query.unwrap_or_default())
    })
    .await
}

#[tauri::command]
pub async fn launcher_log_sessions(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<Vec<LogSessionDto>> {
    let host = state.inner().clone();
    block("launcher_log_sessions", move || {
        logs::sessions(&host.layout, &instance_id)
    })
    .await
}

#[tauri::command]
pub async fn launcher_log_read(
    state: HostState<'_>,
    session_id: String,
    query: Option<LogQuery>,
) -> LauncherResult<LogPageDto> {
    let host = state.inner().clone();
    block("launcher_log_read", move || {
        logs::read(&host.layout, &session_id, &query.unwrap_or_default())
    })
    .await
}

/// `launcher_log_game`：游戏自己写在游戏目录里的那份日志（eratw 的 `emuera.log`）。
#[tauri::command]
pub async fn launcher_log_game(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<Option<logs::GameLogDto>> {
    let host = state.inner().clone();
    block("launcher_log_game", move || {
        logs::game_log(&host, &instance_id)
    })
    .await
}

/// `launcher_log_export`：原生保存对话框 + **同一命令内写盘**（唯一"写到域外"的通道）。
#[tauri::command]
pub async fn launcher_log_export(
    state: HostState<'_>,
    instance_id: String,
    session_id: Option<String>,
    include_diagnostics: Option<bool>,
) -> LauncherResult<Option<String>> {
    let host = state.inner().clone();
    let (suggested, bytes) = block("launcher_log_export 打包", move || {
        let layout = host.layout.clone();
        let instance = store::load_instance(&layout, &instance_id)?;
        logs::export_bytes(
            &layout,
            &instance,
            session_id.as_deref(),
            include_diagnostics.unwrap_or(false),
        )
    })
    .await?;

    let Some(picked) = rfd::AsyncFileDialog::new()
        .set_title("导出启动器日志")
        .set_file_name(&suggested)
        .add_filter("日志文件", &["log", "txt"])
        .save_file()
        .await
    else {
        return Ok(None);
    };
    let path = picked.path().to_path_buf();
    block("launcher_log_export 写入", move || {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| crate::core::error::io_failure("创建导出目录", parent, &e))?;
        }
        std::fs::write(&path, &bytes)
            .map_err(|e| crate::core::error::io_failure("写入导出文件", &path, &e))?;
        Ok(Some(path.to_string_lossy().to_string()))
    })
    .await
}

/* ------------------------------- 任务 ------------------------------- */

#[tauri::command]
pub async fn launcher_task_list(state: HostState<'_>) -> LauncherResult<Vec<TaskDto>> {
    let host = state.inner().clone();
    Ok(tasks::list(&host))
}

#[tauri::command]
pub async fn launcher_task_cancel(state: HostState<'_>, task_id: String) -> LauncherResult<()> {
    let host = state.inner().clone();
    tasks::cancel(&host, &task_id)
}

#[tauri::command]
pub async fn launcher_task_clear_finished(state: HostState<'_>) -> LauncherResult<usize> {
    let host = state.inner().clone();
    Ok(tasks::clear_finished(&host))
}

#[tauri::command]
pub async fn launcher_task_dismiss(state: HostState<'_>, task_id: String) -> LauncherResult<()> {
    let host = state.inner().clone();
    tasks::dismiss(&host, &task_id)
}
