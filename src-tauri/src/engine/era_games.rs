//! Era 网盘游戏目录：`era-games-catalog.v1.json`。
//!
//! 数据来自爬虫整理的游戏本体帖（含网盘/外部链接），与口上目录一样采用
//! 「本地缓存（TTL 12h）→ 内置种子 → 后台刷新 R2」的 stale-while-revalidate 模型，
//! 只在库页/面板真正打开时加载，不随启动联网。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::koujou::KoujouLinkDto;
use super::paths::LauncherLayout;
use super::EmitFn;
use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::download::read_bounded_bytes;

pub const SCHEMA_VERSION: u32 = 1;
const CACHE_SCHEMA_VERSION: u32 = 1;
const CACHE_TTL_MS: u64 = 12 * 60 * 60 * 1000;
const MAX_CATALOG_BYTES: usize = 2 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

const REMOTE_SOURCE: &str =
    "https://eratw-android.asia/updates/kojo/era-games-catalog.v1.json";
const BUNDLED_CATALOG: &str = include_str!("../../data/era-games-catalog.v1.json");

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EraGamesCountsDto {
    #[serde(default)]
    pub reviewed_threads: u32,
    #[serde(default)]
    pub included_threads: u32,
    #[serde(default)]
    pub excluded_threads: u32,
    #[serde(default)]
    pub games: u32,
    #[serde(default)]
    pub links: u32,
    #[serde(default)]
    pub unique_links: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EraTaxonomyOptionDto {
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EraTaxonomyTagDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EraExcludeReasonDto {
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub desc: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EraGamesTaxonomyDto {
    #[serde(default)]
    pub tags: Vec<EraTaxonomyTagDto>,
    #[serde(default)]
    pub game_ids: Vec<EraTaxonomyOptionDto>,
    #[serde(default)]
    pub series: Vec<EraTaxonomyOptionDto>,
    #[serde(default)]
    pub langs: Vec<EraTaxonomyOptionDto>,
    #[serde(default)]
    pub statuses: Vec<EraTaxonomyOptionDto>,
    #[serde(default)]
    pub link_kinds: Vec<String>,
    #[serde(default)]
    pub exclude_reasons: Vec<EraExcludeReasonDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EraGameDto {
    pub id: String,
    #[serde(default)]
    pub tid: u64,
    #[serde(default)]
    pub forum: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub game_id: String,
    #[serde(default)]
    pub series: String,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub source_url: String,
    #[serde(default)]
    pub unpack_password: Option<String>,
    #[serde(default)]
    pub links: Vec<KoujouLinkDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EraGamesCatalogData {
    pub schema_version: u32,
    pub generated_at: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub counts: EraGamesCountsDto,
    #[serde(default)]
    pub taxonomy: EraGamesTaxonomyDto,
    pub games: Vec<EraGameDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EraGamesCatalogDto {
    pub supported: bool,
    pub games: Vec<EraGameDto>,
    pub generated_at: String,
    /// `bundled` / `cache` / `remote`
    pub source: String,
    pub stale: bool,
    pub counts: EraGamesCountsDto,
    pub taxonomy: EraGamesTaxonomyDto,
}

impl EraGamesCatalogDto {
    fn from_data(data: EraGamesCatalogData, source: &str, stale: bool) -> Self {
        Self {
            supported: true,
            games: data.games,
            generated_at: data.generated_at,
            source: source.to_string(),
            stale,
            counts: data.counts,
            taxonomy: data.taxonomy,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EraGamesCacheFile {
    schema_version: u32,
    cached_at: u64,
    catalog: EraGamesCatalogData,
}

#[derive(Debug, Clone)]
struct CachedEraGames {
    catalog: EraGamesCatalogData,
    cached_at: u64,
}

fn fail(message: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::Internal, message)
}

fn schema_error(detail: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::SchemaUnsupported, "网盘游戏目录版本不支持").detail(detail)
}

fn is_http_url(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

fn normalize_string_list(list: &mut Vec<String>) {
    let mut seen = HashSet::new();
    list.retain_mut(|item| {
        *item = item.trim().to_string();
        !item.is_empty() && seen.insert(item.clone())
    });
}

/// 校验并裁剪远端/缓存数据：坏条目跳过，绝不能让一条脏数据拖垮整张目录。
fn validate_catalog(data: EraGamesCatalogData) -> LauncherResult<EraGamesCatalogData> {
    if data.schema_version != SCHEMA_VERSION {
        return Err(schema_error(format!(
            "schemaVersion={} expected={SCHEMA_VERSION}",
            data.schema_version
        )));
    }
    if data.generated_at.trim().is_empty() {
        return Err(fail("网盘游戏目录缺少 generatedAt"));
    }
    let mut games = Vec::with_capacity(data.games.len());
    let mut seen = HashSet::new();
    for mut game in data.games {
        game.id = game.id.trim().to_string();
        game.name = game.name.trim().to_string();
        if game.id.is_empty() || game.name.is_empty() || !seen.insert(game.id.clone()) {
            continue;
        }
        game.forum = game.forum.trim().to_string();
        game.version = game.version.trim().to_string();
        game.author = game.author.trim().to_string();
        game.summary = game.summary.trim().to_string();
        game.description = game.description.trim().to_string();
        game.game_id = game.game_id.trim().to_string();
        game.series = game.series.trim().to_string();
        game.lang = game.lang.trim().to_string();
        game.status = game.status.trim().to_string();
        game.updated_at = game.updated_at.trim().to_string();
        game.unpack_password = game
            .unpack_password
            .take()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        normalize_string_list(&mut game.tags);
        if !is_http_url(&game.source_url) {
            game.source_url.clear();
        } else {
            game.source_url = game.source_url.trim().to_string();
        }
        game.links.retain_mut(|link| {
            link.url = link.url.trim().to_string();
            if !is_http_url(&link.url) {
                return false;
            }
            link.provider = link.provider.trim().to_string();
            if link.provider.is_empty() {
                link.provider = "外部链接".to_string();
            }
            link.kind = link.kind.trim().to_ascii_lowercase();
            link.codes.retain(|code| !code.trim().is_empty());
            true
        });
        if game.links.is_empty() {
            continue;
        }
        games.push(game);
    }
    if games.is_empty() {
        return Err(fail("网盘游戏目录没有可用条目"));
    }
    // 旧客户端/旧种子可能没有 taxonomy/counts 内的新键；保持合法缺省即可。
    let mut taxonomy = data.taxonomy;
    normalize_string_list(&mut taxonomy.link_kinds);
    Ok(EraGamesCatalogData {
        schema_version: data.schema_version,
        generated_at: data.generated_at,
        source: data.source,
        counts: data.counts,
        taxonomy,
        games,
    })
}

fn parse_catalog_bytes(bytes: &[u8]) -> LauncherResult<EraGamesCatalogData> {
    let data: EraGamesCatalogData = serde_json::from_slice(bytes)
        .map_err(|err| fail("网盘游戏目录无法解析").detail(err.to_string()))?;
    validate_catalog(data)
}

pub fn bundled_catalog() -> LauncherResult<EraGamesCatalogData> {
    parse_catalog_bytes(BUNDLED_CATALOG.as_bytes())
}

fn cache_path(layout: &LauncherLayout) -> std::path::PathBuf {
    layout.era_games_cache_file()
}

fn read_cache(layout: &LauncherLayout) -> Option<CachedEraGames> {
    let raw = std::fs::read(cache_path(layout)).ok()?;
    let file: EraGamesCacheFile = serde_json::from_slice(&raw).ok()?;
    if file.schema_version != CACHE_SCHEMA_VERSION {
        return None;
    }
    let catalog = validate_catalog(file.catalog).ok()?;
    Some(CachedEraGames {
        catalog,
        cached_at: file.cached_at,
    })
}


fn write_cache(layout: &LauncherLayout, catalog: &EraGamesCatalogData) -> LauncherResult<()> {
    let envelope = EraGamesCacheFile {
        schema_version: CACHE_SCHEMA_VERSION,
        cached_at: super::unix_ms() as u64,
        catalog: catalog.clone(),
    };
    super::store::write_json(&cache_path(layout), &envelope)
}

fn cache_is_fresh(cached_at: u64, now_ms: u128) -> bool {
    now_ms >= u128::from(cached_at) && now_ms - u128::from(cached_at) < u128::from(CACHE_TTL_MS)
}

pub(crate) fn client() -> LauncherResult<Client> {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    crate::engine::http::with_system_proxy(Client::builder())
        .user_agent("baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)")
        .connect_timeout(Duration::from_secs(4))
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(|err| fail("创建 HTTP 客户端失败").detail(err.to_string()))
}

async fn fetch_remote() -> LauncherResult<EraGamesCatalogData> {
    let client = client()?;
    let bytes = read_bounded_bytes(
        &client,
        REMOTE_SOURCE,
        MAX_CATALOG_BYTES,
        Some(FETCH_TIMEOUT),
    )
    .await
    .map_err(|err| {
        LauncherErrorDto::new(ErrorCode::SourceNetwork, "无法更新网盘游戏目录")
            .detail(format!("{REMOTE_SOURCE}: {err}"))
    })?;
    parse_catalog_bytes(&bytes)
}

async fn foreground_refresh(layout: &LauncherLayout) -> LauncherResult<EraGamesCatalogDto> {
    let catalog = fetch_remote().await?;
    write_cache(layout, &catalog)?;
    Ok(EraGamesCatalogDto::from_data(catalog, "remote", false))
}

struct RefreshGuard {
    in_flight: Arc<AtomicBool>,
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        self.in_flight.store(false, Ordering::Release);
    }
}

fn spawn_background_refresh(
    layout: LauncherLayout,
    emit: Option<EmitFn>,
    in_flight: Arc<AtomicBool>,
) {
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tokio::spawn(async move {
        let _guard = RefreshGuard { in_flight };
        let result = fetch_remote().await;
        let outcome: LauncherResult<(String, usize)> = match result {
            Ok(catalog) => write_cache(&layout, &catalog)
                .map(|_| (catalog.generated_at.clone(), catalog.games.len())),
            Err(err) => Err(err),
        };
        let Some(emit) = emit else {
            return;
        };
        match outcome {
            Ok((generated_at, count)) => emit(
                super::EVENT_ERA_GAMES,
                json!({
                    "ok": true,
                    "stale": false,
                    "source": "remote",
                    "generatedAt": generated_at,
                    "count": count,
                }),
            ),
            Err(err) => emit(
                super::EVENT_ERA_GAMES,
                json!({
                    "ok": false,
                    "stale": true,
                    "errorCode": err.code,
                    "error": err.message,
                    "detail": err.detail,
                }),
            ),
        }
    });
}

/// UI 读取网盘游戏目录：缓存新鲜零网络；过期/无缓存先给旧数据并后台刷新；`force` 前台刷新。
pub async fn load_for_ui(
    layout: &LauncherLayout,
    force: bool,
    emit: Option<EmitFn>,
    in_flight: Arc<AtomicBool>,
) -> LauncherResult<EraGamesCatalogDto> {
    if force {
        return foreground_refresh(layout).await;
    }
    if let Some(cached) = read_cache(layout) {
        if cache_is_fresh(cached.cached_at, super::unix_ms()) {
            return Ok(EraGamesCatalogDto::from_data(cached.catalog, "cache", false));
        }
        spawn_background_refresh(layout.clone(), emit, in_flight);
        return Ok(EraGamesCatalogDto::from_data(cached.catalog, "cache", true));
    }
    let bundled = bundled_catalog()?;
    spawn_background_refresh(layout.clone(), emit, in_flight);
    Ok(EraGamesCatalogDto::from_data(bundled, "bundled", true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_game() -> EraGameDto {
        EraGameDto {
            id: "era-game:1:1".to_string(),
            tid: 1,
            forum: "eratw".to_string(),
            name: "测试网盘游戏".to_string(),
            version: "v1".to_string(),
            author: "作者".to_string(),
            summary: "摘要".to_string(),
            description: "".to_string(),
            tags: vec!["本体".to_string()],
            game_id: "emuera".to_string(),
            series: "original".to_string(),
            lang: "zh".to_string(),
            status: "发布".to_string(),
            updated_at: "2026-12-18".to_string(),
            source_url: "https://tieba.baidu.com/p/1".to_string(),
            unpack_password: None,
            links: vec![KoujouLinkDto {
                provider: "百度网盘".to_string(),
                kind: "baidu".to_string(),
                url: "https://pan.baidu.com/s/abc".to_string(),
                codes: vec!["abcd".to_string()],
                floor: Some(2),
                link_id: Some("l000000000000".to_string()),
                file_id: None,
            }],
        }
    }

    fn sample_catalog() -> EraGamesCatalogData {
        EraGamesCatalogData {
            schema_version: SCHEMA_VERSION,
            generated_at: "2026-12-19T01:46:40+08:00".to_string(),
            source: "test".to_string(),
            counts: EraGamesCountsDto::default(),
            taxonomy: EraGamesTaxonomyDto::default(),
            games: vec![sample_game()],
        }
    }

    // 风险：远端目录 schema 漂移或 link 非 http 时被当成可用数据，界面展示/打开坏地址。
    #[test]
    fn catalog_validation_rejects_bad_schema_and_filters_unsafe_links() {
        let mut bad = sample_catalog();
        bad.schema_version = 99;
        let err = validate_catalog(bad).unwrap_err();
        assert_eq!(err.code, "LAUNCHER_SCHEMA_UNSUPPORTED");

        let mut with_bad_link = sample_catalog();
        with_bad_link.games[0].links[0].url = "javascript:alert(1)".to_string();
        let err = validate_catalog(with_bad_link).unwrap_err();
        assert_eq!(err.code, "LAUNCHER_INTERNAL");

        let mut mixed = sample_catalog();
        mixed.games[0].links.push(KoujouLinkDto {
            provider: "外部链接".to_string(),
            kind: "EXTERNAL".to_string(),
            url: "https://example.com/a".to_string(),
            codes: vec![" ".to_string()],
            floor: None,
            link_id: None,
            file_id: None,
        });
        let clean = validate_catalog(mixed).unwrap();
        assert_eq!(clean.games[0].links.len(), 2);
        assert_eq!(clean.games[0].links[1].kind, "external");
        assert!(clean.games[0].links[1].codes.is_empty());
    }

    // 风险：损坏/旧 schema 的缓存让网盘游戏整页读取失败；必须回退到内置种子，且种子与线上同形。
    #[test]
    fn corrupt_cache_falls_back_to_bundled_and_seed_parses() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let path = layout.era_games_cache_file();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{not json").unwrap();
        assert!(read_cache(&layout).is_none());

        let bundled = bundled_catalog().unwrap();
        assert_eq!(bundled.schema_version, SCHEMA_VERSION);
        assert!(!bundled.games.is_empty());
        assert!(!bundled.taxonomy.link_kinds.is_empty());
        assert!(bundled.games.iter().any(|g| !g.summary.is_empty()));

        write_cache(&layout, &sample_catalog()).unwrap();
        assert!(read_cache(&layout).is_some());
    }
}