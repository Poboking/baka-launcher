//! 口上资源目录：R2 主镜像 + 本地缓存 + 内置种子快照。
//!
//! 目录只存元数据（标题、角色、作者、网盘链接与提取码、贴吧来源），不存压缩包。
//! 读取顺序：本地缓存（TTL 内直接返回）→ 内置种子立即返回 → 后台刷新 R2 →
//! 失败静默保留旧数据；`force`（手动刷新）才前台请求并允许报错。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

use super::catalog::EntryFlag;
use super::paths::LauncherLayout;
use super::EmitFn;
use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::download::read_bounded_bytes;

pub const SCHEMA_VERSION: u32 = 1;
const CACHE_SCHEMA_VERSION: u32 = 1;
const CACHE_TTL_MS: u64 = 12 * 60 * 60 * 1000;
const MAX_POINTER_BYTES: usize = 64 * 1024;
const MAX_CATALOG_BYTES: usize = 2 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// R2 主镜像（latest.json 指向不可变快照）；后一项是同目录直读目录，指针损坏时回退。
const REMOTE_SOURCES: [&str; 2] = [
    "https://eratw-android.asia/updates/kojo/latest.json",
    "https://eratw-android.asia/updates/kojo/kojo-catalog.v1.json",
];

const BUNDLED_CATALOG: &str = include_str!("../../data/kojo-catalog.v1.json");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KoujouLinkDto {
    pub provider: String,
    #[serde(default)]
    pub kind: String,
    pub url: String,
    #[serde(default)]
    pub codes: Vec<String>,
    #[serde(default)]
    pub floor: Option<u32>,
    /// 稳定链接标识（`l` + sha256(规范化 URL) 前 12 位），由目录导出写入；
    /// 旧种子/旧缓存缺字段时为 `None`，反馈侧跳过链接目标，不自行计算。
    #[serde(default)]
    pub link_id: Option<String>,
    /// 多文件分享里要下载的那个文件/条目 id（目录导出可选写入；兼容 `file_id`）。
    #[serde(default, alias = "file_id")]
    pub file_id: Option<String>,
    /// 健康标签（`dead` = 探测确认失效）；旧种子/旧缓存缺省 = 正常。
    #[serde(default)]
    pub flags: Vec<EntryFlag>,
    /// 失效原因（探测结果），只用于提示。
    #[serde(default)]
    pub dead_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KoujouResourceDto {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub character: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default)]
    pub author: String,
    #[serde(default = "default_platform")]
    pub platform: String,
    #[serde(default)]
    pub source_url: String,
    /// 新版目录的摘要字段。旧目录/旧缓存只有 `note`，在 `validate_catalog` 中单向归一到这里；
    /// 序列化时不再输出已弃用的 `note`。
    #[serde(default, deserialize_with = "null_as_empty")]
    pub summary: String,
    #[serde(
        default,
        rename = "note",
        skip_serializing,
        deserialize_with = "null_as_empty"
    )]
    pub legacy_note: String,
    #[serde(default)]
    pub characters: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub game_type: String,
    #[serde(default)]
    pub game_version: String,
    #[serde(default)]
    pub unpack_password: Option<String>,
    #[serde(default)]
    pub links: Vec<KoujouLinkDto>,
}

fn default_category() -> String {
    "kojo".to_string()
}

fn default_platform() -> String {
    "百度贴吧".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KoujouCatalogData {
    pub schema_version: u32,
    pub generated_at: String,
    #[serde(default)]
    pub source: String,
    pub resources: Vec<KoujouResourceDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KoujouCatalogDto {
    pub supported: bool,
    pub resources: Vec<KoujouResourceDto>,
    pub generated_at: String,
    pub source: String,
    pub stale: bool,
}

/// 口上目录面向 eraTW（含蛇版与本地导入的 eraTW）。其它 era 游戏与 eraTW 共用
/// `eratw` 游戏定义（同为 Emuera + ERB/CSV 布局），入口仍按 `game_id` 拦住它们。
pub fn instance_supports_koujou(game_id: &str) -> bool {
    game_id == "eratw"
}

impl KoujouCatalogDto {
    pub fn unsupported() -> Self {
        Self {
            supported: false,
            resources: Vec::new(),
            generated_at: String::new(),
            source: "bundled".to_string(),
            stale: false,
        }
    }

    fn from_data(data: KoujouCatalogData, source: &str, stale: bool) -> Self {
        Self {
            supported: true,
            resources: data.resources,
            generated_at: data.generated_at,
            source: source.to_string(),
            stale,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KoujouCacheFile {
    schema_version: u32,
    cached_at: u64,
    catalog: KoujouCatalogData,
}

#[derive(Debug, Clone)]
struct CachedKoujou {
    catalog: KoujouCatalogData,
    cached_at: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogPointer {
    schema_version: u32,
    path: String,
    sha256: String,
    #[serde(default)]
    bytes: Option<u64>,
}

fn fail(message: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::Internal, message)
}

fn schema_error(detail: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::SchemaUnsupported, "口上目录版本不支持").detail(detail)
}

fn is_http_url(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

fn valid_snapshot_path(path: &str) -> bool {
    if path.is_empty() || path.len() > 160 || path.starts_with('/') || path.contains('\\') {
        return false;
    }
    if !path.starts_with("v1/snapshots/") || !path.ends_with(".json") {
        return false;
    }
    path.split('/').all(|seg| {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    })
}

fn null_as_empty<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn normalize_string_list(list: &mut Vec<String>) {
    let mut seen = HashSet::new();
    list.retain_mut(|item| {
        *item = item.trim().to_string();
        !item.is_empty() && seen.insert(item.clone())
    });
}

/// 校验并裁剪远端/缓存数据：坏条目跳过，不让一条脏数据把整张目录打成错误。
fn validate_catalog(data: KoujouCatalogData) -> LauncherResult<KoujouCatalogData> {
    if data.schema_version != SCHEMA_VERSION {
        return Err(schema_error(format!(
            "schemaVersion={} expected={SCHEMA_VERSION}",
            data.schema_version
        )));
    }
    if data.generated_at.trim().is_empty() {
        return Err(fail("口上目录缺少 generatedAt"));
    }
    let mut resources = Vec::with_capacity(data.resources.len());
    let mut seen = HashSet::new();
    for mut resource in data.resources {
        resource.id = resource.id.trim().to_string();
        resource.name = resource.name.trim().to_string();
        if resource.id.is_empty() || resource.name.is_empty() || !seen.insert(resource.id.clone()) {
            continue;
        }
        if resource.category != "patch" {
            resource.category = "kojo".to_string();
        }
        if resource.platform.trim().is_empty() {
            resource.platform = default_platform();
        }
        if resource.author.trim().is_empty() {
            resource.author = "贴吧用户".to_string();
        }
        if !is_http_url(&resource.source_url) {
            resource.source_url.clear();
        } else {
            resource.source_url = resource.source_url.trim().to_string();
        }
        resource.summary = resource.summary.trim().to_string();
        let legacy_note = std::mem::take(&mut resource.legacy_note);
        if resource.summary.is_empty() {
            resource.summary = legacy_note.trim().to_string();
        }
        resource.character = resource.character.trim().to_string();
        resource.author = resource.author.trim().to_string();
        resource.version = resource.version.trim().to_string();
        resource.status = resource.status.trim().to_string();
        resource.updated_at = resource.updated_at.trim().to_string();
        resource.game_type = resource.game_type.trim().to_string();
        resource.game_version = resource.game_version.trim().to_string();
        resource.unpack_password = resource
            .unpack_password
            .take()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        normalize_string_list(&mut resource.characters);
        if resource.character.is_empty() && !resource.characters.is_empty() {
            resource.character = resource.characters.join("、");
        }
        if resource.characters.is_empty() && !resource.character.is_empty() {
            resource.characters = resource
                .character
                .split(['、', ',', '，', '/'])
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect();
        }
        normalize_string_list(&mut resource.tags);
        resource.links.retain_mut(|link| {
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
            link.flags.dedup();
            link.dead_reason = link
                .dead_reason
                .take()
                .map(|reason| reason.trim().to_string())
                .filter(|reason| !reason.is_empty());
            true
        });
        if resource.links.is_empty() {
            continue;
        }
        resources.push(resource);
    }
    if resources.is_empty() {
        return Err(fail("口上目录没有可用条目"));
    }
    Ok(KoujouCatalogData {
        schema_version: data.schema_version,
        generated_at: data.generated_at,
        source: data.source,
        resources,
    })
}

fn parse_catalog_bytes(bytes: &[u8]) -> LauncherResult<KoujouCatalogData> {
    let data: KoujouCatalogData = serde_json::from_slice(bytes)
        .map_err(|err| fail("口上目录无法解析").detail(err.to_string()))?;
    validate_catalog(data)
}

pub fn bundled_catalog() -> LauncherResult<KoujouCatalogData> {
    parse_catalog_bytes(BUNDLED_CATALOG.as_bytes())
}

fn cache_path(layout: &LauncherLayout) -> std::path::PathBuf {
    layout.koujou_cache_file()
}

/// 只读本地目录缓存（不触发网络）；损坏/旧版本返回 `None`。反馈模块枚举链接目标用。
pub fn cached_catalog(layout: &LauncherLayout) -> Option<KoujouCatalogData> {
    let raw = std::fs::read(cache_path(layout)).ok()?;
    let file: KoujouCacheFile = serde_json::from_slice(&raw).ok()?;
    if file.schema_version != CACHE_SCHEMA_VERSION {
        return None;
    }
    validate_catalog(file.catalog).ok()
}

fn read_cache(layout: &LauncherLayout) -> Option<CachedKoujou> {
    let raw = std::fs::read(cache_path(layout)).ok()?;
    let file: KoujouCacheFile = serde_json::from_slice(&raw).ok()?;
    if file.schema_version != CACHE_SCHEMA_VERSION {
        return None;
    }
    let catalog = validate_catalog(file.catalog).ok()?;
    Some(CachedKoujou {
        catalog,
        cached_at: file.cached_at,
    })
}

fn write_cache(layout: &LauncherLayout, catalog: &KoujouCatalogData) -> LauncherResult<()> {
    let envelope = KoujouCacheFile {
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

async fn fetch_from_source(client: &Client, source_url: &str) -> Result<KoujouCatalogData, String> {
    let bytes = read_bounded_bytes(client, source_url, MAX_CATALOG_BYTES, Some(FETCH_TIMEOUT))
        .await
        .map_err(|err| err.to_string())?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|err| format!("JSON 无效：{err}"))?;
    let is_pointer = value.get("path").is_some() || value.get("sha256").is_some();
    if !is_pointer {
        return parse_catalog_bytes(&bytes)
            .map_err(|err| format!("{}（{:?}）", err.message, err.detail));
    }

    // 指针体积远小于目录：先单独解析，避免把损坏的 latest 当完整目录读。
    if bytes.len() > MAX_POINTER_BYTES {
        return Err("latest.json 体积异常".to_string());
    }
    let pointer: CatalogPointer =
        serde_json::from_value(value).map_err(|err| format!("latest.json 无效：{err}"))?;
    if pointer.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "latest.json schemaVersion={} 不受支持",
            pointer.schema_version
        ));
    }
    if !valid_snapshot_path(&pointer.path) {
        return Err(format!("latest.json 快照路径不合法：{}", pointer.path));
    }
    if pointer.sha256.trim().len() != 64
        || !pointer.sha256.trim().chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err("latest.json sha256 不合法".to_string());
    }
    let base = source_url
        .rsplit_once('/')
        .map(|(base, _)| base)
        .ok_or_else(|| "latest.json 地址没有目录前缀".to_string())?;
    let snapshot_url = format!("{base}/{}", pointer.path);
    let snapshot = read_bounded_bytes(
        client,
        &snapshot_url,
        MAX_CATALOG_BYTES,
        Some(FETCH_TIMEOUT),
    )
    .await
    .map_err(|err| format!("快照读取失败：{err}"))?;
    if let Some(expected) = pointer.bytes {
        if expected != snapshot.len() as u64 {
            return Err(format!(
                "快照字节数不符：期望 {expected} 实际 {}",
                snapshot.len()
            ));
        }
    }
    let actual = crate::engine::trust::sha256_bytes(&snapshot);
    if !actual.eq_ignore_ascii_case(pointer.sha256.trim()) {
        return Err(format!(
            "快照 sha256 不符：期望 {} 实际 {actual}",
            pointer.sha256
        ));
    }
    parse_catalog_bytes(&snapshot).map_err(|err| format!("{}（{:?}）", err.message, err.detail))
}

async fn fetch_remote() -> LauncherResult<KoujouCatalogData> {
    let client = client()?;
    let mut failures = Vec::new();
    for source in REMOTE_SOURCES {
        match fetch_from_source(&client, source).await {
            Ok(catalog) => return Ok(catalog),
            Err(message) => failures.push(format!("{source}: {message}")),
        }
    }
    Err(
        LauncherErrorDto::new(ErrorCode::SourceNetwork, "无法更新口上目录")
            .detail(failures.join("；")),
    )
}

async fn foreground_refresh(layout: &LauncherLayout) -> LauncherResult<KoujouCatalogDto> {
    let catalog = fetch_remote().await?;
    write_cache(layout, &catalog)?;
    Ok(KoujouCatalogDto::from_data(catalog, "remote", false))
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
                .map(|_| (catalog.generated_at.clone(), catalog.resources.len())),
            Err(err) => Err(err),
        };
        let Some(emit) = emit else {
            return;
        };
        match outcome {
            Ok((generated_at, count)) => emit(
                super::EVENT_KOUJOU,
                json!({
                    "ok": true,
                    "stale": false,
                    "source": "remote",
                    "generatedAt": generated_at,
                    "count": count,
                }),
            ),
            Err(err) => emit(
                super::EVENT_KOUJOU,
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

/// UI 读取口上目录：缓存新鲜零网络；过期/无缓存先给旧数据并后台刷新；`force` 前台刷新。
pub async fn load_for_ui(
    layout: &LauncherLayout,
    force: bool,
    emit: Option<EmitFn>,
    in_flight: Arc<AtomicBool>,
) -> LauncherResult<KoujouCatalogDto> {
    if force {
        return foreground_refresh(layout).await;
    }
    if let Some(cached) = read_cache(layout) {
        if cache_is_fresh(cached.cached_at, super::unix_ms()) {
            return Ok(KoujouCatalogDto::from_data(cached.catalog, "cache", false));
        }
        spawn_background_refresh(layout.clone(), emit, in_flight);
        return Ok(KoujouCatalogDto::from_data(cached.catalog, "cache", true));
    }
    let bundled = bundled_catalog()?;
    spawn_background_refresh(layout.clone(), emit, in_flight);
    Ok(KoujouCatalogDto::from_data(bundled, "bundled", true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> KoujouCatalogData {
        KoujouCatalogData {
            schema_version: SCHEMA_VERSION,
            generated_at: "2026-12-17T11:08:36+08:00".to_string(),
            source: "test".to_string(),
            resources: vec![KoujouResourceDto {
                id: "kojo:1".to_string(),
                name: "测试口上".to_string(),
                character: "琪露诺".to_string(),
                category: "kojo".to_string(),
                author: "tester".to_string(),
                platform: "百度贴吧".to_string(),
                source_url: "https://tieba.baidu.com/p/1".to_string(),
                summary: "说明".to_string(),
                legacy_note: String::new(),
                characters: vec!["琪露诺".to_string()],
                tags: vec!["日常".to_string()],
                status: "发布".to_string(),
                version: String::new(),
                updated_at: "2026-12-18".to_string(),
                game_type: String::new(),
                game_version: String::new(),
                unpack_password: None,
                links: vec![KoujouLinkDto {
                    provider: "百度网盘".to_string(),
                    kind: "baidu_pan".to_string(),
                    url: "https://pan.baidu.com/s/abc".to_string(),
                    codes: vec!["abcd".to_string()],
                    floor: Some(2),
                    link_id: None,
                    file_id: None,
                    flags: Vec::new(),
                    dead_reason: None,
                }],
            }],
        }
    }

    // 风险：远端目录带错误 schema 或非 http 链接时被当成可用数据，界面会展示/打开坏地址。
    #[test]
    fn catalog_validation_rejects_bad_schema_and_unsafe_links() {
        let mut bad = sample();
        bad.schema_version = 99;
        let err = validate_catalog(bad).unwrap_err();
        assert_eq!(err.code, "LAUNCHER_SCHEMA_UNSUPPORTED");

        let mut with_bad_link = sample();
        with_bad_link.resources[0].links[0].url = "javascript:alert(1)".to_string();
        let err = validate_catalog(with_bad_link).unwrap_err();
        assert_eq!(err.code, "LAUNCHER_INTERNAL");
    }

    // 风险：校验层丢掉链接失效标记或原因，前端看不到“已失效”且会继续尝试下载。
    #[test]
    fn link_dead_flag_and_reason_survive_validation() {
        let mut data = sample();
        data.resources[0].links[0].flags = vec![EntryFlag::Dead, EntryFlag::Dead];
        data.resources[0].links[0].dead_reason = Some("  链接不存在  ".to_string());
        let clean = validate_catalog(data).unwrap();
        assert_eq!(clean.resources[0].links[0].flags, vec![EntryFlag::Dead]);
        assert_eq!(
            clean.resources[0].links[0].dead_reason.as_deref(),
            Some("链接不存在")
        );
    }

    // 风险：线上目录同时带 `note`（旧，已空）和 `summary`（新），旧缓存只有 `note`；
    // 两者并存不能触发 serde 重名错误，旧缓存要继续能读，输出只暴露 `summary`。
    #[test]
    fn summary_replaces_legacy_note_and_old_cache_still_loads() {
        let base = serde_json::json!({
            "schemaVersion": 1,
            "generatedAt": "2026-12-19T01:46:40+08:00",
            "resources": [{
                "id": "kojo:1",
                "name": "测试口上",
                "note": "旧摘要",
                "summary": "新摘要",
                "tags": ["日常", " 日常 ", ""],
                "status": "发布",
                "version": "v2",
                "updatedAt": "2026-12-18",
                "links": [{
                    "provider": "蓝奏云",
                    "kind": "LANZOU",
                    "url": "https://example.lanzou.com/a",
                    "codes": ["abcd"]
                }]
            }]
        });
        let parsed: KoujouCatalogData =
            serde_json::from_value(base.clone()).expect("summary 与 note 可共存");
        let clean = validate_catalog(parsed).unwrap();
        let resource = &clean.resources[0];
        assert_eq!(resource.summary, "新摘要");
        assert_eq!(resource.tags, vec!["日常".to_string()]);
        assert_eq!(resource.status, "发布");
        assert_eq!(resource.version, "v2");
        assert_eq!(resource.updated_at, "2026-12-18");
        assert_eq!(resource.links[0].kind, "lanzou");
        let serialized = serde_json::to_string(&clean).unwrap();
        assert!(serialized.contains("\"summary\":\"新摘要\""));
        assert!(!serialized.contains("\"note\""));

        let mut old = base;
        old["resources"][0]["note"] = serde_json::json!("旧摘要");
        old["resources"][0]["summary"] = serde_json::json!(null);
        let parsed: KoujouCatalogData =
            serde_json::from_value(old).expect("旧缓存没有 summary 也能读");
        let clean = validate_catalog(parsed).unwrap();
        assert_eq!(clean.resources[0].summary, "旧摘要");

        let bundled = bundled_catalog().unwrap();
        assert!(!bundled.resources.is_empty());
        assert!(bundled.resources.iter().any(|r| !r.summary.is_empty()));
    }

    // 风险：损坏/旧 schema 的缓存文件让口上目录整页读取失败；必须静默回退到内置种子。
    #[test]
    fn corrupt_cache_is_ignored_and_bundled_seed_loads() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let path = layout.koujou_cache_file();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{not json").unwrap();
        assert!(read_cache(&layout).is_none());

        let bundled = bundled_catalog().unwrap();
        assert_eq!(bundled.schema_version, SCHEMA_VERSION);
        assert!(!bundled.resources.is_empty());

        write_cache(&layout, &sample()).unwrap();
        assert!(read_cache(&layout).is_some());
    }

    // 风险：本地导入的 eraTW 没有 `origin.json`，只认蛇版来源会让口上入口整块消失；
    // 其它共用定义的 era 游戏仍不能拿到口上入口。
    #[test]
    fn only_eratw_instances_support_koujou() {
        assert!(instance_supports_koujou("eratw"));
        assert!(!instance_supports_koujou("erauma"));
        assert!(!instance_supports_koujou("eratw-android"));
    }

    // 风险：latest.json 指针若允许绝对路径或 `..`，会把客户端引到任意 URL。
    #[test]
    fn snapshot_pointer_path_must_stay_inside_snapshots_prefix() {
        assert!(valid_snapshot_path("v1/snapshots/2026-12-17-abc.json"));
        assert!(!valid_snapshot_path("/v1/snapshots/a.json"));
        assert!(!valid_snapshot_path("v1/snapshots/../secret.json"));
        assert!(!valid_snapshot_path("v1/other/a.json"));
        assert!(!valid_snapshot_path("v1/snapshots/a.json?x=1"));
    }
}
