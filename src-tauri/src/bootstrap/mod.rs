//! 组合根：只负责创建、注册、注入。
//!
//! 这里可以知道"有哪些实现"（具体游戏、平台容器、宿主），所以它是唯一允许把
//! `games::registry()` / `platform::job::containment()` 塞进 `LauncherHost` 的地方。
//! 业务流程一律不写在这里——setup 里只做装配与恢复。

use std::sync::atomic::Ordering;

use tauri::{Emitter, Manager};

use crate::engine;
use crate::games;
use crate::host;
use crate::platform;

/// `tauri::Builder::setup` 的全部内容。
pub fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    crate::perf::mark("setup_enter");
    let app_dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("取应用数据目录失败：{err}"))?;
    std::fs::create_dir_all(&app_dir)?;

    // 配置根只放指针与窗口状态；实例/基座按 `storage.json` 落到数据根（默认不在系统盘）。
    let config_root = app_dir.join(engine::paths::LAUNCHER_DIR);
    let resolved = engine::storage::resolve(&config_root)
        .map_err(|err| format!("初始化数据目录失败：{}", err.message))?;
    if resolved.legacy {
        crate::blog!(
            "[setup] 数据目录仍在 AppData（旧布局）：{}",
            resolved.layout.root().display()
        );
    }
    if let Some(recovery) = &resolved.recovery {
        crate::blog!(
            "[setup] 上次数据迁移恢复：kind={} entries={} from={} to={}",
            recovery.kind,
            recovery.entries,
            recovery.from,
            recovery.to
        );
    }
    // WebView2 的 profile/cache 跟着数据根走；窗口配置里 `create:false`，这里手动建。
    let webview_cache = resolved.layout.root().join("webview");

    // 内置运行时驱动先登记：实例声明 runtimeId 时才有驱动可查。
    games::register_drivers();

    let host = engine::LauncherHost::with_layout(
        resolved.layout,
        host::app_emitter(app.handle().clone()),
        games::registry(),
        platform::job::containment(),
    );
    // 当前版本只从包信息取，不写死常量；自更新状态机据此比较与判定回滚。
    let current_version = app.package_info().version.to_string();
    host.update.set_current_version(&current_version);
    host.layout
        .ensure_root()
        .map_err(|err| format!("初始化启动器目录失败：{}", err.message))?;
    if let Err(err) = host.recover_interrupted() {
        crate::blog!("[setup] 收口未完成实例失败：{}", err.message);
    }
    // 已安装的第三方运行时也在这里登记：实例声明 runtimeId 时才找得到驱动。
    engine::runtime::package::register_installed(&host.layout);
    // 前端资源热更：启动期解析生效版本；指针/目录/清单/签名任何异常都回落内嵌 dist。
    let active_assets = engine::assets::resolve_active(&host.layout.root());
    // 登记本次进程实际加载的版本：后台热更成功后，命令面据此判断「待重启生效」。
    host.set_boot_assets_version(active_assets.version.clone());
    if !app.manage(host) {
        crate::blog!("[setup] 启动器宿主重复登记");
    }
    if !app.manage(std::sync::Arc::new(host::genie::GenieState::default())) {
        crate::blog!("[setup] 最小化动画状态重复登记");
    }
    // 宿主装配完成（数据根解析、Host 构建、恢复、运行时登记、热更资源解析、manage）；
    // 下一段就是 WebView2 原生初始化（窗口 build），实测独占墙钟大头。
    crate::perf::mark("bootstrap_done");

    create_main_window(app, &webview_cache, &active_assets)?;

    // 窗口 `visible:false`：等前端握手再 show，避免"先看见一个空窗口"。
    attach_geometry_memory(app);
    spawn_show_fallback(app);
    drop_legacy_webview_cache(app);
    crate::perf::mark("setup_done");
    Ok(())
}

/// 按 `tauri.conf.json` 的窗口配置建主窗口，只覆盖 WebView2 数据目录。
///
/// 窗口先按配置加载内嵌 dist；若启动解析出有效的热更版本，再导航到 `baka://`。
/// 导航失败时内嵌页面已经在跑，只记日志、不阻断启动——白屏是红线。
fn create_main_window(
    app: &mut tauri::App,
    webview_cache: &std::path::Path,
    active_assets: &engine::assets::ActiveAssets,
) -> Result<(), Box<dyn std::error::Error>> {
    let config = app
        .config()
        .app
        .windows
        .first()
        .cloned()
        .ok_or("窗口配置缺失：tauri.conf.json 里没有 main 窗口")?;
    std::fs::create_dir_all(webview_cache)?;
    crate::perf::mark("window_build_start");
    let window = tauri::WebviewWindowBuilder::from_config(app, &config)?
        .data_directory(webview_cache.to_path_buf())
        .build()?;
    // WebView2 控制器/原生窗口初始化完成；这一段在真机上独占 1.5–1.8 s 墙钟。
    crate::perf::mark("window_build_done");

    if active_assets.source == "hot" {
        // 平台入口形态由 platform 统一给出（Windows 为 http://baka.localhost）。
        let entry = platform::assets::hot_assets_entry("baka");
        match tauri::Url::parse(&entry) {
            Ok(url) => {
                if let Err(err) = window.navigate(url) {
                    crate::blog!("[setup] 热更资源导航失败，保留内嵌 dist：{err}");
                }
            }
            Err(err) => crate::blog!("[setup] 热更资源 URL 非法，保留内嵌 dist：{err}"),
        }
    }
    crate::perf::mark("window_navigate_done");
    Ok(())
}

/// 缓存已经改落数据根之后，把旧 `%LOCALAPPDATA%\...\EBWebView` 清掉。
///
/// 只删 WebView2 的缓存目录；窗口状态、存档、实例都不在这里。后台删，不拖首帧。
fn drop_legacy_webview_cache(app: &tauri::App) {
    // 调试壳用 `WEBVIEW2_USER_DATA_FOLDER` 把 profile 指到 `.baka-debug/`；
    // 这时 `app_local_data_dir` 不是当前 profile，别把正在用的目录删了。
    if std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_some() {
        return;
    }
    let Ok(local) = app.path().app_local_data_dir() else {
        return;
    };
    let old = local.join("EBWebView");
    if !old.is_dir() {
        return;
    }
    std::thread::spawn(move || {
        let _ = std::fs::remove_dir_all(old);
    });
}

/// 故障保护：前端崩在挂载前也要把窗口放出来。正常启动不靠它——握手会比它早。
fn spawn_show_fallback(app: &tauri::App) {
    let handle = app.handle().clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(5000));
        if let Some(window) = handle.get_webview_window("main") {
            if !window.is_visible().unwrap_or(true) {
                let _ = window.show();
            }
        }
    });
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
            if let Some(geometry) = current_geometry(&watcher, &watched_file) {
                host::window::write(&watched_file, &geometry);
            }
            // 关启动器 = 关 Job = 连带结束游戏进程。玩家没意识到这一点，
            // 关个启动器就把一局游戏（和没存的进度）送走了。有进程在跑就先问一句。
            if !crate::close_allowed().load(Ordering::SeqCst) {
                let running = live_instance_count(watcher.app_handle());
                if running > 0 {
                    api.prevent_close();
                    let _ = watcher.app_handle().emit(
                        "baka:launcher-close",
                        serde_json::json!({ "count": running }),
                    );
                }
            }
        }
    });

    let Some(stored) = host::window::read(&file) else {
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
        // 几何不可信（另一台机器 / 最大化时记下的整屏尺寸）：回到配置里的默认窗口，
        // 也**不**恢复"最大化"—— 那条记忆和脏尺寸是同一批写出来的，一起丢掉，
        // 下次开就是一个尺寸正常的窗口，而不是"还原了却还顶着满屏"。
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

fn current_geometry(
    window: &tauri::WebviewWindow,
    file: &std::path::Path,
) -> Option<host::window::WindowGeometry> {
    let maximized = window.is_maximized().unwrap_or(false);
    let fullscreen = window.is_fullscreen().unwrap_or(false);
    if maximized || fullscreen {
        // 最大化/全屏时 `inner_size()` 回的是整块屏幕。把它当成"窗口尺寸"存下去，
        // 下次启动就会开成满屏，还原也回不到 1080×720（真机上窗口再也缩不回来）。
        // 所以只翻标志，尺寸沿用上一份。
        let mut base = host::window::read(file)?;
        base.maximized = maximized;
        return Some(base);
    }
    let scale = window.scale_factor().ok()?;
    let size = window.inner_size().ok()?.to_logical::<f64>(scale);
    let position = window.outer_position().ok()?.to_logical::<f64>(scale);
    Some(host::window::WindowGeometry {
        width: size.width,
        height: size.height,
        x: position.x,
        y: position.y,
        maximized,
    })
}
