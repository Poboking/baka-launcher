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

/// 「中文 era 游戏全收录计划」的 gitgud 组：wiki 只挂了 16 个单 zip，
/// 组里还有 70 多个游戏仓（东方 / 同人 / 原创），每个都能直接取分支归档。
const GITGUD_GROUP: u32 = 45718;
const GITGUD_ROOT: &str = "https://gitgud.io";
/// 清单结构版本：v2 = 并入 era 宇宙群组 + 画蛇添足三变体。
const CATALOG_REVISION: u32 = 2;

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
    /// 多部件条目（画蛇添足的"代码 + 素材"分开托管）：按顺序下载、按 `into` 合并。
    /// 空 = 就是 `download_url` 那一个包。老缓存没有这个字段，`default` 兜住。
    #[serde(default)]
    pub parts: Vec<CatalogPartDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPartDto {
    pub url: String,
    pub sha1: Option<String>,
    /// 解到游戏根的哪个子目录；`None` = 游戏根（代码包）。
    pub into: Option<String>,
    pub label: Option<String>,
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
    /// 清单来源的版本。加了新来源（群组 / 内置条目）就 +1，让老缓存失效一次 ——
    /// 否则老玩家的 `catalog/touhou.json` 里永远只有那 16 条。
    #[serde(default)]
    pub revision: u32,
}

fn fail(message: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::Internal, message)
}

fn cache_path(layout: &LauncherLayout) -> PathBuf {
    layout.root().join("catalog").join(format!("{SERIES}.json"))
}

fn read_cache(layout: &LauncherLayout) -> Option<CatalogPageDto> {
    let raw = std::fs::read(cache_path(layout)).ok()?;
    let page: CatalogPageDto = serde_json::from_slice(&raw).ok()?;
    // 老缓存（revision 缺省 = 0）当没有：新来源必须当场出现一次。
    (page.revision >= CATALOG_REVISION).then_some(page)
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

/* ------------------------- era 宇宙群组（gitgud） ------------------------- */

/// 组里的 75 个项目按 `last_activity_at` 倒序；wiki 那 16 个是"打包好的发布版"，
/// 这里的每个仓是"可以直接取分支归档"的开发树 —— 两边交叉，玩家能选到 wiki 里没有的
/// 游戏（同人 / 原创）和更新的版本。
fn gitgud_archive(path: &str, branch: &str) -> Option<String> {
    if path.is_empty() || branch.is_empty() || !path.starts_with("era-games-zh/") {
        return None;
    }
    let leaf = path.rsplit('/').next()?;
    if leaf.is_empty() {
        return None;
    }
    // 分支名可能带中文/大写（例如 `Reborn`），归档文件名必须与分支逐字一致。
    let encoded_branch = branch.replace(' ', "%20");
    Some(format!(
        "{GITGUD_ROOT}/{path}/-/archive/{encoded_branch}/{leaf}-{encoded_branch}.zip"
    ))
}

/// 解析 GitLab `groups/:id/projects` 的响应。
///
/// 字体仓（`meta` 组）不是游戏；`eratw-sub-modding` 走内置的三变体（它要拼素材包），
/// 这两类在这里跳过，不做半成品条目。
fn parse_gitgud(body: &str) -> Result<Vec<CatalogEntryDto>, String> {
    let root: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let list = root.as_array().ok_or("era 宇宙索引不是数组")?;
    let mut out = Vec::new();
    for item in list {
        let text = |key: &str| item.get(key).and_then(|value| value.as_str()).unwrap_or("");
        let path = text("path_with_namespace");
        let name = text("name");
        let branch = text("default_branch");
        if path.is_empty() || name.is_empty() || branch.is_empty() {
            continue;
        }
        if path.starts_with("era-games-zh/meta/") || path.ends_with("/eratw-sub-modding") {
            continue;
        }
        let Some(download_url) = gitgud_archive(path, branch) else {
            continue;
        };
        let leaf = path.rsplit('/').next().unwrap_or(name);
        out.push(CatalogEntryDto {
            id: format!("gg-{}", slug(leaf)),
            name: name.to_string(),
            version: Some(branch.to_string()),
            author: Some("中文 era 宇宙".to_string()),
            description: String::new(),
            file_name: Some(format!("{leaf}-{branch}.zip")),
            size: None,
            updated_at: text("last_activity_at").get(..10).map(str::to_string),
            download_url: Some(download_url),
            sha1: None,
            commit_url: Some(text("web_url").to_string()),
            parts: Vec::new(),
        });
    }
    Ok(out)
}

/* ------------------------------ 画蛇添足 ------------------------------ */

const SNAKE_NAME: &str = "eraTW 画蛇添足";
const SNAKE_CODE: &str =
    "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/archive/main/eratw-sub-modding-main.zip";
/// 官方 `resources.lock` 指向的全量素材（4482 文件 / 820 MB）：立绘、背景、差分都在里面。
const SNAKE_ASSETS_FULL: &str =
    "https://gitgud.io/dominare/eratw-resources/-/archive/resources-clean/eratw-resources-resources-clean.zip";
/// 画蛇版自己的 BGI 素材库（210 MB）：`BGI.csv` + 角色编号目录 + 通用背景。
const SNAKE_ASSETS_LITE: &str = "https://codeload.github.com/Paradox-Phenomenon/eratw-sub-modding-BGI_Resource/zip/refs/heads/main";

fn snake_variant(id: &str, variant: &str, size: &str, assets: Option<(&str, &str)>) -> CatalogEntryDto {
    let mut parts = vec![CatalogPartDto {
        url: SNAKE_CODE.to_string(),
        sha1: None,
        into: None,
        label: Some("代码".to_string()),
    }];
    if let Some((url, label)) = assets {
        parts.push(CatalogPartDto {
            url: url.to_string(),
            sha1: None,
            // 两个素材仓的顶层就是 resources/ 的内容，直接并进去。
            into: Some("resources".to_string()),
            label: Some(label.to_string()),
        });
    }
    CatalogEntryDto {
        id: id.to_string(),
        name: SNAKE_NAME.to_string(),
        version: Some(variant.to_string()),
        author: Some("中文 era 宇宙".to_string()),
        description: String::new(),
        file_name: None,
        size: Some(size.to_string()),
        updated_at: None,
        download_url: None,
        sha1: None,
        commit_url: Some(
            "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding".to_string(),
        ),
        parts,
    }
}

/// 三个变体共用同一个 `name`，前端按名字分组 → 一个卡片里三个「版本」。
///
/// `size` 只写素材体积（归档不给 Content-Length，代码包量不出来）；这两个数字来自
/// `resources.lock` 的 4482 文件 / 820,070,548 字节 与 BGI 库的 214,835 KB。
fn snake_entries() -> Vec<CatalogEntryDto> {
    vec![
        snake_variant(
            "eratw-snake-full",
            "蛇版 · 完整素材",
            "素材 820 MB",
            Some((SNAKE_ASSETS_FULL, "全量素材")),
        ),
        snake_variant(
            "eratw-snake-lite",
            "蛇版 · 轻量立绘",
            "素材 210 MB",
            Some((SNAKE_ASSETS_LITE, "BGI 立绘")),
        ),
        snake_variant("eratw-snake-code", "蛇版 · 仅代码", "纯代码", None),
    ]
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
            parts: Vec::new(),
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
        revision: CATALOG_REVISION,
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

    // 画蛇添足排最前：它是东方这边玩家最常指名要的那个版本，且 wiki 里没有。
    let mut entries = snake_entries();
    entries.append(&mut page.entries);

    // era 宇宙群组是**软失败**：wiki 拿到就够用，组里挂了不该整页报错。
    match fetch_gitgud(&client).await {
        Ok(mut more) => entries.append(&mut more),
        Err(message) => page.warnings.push(message),
    }
    page.entries = entries;

    write_cache(layout, &page)?;
    Ok(page)
}

/// `groups/:id/projects?include_subgroups=true`：一次拿全 75 个仓（组里不会更多）。
async fn fetch_gitgud(client: &reqwest::Client) -> Result<Vec<CatalogEntryDto>, String> {
    let url = format!(
        "{GITGUD_ROOT}/api/v4/groups/{GITGUD_GROUP}/projects?include_subgroups=true&per_page=100&order_by=last_activity_at"
    );
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("取 era 宇宙索引失败：{e}"))?;
    if !response.status().is_success() {
        return Err(format!("取 era 宇宙索引失败：HTTP {}", response.status()));
    }
    let body = response
        .text()
        .await
        .map_err(|e| format!("读取 era 宇宙索引失败：{e}"))?;
    if body.len() as u64 > MAX_HTML_BYTES {
        return Err("era 宇宙索引超过 4 MB，拒绝解析".to_string());
    }
    parse_gitgud(&body)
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

    // 风险：组里混进字体仓/蛇版主仓，清单会出现点进去必然失败的条目。
    #[test]
    fn gitgud_group_skips_non_games_and_builds_archive_url() {
        let body = r#"[
          {"name":"eraTW画蛇又添足","path_with_namespace":"era-games-zh/touhou/eratw-sub-modding","default_branch":"main","web_url":"https://gitgud.io/era-games-zh/touhou/eratw-sub-modding","last_activity_at":"2026-11-30T10:00:00.000Z","description":"x"},
          {"name":"eraFonts","path_with_namespace":"era-games-zh/meta/eraFonts","default_branch":"main","web_url":"https://gitgud.io/era-games-zh/meta/eraFonts","last_activity_at":"2026-11-29T10:00:00.000Z","description":"x"},
          {"name":"eratohoK","path_with_namespace":"era-games-zh/touhou/eratohoK","default_branch":"master","web_url":"https://gitgud.io/era-games-zh/touhou/eratohoK","last_activity_at":"2026-11-28T10:00:00.000Z","description":"x"},
          {"name":"eraFl","path_with_namespace":"era-games-zh/original/erafl","default_branch":"main","web_url":"https://gitgud.io/era-games-zh/original/erafl","last_activity_at":"2026-11-27T10:00:00.000Z","description":"x"}
        ]"#;
        let entries = parse_gitgud(body).unwrap();

        assert_eq!(entries.len(), 2, "字体仓和蛇版主仓必须跳过");
        let k = entries.iter().find(|e| e.name == "eratohoK").unwrap();
        assert_eq!(k.id, "gg-eratohok");
        assert_eq!(
            k.download_url.as_deref(),
            Some("https://gitgud.io/era-games-zh/touhou/eratohoK/-/archive/master/eratohoK-master.zip")
        );
        assert_eq!(k.updated_at.as_deref(), Some("2026-11-28"));
        assert!(entries
            .iter()
            .any(|e| e.download_url.as_deref().unwrap_or("").ends_with("/erafl-main.zip")));
    }

    // 风险：蛇版三变体的部件顺序/落点错了，素材会解到游戏根、把代码树搅乱。
    #[test]
    fn snake_variants_put_code_first_and_assets_into_resources() {
        let entries = snake_entries();
        assert_eq!(entries.len(), 3);
        for entry in &entries {
            assert_eq!(entry.name, "eraTW 画蛇添足", "三个变体靠 name 分组，必须同名");
            assert_eq!(entry.parts.len() >= 1, true);
            assert!(entry.parts[0].into.is_none(), "代码包必须排第一、落在游戏根");
            assert!(entry.download_url.is_none(), "多部件条目不再用单包地址");
        }
        let full = entries
            .iter()
            .find(|e| e.id == "eratw-snake-full")
            .unwrap();
        assert_eq!(full.parts.len(), 2);
        assert_eq!(full.parts[1].into.as_deref(), Some("resources"));
        let code_only = entries
            .iter()
            .find(|e| e.id == "eratw-snake-code")
            .unwrap();
        assert_eq!(code_only.parts.len(), 1);
    }

    // 风险：旧的 catalog 缓存没有 `parts` 字段，反序列化失败会让清单整页打不开。
    #[test]
    fn old_cache_without_parts_still_deserializes() {
        let page: CatalogPageDto = serde_json::from_str(
            r#"{"source":"s","series":"touhou","fetchedAt":"x","etag":null,"warnings":[],
                "entries":[{"id":"eratheworld","name":"eraThe World","version":null,
                "author":null,"description":"","fileName":null,"size":null,"updatedAt":null,
                "downloadUrl":null,"sha1":null,"commitUrl":null}]}"#,
        )
        .unwrap();
        assert!(page.entries[0].parts.is_empty());
    }

    /// 真网络冒烟（默认不跑）：`cargo test --lib live_wiki -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_wiki_fetch_and_cache() {
        let root = std::env::temp_dir().join(format!("baka-catalog-{}", std::process::id()));
        let layout = LauncherLayout::new(&root);
        ensure_root(&layout).unwrap();

        let first = tauri::async_runtime::block_on(page(&layout, true)).expect("抓取 wiki");
        // wiki 16 条 + 画蛇添足 3 变体 + 群组其余仓（≥60）。
        assert!(first.entries.len() > 50, "合并后条目数 {}", first.entries.len());
        assert!(first.entries.iter().any(|entry| entry.name == "eraThe World"));
        assert!(first.entries.iter().any(|entry| entry.id == "eratw-snake-full"));
        assert!(first
            .entries
            .iter()
            .any(|entry| entry.id.starts_with("gg-")));
        eprintln!(
            "条目 {}，警告 {:?}",
            first.entries.len(),
            first.warnings
        );

        let cached = tauri::async_runtime::block_on(page(&layout, false)).expect("读缓存");
        assert_eq!(cached.entries.len(), first.entries.len());
        assert_eq!(cached.fetched_at, first.fetched_at);

        let _ = std::fs::remove_dir_all(&root);
    }
}

