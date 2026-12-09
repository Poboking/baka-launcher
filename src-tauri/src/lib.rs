mod core;
mod engine;
mod games;
mod host;
mod platform;

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{Emitter, Manager};

/// 关窗放行标记：前端确认过「游戏还在跑，仍然关闭」之后才置位。
static CLOSE_ALLOWED: AtomicBool = AtomicBool::new(false);

pub(crate) fn allow_close() {
    CLOSE_ALLOWED.store(true, Ordering::SeqCst);
}

/// 有进程在跑的实例数（`starting` / `stopping` 也算：它们随时会变成 running）。
fn live_instance_count(app: &tauri::AppHandle) -> usize {
    let Some(host) = app.try_state::<std::sync::Arc<engine::LauncherHost>>() else {
        return 0;
    };
    engine::process::list(&host)
        .iter()
        .filter(|status| matches!(status.state.as_str(), "running" | "starting" | "stopping"))
        .count()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let app_dir = app
                .path()
                .app_data_dir()
                .map_err(|err| format!("取应用数据目录失败：{err}"))?;
            std::fs::create_dir_all(&app_dir)?;

            // 组合根只做一件事：把内置运行时驱动登记进引擎注册表。
            games::register_drivers();

            let host =
                engine::LauncherHost::new(&app_dir, host::app_emitter(app.handle().clone()));
            host.layout
                .ensure_root()
                .map_err(|err| format!("初始化启动器目录失败：{}", err.message))?;
            if let Err(err) = host.recover_interrupted() {
                eprintln!("[setup] 收口未完成实例失败：{}", err.message);
            }
            // 已安装的第三方运行时也在这里登记：实例声明 runtimeId 时才找得到驱动。
            engine::runtime::package::register_installed(&host.layout);
            if !app.manage(host) {
                eprintln!("[setup] 启动器宿主重复登记");
            }

            // 窗口 `visible:false`：等前端首帧渲染完再 show，避免"先看见一个空窗口"。
            // 兜底 1 s：前端就算崩在挂载前，窗口也必须出来，不能让玩家对着任务栏发呆。
            attach_geometry_memory(app);
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1000));
                if let Some(window) = handle.get_webview_window("main") {
                    if !window.is_visible().unwrap_or(true) {
                        let _ = window.show();
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            host::commands::launcher_game_probe,
            host::commands::launcher_game_define,
            host::commands::launcher_runtime_list,
            host::commands::launcher_runtime_probe,
            host::commands::launcher_runtime_install,
            host::commands::launcher_runtime_remove,
            host::commands::launcher_runtime_keys,
            host::commands::launcher_runtime_add_key,
            host::commands::launcher_app_close,
            host::commands::launcher_app_show,
            host::commands::launcher_workshop_sources,
            host::commands::launcher_workshop_source_add,
            host::commands::launcher_workshop_source_remove,
            host::commands::launcher_workshop_sync,
            host::commands::launcher_workshop_search,
            host::commands::launcher_workshop_package,
            host::commands::launcher_workshop_install,
            host::commands::launcher_workshop_uninstall,
            host::commands::launcher_workshop_updates,
            host::commands::launcher_workshop_lock,
            host::commands::launcher_pick_source_root,
            host::commands::launcher_catalog_touhou,
            host::commands::launcher_catalog_install,
            host::commands::launcher_pick_write_root,
            host::commands::launcher_window_ready,
            host::commands::launcher_window_background,
            host::commands::launcher_instance_list,
            host::commands::launcher_instance_get,
            host::commands::launcher_instance_verify,
            host::commands::launcher_instance_verify_deep,
            host::commands::launcher_instance_usage,
            host::commands::launcher_instance_create,
            host::commands::launcher_instance_update,
            host::commands::launcher_instance_remove,
            host::commands::launcher_instance_repair,
            host::commands::launcher_instance_duplicate,
            host::commands::launcher_instance_open_folder,
            host::commands::launcher_base_list,
            host::commands::launcher_base_switch,
            host::commands::launcher_restore_points,
            host::commands::launcher_restore_last,
            host::commands::launcher_start,
            host::commands::launcher_stop,
            host::commands::launcher_process_status,
            host::commands::launcher_process_list,
            host::commands::launcher_log_tail,
            host::commands::launcher_log_sessions,
            host::commands::launcher_log_read,
            host::commands::launcher_log_export,
            host::commands::launcher_log_game,
            host::commands::launcher_task_list,
            host::commands::launcher_task_cancel,
            host::commands::launcher_task_clear_finished,
            host::commands::launcher_pick_archive,
            host::commands::launcher_content_list,
            host::commands::launcher_content_plan,
            host::commands::launcher_content_apply,
            host::commands::launcher_content_uninstall,
            host::commands::launcher_content_set_enabled,
            host::commands::launcher_content_set_order,
            host::commands::launcher_content_diagnose,
            host::commands::launcher_save_list,
            host::commands::launcher_save_adopt_source,
            host::commands::launcher_save_backups,
            host::commands::launcher_save_backup,
            host::commands::launcher_save_restore,
            host::commands::launcher_save_delete_backup,
            host::commands::launcher_save_import,
            host::commands::launcher_save_apply_import,
            host::commands::launcher_save_export,
        ])
        .run(tauri::generate_context!())
        .expect("Baka Launcher 启动失败");
}

fn geometry_file(app: &tauri::App) -> std::path::PathBuf {
    let app_dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    app_dir.join("launcher").join("window.json")
}

/// 取回上次关窗时的尺寸与位置，并挂上「关窗就记一笔」的监听。
///
/// 监听必须先挂、再谈恢复：首次运行没有 window.json，早退绝不能顺手把监听也跳过，
/// 否则永远是第一次运行。
fn attach_geometry_memory(app: &tauri::App) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let file = geometry_file(app);

    let watcher = window.clone();
    let watched_file = file.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            if let Some(geometry) = current_geometry(&watcher) {
                platform::window::write(&watched_file, &geometry);
            }
            // 关启动器 = 关 Job = 连带结束游戏进程。玩家没意识到这一点，
            // 关个启动器就把一局游戏（和没存的进度）送走了。有进程在跑就先问一句。
            if !CLOSE_ALLOWED.load(Ordering::SeqCst) {
                let running = live_instance_count(watcher.app_handle());
                if running > 0 {
                    api.prevent_close();
                    let _ = watcher
                        .app_handle()
                        .emit("baka:launcher-close", serde_json::json!({ "count": running }));
                }
            }
        }
    });

    let Some(stored) = platform::window::read(&file) else {
        return;
    };
    // 以当前所有显示器里最大的那块的逻辑尺寸为上限：拔了副屏也不至于开到看不见的地方。
    let (mut max_w, mut max_h) = (0.0_f64, 0.0_f64);
    if let Ok(monitors) = app.available_monitors() {
        for monitor in monitors {
            let size = monitor.size().to_logical::<f64>(monitor.scale_factor());
            max_w = max_w.max(size.width);
            max_h = max_h.max(size.height);
        }
    }
    let Some(geometry) = stored.sane(max_w.max(1.0), max_h.max(1.0)) else {
        return;
    };
    let _ = window.set_size(tauri::LogicalSize::new(geometry.width, geometry.height));
    let on_screen = app
        .available_monitors()
        .map(|monitors| {
            monitors.iter().any(|monitor| {
                let origin = monitor.position().to_logical::<f64>(monitor.scale_factor());
                let size = monitor.size().to_logical::<f64>(monitor.scale_factor());
                geometry.x >= origin.x - 32.0
                    && geometry.y >= origin.y - 32.0
                    && geometry.x + 128.0 <= origin.x + size.width
                    && geometry.y + 64.0 <= origin.y + size.height
            })
        })
        .unwrap_or(false);
    if on_screen {
        let _ = window.set_position(tauri::LogicalPosition::new(geometry.x, geometry.y));
    }
    if geometry.maximized {
        let _ = window.maximize();
    }
}

fn current_geometry(window: &tauri::WebviewWindow) -> Option<platform::window::WindowGeometry> {
    let scale = window.scale_factor().ok()?;
    let size = window.inner_size().ok()?.to_logical::<f64>(scale);
    let position = window.outer_position().ok()?.to_logical::<f64>(scale);
    Some(platform::window::WindowGeometry {
        width: size.width,
        height: size.height,
        x: position.x,
        y: position.y,
        maximized: window.is_maximized().unwrap_or(false),
    })
}
