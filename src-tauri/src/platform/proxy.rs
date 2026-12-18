//! 代理环境解析：把用户机器上所有合法的出网配置收敛成统一的 `ProxyEnv`。
//!
//! 为什么需要它：资源管理器启动的进程没有 proxy 环境变量；而用户的网络环境可能是——
//! 1. 显式环境变量（`HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY`，大小写都认）；
//! 2. Windows 手动系统代理（注册表 `Internet Settings`：`ProxyEnable` / `ProxyServer` / `ProxyOverride`）；
//! 3. PAC 脚本 / WPAD 自动检测（交给 WinHTTP 解析，不引入 JS 引擎）；
//! 4. 完全没有代理（直连）。
//!
//! Go 伴随进程的 `http.ProxyFromEnvironment` 只认环境变量，reqwest 默认也只认环境变量；
//! 这里统一解析后分别注入子进程环境 / reqwest 自定义代理，任何一条路都不能假设唯一形态。

use std::collections::BTreeMap;

/// 规范化后的代理配置（一条网络出口）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyEnv {
    pub http: Option<String>,
    pub https: Option<String>,
    pub no_proxy: Option<String>,
}

impl ProxyEnv {
    pub fn is_empty(&self) -> bool {
        self.http.is_none() && self.https.is_none()
    }

    /// 由单个代理 URL 构造（PAC 返回的是「这个目标 URL 走哪个代理」，HTTP/HTTPS 共用）。
    pub fn from_url(url: String, no_proxy: Option<String>) -> Self {
        Self {
            http: Some(url.clone()),
            https: Some(url),
            no_proxy,
        }
    }

    fn for_scheme(&self, scheme: &str) -> Option<&str> {
        match scheme {
            "https" => self.https.as_deref().or(self.http.as_deref()),
            "http" => self.http.as_deref().or(self.https.as_deref()),
            _ => None,
        }
    }

    /// 注入子进程环境：Go 的 `http.ProxyFromEnvironment` 只认 `HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY`，
    /// 不认 `ALL_PROXY`，所以这里展开成具体变量。
    pub fn to_child_env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        if let Some(url) = &self.http {
            env.insert("HTTP_PROXY".to_string(), url.clone());
        }
        if let Some(url) = &self.https {
            env.insert("HTTPS_PROXY".to_string(), url.clone());
        }
        if let Some(no) = &self.no_proxy {
            env.insert("NO_PROXY".to_string(), no.clone());
        }
        env
    }
}

/// 某条系统代理配置对目标 URL 的判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemProxyDecision {
    /// PAC/WPAD 明确要求直连。
    Direct,
    /// 走代理。
    Forward(ProxyEnv),
}

fn non_empty_env(names: &[&str]) -> Option<String> {
    for name in names {
        if let Ok(value) = std::env::var(name) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// 读取显式代理环境变量（大小写都认）；`ALL_PROXY` 补齐缺失的 HTTP/HTTPS 项。
pub fn env_proxy() -> Option<ProxyEnv> {
    let all = non_empty_env(&["ALL_PROXY", "all_proxy"]);
    let http = non_empty_env(&["HTTP_PROXY", "http_proxy"]).or_else(|| all.clone());
    let https = non_empty_env(&["HTTPS_PROXY", "https_proxy"]).or_else(|| all);
    if http.is_none() && https.is_none() {
        return None;
    }
    let no_proxy = non_empty_env(&["NO_PROXY", "no_proxy"]);
    Some(ProxyEnv {
        http,
        https,
        no_proxy,
    })
}

/// Windows 手动系统代理（注册表 `ProxyEnable=1` 时的 `ProxyServer` / `ProxyOverride`）。
/// 纯注册表读取，零延迟；没有配置或已关闭返回 `None`。
pub fn manual_system_proxy() -> Option<ProxyEnv> {
    imp::manual_system_proxy()
}

/// PAC / WPAD 对目标 URL 的判定（WinHTTP 解析，结果短时缓存）。没开自动配置返回 `None`。
pub fn auto_system_proxy(target: &str) -> Option<SystemProxyDecision> {
    imp::auto_system_proxy(target)
}

/// 给 reqwest 自定义代理用的按请求解析（调用方已 `.no_proxy()` 关掉 reqwest 自带的自动代理）：
/// 顺序与伴随进程一致——显式环境代理 → 手动系统代理 → PAC/WPAD → 直连；`None` 即直连。
pub fn proxy_url_for(target: &str) -> Option<String> {
    let (scheme, host) = target_scheme_host(target)?;
    if let Some(env) = env_proxy() {
        if let Some(no_proxy) = env.no_proxy.as_deref() {
            // 显式 NO_PROXY 是用户的硬约束：命中就直连，不再落到后面的系统代理。
            if host_matches_no_proxy(&host, no_proxy) {
                return None;
            }
        }
        if let Some(url) = proxy_url_for_env(&env, &scheme) {
            if candidate_reachable(&env) {
                return Some(url);
            }
        }
    }
    if let Some(manual) = manual_system_proxy() {
        let bypassed = manual
            .no_proxy
            .as_deref()
            .is_some_and(|no_proxy| host_matches_no_proxy(&host, no_proxy));
        if !bypassed {
            if let Some(url) = proxy_url_for_env(&manual, &scheme) {
                if candidate_reachable(&manual) {
                    return Some(url);
                }
            }
        }
    }
    match auto_system_proxy(target) {
        Some(SystemProxyDecision::Forward(env)) => {
            if env
                .no_proxy
                .as_deref()
                .is_some_and(|no_proxy| host_matches_no_proxy(&host, no_proxy))
            {
                return None;
            }
            let url = proxy_url_for_env(&env, &scheme)?;
            candidate_reachable(&env).then_some(url)
        }
        // PAC 明确 DIRECT 或没有自动配置：直连。
        _ => None,
    }
}

fn proxy_url_for_env(env: &ProxyEnv, scheme: &str) -> Option<String> {
    let url = env.for_scheme(scheme)?.to_string();
    // 支持 http(s) 与 socks（reqwest 已启用 `socks` feature）；未知协议跳过，继续看后面的候选/直连。
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("socks4://")
        || lower.starts_with("socks4a://")
        || lower.starts_with("socks5://")
        || lower.starts_with("socks5h://")
    {
        Some(url)
    } else {
        None
    }
}

/// 这条代理配置是否值得尝试：本地回环端口的代理先做一次 TCP 探测，
/// 端口没开（Clash 已退出但系统代理/环境变量残留）直接跳过，避免把请求送去死端口；
/// 远端代理不做探测，交给真实请求的超时与上层重试。
pub fn candidate_reachable(env: &ProxyEnv) -> bool {
    let mut seen: Vec<&str> = Vec::new();
    for url in [env.http.as_deref(), env.https.as_deref()]
        .into_iter()
        .flatten()
    {
        if seen.contains(&url) {
            continue;
        }
        seen.push(url);
        if !loopback_proxy_reachable(url) {
            return false;
        }
    }
    true
}

fn loopback_proxy_reachable(url: &str) -> bool {
    let Some((host, port)) = parse_proxy_endpoint(url) else {
        return true;
    };
    let host = host.trim_matches(['[', ']']).to_string();
    let addr = if host.eq_ignore_ascii_case("localhost") {
        std::net::SocketAddr::from(([127, 0, 0, 1], port))
    } else {
        let Ok(ip) = host.parse::<std::net::IpAddr>() else {
            return true;
        };
        if !ip.is_loopback() {
            return true;
        }
        std::net::SocketAddr::new(ip, port)
    };
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(250)).is_ok()
}

fn parse_proxy_endpoint(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let authority = rest.split('/').next().unwrap_or(rest);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, tail) = bracketed.split_once(']')?;
        let port = tail.strip_prefix(':')?.parse().ok()?;
        return Some((host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => Some((host.to_string(), port.parse().ok()?)),
        None => {
            let port = match scheme.to_ascii_lowercase().as_str() {
                "https" => 443,
                "socks" | "socks5" | "socks5h" => 1080,
                _ => 80,
            };
            Some((authority.to_string(), port))
        }
    }
}

/// 拆出目标 URL 的 scheme 与 host（不依赖 url crate）。
fn target_scheme_host(target: &str) -> Option<(String, String)> {
    let (scheme, rest) = target.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        authority
            .rsplit_once(':')
            .map(|(host, _)| host)
            .unwrap_or(authority)
    };
    Some((scheme.to_ascii_lowercase(), host.to_ascii_lowercase()))
}

/// 把 Windows `ProxyServer` 文本解析成按协议区分的代理 URL。
///
/// 支持裸 `host:port`，以及 `http=host:port;https=host:port;socks=host:port`。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_proxy_server(raw: &str) -> ProxyEnv {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ProxyEnv::default();
    }
    if !trimmed.contains('=') {
        let url = normalize_proxy_url(trimmed);
        return ProxyEnv::from_url(url, None);
    }
    let mut http = None;
    let mut https = None;
    let mut socks = None;
    for entry in trimmed.split(';') {
        let Some((scheme, addr)) = entry.split_once('=') else {
            continue;
        };
        let addr = addr.trim();
        if addr.is_empty() {
            continue;
        }
        match scheme.trim().to_ascii_lowercase().as_str() {
            "https" => https = Some(normalize_proxy_url(addr)),
            "http" => http = Some(normalize_proxy_url(addr)),
            "socks" => socks = Some(normalize_socks_url(addr)),
            _ => {}
        }
    }
    let http_url = http.or_else(|| socks.clone());
    let https_url = https.or(http_url.clone());
    ProxyEnv {
        http: http_url,
        https: https_url,
        no_proxy: None,
    }
}

fn normalize_proxy_url(addr: &str) -> String {
    let lower = addr.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("socks") {
        addr.to_string()
    } else {
        format!("http://{addr}")
    }
}

fn normalize_socks_url(addr: &str) -> String {
    let lower = addr.to_ascii_lowercase();
    if lower.starts_with("socks") {
        addr.to_string()
    } else {
        format!("socks5://{addr}")
    }
}

/// 解析 PAC 返回的代理串（`PROXY host:port; DIRECT`、`SOCKS5 host:port` 等）。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_pac_proxy_list(raw: &str, bypass: &str) -> Option<SystemProxyDecision> {
    let mut proxy_url: Option<String> = None;
    let mut socks_url: Option<String> = None;
    let mut saw_direct = false;
    for token in raw.split(';') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if token.eq_ignore_ascii_case("DIRECT") {
            saw_direct = true;
            continue;
        }
        let (kind, addr) = match token.split_once(char::is_whitespace) {
            Some((kind, rest)) => (kind.trim().to_ascii_uppercase(), rest.trim().to_string()),
            None => ("PROXY".to_string(), token.to_string()),
        };
        if addr.is_empty() {
            continue;
        }
        match kind.as_str() {
            "DIRECT" => saw_direct = true,
            "PROXY" | "HTTP" => {
                if proxy_url.is_none() {
                    proxy_url = Some(normalize_proxy_url(&addr));
                }
            }
            "HTTPS" | "SSL" => {
                if proxy_url.is_none() {
                    proxy_url = Some(format!("https://{}", addr.trim_start_matches("https://")));
                }
            }
            "SOCKS" | "SOCKS4" | "SOCKS5" => {
                if socks_url.is_none() {
                    socks_url = Some(normalize_socks_url(&addr));
                }
            }
            _ => {}
        }
    }
    let chosen = proxy_url.or(socks_url);
    if let Some(url) = chosen {
        let no_proxy = parse_proxy_override(bypass);
        return Some(SystemProxyDecision::Forward(ProxyEnv::from_url(
            url, no_proxy,
        )));
    }
    if saw_direct || raw.trim().is_empty() {
        return Some(SystemProxyDecision::Direct);
    }
    None
}

/// 把 Windows `ProxyOverride`（分号/逗号分隔，支持 `127.*`、`*.example.com`、`<local>`）
/// 转成 NO_PROXY 列表（逗号分隔）。不认识的模式原样保留（域名后缀 / 精确 IP）。
pub fn parse_proxy_override(raw: &str) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in raw.split([';', ',']) {
        let entry = entry.trim();
        if entry.is_empty() || entry.eq_ignore_ascii_case("<local>") {
            continue;
        }
        let converted = wildcard_ipv4_to_cidr(entry)
            .unwrap_or_else(|| entry.trim_start_matches("*.").to_string());
        if !converted.is_empty() && !out.contains(&converted) {
            out.push(converted);
        }
    }
    (!out.is_empty()).then(|| out.join(","))
}

/// `127.*` / `10.*` / `192.168.*` 这类 Windows 通配写法转成 CIDR；
/// 不是 IPv4 通配时返回 `None`，交给按域名处理。
fn wildcard_ipv4_to_cidr(value: &str) -> Option<String> {
    let parts: Vec<&str> = value.split('.').collect();
    let wildcard = parts.iter().position(|part| *part == "*")?;
    if wildcard == 0 || wildcard > 3 || parts[wildcard..].iter().any(|part| *part != "*") {
        return None;
    }
    let mut octets = [0u8; 4];
    for (index, part) in parts[..wildcard].iter().enumerate() {
        octets[index] = part.parse().ok()?;
    }
    Some(format!(
        "{}.{}.{}.{}/{}",
        octets[0],
        octets[1],
        octets[2],
        octets[3],
        wildcard * 8
    ))
}

fn host_matches_no_proxy(host: &str, no_proxy: &str) -> bool {
    let host = host
        .trim_matches(|ch| ch == '[' || ch == ']')
        .to_ascii_lowercase();
    if host == "localhost" || host == "127.0.0.1" || host == "::1" {
        return true;
    }
    let host_ip: Option<std::net::IpAddr> = host.parse().ok();
    for raw in no_proxy.split([',', ';']) {
        let entry = raw.trim().to_ascii_lowercase();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        if let Some((network, bits)) = parse_ipv4_cidr(&entry) {
            if let Some(std::net::IpAddr::V4(addr)) = host_ip {
                if ipv4_in_cidr(addr, network, bits) {
                    return true;
                }
            }
            continue;
        }
        let entry = entry.trim_start_matches("*.").trim_start_matches('.');
        if host == entry || host.ends_with(&format!(".{entry}")) {
            return true;
        }
        if let Some(ip) = entry.parse::<std::net::IpAddr>().ok() {
            if host_ip == Some(ip) {
                return true;
            }
        }
    }
    false
}

fn parse_ipv4_cidr(entry: &str) -> Option<(std::net::Ipv4Addr, u32)> {
    let (ip, bits) = entry.split_once('/')?;
    let ip: std::net::Ipv4Addr = ip.parse().ok()?;
    let bits: u32 = bits.parse().ok()?;
    (bits <= 32).then_some((ip, bits))
}

fn ipv4_in_cidr(addr: std::net::Ipv4Addr, network: std::net::Ipv4Addr, bits: u32) -> bool {
    if bits == 0 {
        return true;
    }
    let mask = u32::MAX << (32 - bits);
    (u32::from(addr) & mask) == (u32::from(network) & mask)
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{GlobalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpGetIEProxyConfigForCurrentUser, WinHttpGetProxyForUrl,
        WinHttpOpen, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_NAMED_PROXY,
        WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_AUTOPROXY_AUTO_DETECT, WINHTTP_AUTOPROXY_CONFIG_URL,
        WINHTTP_AUTOPROXY_OPTIONS, WINHTTP_AUTO_DETECT_TYPE_DHCP, WINHTTP_AUTO_DETECT_TYPE_DNS_A,
        WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_PROXY_INFO,
    };
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    };

    use super::{
        parse_pac_proxy_list, parse_proxy_override, parse_proxy_server, ProxyEnv,
        SystemProxyDecision,
    };

    const INTERNET_SETTINGS: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
    const PAC_CACHE_TTL: Duration = Duration::from_secs(30);

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_dword(name: &str) -> Option<u32> {
        let subkey = wide(INTERNET_SETTINGS);
        let value = wide(name);
        let mut data: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: 两个字符串以 NUL 结尾且在整个调用期间存活；`data`/`size` 指向本函数栈变量，
        // 类型与 `RRF_RT_REG_DWORD` 一致。
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast(),
                &mut size,
            )
        };
        (rc == ERROR_SUCCESS && size == 4).then_some(data)
    }

    fn read_string(name: &str) -> Option<String> {
        let subkey = wide(INTERNET_SETTINGS);
        let value = wide(name);
        let mut size: u32 = 0;
        // 第一次只取所需字节数（含结尾 NUL）。
        // SAFETY: `size` 是本函数栈变量且类型正确；空指针表示只查询大小。
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if rc != ERROR_SUCCESS || size == 0 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let mut size_bytes = (buf.len() * 2) as u32;
        // SAFETY: `buf` 按上面查询到的字节数分配，`size_bytes` 与之匹配。
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size_bytes,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|&ch| ch == 0).unwrap_or(buf.len());
        String::from_utf16(&buf[..len]).ok()
    }

    /// 复制并释放 WinHTTP / GlobalAlloc 分配的宽字符串。
    fn take_wide_string(ptr: *mut u16) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        // SAFETY: WinHTTP 返回的是以 NUL 结尾的宽字符串；给个上限防异常指针失控。
        unsafe {
            while len < 32_768 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16(slice).ok();
            let _ = GlobalFree(ptr.cast());
            text
        }
    }

    fn free_wide(ptr: *mut u16) {
        if !ptr.is_null() {
            // SAFETY: 仅释放 WinHTTP 分配且尚未释放的指针。
            unsafe {
                let _ = GlobalFree(ptr.cast());
            }
        }
    }

    struct IeConfig {
        auto_detect: bool,
        auto_config_url: Option<String>,
    }

    fn read_ie_config() -> Option<IeConfig> {
        let mut config: WINHTTP_CURRENT_USER_IE_PROXY_CONFIG = unsafe { std::mem::zeroed() };
        // SAFETY: `config` 是栈上结构体；成功时 WinHTTP 写入需由调用方释放的指针。
        let ok = unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut config) };
        if ok == 0 {
            return None;
        }
        let auto_detect = config.fAutoDetect != 0;
        let auto_config_url = take_wide_string(config.lpszAutoConfigUrl);
        free_wide(config.lpszProxy);
        free_wide(config.lpszProxyBypass);
        Some(IeConfig {
            auto_detect,
            auto_config_url,
        })
    }

    fn cache_key(target: &str) -> String {
        let (scheme, rest) = target.split_once("://").unwrap_or(("https", target));
        let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        format!(
            "{}://{}",
            scheme.to_ascii_lowercase(),
            authority.to_ascii_lowercase()
        )
    }

    type PacCache = HashMap<String, (Instant, Option<SystemProxyDecision>)>;
    static PAC_CACHE: OnceLock<Mutex<PacCache>> = OnceLock::new();

    fn cached_auto_proxy(
        target: &str,
        pac_url: Option<&str>,
        auto_detect: bool,
    ) -> Option<SystemProxyDecision> {
        let key = format!(
            "{}|{}|{}",
            pac_url.unwrap_or(""),
            auto_detect,
            cache_key(target)
        );
        let cache = PAC_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        {
            let guard = cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((at, result)) = guard.get(&key) {
                if at.elapsed() < PAC_CACHE_TTL {
                    return result.clone();
                }
            }
        }
        let resolved = resolve_auto_proxy(pac_url, auto_detect, target);
        let mut guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() > 256 {
            guard.clear();
        }
        guard.insert(key, (Instant::now(), resolved.clone()));
        resolved
    }

    pub(super) fn resolve_auto_proxy(
        pac_url: Option<&str>,
        auto_detect: bool,
        target: &str,
    ) -> Option<SystemProxyDecision> {
        let agent = wide("BakaLauncher/0.1");
        // SAFETY: 代理参数为空指针表示不预设代理，仅用会话解析 PAC。
        let session = unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
        if session.is_null() {
            return None;
        }
        // SAFETY: session 是本函数刚成功打开的句柄。
        unsafe {
            WinHttpSetTimeouts(session, 3000, 3000, 3000, 5000);
        }
        let mut options: WINHTTP_AUTOPROXY_OPTIONS = unsafe { std::mem::zeroed() };
        if pac_url.is_some() {
            options.dwFlags |= WINHTTP_AUTOPROXY_CONFIG_URL;
        }
        if auto_detect || pac_url.is_none() {
            options.dwFlags |= WINHTTP_AUTOPROXY_AUTO_DETECT;
            options.dwAutoDetectFlags =
                WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
        }
        options.fAutoLogonIfChallenged = 1;
        let pac_wide = pac_url.map(wide);
        if let Some(pac) = &pac_wide {
            options.lpszAutoConfigUrl = pac.as_ptr();
        }
        let target_wide = wide(target);
        let mut info: WINHTTP_PROXY_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: 所有指针都在调用期间存活；成功时 info 里的字符串由下面释放。
        let ok = unsafe {
            WinHttpGetProxyForUrl(session, target_wide.as_ptr(), &mut options, &mut info)
        };
        let decision = if ok != 0 {
            match info.dwAccessType {
                WINHTTP_ACCESS_TYPE_NAMED_PROXY => {
                    let proxy = take_wide_string(info.lpszProxy);
                    let bypass = take_wide_string(info.lpszProxyBypass);
                    parse_pac_proxy_list(
                        proxy.as_deref().unwrap_or(""),
                        bypass.as_deref().unwrap_or(""),
                    )
                }
                WINHTTP_ACCESS_TYPE_NO_PROXY => {
                    free_wide(info.lpszProxy);
                    free_wide(info.lpszProxyBypass);
                    Some(SystemProxyDecision::Direct)
                }
                _ => {
                    free_wide(info.lpszProxy);
                    free_wide(info.lpszProxyBypass);
                    None
                }
            }
        } else {
            free_wide(info.lpszProxy);
            free_wide(info.lpszProxyBypass);
            None
        };
        // SAFETY: session 不再使用，关闭一次。
        unsafe {
            WinHttpCloseHandle(session);
        }
        decision
    }

    pub fn manual_system_proxy() -> Option<ProxyEnv> {
        if read_dword("ProxyEnable") != Some(1) {
            return None;
        }
        let server = read_string("ProxyServer")?;
        let mut env = parse_proxy_server(&server);
        if env.is_empty() {
            return None;
        }
        env.no_proxy = read_string("ProxyOverride")
            .as_deref()
            .and_then(parse_proxy_override);
        Some(env)
    }

    pub fn auto_system_proxy(target: &str) -> Option<SystemProxyDecision> {
        let ie = read_ie_config()?;
        if !ie.auto_detect && ie.auto_config_url.is_none() {
            return None;
        }
        cached_auto_proxy(target, ie.auto_config_url.as_deref(), ie.auto_detect)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{ProxyEnv, SystemProxyDecision};

    pub fn manual_system_proxy() -> Option<ProxyEnv> {
        None
    }

    pub fn auto_system_proxy(_target: &str) -> Option<SystemProxyDecision> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：ProxyServer 的按协议分段写法解析错，HTTPS 走到错误的代理或干脆直连。
    #[test]
    fn proxy_server_variants_parse_by_scheme() {
        let bare = parse_proxy_server("127.0.0.1:7890");
        assert_eq!(bare.http.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(bare.https.as_deref(), Some("http://127.0.0.1:7890"));

        let split = parse_proxy_server("http=127.0.0.1:7891;https=127.0.0.1:7892");
        assert_eq!(split.http.as_deref(), Some("http://127.0.0.1:7891"));
        assert_eq!(split.https.as_deref(), Some("http://127.0.0.1:7892"));

        let http_only = parse_proxy_server("http=127.0.0.1:7891");
        assert_eq!(http_only.https.as_deref(), Some("http://127.0.0.1:7891"));

        let socks = parse_proxy_server("socks=127.0.0.1:1080");
        assert_eq!(socks.http.as_deref(), Some("socks5://127.0.0.1:1080"));
        assert_eq!(socks.https.as_deref(), Some("socks5://127.0.0.1:1080"));

        assert!(parse_proxy_server("  ").is_empty());
    }

    // 风险：ProxyOverride 的 Windows 通配写法原样塞进 NO_PROXY，本地/内网地址被错误送回代理。
    #[test]
    fn proxy_override_converts_to_no_proxy_list() {
        let got = parse_proxy_override("localhost;127.*;10.*;*.example.com;<local>").unwrap();
        assert_eq!(got, "localhost,127.0.0.0/8,10.0.0.0/8,example.com");
        assert_eq!(parse_proxy_override("<local>"), None);
        assert_eq!(parse_proxy_override(""), None);
    }

    // 风险：PAC 返回串解析错（PROXY/DIRECT/SOCKS 混排），有 PAC 的用户全部走错出口。
    #[test]
    fn pac_proxy_list_parses_forward_and_direct() {
        match parse_pac_proxy_list("PROXY 127.0.0.1:7890; DIRECT", "") {
            Some(SystemProxyDecision::Forward(env)) => {
                assert_eq!(env.https.as_deref(), Some("http://127.0.0.1:7890"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            parse_pac_proxy_list("DIRECT", ""),
            Some(SystemProxyDecision::Direct)
        );
        match parse_pac_proxy_list("SOCKS5 127.0.0.1:1080", "") {
            Some(SystemProxyDecision::Forward(env)) => {
                assert_eq!(env.https.as_deref(), Some("socks5://127.0.0.1:1080"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    // 风险：NO_PROXY 的 CIDR / 域名后缀匹配错，内网或显式绕过域名被硬塞进代理。
    #[test]
    fn no_proxy_matching_handles_cidr_and_suffix() {
        assert!(!host_matches_no_proxy(
            "g.api.mega.co.nz",
            "localhost,127.0.0.0/8"
        ));
        assert!(host_matches_no_proxy("192.168.1.20", "192.168.0.0/16"));
        assert!(host_matches_no_proxy("sub.example.com", "example.com"));
        assert!(host_matches_no_proxy("localhost", ""));
        assert!(!host_matches_no_proxy(
            "g.api.mega.co.nz",
            "localhost,10.0.0.0/8"
        ));
        assert!(!host_matches_no_proxy("notexample.com", "example.com"));
    }

    // 风险：Clash 退出后本地代理端口已关闭但系统代理残留，不探测就会把所有请求送去死端口。
    #[test]
    fn candidate_reachable_probes_loopback_ports() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let env = ProxyEnv::from_url(format!("http://127.0.0.1:{port}"), None);
        assert!(candidate_reachable(&env));
        drop(listener);
        assert!(!candidate_reachable(&env));
        // 远端代理不做阻塞探测，始终视为可尝试。
        let remote = ProxyEnv::from_url("http://203.0.113.1:7890".to_string(), None);
        assert!(candidate_reachable(&remote));
    }
}

/// 用本机回环的假 PAC 服务验证 WinHTTP 自动代理解析整条链路（不访问外网）。
#[cfg(all(test, windows))]
mod pac_tests {
    use super::{imp, SystemProxyDecision};

    fn serve_pac(body: &'static str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ns-proxy-autoconfig\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        format!("http://{addr}/proxy.pac")
    }

    // 风险：PAC 用户的代理脚本解析（WinHTTP FFI / 返回串）断了，所有请求都直连失败。
    #[test]
    fn pac_script_resolves_to_forward_proxy() {
        let pac = serve_pac(
            "function FindProxyForURL(url, host) { return \"PROXY 127.0.0.1:7890; DIRECT\"; }",
        );
        let decision = imp::resolve_auto_proxy(Some(&pac), false, "https://g.api.mega.co.nz/");
        match decision {
            Some(SystemProxyDecision::Forward(env)) => {
                assert_eq!(env.https.as_deref(), Some("http://127.0.0.1:7890"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    // 风险：PAC 明确返回 DIRECT 时仍被当成走代理，或解析失败回落到错误出口。
    #[test]
    fn pac_script_resolves_to_direct() {
        let pac = serve_pac("function FindProxyForURL(url, host) { return \"DIRECT\"; }");
        let decision = imp::resolve_auto_proxy(Some(&pac), false, "https://g.api.mega.co.nz/");
        assert_eq!(decision, Some(SystemProxyDecision::Direct));
    }
}
