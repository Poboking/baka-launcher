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
    /// 无密码协议字段（新版分享页）：`ajaxdata` / `signs` / `websignkey` / `websign`。
    pub signs: Option<String>,
    pub websignkey: Option<String>,
    pub websign: Option<String>,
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

/// 是否蓝奏系主机：`lanzou*` / `lan[zs]o[ux]` / `lanzn` 的 `com/net/org/cn` 域及其子域，
/// 外加 `woozooo.com`（AJAX 接口域）。域名族与下载器 `LanzouConstants.HOST_REGEX` 对齐。
/// `ilanzou.*`（优享）不在白名单里，按不支持处理。
pub fn is_lanzou_host(host: &str) -> bool {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let labels: Vec<&str> = lower.split('.').collect();
    if labels.len() < 2 || labels.iter().any(|label| label.is_empty()) {
        return false;
    }
    // 只认蓝奏自有域名的直接子域（`<prefix>.lanzou*.com` 等）。不能按任意标签命中判断，
    // 否则 `lanzou.evil.com`、`evil.lanzou.attacker.com` 都会变成任意站点/内网代理。
    let tld = labels[labels.len() - 1];
    let parent = labels[labels.len() - 2];
    let is_lanzou_label = parent == "woozooo"
        || parent == "lanzn"
        || parent == "lansou"
        || parent == "lansox"
        || parent == "lanzox"
        || parent == "lanzou"
        || (parent.len() == 7
            && parent.starts_with("lanzou")
            && parent.as_bytes()[6].is_ascii_alphabetic());
    matches!(tld, "com" | "net" | "org" | "cn") && is_lanzou_label
}

/// 目录链接的 URL 兜底识别：kind 缺失/未知时，按域名族识别蓝奏分享。
pub fn is_lanzou_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    parsed.host_str().is_some_and(is_lanzou_host)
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

/// 在 JS 文本里找 `name = 'value'` / `name: 'value'` / `'name': 'value'` 的字符串字面量，
/// 取最后一个非空值（新版页面会先声明空占位再赋真值）。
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
        // 对象字面量的引号键：`'sign': '...'` / `"sign": "..."`。
        if cursor < bytes.len() && (bytes[cursor] == b'\'' || bytes[cursor] == b'"') {
            cursor += 1;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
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

fn attr_value(tag: &str, attr: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let attr_lower = attr.to_ascii_lowercase();
    let mut search = 0;
    while let Some(pos) = lower[search..].find(&attr_lower) {
        let at = search + pos;
        let prev_ok = at == 0
            || matches!(
                lower.as_bytes()[at - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b'<'
            );
        let after = at + attr_lower.len();
        let mut cursor = after;
        while cursor < lower.len() && lower.as_bytes()[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if prev_ok && cursor < lower.len() && lower.as_bytes()[cursor] == b'=' {
            cursor += 1;
            while cursor < lower.len() && lower.as_bytes()[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor < lower.len() && (lower.as_bytes()[cursor] == b'\'' || lower.as_bytes()[cursor] == b'"') {
                let quote = lower.as_bytes()[cursor];
                let start = cursor + 1;
                if let Some(rel_end) = tag.as_bytes()[start..].iter().position(|b| *b == quote) {
                    return Some(tag[start..start + rel_end].to_string());
                }
            }
        }
        search = after;
    }
    None
}

/// `<input name="name" value="...">` 里的值（属性顺序不定）。
fn input_value(html: &str, name: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find("<input") {
        let start = from + pos;
        let Some(rel_end) = html[start..].find('>') else {
            break;
        };
        let end = start + rel_end + 1;
        let tag = &html[start..end];
        if attr_value(tag, "name").is_some_and(|value| value.eq_ignore_ascii_case(name)) {
            if let Some(value) = attr_value(tag, "value") {
                if !value.trim().is_empty() {
                    return Some(value.trim().to_string());
                }
            }
        }
        from = end;
    }
    None
}

/// 新版模板不再把 `ajax*.php?file=` 写进引号 URL，也会把文件 id 放在 input 里。
fn extract_file_id(html: &str) -> Option<String> {
    for needle in [
        "ajaxfile.php?file=",
        "ajaxfiles.php?file=",
        "ajaxm.php?file=",
        "file=",
    ] {
        let mut from = 0;
        while let Some(pos) = html[from..].find(needle) {
            let start = from + pos + needle.len();
            let digits: String = html[start..]
                .chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                return Some(digits);
            }
            from = start;
        }
    }
    input_value(html, "file")
}

/// 下载页里的同源 iframe：新版蓝奏会把真正的下载参数放在 iframe 里；跨域 iframe 一律拒绝。
fn iframe_url(html: &str, page_url: &str, page_host: &str) -> LauncherResult<Option<String>> {
    let lower = html.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find("<iframe") {
        let start = from + pos;
        let end = html[start..]
            .find('>')
            .map(|rel| start + rel + 1)
            .unwrap_or(html.len());
        let tag = &html[start..end.min(html.len())];
        if let Some(src) = attr_value(tag, "src") {
            let src = src.trim();
            if !src.is_empty() {
                let base = reqwest::Url::parse(page_url).map_err(|_| {
                    fail(
                        ErrorCode::SourceLinkInvalid,
                        "来源链接无效",
                        redacted_url(page_url),
                    )
                })?;
                let joined = base.join(src).map_err(|_| {
                    fail(
                        ErrorCode::NetdiskParseFailed,
                        "网盘链接解析失败",
                        "蓝奏 iframe 地址无效",
                    )
                })?;
                if joined.scheme() != "http" && joined.scheme() != "https" {
                    return Err(fail(
                        ErrorCode::NetdiskParseFailed,
                        "网盘链接解析失败",
                        "蓝奏 iframe 协议无效",
                    ));
                }
                let host = joined.host_str().unwrap_or_default().to_ascii_lowercase();
                if host != page_host.to_ascii_lowercase() || !is_lanzou_host(&host) {
                    return Err(fail(
                        ErrorCode::NetdiskParseFailed,
                        "蓝奏下载页面地址异常",
                        redacted_url(page_url),
                    ));
                }
                return Ok(Some(joined.to_string()));
            }
        }
        from = start + "<iframe".len();
    }
    Ok(None)
}

fn matching_brace(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else if b == b'\'' || b == b'"' {
            quote = Some(b);
        } else if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// 新版分享页把下载参数放在 `{ action: 'downprocess', sign: ..., websignkey: ... }` 对象里。
fn last_downprocess_object(html: &str) -> Option<&str> {
    let mut found: Option<&str> = None;
    let mut from = 0;
    while let Some(pos) = html[from..].find("downprocess") {
        let at = from + pos;
        if let Some(start) = html[..at].rfind('{') {
            if let Some(end) = matching_brace(html, start) {
                let object = &html[start..=end];
                let is_down = js_string_assignment(object, "action")
                    .is_some_and(|action| action == "downprocess");
                let has_sign = js_string_assignment(object, "sign").is_some_and(|sign| !sign.is_empty());
                if is_down && has_sign {
                    found = Some(object);
                }
            }
        }
        from = at + "downprocess".len();
    }
    found
}

const ACW_POS: [usize; 40] = [
    15, 35, 29, 24, 33, 16, 1, 38, 10, 9, 19, 31, 40, 27, 22, 23, 25, 13, 6, 11, 39, 18,
    20, 8, 14, 21, 32, 26, 2, 30, 7, 4, 17, 5, 3, 28, 34, 37, 12, 36,
];
const ACW_MASK: &str = "3000176000856006061501533003690027800375";

/// 蓝奏 / 阿里系 WAF 的 `acw_sc__v2`：arg1 按固定位置表重排后与掩码逐字节异或。
fn acw_sc_v2(arg1: &str) -> Option<String> {
    let chars: Vec<char> = arg1.chars().collect();
    if chars.len() != 40 || !chars.iter().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    let perm: String = ACW_POS.iter().map(|&pos| chars[pos - 1]).collect();
    let mut out = String::with_capacity(40);
    for i in (0..40).step_by(2) {
        let a = u8::from_str_radix(&perm[i..i + 2], 16).ok()?;
        let b = u8::from_str_radix(&ACW_MASK[i..i + 2], 16).ok()?;
        out.push_str(&format!("{:02x}", a ^ b));
    }
    Some(out)
}

fn challenge_cookie(source: &str) -> Option<String> {
    let lower = source.to_ascii_lowercase();
    let bytes = source.as_bytes();
    let mut from = 0;
    while let Some(pos) = lower[from..].find("arg1") {
        let at = from + pos;
        let prev_ok = at == 0
            || !(bytes[at - 1].is_ascii_alphanumeric()
                || bytes[at - 1] == b'_'
                || bytes[at - 1] == b'$');
        if !prev_ok {
            from = at + 4;
            continue;
        }
        let mut cursor = at + 4;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor < bytes.len() && bytes[cursor] == b'=' {
            cursor += 1;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor < bytes.len() && (bytes[cursor] == b'\'' || bytes[cursor] == b'"') {
                let quote = bytes[cursor];
                let start = cursor + 1;
                if start + 40 <= bytes.len()
                    && bytes[start..start + 40]
                        .iter()
                        .all(|b| b.is_ascii_hexdigit())
                    && bytes[start + 40] == quote
                {
                    if let Some(cookie) = acw_sc_v2(&source[start..start + 40]) {
                        return Some(cookie);
                    }
                }
            }
        }
        from = at + 4;
    }
    None
}

fn store_cookie(jar: &mut Vec<String>, pair: &str) {
    let name = pair.split('=').next().unwrap_or("").trim();
    if name.is_empty() {
        return;
    }
    jar.retain(|item| item.split('=').next().map(str::trim) != Some(name));
    jar.push(pair.to_string());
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

    let requires_passcode = html.contains("id=\"pwd\"")
        || html.contains("id='pwd'")
        || html.contains("class=\"passwdinput\"")
        || html.contains("passwddiv")
        || html.contains("请输入密码")
        || html.contains("id=\"pwbox\"")
        || html.contains("id='pwbox'")
        || html.contains("input_password")
        || html.contains("密码不正确")
        // 新版模板用 `function down_p(` 标记「这个分享要提取码」。
        || html.contains("function down_p(");

    let file_id = extract_file_id(html).ok_or_else(|| {
        fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            format!("{} 缺少文件 id", redacted_url(page_url)),
        )
    })?;

    let ajax_url = [
        "ajaxfile.php?file=",
        "ajaxfiles.php?file=",
        "ajaxm.php?file=",
    ]
    .iter()
    .find_map(|needle| quoted_url_containing(html, needle, &origin, &scheme))
    .unwrap_or_else(|| {
        let endpoint = if requires_passcode {
            "ajaxfile.php"
        } else {
            "ajaxm.php"
        };
        format!("{origin}/{endpoint}?file={file_id}")
    });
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
    let file_id = query_param(&ajax_url, "file").unwrap_or(file_id);

    let down_object = last_downprocess_object(html);
    let sign = down_object
        .and_then(|object| js_string_assignment(object, "sign"))
        .or_else(|| js_string_assignment(html, "wp_sign"))
        .or_else(|| js_string_assignment(html, "sign"))
        .or_else(|| js_string_assignment(html, "isngis"))
        .or_else(|| input_value(html, "sign"))
        .ok_or_else(|| {
            fail(
                ErrorCode::NetdiskParseFailed,
                "网盘链接解析失败",
                format!("{} 页面缺少签名", redacted_url(page_url)),
            )
        })?;

    let ajaxdata = js_string_assignment(html, "ajaxdata");
    let signs = ajaxdata.clone().or_else(|| {
        down_object
            .and_then(|object| js_string_assignment(object, "signs"))
            .filter(|value| !value.is_empty())
    });
    let websignkey = down_object
        .and_then(|object| js_string_assignment(object, "websignkey"))
        .filter(|value| !value.is_empty())
        .or_else(|| ajaxdata.clone().filter(|value| !value.is_empty()))
        .or_else(|| js_string_assignment(html, "websignkey"))
        .or_else(|| input_value(html, "websignkey"));
    let websign = down_object
        .and_then(|object| js_string_assignment(object, "websign"))
        .or_else(|| js_string_assignment(html, "websign"));

    Ok(ParsedShare {
        ajax_url,
        file_id,
        sign,
        requires_passcode,
        signs,
        websignkey,
        websign,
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
                if !pair.is_empty() {
                    store_cookie(jar, pair);
                }
            }
        }
    }
}

fn network_error(err: reqwest::Error) -> LauncherErrorDto {
    fail(ErrorCode::SourceNetwork, "网络连接失败", err.to_string())
}

fn invalid_link(url: &str) -> LauncherErrorDto {
    fail(
        ErrorCode::SourceLinkInvalid,
        "来源链接无效",
        redacted_url(url),
    )
}

/// 拉取蓝奏页面：只允许在蓝奏域名族内跳转，并处理 `acw_sc__v2` 人机校验页。
async fn fetch_lanzou_page(
    client: &reqwest::Client,
    start_url: &str,
    initial_referer: &str,
    jar: &mut Vec<String>,
    cancel: &AtomicBool,
) -> LauncherResult<(String, String)> {
    let mut current = start_url.to_string();
    let mut referer = initial_referer.to_string();
    let mut redirects = 0usize;
    let mut challenged = std::collections::HashSet::new();

    for _ in 0..12 {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        let parsed = reqwest::Url::parse(&current).map_err(|_| invalid_link(&current))?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(invalid_link(&current));
        }
        let host = parsed.host_str().unwrap_or_default().to_string();
        if !is_lanzou_host(&host) {
            return Err(fail(
                ErrorCode::NetdiskParseFailed,
                "蓝奏分享链接无效",
                redacted_url(&current),
            ));
        }
        let mut request = client
            .get(&current)
            .header(reqwest::header::USER_AGENT, UA)
            .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml")
            .header(reqwest::header::REFERER, &referer);
        if !jar.is_empty() {
            request = request.header(reqwest::header::COOKIE, jar.join("; "));
        }
        let response = request.send().await.map_err(network_error)?;
        cookie_pairs(response.headers(), jar);
        let status = response.status();
        if status.is_redirection() {
            redirects += 1;
            if redirects > MAX_REDIRECTS {
                return Err(fail(
                    ErrorCode::NetdiskParseFailed,
                    "网盘链接解析失败",
                    format!("{} 重定向次数过多", redacted_url(start_url)),
                ));
            }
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
            let next = parsed.join(location).map_err(|err| {
                fail(
                    ErrorCode::NetdiskParseFailed,
                    "网盘链接解析失败",
                    err.to_string(),
                )
            })?;
            let next_host = next.host_str().unwrap_or_default().to_string();
            if !is_lanzou_host(&next_host) {
                return Err(fail(
                    ErrorCode::NetdiskParseFailed,
                    "蓝奏分享链接无效",
                    redacted_url(next.as_str()),
                ));
            }
            referer = current;
            current = next.to_string();
            continue;
        }
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
            return Err(fail(
                ErrorCode::NetdiskShareExpired,
                "分享已失效或不存在",
                redacted_url(&current),
            ));
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(fail(
                ErrorCode::NetdiskRateLimited,
                "请求过于频繁，请稍后再试",
                redacted_url(&current),
            ));
        }
        if !status.is_success() {
            return Err(status_error(&current, status));
        }
        let body = read_limited(response, MAX_PAGE_BYTES).await?;
        if let Some(cookie) = challenge_cookie(&body) {
            if !challenged.insert(host) {
                return Err(fail(
                    ErrorCode::NetdiskParseFailed,
                    "蓝奏需要进一步验证",
                    format!("{} acw_sc__v2 校验未通过", redacted_url(&current)),
                ));
            }
            store_cookie(jar, &format!("acw_sc__v2={cookie}"));
            continue;
        }
        if body.contains("文件已取消") || body.contains("不存在") {
            return Err(fail(
                ErrorCode::NetdiskShareExpired,
                "分享已失效或不存在",
                redacted_url(&current),
            ));
        }
        if body.contains("请求过于频繁") || body.contains("稍后再试") || body.contains("操作过于频繁") {
            return Err(fail(
                ErrorCode::NetdiskRateLimited,
                "请求过于频繁，请稍后再试",
                redacted_url(&current),
            ));
        }
        return Ok((body, current));
    }
    Err(fail(
        ErrorCode::NetdiskParseFailed,
        "网盘链接解析失败",
        format!("{} 跳转或校验次数过多", redacted_url(start_url)),
    ))
}

/// 提交节点页的「验证并下载」表单，返回新的直链地址。
async fn submit_verify(
    client: &reqwest::Client,
    node_url: &str,
    html: &str,
    jar: &mut Vec<String>,
    cancel: &AtomicBool,
) -> LauncherResult<Option<String>> {
    let file = js_string_assignment(html, "file").or_else(|| input_value(html, "file"));
    let sign = js_string_assignment(html, "sign").or_else(|| input_value(html, "sign"));
    let (Some(file), Some(sign)) = (file, sign) else {
        return Ok(None);
    };
    let parsed = reqwest::Url::parse(node_url).map_err(|_| invalid_link(node_url))?;
    let host = parsed.host_str().unwrap_or_default().to_string();
    if host.is_empty() {
        return Ok(None);
    }
    let scheme = parsed.scheme().to_string();
    let origin = format!("{scheme}://{host}");
    let ajax_url = format!("{origin}/ajax.php");
    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    // 节点页按钮两秒后才可提交。
    tokio::time::sleep(Duration::from_secs(2)).await;
    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    let form = [
        ("file", file),
        ("el", "2".to_string()),
        ("sign", sign),
    ];
    let mut request = client
        .post(&ajax_url)
        .header(reqwest::header::USER_AGENT, UA)
        .header(reqwest::header::REFERER, node_url)
        .header(reqwest::header::ORIGIN, &origin)
        .header("X-Requested-With", "XMLHttpRequest")
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded; charset=UTF-8",
        );
    if !jar.is_empty() {
        request = request.header(reqwest::header::COOKIE, jar.join("; "));
    }
    let response = request
        .body(form_encode(&form))
        .send()
        .await
        .map_err(|err| {
            fail(
                ErrorCode::SourceNetwork,
                "蓝奏下载验证服务暂时不可用，请稍后重试",
                err.to_string(),
            )
        })?;
    if !response.status().is_success() {
        return Err(fail(
            ErrorCode::NetdiskParseFailed,
            "蓝奏下载验证服务暂时不可用，请稍后重试",
            redacted_url(node_url),
        ));
    }
    cookie_pairs(response.headers(), jar);
    let body = read_limited(response, MAX_JSON_BYTES).await?;
    let value: Value = serde_json::from_str(&body).map_err(|err| {
        fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            err.to_string(),
        )
    })?;
    let zt = value.get("zt").and_then(Value::as_i64).unwrap_or(0);
    let url = value.get("url").and_then(Value::as_str).unwrap_or("").trim();
    if zt != 1 || url.is_empty() {
        let message = if url.is_empty() {
            "蓝奏需要进一步验证，请在分享页完成验证后重试".to_string()
        } else {
            url.to_string()
        };
        return Err(fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            message,
        ));
    }
    if url == "?SignError" {
        return Err(fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            "蓝奏下载验证已过期，请重新解析",
        ));
    }
    let next = parsed.join(url).map_err(|err| {
        fail(
            ErrorCode::NetdiskParseFailed,
            "网盘链接解析失败",
            err.to_string(),
        )
    })?;
    Ok(Some(next.to_string()))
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

    let (mut html, mut final_url) = fetch_lanzou_page(
        &client,
        &page_url,
        &format!("{origin}/"),
        &mut jar,
        cancel,
    )
    .await?;
    let final_host = reqwest::Url::parse(&final_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_default();
    if let Some(iframe) = iframe_url(&html, &final_url, &final_host)? {
        let (iframe_html, iframe_final) =
            fetch_lanzou_page(&client, &iframe, &final_url, &mut jar, cancel).await?;
        html = iframe_html;
        final_url = iframe_final;
    }
    let share = parse_share_page(&html, &final_url)?;
    let origin = reqwest::Url::parse(&final_url)
        .ok()
        .map(|url| {
            format!(
                "{}://{}",
                url.scheme(),
                url.host_str().unwrap_or_default()
            )
        })
        .unwrap_or(origin);

    if share.requires_passcode && source.passcode.is_none() {
        return Err(fail(
            ErrorCode::NetdiskParseFailed,
            "分享需要提取码",
            format!("{} file={}", source.redacted_url(), share.file_id),
        ));
    }

    let mut form: Vec<(&str, String)> = vec![
        ("action", "downprocess".to_string()),
        ("sign", share.sign.clone()),
    ];
    if share.requires_passcode {
        form.push(("p", source.passcode.clone().unwrap_or_default()));
        form.push(("kd", "1".to_string()));
    } else if let Some(key) = share.websignkey.clone().filter(|value| !value.is_empty()) {
        // 新版无密码协议：signs / websignkey / websign / ves。
        if let Some(signs) = share.signs.clone().filter(|value| !value.is_empty()) {
            form.push(("signs", signs));
        }
        form.push(("websignkey", key));
        form.push(("websign", share.websign.clone().unwrap_or_default()));
        form.push(("kd", "1".to_string()));
        form.push(("ves", "1".to_string()));
    } else {
        // 旧版无密码页面：保留空密码分支。
        form.push(("kd", "1".to_string()));
        form.push(("p", String::new()));
    }

    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    let mut post = client
        .post(&share.ajax_url)
        .header(reqwest::header::USER_AGENT, UA)
        .header(reqwest::header::REFERER, &final_url)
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
        .map_err(network_error)?;
    if !response.status().is_success() {
        return Err(status_error(&final_url, response.status()));
    }
    cookie_pairs(response.headers(), &mut jar);
    let body = read_limited(response, MAX_JSON_BYTES).await?;
    let mut current = parse_ajax_response(&body, &final_url)?;

    // 下载节点要求 down_ip=1 Cookie；探测重定向链并处理 acw_sc__v2 / 验证页。
    store_cookie(&mut jar, "down_ip=1");
    let mut headers = vec![
        ("User-Agent".to_string(), UA.to_string()),
        ("Referer".to_string(), format!("{origin}/")),
    ];
    let mut redirects = 0usize;
    let mut challenged = std::collections::HashSet::new();
    let mut verified = std::collections::HashSet::new();
    for _ in 0..16 {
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
        let response = request.send().await.map_err(network_error)?;
        cookie_pairs(response.headers(), &mut jar);
        let status = response.status();
        if status.is_redirection() {
            redirects += 1;
            if redirects > MAX_REDIRECTS {
                return Err(fail(
                    ErrorCode::NetdiskParseFailed,
                    "网盘链接解析失败",
                    format!("{} 重定向次数过多", redacted_url(&page_url)),
                ));
            }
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
            let base = reqwest::Url::parse(&current).map_err(|_| invalid_link(&current))?;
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
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if status.is_success() && content_type.contains("text/html") {
                let node_host = reqwest::Url::parse(&current)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_string))
                    .unwrap_or_default();
                let body = read_limited(response, MAX_PAGE_BYTES).await?;
                if let Some(cookie) = challenge_cookie(&body) {
                    if !challenged.insert(node_host) {
                        return Err(fail(
                            ErrorCode::NetdiskParseFailed,
                            "蓝奏需要进一步验证，请在分享页完成验证后重试",
                            redacted_url(&current),
                        ));
                    }
                    store_cookie(&mut jar, &format!("acw_sc__v2={cookie}"));
                    continue;
                }
                if body.contains("验证并下载") {
                    if !verified.insert(current.clone()) {
                        return Err(fail(
                            ErrorCode::NetdiskParseFailed,
                            "蓝奏需要进一步验证，请在分享页完成验证后重试",
                            redacted_url(&current),
                        ));
                    }
                    if let Some(next) =
                        submit_verify(&client, &current, &body, &mut jar, cancel).await?
                    {
                        current = next;
                        continue;
                    }
                    return Err(fail(
                        ErrorCode::NetdiskParseFailed,
                        "蓝奏需要进一步验证，请在分享页完成验证后重试",
                        redacted_url(&current),
                    ));
                }
                return Err(fail(
                    ErrorCode::NetdiskParseFailed,
                    "蓝奏返回的是验证页面，未创建下载任务，请在分享页完成验证后重试",
                    redacted_url(&current),
                ));
            }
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
        format!("{} 重定向或验证次数过多", redacted_url(&page_url)),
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
        // 与下载器 LanzouConstants.HOST_REGEX 对齐的新域名族 / TLD。
        assert!(is_lanzou_host("www.lanzn.com"));
        assert!(is_lanzou_host("pan.lanzou.cn"));
        assert!(is_lanzou_host("lanzou.org"));
        assert!(is_lanzou_host("lansou.net"));
        assert!(is_lanzou_host("lansox.com"));
        assert!(is_lanzou_host("lanzox.com"));
        assert!(is_lanzou_host("sub.lanzn.cn"));
        assert!(!is_lanzou_host("lanzou.evil.cn"));
        assert!(!is_lanzou_host("lanzn.com.evil.net"));
        assert!(is_lanzou_url("https://www.lanzn.com/iabc123"));
        assert!(is_lanzou_url("http://pan.lanzou.cn/iabc123?pwd=ab12"));
        assert!(!is_lanzou_url("https://evil.example/lanzn.com/iabc123"));
        assert!(!is_lanzou_url("ftp://www.lanzn.com/iabc123"));
    }

    // 风险：新版页面把 sign/websignkey/signs 放进 data 对象且不再写死 AJAX 地址，旧解析器会报缺少签名。
    #[test]
    fn parses_modern_share_page_with_data_objects() {
        let html = r#"
<script>
window.__CONFIG__ = {"file":"keep"};
var data = [
  { action: 'downprocess', sign: '' },
  { action: 'downprocess', sign: 'SIGN_FROM_DATA', signs: 'AJAX_DATA', websignkey: 'WEB_KEY', websign: 'WEB_SIGN' }
];
var other = { action: 'list', sign: 'WRONG' };
</script>
<input type="hidden" name="file" value="99887766" />
"#;
        let share = parse_share_page(html, "https://www.lanzn.com/iabc123").expect("新版页面必须可解析");
        assert_eq!(share.file_id, "99887766");
        assert_eq!(share.sign, "SIGN_FROM_DATA");
        assert!(!share.requires_passcode);
        assert_eq!(share.signs.as_deref(), Some("AJAX_DATA"));
        assert_eq!(share.websignkey.as_deref(), Some("WEB_KEY"));
        assert_eq!(share.websign.as_deref(), Some("WEB_SIGN"));
        assert_eq!(share.ajax_url, "https://www.lanzn.com/ajaxm.php?file=99887766");
    }

    // 风险：无密码模板的引号键与 ajaxdata 优先级没对齐下载器，提取码页/新模板会拿错 websignkey。
    #[test]
    fn parses_quoted_keys_and_ajaxdata() {
        let html = r#"
<script>
var ajaxdata = 'AJAXDATA_FROM_VAR';
var info = { 'action': 'downprocess', 'sign': 'QUOTED_SIGN', 'websignkey': 'KEY_IN_OBJ' };
</script>
<input name="file" value="123456" />
"#;
        let share = parse_share_page(html, "https://wwi.lanzoup.com/i123").expect("引号键必须可解析");
        assert_eq!(share.sign, "QUOTED_SIGN");
        assert_eq!(share.websignkey.as_deref(), Some("KEY_IN_OBJ"));
        assert_eq!(share.signs.as_deref(), Some("AJAXDATA_FROM_VAR"));
    }

    // 风险：iframe 域名校验缺失会把解析器变成任意站点代理；同源 iframe 没跟进则新版页面拿不到参数。
    #[test]
    fn guards_iframe_hosts() {
        let html = r#"<iframe src="/tmp_download.html?x=1"></iframe>"#;
        let url = iframe_url(html, "https://wwaxl.lanzouc.com/iabc", "wwaxl.lanzouc.com")
            .expect("同源 iframe 必须识别")
            .expect("必须返回 iframe 地址");
        assert_eq!(url, "https://wwaxl.lanzouc.com/tmp_download.html?x=1");
        let err = iframe_url(
            r#"<iframe src="https://evil.example/page"></iframe>"#,
            "https://wwaxl.lanzouc.com/iabc",
            "wwaxl.lanzouc.com",
        )
        .unwrap_err();
        assert_eq!(err.code, "LAUNCHER_NETDISK_PARSE_FAILED");
    }

    // 风险：acw_sc__v2 重排/异或写错，下载节点会一直返回人机校验页，直链永远拿不到。
    #[test]
    fn computes_acw_challenge_cookie() {
        let body = r#"<script>var arg1='0123456789ABCDEF0123456789abcdef01234567';</script>"#;
        assert_eq!(
            challenge_cookie(body).as_deref(),
            Some("d2c7186598ab1a508a4f6064e4fa746323ab17c6")
        );
        assert_eq!(challenge_cookie("<html>no challenge</html>"), None);
        assert_eq!(
            challenge_cookie("var arg1='nothex';"),
            None
        );
    }

    #[test]
    fn cookie_jar_replaces_same_name() {
        let mut jar = vec!["down_ip=1".to_string(), "acw_sc__v2=old".to_string()];
        store_cookie(&mut jar, "acw_sc__v2=new");
        assert_eq!(jar, vec!["down_ip=1".to_string(), "acw_sc__v2=new".to_string()]);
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
