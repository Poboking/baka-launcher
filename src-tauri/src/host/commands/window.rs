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
) -> LauncherResult<()> {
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
