//! 蓝奏云免登录解析（`DESIGN.md` §20.3）：只做 **Resolve**，产出直链 + 请求头，
//! 下载与校验仍走 `engine/download.rs`。
//!
//! 口径：
//! - 只允许蓝奏系域名（含 `apifile*.woozooo.com` 这类 AJAX 域），不让清单把解析器当
//!   通用代理去打任意主机；
//! - 分享页 → `isngis` 签名 + `ajaxfile.php` 地址 → POST `downprocess` → `dom/file/url`；
//! - 任何失败都映射到 `LAUNCHER_NETDISK_*` 稳定码；日志/详情只写脱敏地址与提取码以外的信息。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::source::{redacted_url, ResolvedLink, SourceRef};

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";
const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_JSON_BYTES: usize = 1024 * 1024;
const MAX_REDIRECTS: usize = 6;

/// 分享页解析结果（纯函数产物，便于用夹具锁口径）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShare {
    pub ajax_url: String,
    pub file_id: String,
    pub sign: String,
    pub requires_passcode: bool,
}

fn fail(code: ErrorCode, message: &str, detail: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(code, message).detail(detail)
}

/// `application/x-www-form-urlencoded` 编码（reqwest 关掉了默认表单特性，自己编码最轻）。
fn form_encode(pairs: &[(&str, String)]) -> String {
    fn encode(raw: &str) -> String {
        let mut out = String::new();
        for byte in raw.as_bytes() {
            let ch = *byte as char;
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '*') {
                out.push(ch);
            } else if ch == ' ' {
                out.push('+');
            } else {
                out.push_str(&format!("%{:02X}", byte));
            }
        }
        out
    }
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn cancelled() -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::TaskCancelled, "操作已取消")
}

/// 是否蓝奏系主机：`lanzou*.com`（单字母分流域名）/ `lanzou.com` / `woozooo.com`
/// 及其子域。`ilanzou.com`（优享）不在白名单里，按不支持处理。
pub fn is_lanzou_host(host: &str) -> bool {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let labels: Vec<&str> = lower.split('.').collect();
    if labels.len() < 2 || labels.iter().any(|label| label.is_empty()) {
        return false;
    }
    // 只认蓝奏自有域名的直接子域：`*.lanzou*.com` / `*.woozooo.com` / 裸域。
    // 不能按"任意标签命中"判断，否则 `lanzou.evil.com`、`evil.lanzou.attacker.com`
    // 都会被当成蓝奏，进而变成任意站点/内网代理。
    let tld = labels[labels.len() - 1];
    let parent = labels[labels.len() - 2];
    let is_lanzou_label = parent == "lanzou"
        || parent == "woozooo"
        || (parent.starts_with("lanzou")
            && parent.len() == 7
            && parent.as_bytes()[6].is_ascii_alphabetic());
    tld == "com" && is_lanzou_label
}

/// 从 `html` 里找带 `needle` 的引号内 URL，并补成绝对地址。
fn quoted_url_containing(html: &str, needle: &str, origin: &str, scheme: &str) -> Option<String> {
    let mut from = 0;
    while let Some(pos) = html[from..].find(needle) {
        let at = from + pos;
        let bytes = html.as_bytes();
        let mut start = at;
        while start > 0 {
            let ch = bytes[start - 1];
            if ch == b'\'' || ch == b'"' || ch == b'(' || ch == b')' || ch == b'<' || ch == b'>' {
                break;
            }
            if ch.is_ascii_whitespace() && start > 0 {
                break;
            }
            start -= 1;
        }
        let mut end = at;
        while end < html.len() {
            let ch = bytes[end];
            if ch == b'\'' || ch == b'"' || ch == b'<' || ch == b'>' || ch.is_ascii_whitespace() {
                break;
            }
            end += 1;
        }
        let token = html[start..end].trim_matches(|c: char| c == '(' || c == ')');
        if token.contains(needle) && !token.is_empty() {
            let normalized = if token.starts_with("http://") || token.starts_with("https://") {
                token.to_string()
            } else if let Some(rest) = token.strip_prefix("//") {
                format!("{scheme}://{rest}")
            } else if token.starts_with('/') {
                format!("{origin}{token}")
            } else {
                format!("{origin}/{token}")
            };
            return Some(normalized);
        }
        from = at + needle.len();
    }
    None
}

/// 在 JS 文本里找 `name = 'value'` / `name: 'value'` 的字符串字面量，取最后一个非空值。
fn js_string_assignment(html: &str, name: &str) -> Option<String> {
    let bytes = html.as_bytes();
    let mut found: Option<String> = None;
    let mut from = 0;
    while let Some(pos) = html[from..].find(name) {
        let at = from + pos;
        // 前面不能紧贴标识符字符，避免 `mysign` 误中。
        let prev_ok = at == 0
            || !(bytes[at - 1].is_ascii_alphanumeric()
                || bytes[at - 1] == b'_'
                || bytes[at - 1] == b'$');
        let after_name = at + name.len();
        if !prev_ok {
            from = after_name;
            continue;
        }
        let mut cursor = after_name;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor >= bytes.len() || (bytes[cursor] != b'=' && bytes[cursor] != b':') {
            from = after_name;
            continue;
        }
        cursor += 1;
        if cursor < bytes.len() && bytes[cursor] == b'=' {
            // `==`
            from = cursor;
            continue;
        }
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor >= bytes.len() || (bytes[cursor] != b'\'' && bytes[cursor] != b'"') {
            from = after_name;
            continue;
        }
        let quote = bytes[cursor];
        let value_start = cursor + 1;
        let Some(rel_end) = bytes[value_start..].iter().position(|b| *b == quote) else {
            break;
        };
        let value = &html[value_start..value_start + rel_end];
        if !value.is_empty() {
            found = Some(value.replace("\\/", "/"));
        }
        from = value_start + rel_end + 1;
    }
    found
}

fn query_param(url: &str, key: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    parsed
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

/// 解析分享页 HTML。`page_url` 必须已确认是蓝奏域名。
pub fn parse_share_page(html: &str, page_url: &str) -> LauncherResult<ParsedShare> {
    let parsed_url = reqwest::Url::parse(page_url).map_err(|_| {
        fail(
            ErrorCode::SourceLinkInvalid,
            "来源链接无效",
            redacted_url(page_url),
        )
    })?;
    let host = parsed_url.host_str().unwrap_or_default().to_string();
    if !is_lanzou_host(&host) {
        return Err(fail(
            ErrorCode::NetdiskUnsupported,
            "暂不支持这个网盘",
            redacted_url(page_url),
        ));
    }
    let scheme = parsed_url.scheme().to_string();
    let origin = format!("{scheme}://{host}");

    let ajax_url = [
        "ajaxfile.php?file=",
        "ajaxfiles.php?file=",
        "ajaxm.php?file=",
    ]
    .iter()
    .find_map(|needle| quoted_url_containing(html, needle, &origin, &scheme))
    .ok_or_else(|| {
        fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            format!("{} 页面缺少下载接口", redacted_url(page_url)),
        )
    })?;
    let ajax_host = reqwest::Url::parse(&ajax_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_default();
    if !is_lanzou_host(&ajax_host) {
        return Err(fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            format!("接口域名不可信：{ajax_host}"),
        ));
    }
    let file_id = query_param(&ajax_url, "file").ok_or_else(|| {
        fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            format!("{} 缺少文件 id", redacted_url(page_url)),
        )
    })?;
    let sign = ["isngis", "wp_sign", "sign"]
        .iter()
        .find_map(|name| js_string_assignment(html, name))
        .ok_or_else(|| {
            fail(
                ErrorCode::NetdiskParseFailed,
                "网盘链接解析失败",
                format!("{} 页面缺少签名", redacted_url(page_url)),
            )
        })?;

    let requires_passcode = html.contains("id=\"pwd\"")
        || html.contains("id='pwd'")
        || html.contains("class=\"passwdinput\"")
        || html.contains("passwddiv");

    Ok(ParsedShare {
        ajax_url,
        file_id,
        sign,
        requires_passcode,
    })
}

fn map_zt_failure(inf: &str, page_url: &str) -> LauncherErrorDto {
    let code = if inf.contains("失效") || inf.contains("不存在") || inf.contains("删除") {
        ErrorCode::NetdiskShareExpired
    } else if inf.contains("频繁") || inf.contains("稍后") || inf.contains("限制") {
        ErrorCode::NetdiskRateLimited
    } else {
        ErrorCode::NetdiskParseFailed
    };
    fail(
        code,
        "网盘链接解析失败",
        format!("{}：{inf}", redacted_url(page_url)),
    )
}

/// 解析 `ajaxfile.php` 的 JSON 响应，返回可直接下载的 `dom/file/url`。
pub fn parse_ajax_response(body: &str, page_url: &str) -> LauncherResult<String> {
    let value: Value = serde_json::from_str(body).map_err(|err| {
        fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            err.to_string(),
        )
    })?;
    let zt = value
        .get("zt")
        .and_then(|raw| {
            raw.as_i64()
                .or_else(|| raw.as_str().and_then(|text| text.trim().parse().ok()))
        })
        .unwrap_or(0);
    if zt != 1 {
        let inf = value
            .get("inf")
            .map(|raw| {
                raw.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| raw.to_string())
            })
            .unwrap_or_else(|| format!("zt={zt}"));
        return Err(map_zt_failure(&inf, page_url));
    }
    let dom = value
        .get("dom")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            fail(
                ErrorCode::NetdiskParseFailed,
                "网盘链接解析失败",
                "响应缺少 dom",
            )
        })?;
    let url = value
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            fail(
                ErrorCode::NetdiskParseFailed,
                "网盘链接解析失败",
                "响应缺少 url",
            )
        })?;
    let dom = if let Some(rest) = dom.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        dom.to_string()
    };
    if !(dom.starts_with("http://") || dom.starts_with("https://")) {
        return Err(fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            format!("dom 不是完整地址：{}", redacted_url(&dom)),
        ));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return Ok(url.to_string());
    }
    Ok(format!(
        "{}/file/{}",
        dom.trim_end_matches('/'),
        url.trim_start_matches('/')
    ))
}

fn session_client() -> LauncherResult<reqwest::Client> {
    #[allow(deprecated)]
    // rustls 0.23 的 provider 安装入口尚未有稳定替代；与 install::client 同源。
    let _ = rustls::crypto::ring::default_provider().install_default();
    crate::engine::http::with_system_proxy(reqwest::Client::builder())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(25))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|err| fail(ErrorCode::SourceNetwork, "网络连接失败", err.to_string()))
}

async fn read_limited(response: reqwest::Response, max: usize) -> LauncherResult<String> {
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|err| fail(ErrorCode::SourceNetwork, "网络连接失败", err.to_string()))?;
        if bytes.len() + chunk.len() > max {
            return Err(fail(
                ErrorCode::NetdiskParseFailed,
                "网盘链接解析失败",
                format!("响应超过 {max} 字节上限"),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| {
        fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            "响应不是 UTF-8",
        )
    })
}

fn status_error(page_url: &str, status: reqwest::StatusCode) -> LauncherErrorDto {
    let code = if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
        ErrorCode::NetdiskShareExpired
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        ErrorCode::NetdiskRateLimited
    } else {
        ErrorCode::NetdiskParseFailed
    };
    fail(
        code,
        "网盘链接解析失败",
        format!("{} 返回 HTTP {status}", redacted_url(page_url)),
    )
}

fn cookie_pairs(headers: &reqwest::header::HeaderMap, jar: &mut Vec<String>) {
    for value in headers.get_all(reqwest::header::SET_COOKIE) {
        if let Ok(text) = value.to_str() {
            if let Some(pair) = text.split(';').next().map(str::trim) {
                if !pair.is_empty() && !jar.iter().any(|item| item == pair) {
                    jar.push(pair.to_string());
                }
            }
        }
    }
}

/// 解析一条蓝奏来源：分享页 → 签名 → AJAX → 直链（跟随重定向拿到最终 CDN 地址）。
pub async fn resolve(source: &SourceRef, cancel: &AtomicBool) -> LauncherResult<ResolvedLink> {
    source.validate()?;
    if source.kind != crate::core::source::SourceKind::Netdisk || source.provider != "lanzou" {
        return Err(fail(
            ErrorCode::NetdiskUnsupported,
            "暂不支持这个网盘",
            format!("provider={}", source.provider),
        ));
    }
    let page_url = source.url.trim().to_string();
    let parsed_url = reqwest::Url::parse(&page_url).map_err(|_| {
        fail(
            ErrorCode::SourceLinkInvalid,
            "来源链接无效",
            source.redacted_url(),
        )
    })?;
    let host = parsed_url.host_str().unwrap_or_default().to_string();
    if !is_lanzou_host(&host) {
        return Err(fail(
            ErrorCode::NetdiskUnsupported,
            "暂不支持这个网盘",
            source.redacted_url(),
        ));
    }
    let origin = format!("{}://{}", parsed_url.scheme(), host);
    let client = session_client()?;
    let mut jar: Vec<String> = Vec::new();

    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    let response = client
        .get(&page_url)
        .header(reqwest::header::USER_AGENT, UA)
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml")
        .header(reqwest::header::REFERER, format!("{origin}/"))
        .send()
        .await
        .map_err(|err| fail(ErrorCode::SourceNetwork, "网络连接失败", err.to_string()))?;
    if !response.status().is_success() {
        return Err(status_error(&page_url, response.status()));
    }
    cookie_pairs(response.headers(), &mut jar);
    let html = read_limited(response, MAX_PAGE_BYTES).await?;
    let share = parse_share_page(&html, &page_url)?;

    if share.requires_passcode && source.passcode.is_none() {
        return Err(fail(
            ErrorCode::NetdiskParseFailed,
            "分享需要提取码",
            format!("{} file={}", source.redacted_url(), share.file_id),
        ));
    }

    let mut form: Vec<(&str, String)> = vec![
        ("action", "downprocess".to_string()),
        ("sign", share.sign),
        ("kd", "1".to_string()),
        ("p", source.passcode.clone().unwrap_or_default()),
    ];
    // 兼容部分页面的额外签名字段（存在才带）。
    for key in ["websignkey", "websign"] {
        if let Some(value) = js_string_assignment(&html, key) {
            form.push((key, value));
        }
    }

    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    let mut post = client
        .post(&share.ajax_url)
        .header(reqwest::header::USER_AGENT, UA)
        .header(reqwest::header::REFERER, &page_url)
        .header(reqwest::header::ORIGIN, &origin)
        .header("X-Requested-With", "XMLHttpRequest");
    if !jar.is_empty() {
        post = post.header(reqwest::header::COOKIE, jar.join("; "));
    }
    let response = post
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded; charset=UTF-8",
        )
        .body(form_encode(&form))
        .send()
        .await
        .map_err(|err| fail(ErrorCode::SourceNetwork, "网络连接失败", err.to_string()))?;
    if !response.status().is_success() {
        return Err(status_error(&page_url, response.status()));
    }
    cookie_pairs(response.headers(), &mut jar);
    let body = read_limited(response, MAX_JSON_BYTES).await?;
    let mut current = parse_ajax_response(&body, &page_url)?;

    // 跟随重定向（最多 6 跳），拿到最终 CDN 地址；下载器再拿它分段。
    let mut headers = vec![
        ("User-Agent".to_string(), UA.to_string()),
        ("Referer".to_string(), format!("{origin}/")),
    ];
    for _ in 0..=MAX_REDIRECTS {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        let mut request = client
            .get(&current)
            .header(reqwest::header::USER_AGENT, UA)
            .header(reqwest::header::REFERER, format!("{origin}/"))
            .header(reqwest::header::RANGE, "bytes=0-0");
        if !jar.is_empty() {
            request = request.header(reqwest::header::COOKIE, jar.join("; "));
        }
        let response = request
            .send()
            .await
            .map_err(|err| fail(ErrorCode::SourceNetwork, "网络连接失败", err.to_string()))?;
        cookie_pairs(response.headers(), &mut jar);
        let status = response.status();
        if status.is_redirection() {
            let Some(location) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
            else {
                return Err(fail(
                    ErrorCode::NetdiskParseFailed,
                    "网盘链接解析失败",
                    format!("{} 重定向缺少 Location", redacted_url(&current)),
                ));
            };
            let base = reqwest::Url::parse(&current).map_err(|_| {
                fail(
                    ErrorCode::SourceLinkInvalid,
                    "来源链接无效",
                    redacted_url(&current),
                )
            })?;
            current = base
                .join(location)
                .map_err(|err| {
                    fail(
                        ErrorCode::NetdiskParseFailed,
                        "网盘链接解析失败",
                        err.to_string(),
                    )
                })?
                .to_string();
            continue;
        }
        if status.is_success() || status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            if !jar.is_empty() {
                headers.push(("Cookie".to_string(), jar.join("; ")));
            }
            return Ok(ResolvedLink {
                url: current,
                headers,
                expires_at_ms: None,
                name: None,
            });
        }
        return Err(status_error(&current, status));
    }
    Err(fail(
        ErrorCode::NetdiskParseFailed,
        "网盘链接解析失败",
        format!("{} 重定向次数过多", redacted_url(&page_url)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：分享页解析把空签名当成有效签名、或拿错 AJAX 地址，真实分享永远解析失败。
    #[test]
    fn parses_pwd_share_page_from_fixture() {
        let html = include_str!("../../../fixtures/lanzou/share_pwd.html");
        let page_url = "https://wwaxl.lanzouc.com/ia62a4fl9qwd";
        let share = parse_share_page(html, page_url).expect("夹具页面必须可解析");
        assert_eq!(share.file_id, "330245133");
        assert_eq!(share.sign, "FAKE_SIGN_VALUE_1234567890");
        assert_eq!(
            share.ajax_url,
            "https://apifile2.woozooo.com/ajaxfile.php?file=330245133"
        );
        assert!(share.requires_passcode);
    }

    // 风险：AJAX 返回的 dom/url 拼错，下载器拿到 404 链接，玩家看到的是「解析成功」却下不动。
    #[test]
    fn builds_direct_link_from_ajax_response() {
        let body = include_str!("../../../fixtures/lanzou/ajax_ok.json");
        let direct = parse_ajax_response(body, "https://wwaxl.lanzouc.com/ia62a4fl9qwd")
            .expect("成功响应必须拼出直链");
        assert_eq!(
            direct,
            "https://wwaxl.lanzouc.com/file/?ctdf=abc123&sign=xyz"
        );
    }

    // 风险：把「分享失效」「请求过频」「提取码错误」混成一档，玩家会对着失效链接反复重试。
    #[test]
    fn maps_ajax_failures_to_stable_codes() {
        let page = "https://wwaxl.lanzouc.com/ia62a4fl9qwd";
        let expired = parse_ajax_response(r#"{"zt":0,"inf":"文件已失效"}"#, page).unwrap_err();
        assert_eq!(expired.code, "LAUNCHER_NETDISK_SHARE_EXPIRED");
        let limited = parse_ajax_response(r#"{"zt":0,"inf":"操作过于频繁"}"#, page).unwrap_err();
        assert_eq!(limited.code, "LAUNCHER_NETDISK_RATE_LIMITED");
        let wrong = parse_ajax_response(r#"{"zt":0,"inf":"密码不正确"}"#, page).unwrap_err();
        assert_eq!(wrong.code, "LAUNCHER_NETDISK_PARSE_FAILED");
        assert!(!wrong.detail.unwrap_or_default().contains("fwn9"));
    }

    // 风险：解析器接受非蓝奏域名，被清单当作任意 HTTP 代理去访问内网/第三方站点。
    #[test]
    fn rejects_non_lanzou_hosts() {
        let html = include_str!("../../../fixtures/lanzou/share_pwd.html");
        let err = parse_share_page(html, "https://evil.example/ia62a4fl9qwd").unwrap_err();
        assert_eq!(err.code, "LAUNCHER_NETDISK_UNSUPPORTED");
        assert!(is_lanzou_host("wwaxl.lanzouc.com"));
        assert!(is_lanzou_host("apifile2.woozooo.com"));
        assert!(!is_lanzou_host("www.ilanzou.com"));
        assert!(!is_lanzou_host("pan.quark.cn"));
        // 风险：按标签命中会让伪造域名绕过蓝奏白名单，被当成跳板访问任意站点。
        assert!(!is_lanzou_host("lanzou.evil.com"));
        assert!(!is_lanzou_host("evil.lanzou.attacker.com"));
        assert!(!is_lanzou_host("lanzou.com.evil.cn"));
        assert!(!is_lanzou_host("evil-lanzou.com"));
        assert!(!is_lanzou_host("lanzou..com"));
        assert!(is_lanzou_host("lanzou.com"));
        assert!(is_lanzou_host("wwi.lanzoup.com"));
        assert!(is_lanzou_host("www.woozooo.com"));
    }

    // 风险：线上真实分享的解析链路（页面 → AJAX → 直链）失效，默认套件不联网，只能靠 ignored 冒烟。
    #[test]
    #[ignore]
    fn live_lanzou_resolve() {
        let url = std::env::var("BAKA_SMOKE_LANZOU_URL")
            .unwrap_or_else(|_| "https://wwaxl.lanzouc.com/ia62a4fl9qwd".to_string());
        let passcode = std::env::var("BAKA_SMOKE_LANZOU_PWD").ok();
        let source = SourceRef {
            schema_version: crate::core::source::SOURCE_SCHEMA_VERSION,
            id: "primary".to_string(),
            kind: crate::core::source::SourceKind::Netdisk,
            provider: "lanzou".to_string(),
            url,
            passcode,
            file_id: None,
            sha1: None,
            into: None,
            label: None,
            size: None,
        };
        let cancel = AtomicBool::new(false);
        let resolved = tauri::async_runtime::block_on(resolve(&source, &cancel))
            .expect("真实蓝奏必须解析成功");
        assert!(resolved.url.starts_with("https://"), "{}", resolved.url);
    }
}
