mod archive_guard;
mod core;
mod era;
mod launcher;
mod shell;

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

            let host =
                launcher::LauncherHost::new(&app_dir, launcher::app_emitter(app.handle().clone()));
            host.layout
                .ensure_root()
                .map_err(|err| format!("初始化启动器目录失败：{}", err.message))?;
            if let Err(err) = host.recover_interrupted() {
                eprintln!("[setup] 收口未完成实例失败：{}", err.message);
            }
            if !app.manage(host) {
                eprintln!("[setup] 启动器宿主重复登记");
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            era::baka_era_probe,
            launcher::commands::launcher_pick_source_root,
            launcher::commands::launcher_catalog_touhou,
            launcher::commands::launcher_catalog_install,
            launcher::commands::launcher_pick_write_root,
            launcher::commands::launcher_instance_list,
            launcher::commands::launcher_instance_get,
            launcher::commands::launcher_instance_verify,
            launcher::commands::launcher_instance_verify_deep,
            launcher::commands::launcher_instance_create,
            launcher::commands::launcher_instance_update,
            launcher::commands::launcher_instance_remove,
            launcher::commands::launcher_instance_duplicate,
            launcher::commands::launcher_instance_open_folder,
            launcher::commands::launcher_base_list,
            launcher::commands::launcher_base_switch,
            launcher::commands::launcher_restore_points,
            launcher::commands::launcher_restore_last,
            launcher::commands::launcher_start,
            launcher::commands::launcher_stop,
            launcher::commands::launcher_process_status,
            launcher::commands::launcher_process_list,
            launcher::commands::launcher_log_tail,
            launcher::commands::launcher_log_sessions,
            launcher::commands::launcher_log_read,
            launcher::commands::launcher_log_export,
            launcher::commands::launcher_task_list,
            launcher::commands::launcher_task_cancel,
            launcher::commands::launcher_pick_archive,
            launcher::commands::launcher_content_list,
            launcher::commands::launcher_content_plan,
            launcher::commands::launcher_content_apply,
            launcher::commands::launcher_content_uninstall,
            launcher::commands::launcher_content_set_enabled,
            launcher::commands::launcher_content_set_order,
            launcher::commands::launcher_content_diagnose,
            launcher::commands::launcher_save_list,
            launcher::commands::launcher_save_backups,
            launcher::commands::launcher_save_backup,
            launcher::commands::launcher_save_restore,
            launcher::commands::launcher_save_delete_backup,
            launcher::commands::launcher_save_import,
            launcher::commands::launcher_save_apply_import,
            launcher::commands::launcher_save_export,
        ])
        .run(tauri::generate_context!())
        .expect("Baka Launcher 启动失败");
}
