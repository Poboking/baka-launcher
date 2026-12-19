//! 外部链接：把目录里的帖子 / 来源地址交给系统默认浏览器。
//!
//! 前端 WebView 不允许直接 `window.open`，`opener` 插件的能力白名单也不适合逐个列举
//! 社区帖子域名；这里只在宿主侧校验 scheme，非 http/https 一律拒绝。

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

fn valid_external_url(raw: &str) -> Option<&str> {
    let url = raw.trim();
    if url.is_empty()
        || url.len() > 8192
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let parsed = reqwest::Url::parse(url).ok()?;
    matches!(parsed.scheme(), "http" | "https").then_some(url)
}

#[tauri::command]
pub async fn launcher_open_external(app: tauri::AppHandle, url: String) -> LauncherResult<()> {
    let Some(url) = valid_external_url(&url) else {
        return Err(
            LauncherErrorDto::new(ErrorCode::Internal, "无法打开外部链接")
                .detail("url 只接受 http/https"),
        );
    };
    use tauri_plugin_opener::OpenerExt;
    app.opener().open_url(url, None::<&str>).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::Internal, "无法打开浏览器").detail(err.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::valid_external_url;

    // 风险：file:// 或 javascript: 链接被当成帖子地址交给系统打开。
    #[test]
    fn external_url_only_accepts_http_and_https() {
        assert_eq!(
            valid_external_url(" https://tieba.baidu.com/p/1 "),
            Some("https://tieba.baidu.com/p/1")
        );
        assert_eq!(
            valid_external_url("http://example.com/a?b=1"),
            Some("http://example.com/a?b=1")
        );
        assert_eq!(valid_external_url("file:///C:/Windows/win.ini"), None);
        assert_eq!(valid_external_url("javascript:alert(1)"), None);
        assert_eq!(valid_external_url(""), None);
    }
}
