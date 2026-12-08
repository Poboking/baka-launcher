mod core;
mod engine;
mod games;
mod host;
mod platform;

use tauri::Manager;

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
            host::commands::launcher_instance_list,
            host::commands::launcher_instance_get,
            host::commands::launcher_instance_verify,
            host::commands::launcher_instance_verify_deep,
            host::commands::launcher_instance_create,
            host::commands::launcher_instance_update,
            host::commands::launcher_instance_remove,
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
