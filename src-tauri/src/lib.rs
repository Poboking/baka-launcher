mod bootstrap;
mod core;
mod engine;
mod games;
mod host;
mod perf;
mod platform;

// 构建期资源包工具（src/bin/pack-assets.rs）共用 engine::assets 的校验/哈希纯函数。
// 只再导出打包器需要的公开项；install_package/load_trusted_keys 带 crate 内类型
// （TrustedKey），不对外暴露，也不涉及 IPC 命令注册。
pub use engine::assets::{
    blake3_of, compute_tree_hash, forbidden_extension, validate_manifest, AssetFileEntry,
    AssetManifest, ENTRY_FILE, MANIFEST_FILE, MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_UNPACKED_BYTES,
    SCHEMA_VERSION, SIGNATURE_FILE,
};
pub use engine::paths;
// 目录快照生成器（src/bin/catalog-snapshot.rs）复用同一套抓取/校验/构建逻辑。
pub use engine::catalog::{
    build_snapshot, scrape_upstream, BuiltSnapshot, CatalogPageDto, CatalogPointer,
    MAX_CATALOG_BYTES, SNAPSHOT_SCHEMA_VERSION,
};

use std::sync::atomic::{AtomicBool, Ordering};

/// 诊断日志：写失败就算了，**绝不 panic**。
///
/// 不用 `eprintln!`：GUI 子系统在没有继承到 stderr 时（资源管理器双击启动，
/// `STD_ERROR_HANDLE` 为空）写入返回 ERROR_INVALID_HANDLE，`eprintln!` 直接 panic ——
/// 一行日志能把进程和任务栏按钮一起送走，现象是「点了最小化，应用没了」。
#[macro_export]
macro_rules! blog {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

/// 关窗放行标记：前端确认过「游戏还在跑，仍然关闭」之后才置位。
static CLOSE_ALLOWED: AtomicBool = AtomicBool::new(false);

pub(crate) fn close_allowed() -> &'static AtomicBool {
    &CLOSE_ALLOWED
}

pub(crate) fn allow_close() {
    CLOSE_ALLOWED.store(true, Ordering::SeqCst);
}

/// rustls 0.23 的 provider 只能装一次；重复调用返回 Err，忽略即可。
#[allow(deprecated)] // 与 `engine::install::client` 同源，稳定替代尚未发布。
fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// 纯组装入口：setup 在 `bootstrap`，命令面在 `host`，这里只把它们接起来。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 启动分段零点：BAKA_PERF 开启时在此打印 anchor；关闭时仅一次原子读。
    crate::perf::mark("rust_entry");
    // 单实例判定必须早于一切 Tauri 装配：第二进程只通知首实例激活后立即退出，
    // 不建窗口、不解析数据根、不跑 setup，因此不会写台账、不会起进程监控与任务队列。
    let activation = match crate::platform::single_instance::acquire() {
        crate::platform::single_instance::Decision::Secondary => return,
        crate::platform::single_instance::Decision::Primary(channel) => channel,
    };
    crate::perf::mark("single_instance_done");
    // reqwest 用的是 `rustls-no-provider`：进程里没人先装 provider 时，第一次建 client
    // 会 panic（真机冷启动 90s 后台查更新就撞上过）。这里装一次，比在每个调用点都记着
    // 装一遍可靠——漏一处就是一个只在特定启动顺序下才炸的崩溃。
    install_crypto_provider();
    crate::perf::mark("crypto_provider_done");
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        // 自更新检查/下载/验签/安装全部在本进程的 engine::update 内完成（唯一信任根是
        // update::keyring）；安装器拉起与进程重启交给 process 插件。
        .plugin(tauri_plugin_process::init())
        // 前端资源热更协议：数据根签名包优先，异常时窗口回退内嵌 dist（见 bootstrap）。
        .register_uri_scheme_protocol("baka", host::assets::handle_protocol)
        .setup(move |app| {
            spawn_activation_listener(app, activation);
            bootstrap::setup(app)
        })
        .invoke_handler(tauri::generate_handler![
            host::commands::launcher_platform_caps,
            host::commands::launcher_game_probe,
            host::commands::launcher_game_define,
            host::commands::launcher_runtime_list,
            host::commands::launcher_runtime_download,
            host::commands::launcher_runtime_probe,
            host::commands::launcher_runtime_install,
            host::commands::launcher_runtime_remove,
            host::commands::launcher_runtime_keys,
            host::commands::launcher_runtime_add_key,
            host::commands::launcher_runtime_pack_state,
            host::commands::launcher_runtime_pack_refresh,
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
            host::commands::launcher_workshop_update_check,
            host::commands::launcher_workshop_update_state,
            host::commands::launcher_pick_source_root,
            host::commands::launcher_catalog_touhou,
            host::commands::launcher_catalog_install,
            host::commands::launcher_source_status,
            host::commands::launcher_source_connect,
            host::commands::launcher_source_helpers_state,
            host::commands::launcher_source_helpers_download,
            host::commands::launcher_source_helpers_cancel,
            host::commands::launcher_source_helper_requirements,
            host::commands::launcher_changelog_sources,
            host::commands::launcher_changelog_entry,
            host::commands::launcher_instance_check_update,
            host::commands::launcher_instance_set_origin,
            host::commands::launcher_instance_check_all,
            host::commands::launcher_task_retry,
            host::commands::launcher_pick_write_root,
            host::commands::launcher_window_ready,
            host::commands::launcher_window_background,
            host::commands::launcher_genie_arm,
            host::commands::launcher_genie_minimize,
            host::commands::launcher_genie_abandon,
            host::commands::launcher_window_state,
            host::commands::launcher_window_action,
            host::commands::launcher_snapshot,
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
            host::commands::launcher_instance_display,
            host::commands::launcher_instance_display_fix,
            host::commands::launcher_instance_window_set,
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
            host::commands::launcher_open_external,
            host::commands::launcher_koujou_list,
            host::commands::launcher_koujou_install,
            host::commands::launcher_koujou_manual,
            host::commands::launcher_koujou_open_manual,
            host::commands::launcher_koujou_feedback_load,
            host::commands::launcher_koujou_feedback_set_tags,
            host::commands::launcher_koujou_feedback_add_custom_tag,
            host::commands::launcher_koujou_feedback_delete_custom_tag,
            host::commands::launcher_koujou_feedback_submit_review,
            host::commands::launcher_koujou_feedback_edit_review,
            host::commands::launcher_koujou_feedback_delete_review,
            host::commands::launcher_koujou_feedback_report_review,
                        host::commands::launcher_task_list,
            host::commands::launcher_task_cancel,
            host::commands::launcher_task_clear_finished,
            host::commands::launcher_task_dismiss,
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
            host::commands::launcher_storage_state,
            host::commands::launcher_storage_meta,
            host::commands::launcher_storage_clean,
            host::commands::launcher_storage_migrate,
            host::commands::launcher_update_check,
            host::commands::launcher_update_state,
            host::commands::launcher_update_download,
            host::commands::launcher_update_cancel,
            host::commands::launcher_update_skip,
            host::commands::launcher_update_install,
            host::commands::launcher_update_rollback,
            host::commands::launcher_assets_state,
            host::commands::launcher_assets_apply,
            host::commands::launcher_assets_rollback,
            host::commands::launcher_repo_stars,
        ])
        .build(tauri::generate_context!())
        .expect("Baka Launcher 启动失败")
        .run(|_, event| {
            if let tauri::RunEvent::Exit = event {
                // 退出前对活跃的常驻网盘助手发起优雅关闭（关 stdin：助手取消在途请求如登录窗、
                // 冲清理队列、checkpoint 数据库、释放 CEF）；不依赖业务槽锁，拿不到退路由 Job 兜底。
                crate::engine::source::yunx::shutdown_warm_on_exit();
            }
        });
}

/// 首实例收到第二进程的激活事件后，把主窗口还原并提到前台。
///
/// 监听线程在 setup 内、主窗口创建前后都可能挂：回调里窗口还不存在或尚未显示
/// （首帧握手前 `visible:false`）时直接跳过——窗口随后会自己 show，提前 show
/// 只会闪一个空窗。
fn spawn_activation_listener(
    app: &tauri::App,
    channel: crate::platform::single_instance::ActivationChannel,
) {
    let handle = app.handle().clone();
    channel.wait_for_activation(move || {
        use tauri::Manager;
        let Some(window) = handle.get_webview_window("main") else {
            return;
        };
        if !window.is_visible().unwrap_or(false) {
            return;
        }
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        // Windows 前台锁可能让 set_focus 静默失败：platform 层用 AttachThreadInput 兜底。
        #[cfg(windows)]
        if let Ok(hwnd) = window.hwnd() {
            crate::platform::window::bring_to_foreground(hwnd.0 as isize);
        }
    });
}
