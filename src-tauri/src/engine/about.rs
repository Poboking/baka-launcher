//! 关于卡上的远端项目数据：GitHub Star 数。
//!
//! 不走 `api.github.com`：匿名 60 次/小时，共享出口 IP 实测已被打到 403（同 update / catalog）。
//! 直接取仓库页面内嵌的 `stargazerCount`；解析不到就返回错误，由前端静默隐藏数字——
//! 关于页不因为一个展示字段变成错误面。

use std::time::Duration;

use serde::Serialize;

use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::download;

/// 项目仓库页面。与 `SettingsView.tsx` 的 `REPO` 是同一个地址。
const REPO_PAGE_URL: &str = "https://github.com/Poboking/baka-launcher";
/// 页面实测约 250 KB；2 MiB 留足模板改版余量，又不至于把被劫持的响应整包读进内存。
const MAX_REPO_PAGE_BYTES: usize = 2 * 1024 * 1024;
/// 展示字段，不值得让玩家等：超时就当取不到。
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const MARKER: &str = "\"stargazerCount\":";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoStarsDto {
    pub count: u64,
}

/// 从仓库页面 HTML 里取 `"stargazerCount":N` 的 N。
///
/// 页面内嵌 JSON 里该字段可能出现多次（侧栏两份数据），值相同，取第一处即可。
pub fn parse_stargazer_count(html: &str) -> Option<u64> {
    let rest = html.split(MARKER).nth(1)?.trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    rest[..end].parse::<u64>().ok()
}

pub async fn fetch_repo_stars() -> LauncherResult<RepoStarsDto> {
    // 进程入口已装过 provider；这里再兜一次，漏装的代价是 panic 而不是一条错误。
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = crate::engine::http::with_system_proxy(reqwest::Client::builder())
        .user_agent("baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)")
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(|err| internal("创建项目数据客户端失败").detail(err.to_string()))?;
    let bytes = download::read_bounded_bytes(&client, REPO_PAGE_URL, MAX_REPO_PAGE_BYTES, None)
        .await
        .map_err(|err| {
            LauncherErrorDto::new(ErrorCode::SourceNetwork, "无法获取项目 Star 数")
                .detail(format!("{REPO_PAGE_URL}：{err}"))
        })?;
    let html = String::from_utf8_lossy(&bytes);
    let count = parse_stargazer_count(&html).ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::SourceNetwork, "无法获取项目 Star 数")
            .detail(format!("{REPO_PAGE_URL} 页面里没有 stargazerCount"))
    })?;
    Ok(RepoStarsDto { count })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 风险：GitHub 页面内嵌 JSON 的空白/字段顺序变化时解析出错误数字或误读邻字段。
    #[test]
    fn parse_stargazer_count_reads_only_its_own_field() {
        let html = r#"{"watcherCount":9,"sidebar":{"stargazerCount":1234,"forksCount":3}}"#;
        assert_eq!(parse_stargazer_count(html), Some(1234));
        assert_eq!(parse_stargazer_count("{\"stargazerCount\": 42 }"), Some(42));
        // 缺字段 / 字段值为 null / 溢出都不能硬凑一个数字出来。
        assert_eq!(parse_stargazer_count(r#"{"watcherCount":9}"#), None);
        assert_eq!(parse_stargazer_count(r#""stargazerCount":null"#), None);
        assert_eq!(
            parse_stargazer_count(r#""stargazerCount":99999999999999999999999"#),
            None
        );
    }
}
