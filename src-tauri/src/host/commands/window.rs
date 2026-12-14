//! 窗口命令：何时显示、底色是什么。
//!
//! 两条命令都只和 `tauri.conf` 的 `visible:false` 配合，不碰实例状态与驱动；
//! 放在单独模块是为了让 `instance.rs` 只管实例。

use super::*;

/// `launcher_window_ready`：前端首帧画完后的"可以显示了"。
///
/// 窗口在 `tauri.conf` 里是 `visible:false`，前端用这一条命令负责 show：
/// 放在前端是为了等 React 真正提交完首帧；写成一个宿主命令是为了**不把
/// `@tauri-apps/api/window` 拖进主包**（+16 KB raw 就为了调一次 show 不划算）。
#[tauri::command]
pub async fn launcher_window_ready(
    app: tauri::AppHandle,
    background: Option<String>,
    perf: Option<crate::perf::FrontendPerfPayload>,
    state: State<'_, Arc<LauncherHost>>,
) -> LauncherResult<()> {
    // 前端首帧分段随握手一次性附带；BAKA_PERF 关闭时 perf 模块直接忽略，不产生日志。
    if let Some(payload) = perf.as_ref() {
        crate::perf::log_frontend(payload);
    }
    crate::perf::mark("frontend_ready");
    // 首帧已提交、窗口即将显示：后台 Io 通道跑一次前端资源自更新检查。
    // 只更新 current.json 指针（下次启动生效），不阻塞 show、不 reload、不退出。
    crate::engine::assets_autoupdate::spawn_background_check(
        state.inner().layout.root().to_path_buf(),
    );
    use tauri::Manager;
    if let Some(window) = app.get_webview_window("main") {
        // 底色与 show 同一条命令：两次 IPC 之间窗口可能已经被合成，先露出来的就是旧底色。
        if let Some(rgba) = background.as_deref().and_then(parse_hex_rgb) {
            let _ = window.set_background_color(Some(tauri::window::Color(
                rgba[0], rgba[1], rgba[2], rgba[3],
            )));
        }
        return window
            .show()
            .map_err(|err| internal("显示窗口失败").detail(err.to_string()));
    }
    Ok(())
}

/// `launcher_window_background`：把窗口底色换成当前主题的底色。
///
/// WebView 提交首帧以前，屏幕上露出的是宿主窗口的底色；`tauri.conf` 只能写死一个值，
/// 浅色主题冷启动就会先闪一下深色。前端在 show 之前把 `--color-background` 的计算值
/// 递进来，宿主只做解析与设置，**不复制调色板**——颜色仍然只有 `tokens.css` 一份。
///
/// 设置失败不报错：不支持改底色的平台最多退回配置里的颜色，不值得拦住启动。
#[tauri::command]
pub async fn launcher_window_background(
    app: tauri::AppHandle,
    color: String,
) -> LauncherResult<()> {
    use tauri::Manager;
    let Some([red, green, blue, alpha]) = parse_hex_rgb(&color) else {
        return Err(internal("窗口底色格式无效").detail(color));
    };
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.set_background_color(Some(tauri::window::Color(red, green, blue, alpha)));
    }
    Ok(())
}

/// `#rrggbb` → RGBA。只认这一种写法：前端递的是 CSS 变量的计算值，格式由
/// `tokens.css` 定死，宿主不需要第二套颜色语法。
fn parse_hex_rgb(value: &str) -> Option<[u8; 4]> {
    let body = value.strip_prefix('#').filter(|body| body.len() == 6)?;
    let mut rgba = [0_u8, 0, 0, 255];
    for (slot, pair) in rgba.iter_mut().zip(body.as_bytes().chunks(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(rgba)
}

/* --------------------------- 无边框窗口的动作面 --------------------------- */

/// 窗口动作。前端自绘的标题栏按钮与 F11/Esc 快捷键都只发这一条。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    Minimize,
    ToggleMaximize,
    /// 和点系统叉完全同一条路：`close()` 会触发 `CloseRequested`，
    /// 有游戏在跑时照样走"先问一句"，不会因为换了按钮就绕过拦截。
    Close,
    ToggleFullscreen,
    /// 按住标题栏拖动窗口。
    ///
    /// **故意不用 `data-tauri-drag-region`**：那个属性靠宿主注入的 document 级
    /// `mousedown` 监听，命中就进原生拖动循环 —— `mouseup` 再也回不到页面，
    /// 于是标题栏里所有按钮的 `onClick` 全部哑掉（真机上表现为"最小化点了没反应，
    /// 动画也不播"，而且只在窗口最大化时稳定复现）。宁可多一条命令，也不要把
    /// 按钮的命交给宿主的一段注入脚本。
    Drag,
}

/// 窗口当前形态。前端只拿它决定画"最大化"还是"还原"、要不要收起标题栏。
///
/// `minimized` 只给调试回路用（`node tools/debug.mjs state`）：验收"点了最小化
/// 真的最小化了"必须问宿主，页面的 `visibilityState` 在 WebView2 里即使窗口被
/// 吸进任务栏也一直报 `visible`，照它会得出完全相反的结论。
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowStateDto {
    pub maximized: bool,
    pub fullscreen: bool,
    pub minimized: bool,
}

fn main_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    use tauri::Manager;
    app.get_webview_window("main")
}

fn state_of(window: &tauri::WebviewWindow) -> WindowStateDto {
    WindowStateDto {
        maximized: window.is_maximized().unwrap_or(false),
        fullscreen: window.is_fullscreen().unwrap_or(false),
        minimized: window.is_minimized().unwrap_or(false),
    }
}

/// `launcher_window_state`：按一次当前形态。
///
/// 前端在首帧、窗口尺寸变化（去抖后）、以及每次动作之后各按一次；不做事件推送——
/// 拖动边角会连发几十条 `Resized`，为几个布尔值铺一条事件通道不值得。
#[tauri::command]
pub async fn launcher_window_state(app: tauri::AppHandle) -> LauncherResult<WindowStateDto> {
    Ok(main_window(&app)
        .map(|window| state_of(&window))
        .unwrap_or_default())
}

/// `launcher_window_action`：最小化 / 最大化-还原 / 关窗 / 全屏-退出全屏。
///
/// 返回值是**目标形态**而不是回读：Win32 的 `ShowWindow`/`set_fullscreen` 生效是异步的，
/// 立刻回读常常拿到旧值，按钮图标就会闪一下再翻回来。真正的事实仍由随后的
/// 尺寸变化事件校正。
#[tauri::command]
pub async fn launcher_window_action(
    app: tauri::AppHandle,
    action: WindowAction,
) -> LauncherResult<WindowStateDto> {
    let Some(window) = main_window(&app) else {
        return Ok(WindowStateDto::default());
    };
    let mut state = state_of(&window);
    let result = match action {
        // 最小化：动画在前端调这条命令**之前**播（覆盖层在主窗口页面里，
        // 见 `host::genie` 顶部注释）。命令层只负责最后那一下系统最小化 ——
        // 这样键盘快捷键、系统手势直接触发时也有一条确定的行为，不会半路卡住。
        WindowAction::Minimize => window.minimize(),
        WindowAction::ToggleMaximize => {
            state.maximized = !state.maximized;
            if state.maximized {
                window.maximize()
            } else {
                window.unmaximize()
            }
        }
        WindowAction::Close => window.close(),
        WindowAction::ToggleFullscreen => {
            state.fullscreen = !state.fullscreen;
            window.set_fullscreen(state.fullscreen)
        }
        WindowAction::Drag => window.start_dragging(),
    };
    result.map_err(|err| internal("窗口操作失败").detail(format!("{action:?}：{err}")))?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::parse_hex_rgb;

    /// 风险：畸形输入被当成颜色接受，窗口底色变成任意值（或解析时 panic）。
    #[test]
    fn hex_color_accepts_only_six_digit_rgb() {
        assert_eq!(parse_hex_rgb("#0e1015"), Some([14, 16, 21, 255]));
        assert_eq!(parse_hex_rgb("#FFFFFF"), Some([255, 255, 255, 255]));

        for bad in [
            "",
            "#",
            "#0e101",
            "#0e1015ff",
            "0e1015",
            "#gggggg",
            "#0e101g",
        ] {
            assert_eq!(parse_hex_rgb(bad), None, "{bad:?} 不该被接受");
        }
    }
}
