//! 自定义协议入口 URL 的平台形态。
//!
//! Tauri 2 注册的自定义协议在各平台 WebView 里的实际源不同：
//! - Windows / Android：`http://<scheme>.localhost/...`（wry 把 `<scheme>://localhost` 映射过去）；
//! - macOS / iOS / Linux：`<scheme>://localhost/...`。
//!
//! 启动窗口要导航到热更入口时用本函数取 URL，宿主层不写平台分支。

/// 热更资源协议的入口页 URL（`index.html`）。
pub fn hot_assets_entry(scheme: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        format!("http://{scheme}.localhost/index.html")
    }
    #[cfg(not(target_os = "windows"))]
    {
        format!("{scheme}://localhost/index.html")
    }
}
