//! era 宇宙 wiki 的 release 清单（catalog）。
//!
//! 只做一件事：把 wiki 的展示页变成稳定的结构化清单，落一份缓存。
//! 链接是否还活着、包能不能装，留给安装阶段再验；这里不替玩家做可用性承诺。
//!
//! 结构对不上时**不猜**：缺字段的条目照样返回，同时进 `warnings`，让前端能显示
//! "这条缺下载地址"，而不是整页解析失败。

use std::path::PathBuf;

use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

use super::paths::LauncherLayout;
use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

const SOURCE: &str = "https://erag.eu.org/touhou/";
const SERIES: &str = "touhou";
const MAX_HTML_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntryDto {
    pub id: String,
    pub name: String,
    pub version: Option<String>,
    pub author: Option<String>,
    pub description: String,
    pub file_name: Option<String>,
    pub size: Option<String>,
    pub updated_at: Option<String>,
    pub download_url: Option<String>,
    pub sha1: Option<String>,
    pub commit_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPageDto {
    pub source: String,
    pub series: String,
    pub fetched_at: String,
    pub etag: Option<String>,
    pub entries: Vec<CatalogEntryDto>,
    pub warnings: Vec<String>,
}

fn fail(message: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::Internal, message)
}

fn cache_path(layout: &LauncherLayout) -> PathBuf {
    layout.root().join("catalog").join(format!("{SERIES}.json"))
}

fn read_cache(layout: &LauncherLayout) -> Option<CatalogPageDto> {
    let raw = std::fs::read(cache_path(layout)).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_cache(layout: &LauncherLayout, page: &CatalogPageDto) -> LauncherResult<()> {
    let path = cache_path(layout);
    let dir = path.parent().ok_or_else(|| fail("catalog 缓存路径无效"))?;
    std::fs::create_dir_all(dir).map_err(|e| fail(format!("创建 catalog 目录失败：{e}")))?;
    let bytes = serde_json::to_vec_pretty(page).map_err(|e| fail(format!("序列化 catalog 失败：{e}")))?;
    std::fs::write(&path, &bytes).map_err(|e| fail(format!("写入 catalog 缓存失败：{e}")))?;
    Ok(())
}

fn text_of(node: scraper::ElementRef<'_>, selector: &Selector) -> Option<String> {
    let text = node
        .select(selector)
        .next()?
        .text()
        .collect::<String>()
        .trim()
        .to_string();
    (!text.is_empty()).then_some(text)
}

fn slug(raw: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn id_of(name: &str, file: Option<&str>, index: usize) -> String {
    let from_file = file
        .and_then(|file| file.strip_suffix(".zip").or_else(|| file.strip_suffix(".ZIP")))
        .map(slug)
        .filter(|id| !id.is_empty());
    let from_name = slug(name);
    if let Some(id) = from_file.or((!from_name.is_empty()).then_some(from_name)) {
        return id;
    }
    format!("{SERIES}-{index}")
}

fn size_in(meta: &str) -> Option<String> {
    let spaced = meta.replace('(', " (").replace(')', ") ");
    let tokens: Vec<&str> = spaced.split_whitespace().collect();
    tokens.windows(2).find_map(|pair| {
        let unit = pair[1].trim_matches(|c: char| !c.is_ascii_alphabetic());
        matches!(unit, "B" | "KB" | "MB" | "GB")
            .then(|| format!("{} {}", pair[0].trim_matches('('), unit))
    })
}

fn download_in(button: Option<scraper::ElementRef<'_>>) -> Option<String> {
    let onclick = button?.attr("onclick")?;
    let start = onclick.find("window.open(\"")? + "window.open(\"".len();
    let rest = &onclick[start..];
    let end = rest.find('"')?;
    let url = rest[..end].trim();
    url.starts_with("http").then(|| url.to_string())
}

fn sha1_in(button: Option<scraper::ElementRef<'_>>) -> Option<String> {
    let title = button?.attr("title")?;
    let raw = title.trim().strip_prefix("sha1:")?.trim();
    (raw.len() == 40 && raw.chars().all(|c| c.is_ascii_hexdigit())).then(|| raw.to_ascii_lowercase())
}

/// 解析 wiki 页面。字段缺失不抛错，进 `warnings`。
pub fn parse(html: &str) -> Result<CatalogPageDto, String> {
    let document = Html::parse_document(html);
    let box_sel = Selector::parse("div.era-game-box").map_err(|e| e.to_string())?;
    let title_sel = Selector::parse("h3.era-game-title b").map_err(|e| e.to_string())?;
    let title_fallback = Selector::parse("h3.era-game-title").map_err(|e| e.to_string())?;
    let version_sel = Selector::parse("code.era-game-version").map_err(|e| e.to_string())?;
    let author_sel = Selector::parse("span.era-game-author").map_err(|e| e.to_string())?;
    let desc_sel = Selector::parse("div.era-game-desc").map_err(|e| e.to_string())?;
    let file_sel = Selector::parse("div.era-game-meta code").map_err(|e| e.to_string())?;
    let update_sel = Selector::parse("span.update-time").map_err(|e| e.to_string())?;
    let button_sel = Selector::parse("button[onclick]").map_err(|e| e.to_string())?;
    let link_sel = Selector::parse("a[href]").map_err(|e| e.to_string())?;

    let mut entries = Vec::new();
    let mut warnings = Vec::new();

    for (index, node) in document.select(&box_sel).enumerate() {
        let name = text_of(node, &title_sel)
            .or_else(|| text_of(node, &title_fallback))
            .unwrap_or_default();
        let file_name = text_of(node, &file_sel);
        let download_url = download_in(node.select(&button_sel).next());
        let sha1 = sha1_in(node.select(&button_sel).next());
        let meta_text = text_of(node, &Selector::parse("div.era-game-meta").unwrap())
            .unwrap_or_default();
        let updated_at = text_of(node, &update_sel).map(|text| {
            text.trim_start_matches("最后更新于").trim().to_string()
        });
        let commit_url = node
            .select(&link_sel)
            .filter_map(|link| link.attr("href"))
            .find(|href| href.contains("gitgud.io") || href.contains("github.com"))
            .map(str::to_string);

        let mut problems = Vec::new();
        if name.is_empty() {
            problems.push("缺名称");
        }
        if download_url.is_none() {
            problems.push("缺下载地址");
        }
        if sha1.is_none() {
            problems.push("缺 sha1");
        }
        if !problems.is_empty() {
            warnings.push(format!(
                "第 {} 条（{}）：{}",
                index + 1,
                if name.is_empty() { "未命名" } else { &name },
                problems.join("、")
            ));
        }

        entries.push(CatalogEntryDto {
            id: id_of(&name, file_name.as_deref(), index),
            name,
            version: text_of(node, &version_sel),
            author: text_of(node, &author_sel).or_else(|| {
                node.select(&author_sel)
                    .next()
                    .and_then(|span| span.attr("title"))
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string)
            }),
            description: text_of(node, &desc_sel).unwrap_or_default(),
            file_name,
            size: size_in(&meta_text),
            updated_at,
            download_url,
            sha1,
            commit_url,
        });
    }

    if entries.is_empty() {
        return Err("页面里没有找到任何游戏条目".to_string());
    }

    Ok(CatalogPageDto {
        source: SOURCE.to_string(),
        series: SERIES.to_string(),
        fetched_at: super::iso_now(),
        etag: None,
        entries,
        warnings,
    })
}

pub async fn page(layout: &LauncherLayout, force: bool) -> LauncherResult<CatalogPageDto> {
    let cached = read_cache(layout);
    if !force {
        if let Some(page) = cached.as_ref() {
            return Ok(page.clone());
        }
    }

    // `reqwest` 的 rustls 后端不带默认 provider，进程内只安一次。
    #[allow(deprecated)] // rustls 0.23 的 provider 安装入口尚未有稳定替代。
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder()
        .user_agent("baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)")
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| fail(format!("创建 HTTP 客户端失败：{e}")))?;

    let mut request = client.get(SOURCE);
    if let Some(etag) = cached.as_ref().and_then(|page| page.etag.as_deref()) {
        request = request.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    let response = request
        .send()
        .await
        .map_err(|e| fail(format!("抓取 wiki 失败：{e}")))?;

    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        return cached.ok_or_else(|| fail("服务器返回 304，但本地没有缓存"));
    }
    if !response.status().is_success() {
        return Err(fail(format!("抓取 wiki 失败：HTTP {}", response.status())));
    }
    if response.content_length().unwrap_or(0) > MAX_HTML_BYTES {
        return Err(fail("wiki 页面超过 4 MB，拒绝解析"));
    }

    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = response
        .text()
        .await
        .map_err(|e| fail(format!("读取 wiki 响应失败：{e}")))?;
    let mut page = parse(&body).map_err(fail)?;
    page.etag = etag;
    write_cache(layout, &page)?;
    Ok(page)
}

pub fn ensure_root(layout: &LauncherLayout) -> LauncherResult<()> {
    layout
        .ensure_root()
        .map_err(|e| fail(format!("初始化启动器目录失败：{}", e.message)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> CatalogPageDto {
        parse(include_str!("../../fixtures/catalog/touhou.html")).expect("fixture 必须能解析")
    }

    #[test]
    fn parses_known_wiki_fields() {
        let page = fixture();
        assert_eq!(page.entries.len(), 16, "东方向页面当前有 16 个条目");
        let game = page
            .entries
            .iter()
            .find(|entry| entry.name == "eraThe World")
            .expect("eraThe World 必须在清单里");
        assert_eq!(game.file_name.as_deref(), Some("eraTheWorld.zip"));
        assert_eq!(game.size.as_deref(), Some("88 MB"));
        assert_eq!(game.sha1.as_deref(), Some("c575bdbb2a9b9997f03e08f6e9b3072b52840bd5"));
        assert_eq!(
            game.download_url.as_deref(),
            Some("https://cdn.erag.eu.org/eraTheWorld.zip")
        );
        assert!(game.commit_url.as_deref().unwrap_or("").contains("37cb45cf"));
        assert_eq!(game.updated_at.as_deref(), Some("2022-08-24 13:42:25"));
    }

    #[test]
    fn missing_fields_become_warnings_not_failures() {
        let html = r#"
        <div class="era-game-box">
          <h3 class="era-game-title"><span><b>无链接的游戏</b></span></h3>
          <div class="era-game-desc">说明</div>
          <div class="era-game-meta"><span><code>no-link.zip</code> (1 MB)</span></div>
          <div class="era-game-content"></div>
        </div>"#;
        let page = parse(html).unwrap();
        assert_eq!(page.entries.len(), 1);
        assert!(page.entries[0].download_url.is_none());
        assert_eq!(page.warnings.len(), 1);
        assert!(page.warnings[0].contains("缺下载地址"));
    }

    #[test]
    fn empty_page_is_an_error() {
        assert!(parse("<html><body>没有条目</body></html>").is_err());
    }

    /// 真网络冒烟（默认不跑）：`cargo test --lib live_wiki -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_wiki_fetch_and_cache() {
        let root = std::env::temp_dir().join(format!("baka-catalog-{}", std::process::id()));
        let layout = LauncherLayout::new(&root);
        ensure_root(&layout).unwrap();

        let first = tauri::async_runtime::block_on(page(&layout, true)).expect("抓取 wiki");
        assert_eq!(first.entries.len(), 16);
        assert!(first.entries.iter().any(|entry| entry.name == "eraThe World"));

        let cached = tauri::async_runtime::block_on(page(&layout, false)).expect("读缓存");
        assert_eq!(cached.entries.len(), first.entries.len());
        assert_eq!(cached.fetched_at, first.fetched_at);

        let _ = std::fs::remove_dir_all(&root);
    }
}

