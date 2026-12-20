//! 出站 HTTP 客户端的统一代理配置。
//!
//! reqwest 自带的自动代理只认环境变量；这里关掉它（`.no_proxy()`），换成按目标 URL
//! 解析的自定义代理：环境代理 → 手动系统代理 → PAC/WPAD → 直连，并应用绕过列表、
//! 跳过已关闭的本地代理端口。所有 `reqwest::Client` 都经此构建，行为与伴随进程一致。

/// 给任意 `reqwest::ClientBuilder` 挂上统一的出口解析（含环境代理 / 系统代理 / PAC）。
pub fn with_system_proxy(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    builder.no_proxy().proxy(custom_proxy())
}

/// 同口径的阻塞版：gix 的 reqwest 后端用 `reqwest::blocking::ClientBuilder`。
pub(crate) fn with_system_proxy_blocking(
    builder: reqwest::blocking::ClientBuilder,
) -> reqwest::blocking::ClientBuilder {
    builder.no_proxy().proxy(custom_proxy())
}

fn custom_proxy() -> reqwest::Proxy {
    reqwest::Proxy::custom(|url| {
        crate::platform::proxy::proxy_url_for(url.as_str())
            .and_then(|raw| reqwest::Url::parse(&raw).ok())
    })
}
