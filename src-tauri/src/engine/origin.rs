//! 实例本体来源记录（`origin.json`）与版本结论。
//!
//! 早期实例没有 `origin.json`：它是安装完成后才补写的旁注，老实例一律
//! 「无法检查」。本模块负责：
//!
//! 1. 安装时由 `engine::install` 写入 `confidence = recorded` 的来源；
//! 2. 老实例缺失记录时，用可得证据（games 探测指纹、清单条目、目录/URL 残留）
//!    推断来源并落盘 `confidence = inferred`，推断可被玩家手动指定推翻；
//! 3. 玩家手动指定来源（`confidence = manual`），永远优先、不被推断覆盖；
//! 4. 单实例与批量检查统一产出 `latest` / `update_available` / `unknown`
//!    三态结论，`unknown` 必带稳定原因码与一个可执行动作码。
//!
//! 本模块不出现具体游戏名：游戏探测与目录布局只经 `GameCatalog` 端口与
//! `games/<id>/` 进入，引擎只处理通用证据结构。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::catalog::{CatalogEntryDto, CatalogPageDto};
use crate::engine::store::{self, StoredInstance};
use crate::engine::LauncherHost;

/// 来源记录文件名（位于实例目录内）。
pub const ORIGIN_FILE: &str = "origin.json";
/// 持久化结构版本；字段语义变化时递增并在 [`migrate`] 里幂等升级。
/// v3 = 记下安装渠道（`stable` / `dev`）：开发版实例的「有没有新版」要看开发分支，
/// 拿稳定包的指纹去比，永远是一条假的「可更新」。
pub const ORIGIN_SCHEMA: u32 = 3;

/// 来源可信度：安装时记录 / 事后推断 / 玩家手动指定。
pub const CONF_RECORDED: &str = "recorded";
pub const CONF_INFERRED: &str = "inferred";
pub const CONF_MANUAL: &str = "manual";

/// 三态结论（批量检查与单实例检查共用的稳定线协议 code）。
pub const LATEST: &str = "latest";
pub const UPDATE_AVAILABLE: &str = "update_available";
pub const UNKNOWN: &str = "unknown";
/// 旧线协议名，等价于 [`UPDATE_AVAILABLE`]；既有测试与旧前端仍引用该常量。
pub const OUTDATED: &str = UPDATE_AVAILABLE;

/// `unknown` 原因码（前端映射玩家文案，Rust 不写中文句子）。
pub const REASON_NO_SOURCE: &str = "no-source-evidence";
pub const REASON_ENTRY_GONE: &str = "catalog-entry-gone";
pub const REASON_MANUAL_UNMATCHED: &str = "manual-source-unmatched";
pub const REASON_CATALOG_UNAVAILABLE: &str = "catalog-unavailable";
pub const REASON_CHECK_FAILED: &str = "check-failed";
/// 开发版实例，但清单刷新时没取到开发分支 HEAD：这一档推不出结论。
pub const REASON_DEV_HEAD_MISSING: &str = "dev-head-missing";

/// `unknown` 可执行动作码（前端据此渲染唯一主按钮）。
pub const ACTION_SPECIFY_SOURCE: &str = "specify-source";
pub const ACTION_REFRESH_CATALOG: &str = "refresh-catalog";
pub const ACTION_RETRY_CHECK: &str = "retry-check";

/// 批量检查结果事件名（仓库既有事件统一 `baka:launcher-*` 前缀）。
pub const EVENT_INSTANCE_UPDATES: &str = "baka:launcher-instance-updates";

/// 批量结果缓存 TTL：避免每次点开都重跑推断与清单读取（清单自身缓存由
/// `engine::catalog` 的 TTL 负责，这里只缓存本模块的结论）。
const CHECK_CACHE_TTL_SECS: u64 = 600;

/// 一条安装包指纹：URL + 期望 sha1 + 解包相对目录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PartFingerprint {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub into: Option<String>,
}

/// 实例本体来源记录（`origin.json`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OriginDto {
    pub schema_version: u32,
    /// 清单条目 id；手动 URL 来源且清单无匹配时为空串。
    pub entry_id: String,
    pub entry_name: String,
    /// 安装时各包的指纹；与当前清单比对得出更新结论。
    pub parts: Vec<PartFingerprint>,
    /// 安装时间（ISO8601）；老记录缺失时由调用方补实例创建时间。
    pub installed_at: String,
    /// 来源可信度；旧文件缺字段时迁移为 `inferred`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<String>,
    /// 手动指定的来源链接（`confidence = manual` 且为 URL 形态时存在）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// 推断/手动依据的稳定证据码（如 `source-url-match`、`manual`）。
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inferred_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_at: Option<String>,
    /// `stable` / `dev`：装的是发布树还是开发分支。旧记录迁移为 `stable`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

impl OriginDto {
    /// 安装落盘时的权威记录（`confidence = recorded`）。
    pub fn of(entry: &CatalogEntryDto, installed_at: String) -> Self {
        Self {
            schema_version: ORIGIN_SCHEMA,
            entry_id: entry.id.clone(),
            entry_name: entry.name.clone(),
            parts: fingerprints_of(entry),
            installed_at,
            confidence: Some(CONF_RECORDED.to_string()),
            source_url: entry
                .download_url
                .clone()
                .or_else(|| entry.commit_url.clone()),
            evidence: vec!["install-recorded".to_string()],
            inferred_at: None,
            manual_at: None,
            channel: Some(crate::engine::catalog::CHANNEL_STABLE.to_string()),
        }
    }

    /// 安装渠道：`dev` 的那一次要在记录里留痕，否则「检查更新」会拿稳定包去比。
    pub fn with_channel(mut self, channel: &str) -> Self {
        self.channel = Some(channel.to_string());
        self
    }

    /// 老实例事后推断出的来源（`confidence = inferred`）。
    pub fn inferred(
        entry: &CatalogEntryDto,
        evidence: &InstanceEvidence,
        signals: Vec<String>,
    ) -> Self {
        Self {
            schema_version: ORIGIN_SCHEMA,
            entry_id: entry.id.clone(),
            entry_name: entry.name.clone(),
            parts: fingerprints_of(entry),
            installed_at: evidence.created_at.clone(),
            confidence: Some(CONF_INFERRED.to_string()),
            source_url: None,
            evidence: signals,
            inferred_at: Some(crate::engine::iso_now()),
            manual_at: None,
            channel: None,
        }
    }
}

/// 批量/单实例检查的统一结论 DTO（前端只认稳定 code，文案在 `src/copy`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceUpdateDto {
    pub instance_id: String,
    pub instance_name: String,
    /// `latest` / `update_available` / `unknown`。
    pub state: String,
    /// `recorded` / `inferred` / `manual`；未知来源时为 `None`。
    pub confidence: Option<String>,
    /// 是否为推断来源（前端据此显示「推断」标记，不冒充确定）。
    pub inferred: bool,
    /// `unknown` 原因码。
    pub reason: Option<String>,
    /// `unknown` 可执行动作码。
    pub action: Option<String>,
    pub entry_id: Option<String>,
    pub entry_name: Option<String>,
    pub installed_at: Option<String>,
    pub latest_updated_at: Option<String>,
    pub evidence: Vec<String>,
    pub checked_at: String,
    /// 单实例检查失败的技术细节（只进折叠区，不进玩家主文案）。
    pub error: Option<String>,
}

/// 批量检查结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckAllOutcome {
    pub results: Vec<InstanceUpdateDto>,
    pub cancelled: bool,
    /// 是否直接回放了未过期的结果缓存（未联网/未重算）。
    pub from_cache: bool,
}

/// 推断用的实例侧证据（由 host 经 `GameCatalog` 端口与浅层目录读取组装，
/// 引擎本身不认识任何具体游戏）。
#[derive(Debug, Clone, Serialize)]
pub struct InstanceEvidence {
    pub instance_name: String,
    pub created_at: String,
    pub source_root: Option<String>,
    /// 游戏根浅层条目（仅根层文件名/大小，不递归全树）。
    pub root_entries: Vec<FileEvidence>,
    /// games 探测端口给出的可执行候选相对路径。
    pub executable_files: Vec<String>,
    /// games 定义声明的默认清单条目 id（可能在当前清单中已不存在）。
    pub definition_entry_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileEvidence {
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
}

/// 从清单条目提取安装指纹：多包条目逐包记录，来源条目记录来源地址，单包条目用下载地址。
pub fn fingerprints_of(entry: &CatalogEntryDto) -> Vec<PartFingerprint> {
    if !entry.parts.is_empty() {
        return entry
            .parts
            .iter()
            .map(|part| PartFingerprint {
                url: part.url.clone(),
                sha1: part.sha1.clone(),
                into: part.into.clone(),
            })
            .collect();
    }
    if !entry.sources.is_empty() {
        return entry
            .sources
            .iter()
            .map(|source| PartFingerprint {
                // 来源 URL 可能带 MEGA `#key`；来源记录只留脱敏地址。
                url: source.redacted_url(),
                sha1: source.sha1.clone(),
                into: source.into.clone(),
            })
            .collect();
    }
    vec![PartFingerprint {
        url: entry.download_url.clone().unwrap_or_default(),
        sha1: entry.sha1.clone(),
        into: None,
    }]
}

fn path_of(instance_dir: &Path) -> PathBuf {
    instance_dir.join(ORIGIN_FILE)
}

/// 安装渠道：缺字段（v2 及更早记录）一律当 `stable` —— 那些记录都是按发布树装的。
pub fn channel_of(origin: &OriginDto) -> &str {
    match origin.channel.as_deref() {
        Some("dev") => crate::engine::catalog::CHANNEL_DEV,
        _ => crate::engine::catalog::CHANNEL_STABLE,
    }
}

/// 记录下来的包地址里钉着的 commit。两种归档同形：`/-/archive/<sha>/…`、`/zip/<sha>`。
pub fn sha_of_parts(parts: &[PartFingerprint]) -> Option<String> {
    parts
        .iter()
        .find_map(|part| crate::engine::catalog::sha_in_url(&part.url))
}

/// 宽容读取（缺失 / 损坏 / 未来版本都收敛为 `None`），仅供测试与旧契约断言；
/// 生产检查路径一律走 [`read_checked`]，未来版本必须显式拒绝、不得静默当无来源。
#[cfg(test)]
pub fn read(instance_dir: &Path) -> Option<OriginDto> {
    read_checked(instance_dir).ok().flatten()
}

/// 读取来源记录：缺失 / 损坏 = `Ok(None)`（来源是辅助旁注，损坏按无来源降级）；
/// 版本高于本机 = `Err(SCHEMA_UNSUPPORTED)`，调用方不得据此推断或回填覆盖。
pub fn read_checked(instance_dir: &Path) -> LauncherResult<Option<OriginDto>> {
    let path = path_of(instance_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(crate::core::error::io_failure("读取来源记录", &path, &err)),
    };
    let dto: OriginDto = match serde_json::from_str(&text) {
        Ok(dto) => dto,
        Err(_) => return Ok(None),
    };
    if dto.schema_version > ORIGIN_SCHEMA {
        return Err(LauncherErrorDto::new(
            ErrorCode::SchemaUnsupported,
            "实例来源记录版本高于本应用支持的版本，请升级应用",
        )
        .detail(format!(
            "{}：schemaVersion={}（本机支持 {}）",
            path.display(),
            dto.schema_version,
            ORIGIN_SCHEMA
        )));
    }
    Ok(Some(migrate(dto)))
}

/// 幂等迁移：旧文件缺 `confidence` 时按 `inferred` 处理，保留全部已有字段；
/// 版本号抬到当前 schema。纯函数，不写盘（写盘发生在回填/手动指定时）。
pub fn migrate(mut dto: OriginDto) -> OriginDto {
    if dto.confidence.as_deref().map_or(true, |c| c.is_empty()) {
        dto.confidence = Some(CONF_INFERRED.to_string());
    }
    if dto.channel.as_deref().map_or(true, |c| c.is_empty()) {
        dto.channel = Some(crate::engine::catalog::CHANNEL_STABLE.to_string());
    }
    if dto.schema_version < ORIGIN_SCHEMA {
        dto.schema_version = ORIGIN_SCHEMA;
    }
    dto
}

/// 安装流程写入来源记录（best-effort：失败只影响更新提示，不阻断安装）。
pub fn write(instance_dir: &Path, origin: &OriginDto) {
    let text = match serde_json::to_string_pretty(origin) {
        Ok(text) => text,
        Err(_) => return,
    };
    let _ = std::fs::write(path_of(instance_dir), text);
}

/// 手动指定等显式写盘：失败必须返回错误，不能静默丢玩家输入。
pub fn write_checked(instance_dir: &Path, origin: &OriginDto) -> LauncherResult<()> {
    let text = serde_json::to_string_pretty(origin)
        .map_err(|e| internal("序列化来源记录失败").detail(e.to_string()))?;
    std::fs::write(path_of(instance_dir), text)
        .map_err(|e| crate::core::error::io_failure("写入来源记录", instance_dir, &e))
}

/// 安装完成后登记来源（安装 worker 调用）。`channel` 决定以后拿哪条分支比。
pub fn record(instance_dir: &Path, entry: &CatalogEntryDto, channel: &str) {
    write(
        instance_dir,
        &OriginDto::of(entry, crate::engine::iso_now()).with_channel(channel),
    );
}

/// 清单里每个部件允许匹配的指纹集合：主地址与 `mirrors` 指向的是同一份字节的等价来源，
/// 老版本安装记录里的地址也可能是迁移到静态镜像前的归档 URL（如 GitGud）。
/// 同一部件的所有候选都保留同一份期望 sha1 与落点，_match 时逐项尝试。
fn fingerprint_candidates(entry: &CatalogEntryDto) -> Vec<Vec<PartFingerprint>> {
    if !entry.parts.is_empty() {
        return entry
            .parts
            .iter()
            .map(|part| {
                let mut urls = vec![part.url.clone()];
                for mirror in &part.mirrors {
                    if !urls.contains(mirror) {
                        urls.push(mirror.clone());
                    }
                }
                urls.into_iter()
                    .map(|url| PartFingerprint {
                        url,
                        sha1: part.sha1.clone(),
                        into: part.into.clone(),
                    })
                    .collect()
            })
            .collect();
    }
    if !entry.sources.is_empty() {
        return entry
            .sources
            .iter()
            .map(|source| {
                vec![PartFingerprint {
                    // 来源 URL 可能带 MEGA `#key`；来源记录只留脱敏地址。
                    url: source.redacted_url(),
                    sha1: source.sha1.clone(),
                    into: source.into.clone(),
                }]
            })
            .collect();
    }
    vec![vec![PartFingerprint {
        url: entry.download_url.clone().unwrap_or_default(),
        sha1: entry.sha1.clone(),
        into: None,
    }]]
}

/// 安装记录里的旧指纹是否仍代表当前清单的同一份安装。
///
/// 1. URL 可以是部件的主地址或任意 mirror（主地址从 GitGud 迁到静态镜像不算换包）。
/// 2. 旧记录没写 sha1（旧清单该部件无摘要），而清单后来为同一地址补了摘要：不算换包；
///    反过来旧记录有摘要而清单没有，说明来源承诺变弱，按有变化处理。
fn origin_parts_match(origin: &[PartFingerprint], entry: &CatalogEntryDto) -> bool {
    let candidates = fingerprint_candidates(entry);
    if origin.len() != candidates.len() {
        return false;
    }
    origin.iter().zip(candidates.iter()).all(|(old, options)| {
        options.iter().any(|current| {
            old.into == current.into
                && old.url == current.url
                && match (&old.sha1, &current.sha1) {
                    (None, _) => true,
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    (Some(_), None) => false,
                }
        })
    })
}

/// 旧结论函数：指纹与当前清单一致即 `latest`，否则 `update_available`。
/// 保留给既有测试与外部调用方；新代码请用 [`evaluate_origin`] / [`check_one`]。
#[allow(dead_code)]
pub fn verdict(origin: &OriginDto, entry: &CatalogEntryDto) -> &'static str {
    if origin_parts_match(&origin.parts, entry) {
        LATEST
    } else {
        OUTDATED
    }
}

/// 指纹比对的规范状态码（`update_available` 为新线协议名）。
fn verdict_state(origin: &OriginDto, entry: &CatalogEntryDto) -> &'static str {
    if origin_parts_match(&origin.parts, entry) {
        LATEST
    } else {
        UPDATE_AVAILABLE
    }
}

/* ------------------------------- 来源推断 ------------------------------- */

const STOP_WORDS: &[&str] = &[
    "http",
    "https",
    "www",
    "com",
    "org",
    "net",
    "io",
    "github",
    "gitgud",
    "codeload",
    "archive",
    "zip",
    "refs",
    "heads",
    "main",
    "master",
    "dev",
    "develop",
    "stable",
    "latest",
    "download",
    "api",
    "v4",
    "projects",
    "group",
    "groups",
    "repository",
    "tree",
    "commits",
    "raw",
    "blob",
    "release",
    "releases",
    "tag",
    "tags",
];

fn tokenize(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 3 && !STOP_WORDS.contains(t))
        .map(str::to_string)
        .collect()
}

/// 从下载/提交 URL 提取可与目录名比对的核心名：去 `.zip`、去钉 commit 的 sha、
/// 去 `main/master` 等分支尾。例：`.../eratw-sub-modding-main.zip` → `eratw-sub-modding`。
fn url_core(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let last = path.rsplit('/').next().unwrap_or(path);
    let stem = last
        .strip_suffix(".zip")
        .or_else(|| last.strip_suffix(".ZIP"))
        .unwrap_or(last);
    let mut segments: Vec<&str> = stem.split('-').collect();
    while let Some(last_seg) = segments.last() {
        let lower = last_seg.to_ascii_lowercase();
        let is_commit = lower.len() == 40 && lower.chars().all(|c| c.is_ascii_hexdigit());
        let is_branch = matches!(
            lower.as_str(),
            "main" | "master" | "dev" | "develop" | "stable" | "latest"
        );
        if is_commit || is_branch {
            segments.pop();
        } else {
            break;
        }
    }
    segments.join("-").to_ascii_lowercase()
}

fn entry_urls(entry: &CatalogEntryDto) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(url) = &entry.download_url {
        urls.push(url.clone());
    }
    if let Some(url) = &entry.commit_url {
        urls.push(url.clone());
    }
    for part in &entry.parts {
        urls.push(part.url.clone());
        urls.extend(part.mirrors.iter().cloned());
    }
    urls
}

fn entry_search_tokens(entry: &CatalogEntryDto) -> HashSet<String> {
    let mut tokens = HashSet::new();
    tokens.extend(tokenize(&entry.id));
    tokens.extend(tokenize(&entry.name));
    if let Some(file) = &entry.file_name {
        tokens.extend(tokenize(file));
    }
    for url in entry_urls(entry) {
        tokens.extend(tokenize(&url));
    }
    tokens
}

/// 简易公历日期转天数（仅用于安装时间邻近度的弱加权，不引 chrono）。
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m as i64 + if m > 2 { -3 } else { 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn date_days(s: &str) -> Option<i64> {
    let date = s.get(..10)?;
    let mut parts = date.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    Some(days_from_civil(y, m, d))
}

/// 清单条目更新时间是否落在实例安装时间附近（前 60 天 ~ 后 7 天）。
fn time_near_install(created_at: &str, updated_at: Option<&str>) -> bool {
    let (Some(created), Some(updated)) = (date_days(created_at), updated_at.and_then(date_days))
    else {
        return false;
    };
    let diff = created - updated;
    (-7..=60).contains(&diff)
}

/// 对单个清单条目打分；只有命中强信号（定义 id / URL 核心名 / 文件名 / 条目 id）
/// 才返回候选，避免纯 token 重叠制造假精度。
fn score_entry(
    evidence: &InstanceEvidence,
    entry: &CatalogEntryDto,
) -> Option<(u32, Vec<&'static str>)> {
    let mut score = 0u32;
    let mut signals: Vec<&'static str> = Vec::new();

    if let Some(def_id) = &evidence.definition_entry_id {
        if def_id == &entry.id {
            score += 100;
            signals.push("game-definition");
        }
    }

    let mut blob = String::new();
    blob.push_str(&evidence.instance_name.to_lowercase());
    blob.push(' ');
    if let Some(source_root) = &evidence.source_root {
        if let Some(name) = Path::new(source_root).file_name() {
            blob.push_str(&name.to_string_lossy().to_lowercase());
            blob.push(' ');
        }
    }
    for exe in &evidence.executable_files {
        blob.push_str(&exe.to_lowercase());
        blob.push(' ');
    }
    for file in &evidence.root_entries {
        blob.push_str(&file.name.to_lowercase());
        blob.push(' ');
    }

    for url in entry_urls(entry) {
        let core = url_core(&url);
        if core.len() >= 6 && blob.contains(&core) {
            score += 45;
            signals.push("source-url-match");
            break;
        }
    }

    if let Some(file_name) = &entry.file_name {
        let stem = file_name
            .strip_suffix(".zip")
            .or_else(|| file_name.strip_suffix(".ZIP"))
            .unwrap_or(file_name);
        let core = url_core(&format!("https://x/{stem}"));
        if core.len() >= 6 && blob.contains(&core) {
            score += 35;
            signals.push("file-name-match");
        }
    }

    if entry.id.len() >= 6 && blob.contains(&entry.id.to_lowercase()) {
        score += 30;
        signals.push("entry-id-match");
    }

    // 弱信号只在强信号成立时参与加权，防止常见词（game/era 等）误匹配。
    if score >= 35 {
        let evidence_tokens: HashSet<String> = tokenize(&blob).into_iter().collect();
        let overlap = entry_search_tokens(entry)
            .iter()
            .filter(|token| evidence_tokens.contains(*token))
            .count() as u32;
        score += overlap.min(4) * 6;
        if overlap > 0 {
            signals.push("name-token-match");
        }
        if time_near_install(&evidence.created_at, entry.updated_at.as_deref()) {
            score += 4;
            signals.push("catalog-time");
        }
        Some((score, signals))
    } else {
        None
    }
}

/// 在当前清单中为老实例推断来源；无足够证据时返回 `None`（不写假记录）。
pub fn infer_entry(evidence: &InstanceEvidence, page: &CatalogPageDto) -> Option<InferredMatch> {
    let mut best: Option<(u32, CatalogEntryDto, Vec<String>)> = None;
    for entry in &page.entries {
        if let Some((score, signals)) = score_entry(evidence, entry) {
            if best
                .as_ref()
                .map_or(true, |(best_score, _, _)| score > *best_score)
            {
                best = Some((
                    score,
                    entry.clone(),
                    signals.into_iter().map(str::to_string).collect(),
                ));
            }
        }
    }
    best.map(|(_score, entry, signals)| InferredMatch { entry, signals })
}

/// 推断命中结果（信号码仅用于证据留痕，不向玩家展示假精度）。
#[derive(Debug, Clone)]
pub struct InferredMatch {
    pub entry: CatalogEntryDto,
    pub signals: Vec<String>,
}

/// 组装实例侧证据：浅层列目录（不递归全树）+ games 端口探测 + 定义条目 id。
pub fn gather_evidence(host: &LauncherHost, instance: &StoredInstance) -> InstanceEvidence {
    let game_root = instance.game_root(&host.layout).unwrap_or_default();
    let root_entries = shallow_entries(&game_root);
    let executable_files = host
        .games
        .probe(&game_root.to_string_lossy())
        .map(|candidates| {
            candidates
                .into_iter()
                .map(|candidate| candidate.relative_path)
                .collect()
        })
        .unwrap_or_default();
    let definition_entry_id = host
        .games
        .definition(&instance.game_id)
        .ok()
        .and_then(|definition| definition.catalog_entry_id);
    InstanceEvidence {
        instance_name: instance.name.clone(),
        created_at: instance.created_at.clone(),
        source_root: instance.source_root.clone(),
        root_entries,
        executable_files,
        definition_entry_id,
    }
}

/// 只列游戏根一层的文件名/大小；目录不存在或无权限时返回空，不报错。
fn shallow_entries(root: &Path) -> Vec<FileEvidence> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let metadata = entry.metadata().ok();
        out.push(FileEvidence {
            name: entry.file_name().to_string_lossy().to_string(),
            size: metadata.as_ref().map(|m| m.len()).unwrap_or(0),
            is_dir: metadata.map(|m| m.is_dir()).unwrap_or(false),
        });
    }
    out
}

/// 老实例回填：已有 `origin.json`（含 manual）一律不覆盖；缺失且推断命中才落盘。
pub fn backfill_from_evidence(
    instance_dir: &Path,
    evidence: &InstanceEvidence,
    page: &CatalogPageDto,
) -> Option<OriginDto> {
    match read_checked(instance_dir) {
        Ok(Some(existing)) => return Some(existing),
        Ok(None) => {}
        // 未来版本：不推断、不写回，避免把更高版本来源记录降级覆盖；由检查路径显式报错。
        Err(_) => return None,
    }
    let matched = infer_entry(evidence, page)?;
    let dto = OriginDto::inferred(&matched.entry, evidence, matched.signals);
    write(instance_dir, &dto);
    Some(dto)
}

/// 由清单条目生成手动来源记录。
///
/// 开发版实例的「已装版本」是记录里钉住的 dev commit；手动指定来源只是修正
/// 条目归属，不能顺手把渠道和那颗 commit 冲掉——否则下一次检查会拿稳定包
/// 指纹去比，弹出假的「可更新」。
fn manual_entry_origin(
    entry: &CatalogEntryDto,
    instance_created: &str,
    previous: Option<&OriginDto>,
) -> OriginDto {
    let mut dto = OriginDto::of(entry, instance_created.to_string());
    dto.confidence = Some(CONF_MANUAL.to_string());
    dto.source_url = entry
        .download_url
        .clone()
        .or_else(|| entry.commit_url.clone());
    dto.evidence = vec!["manual".to_string(), "catalog-entry".to_string()];
    dto.manual_at = Some(crate::engine::iso_now());
    if let Some(prev) = previous {
        if entry.dev.is_some() && channel_of(prev) == crate::engine::catalog::CHANNEL_DEV {
            dto.channel = Some(crate::engine::catalog::CHANNEL_DEV.to_string());
            dto.parts = prev.parts.clone();
        }
    }
    dto
}

/* ------------------------------- 手动指定 ------------------------------- */

/// 玩家手动指定来源（清单条目 id 或 http(s) 链接），写入 `confidence = manual`。
/// 手动记录优先级最高，后续推断/批量检查都不会覆盖它。
pub fn set_manual(
    host: &LauncherHost,
    instance_id: &str,
    source: &str,
) -> LauncherResult<OriginDto> {
    let instance = store::load_instance(&host.layout, instance_id)?;
    let instance_dir = host.layout.instance_root(instance_id)?;
    let source = source.trim();
    if source.is_empty() {
        return Err(internal("来源不能为空"));
    }

    // 清单读取走既有公开接口（缓存优先，不强制联网）；失败时仍允许 URL 形态。
    let page =
        tauri::async_runtime::block_on(crate::engine::catalog::page(&host.layout, false)).ok();
    // 未来版本的来源记录不能被手动写入静默降级覆盖。
    let previous = read_checked(&instance_dir)?;

    let dto = if let Some(entry) = page
        .as_ref()
        .and_then(|page| page.entries.iter().find(|entry| entry.id == source))
    {
        manual_entry_origin(entry, &instance.created_at, previous.as_ref())
    } else if let Ok(url) = reqwest::Url::parse(source) {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(internal("来源必须是 http(s) 链接或清单条目 id"));
        }
        let name = url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|segment| !segment.is_empty())
            .unwrap_or(source)
            .to_string();
        OriginDto {
            schema_version: ORIGIN_SCHEMA,
            entry_id: String::new(),
            entry_name: name,
            parts: vec![PartFingerprint {
                url: source.to_string(),
                sha1: None,
                into: None,
            }],
            installed_at: instance.created_at.clone(),
            confidence: Some(CONF_MANUAL.to_string()),
            source_url: Some(source.to_string()),
            evidence: vec!["manual".to_string(), "url".to_string()],
            inferred_at: None,
            manual_at: Some(crate::engine::iso_now()),
            channel: None,
        }
    } else {
        return Err(LauncherErrorDto::new(
            ErrorCode::Internal,
            "来源必须是清单条目 id 或 http(s) 链接",
        )
        .detail(source.to_string()));
    };

    write_checked(&instance_dir, &dto)?;
    Ok(dto)
}

/* ------------------------------- 结论评估 ------------------------------- */

fn unknown_dto(mut dto: InstanceUpdateDto, reason: &str, action: &str) -> InstanceUpdateDto {
    dto.state = UNKNOWN.to_string();
    dto.reason = Some(reason.to_string());
    dto.action = Some(action.to_string());
    dto
}

fn failed_dto(instance: &StoredInstance, error: &str) -> InstanceUpdateDto {
    InstanceUpdateDto {
        instance_id: instance.id.clone(),
        instance_name: instance.name.clone(),
        state: UNKNOWN.to_string(),
        confidence: None,
        inferred: false,
        reason: Some(REASON_CHECK_FAILED.to_string()),
        action: Some(ACTION_RETRY_CHECK.to_string()),
        entry_id: None,
        entry_name: None,
        installed_at: None,
        latest_updated_at: None,
        evidence: Vec::new(),
        checked_at: crate::engine::iso_now(),
        error: Some(error.to_string()),
    }
}

fn entry_has_url(entry: &CatalogEntryDto, url: &str) -> bool {
    entry.download_url.as_deref() == Some(url)
        || entry.commit_url.as_deref() == Some(url)
        || entry
            .parts
            .iter()
            .any(|part| part.url == url || part.mirrors.iter().any(|mirror| mirror == url))
}

/// 把一个清单条目套到结论上；返回 `Some((reason, action))` 表示只能给「推不出来」。
///
/// 开发版不能拿稳定包的指纹去比：蛇版开发包钉的是 `develop` 的 commit，跟 `main`
/// 永远对不上 —— 那样每个开发版实例都会永远挂着一条「可更新」。所以按渠道分流：
/// 开发版比开发分支 HEAD，稳定版比包指纹。
fn apply_entry(
    dto: &mut InstanceUpdateDto,
    origin: &OriginDto,
    entry: &CatalogEntryDto,
) -> Option<(&'static str, &'static str)> {
    dto.entry_name = Some(entry.name.clone());
    if channel_of(origin) == crate::engine::catalog::CHANNEL_DEV {
        if let Some(dev) = entry.dev.as_ref() {
            if !dto.evidence.iter().any(|code| code == "dev-channel") {
                dto.evidence.push("dev-channel".to_string());
            }
            let Some(head) = dev.head_sha.as_deref().filter(|sha| !sha.is_empty()) else {
                // 清单刷新时没取到开发分支：推不出结论，别让玩家对着一条假结论去下 900 MB。
                return Some((REASON_DEV_HEAD_MISSING, ACTION_RETRY_CHECK));
            };
            dto.state = if sha_of_parts(&origin.parts).as_deref() == Some(head) {
                LATEST
            } else {
                UPDATE_AVAILABLE
            }
            .to_string();
            dto.latest_updated_at = dev.head_day.clone();
            return None;
        }
    }
    dto.state = verdict_state(origin, entry).to_string();
    dto.latest_updated_at = entry.updated_at.clone();
    None
}

/// 依据来源记录与当前清单产出三态结论。
fn evaluate_origin(
    mut dto: InstanceUpdateDto,
    origin: &OriginDto,
    page: Option<&CatalogPageDto>,
) -> InstanceUpdateDto {
    dto.confidence = origin.confidence.clone();
    dto.inferred = origin.confidence.as_deref() == Some(CONF_INFERRED);
    dto.evidence = origin.evidence.clone();
    if !origin.entry_id.is_empty() {
        dto.entry_id = Some(origin.entry_id.clone());
    }
    dto.entry_name = Some(origin.entry_name.clone());
    dto.installed_at = Some(origin.installed_at.clone());

    let Some(page) = page else {
        return unknown_dto(dto, REASON_CATALOG_UNAVAILABLE, ACTION_REFRESH_CATALOG);
    };

    if !origin.entry_id.is_empty() {
        match page
            .entries
            .iter()
            .find(|entry| entry.id == origin.entry_id)
        {
            Some(entry) => {
                if let Some((reason, action)) = apply_entry(&mut dto, origin, entry) {
                    return unknown_dto(dto, reason, action);
                }
            }
            None => {
                return unknown_dto(dto, REASON_ENTRY_GONE, ACTION_SPECIFY_SOURCE);
            }
        }
    } else if let Some(url) = origin.source_url.as_deref() {
        match page.entries.iter().find(|entry| entry_has_url(entry, url)) {
            Some(entry) => {
                if let Some((reason, action)) = apply_entry(&mut dto, origin, entry) {
                    return unknown_dto(dto, reason, action);
                }
            }
            None => {
                return unknown_dto(dto, REASON_MANUAL_UNMATCHED, ACTION_SPECIFY_SOURCE);
            }
        }
    } else {
        return unknown_dto(dto, REASON_NO_SOURCE, ACTION_SPECIFY_SOURCE);
    }
    dto
}

/// 检查单个实例：读来源 → 缺失则推断回填 → 评估三态。任何单实例错误都收敛为
/// `unknown` DTO，不向调用方抛错（批量循环依赖这一点做隔离）。
pub fn check_one(
    host: &LauncherHost,
    instance: &StoredInstance,
    page: Option<&CatalogPageDto>,
    checked_at: &str,
) -> InstanceUpdateDto {
    let base = InstanceUpdateDto {
        instance_id: instance.id.clone(),
        instance_name: instance.name.clone(),
        state: UNKNOWN.to_string(),
        confidence: None,
        inferred: false,
        reason: None,
        action: None,
        entry_id: None,
        entry_name: None,
        installed_at: None,
        latest_updated_at: None,
        evidence: Vec::new(),
        checked_at: checked_at.to_string(),
        error: None,
    };

    let instance_dir = match host.layout.instance_root(&instance.id) {
        Ok(dir) => dir,
        Err(err) => return failed_dto(instance, &err.message),
    };

    let origin = match read_checked(&instance_dir) {
        Ok(Some(origin)) => origin,
        Ok(None) => {
            let Some(page) = page else {
                return unknown_dto(base, REASON_CATALOG_UNAVAILABLE, ACTION_REFRESH_CATALOG);
            };
            let evidence = gather_evidence(host, instance);
            match backfill_from_evidence(&instance_dir, &evidence, page) {
                Some(origin) => origin,
                None => return unknown_dto(base, REASON_NO_SOURCE, ACTION_SPECIFY_SOURCE),
            }
        }
        // 未来版本来源记录：收敛为 unknown（带技术细节），绝不推断覆盖。
        Err(err) => return failed_dto(instance, &err.message),
    };

    evaluate_origin(base, &origin, page)
}

/// 按实例 id 检查（单实例命令用）；实例不存在等致命错误向上抛。
///
/// `page` 为 `None` 表示清单此刻取不到：结论收敛成 `unknown / catalog-unavailable /
/// refresh-catalog`，**不抛错**。清单拉不到是玩家可处置的状态（刷新清单），不是
/// 命令故障；抛错会让详情页只剩一个通用错误面，「刷新清单」按钮永远出不来。
pub fn evaluate_instance_by_id(
    host: &LauncherHost,
    instance_id: &str,
    page: Option<&CatalogPageDto>,
) -> LauncherResult<InstanceUpdateDto> {
    let instance = store::load_instance(&host.layout, instance_id)?;
    Ok(check_one(host, &instance, page, &crate::engine::iso_now()))
}

/* ------------------------------- 批量检查 ------------------------------- */

/// 批量循环的受控并发骨架：走 I/O Rayon 池（上限 8），每个实例独立 catch，
/// 单个 panic/失败只产出 `unknown` 结果，不污染其余实例。
pub fn batch_collect<F>(
    instances: &[StoredInstance],
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    check: F,
) -> Vec<InstanceUpdateDto>
where
    F: Fn(&StoredInstance) -> InstanceUpdateDto + Sync,
{
    let total = instances.len() as u64;
    let done = AtomicU64::new(0);
    let results = crate::core::parallel::io_pool().install(|| {
        use rayon::prelude::*;
        instances
            .par_iter()
            .map(|instance| {
                if cancel.load(Ordering::SeqCst) {
                    return None;
                }
                let dto =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(instance)))
                        .unwrap_or_else(|_| failed_dto(instance, "check-failed"));
                let finished = done.fetch_add(1, Ordering::SeqCst) + 1;
                progress(finished, total);
                Some(dto)
            })
            .collect::<Vec<_>>()
    });
    results.into_iter().flatten().collect()
}

/// 逐个加载实例清单：单个实例 manifest 损坏只跳过并记录，不拖垮整批。
fn load_instances_isolated(
    layout: &crate::engine::LauncherLayout,
) -> LauncherResult<Vec<StoredInstance>> {
    let registry = store::load_registry(layout)?;
    let mut instances = Vec::with_capacity(registry.instances.len());
    for entry in &registry.instances {
        match store::load_instance(layout, &entry.id) {
            Ok(instance) => instances.push(instance),
            Err(err) => {
                eprintln!(
                    "[launcher] 批量检查跳过无法读取的实例 {}：{}",
                    entry.id, err.message
                );
            }
        }
    }
    Ok(instances)
}

fn check_cache_path(layout: &crate::engine::LauncherLayout) -> PathBuf {
    layout.root().join("cache").join("instance-updates.json")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateCacheFile {
    schema_version: u32,
    checked_at: String,
    results: Vec<InstanceUpdateDto>,
}

fn read_check_cache(layout: &crate::engine::LauncherLayout) -> Option<UpdateCacheFile> {
    let path = check_cache_path(layout);
    let metadata = std::fs::metadata(&path).ok()?;
    let age = metadata.modified().ok()?.elapsed().ok()?.as_secs();
    if age > CHECK_CACHE_TTL_SECS {
        return None;
    }
    let raw = std::fs::read(&path).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_check_cache(
    layout: &crate::engine::LauncherLayout,
    checked_at: &str,
    results: &[InstanceUpdateDto],
) {
    let path = check_cache_path(layout);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = UpdateCacheFile {
        schema_version: 1,
        checked_at: checked_at.to_string(),
        results: results.to_vec(),
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&file) {
        let _ = std::fs::write(&path, bytes);
    }
}

/// 批量检查全部实例：后台任务调用。缓存 TTL 内直接回放；否则读一次清单
/// （`engine::catalog` 公开接口，缓存优先），受控并发评估，逐实例发事件，
/// 可取消，单实例失败隔离。
pub fn check_all(
    host: &LauncherHost,
    force: bool,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<CheckAllOutcome> {
    let checked_at = crate::engine::iso_now();

    if !force {
        if let Some(cached) = read_check_cache(&host.layout) {
            for dto in &cached.results {
                host.emit_event(
                    EVENT_INSTANCE_UPDATES,
                    json!({ "phase": "item", "update": dto }),
                );
            }
            host.emit_event(
                EVENT_INSTANCE_UPDATES,
                json!({ "phase": "done", "checkedAt": cached.checked_at, "results": cached.results }),
            );
            return Ok(CheckAllOutcome {
                results: cached.results,
                cancelled: false,
                from_cache: true,
            });
        }
    }

    let instances = load_instances_isolated(&host.layout)?;
    // 清单读取失败不致命：以空清单继续，各实例会落到 catalog-unavailable。
    let page =
        tauri::async_runtime::block_on(crate::engine::catalog::page(&host.layout, false)).ok();

    let host_ref = host;
    let page_ref = page.as_ref();
    let checked_at_worker = checked_at.clone();
    let results = batch_collect(&instances, cancel, progress, move |instance| {
        let dto = check_one(host_ref, instance, page_ref, &checked_at_worker);
        host_ref.emit_event(
            EVENT_INSTANCE_UPDATES,
            json!({ "phase": "item", "update": dto }),
        );
        dto
    });

    let cancelled = cancel.load(Ordering::SeqCst);
    if !cancelled {
        write_check_cache(&host.layout, &checked_at, &results);
    }
    host.emit_event(
        EVENT_INSTANCE_UPDATES,
        json!({
            "phase": if cancelled { "cancelled" } else { "done" },
            "checkedAt": checked_at,
            "results": results,
        }),
    );

    Ok(CheckAllOutcome {
        results,
        cancelled,
        from_cache: false,
    })
}

/* -------------------------------- 测试 -------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::catalog::CatalogPartDto;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "baka-origin-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn part(url: &str, sha1: Option<&str>, into: Option<&str>) -> CatalogPartDto {
        CatalogPartDto {
            url: url.to_string(),
            sha1: sha1.map(str::to_string),
            into: into.map(str::to_string),
            label: None,
            mirrors: Vec::new(),
        }
    }

    fn entry(
        parts: Vec<CatalogPartDto>,
        download: Option<&str>,
        commit: Option<&str>,
    ) -> CatalogEntryDto {
        CatalogEntryDto {
            id: "eratw-snake-full".to_string(),
            name: "eraTW 画蛇添足".to_string(),
            version: Some("4.980".to_string()),
            author: None,
            description: String::new(),
            file_name: Some("eratw-sub-modding-main.zip".to_string()),
            size: Some("938 MB".to_string()),
            updated_at: Some("2026-11-17T00:00:00Z".to_string()),
            download_url: download.map(str::to_string),
            sha1: Some("111".to_string()),
            commit_url: commit.map(str::to_string),
            parts,
            sources: Vec::new(),
            game_id: None,
            lang: None,
            dev: None,
            flags: Vec::new(),
            dead_reason: None,
        }
    }

    fn page(entries: Vec<CatalogEntryDto>) -> CatalogPageDto {
        CatalogPageDto {
            source: "zh".to_string(),
            series: "zh".to_string(),
            fetched_at: "2026-12-14T00:00:00Z".to_string(),
            etag: None,
            entries,
            warnings: Vec::new(),
            revision: 7,
            recommendations: Vec::new(),
        }
    }

    fn evidence() -> InstanceEvidence {
        InstanceEvidence {
            instance_name: "eraTW 老实例".to_string(),
            created_at: "2026-11-20T00:00:00Z".to_string(),
            source_root: Some("D:\\Game\\eratw\\eratw-sub-modding-eratw4.980-260326".to_string()),
            root_entries: vec![FileEvidence {
                name: "ERB".to_string(),
                size: 0,
                is_dir: true,
            }],
            executable_files: vec!["Emuera_LazyLoadingV3.0_x64.exe".to_string()],
            definition_entry_id: Some("eratw".to_string()),
        }
    }

    // 风险：老实例没有 origin.json 时检查永远 unknown，玩家收不到更新提示。
    #[test]
    fn old_instance_without_origin_backfills_to_conclusion() {
        let dir = temp_dir("backfill");
        let catalog_entry = entry(
            vec![part(
                "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/archive/main/eratw-sub-modding-main.zip",
                Some("111"),
                None,
            )],
            Some("https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/archive/main/eratw-sub-modding-main.zip"),
            None,
        );
        let catalog_page = page(vec![catalog_entry.clone()]);

        let dto = backfill_from_evidence(&dir, &evidence(), &catalog_page)
            .expect("证据足够时应推断出来源");
        assert_eq!(dto.confidence.as_deref(), Some(CONF_INFERRED));
        assert_eq!(dto.entry_id, catalog_entry.id);
        assert_ne!(verdict_state(&dto, &catalog_entry), UNKNOWN);
        assert!(read(&dir).is_some(), "推断结果必须落盘 origin.json");

        // 证据完全不匹配时不许编造记录。
        let empty_evidence = InstanceEvidence {
            source_root: Some("D:\\Game\\some-other-game".to_string()),
            ..evidence()
        };
        let dir2 = temp_dir("backfill-none");
        assert!(backfill_from_evidence(&dir2, &empty_evidence, &catalog_page).is_none());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    // 风险：玩家手动指定的真实来源被后续推断覆盖，导致结论被篡改。
    #[test]
    fn manual_origin_is_never_overwritten_by_inference() {
        let dir = temp_dir("manual");
        let manual = OriginDto {
            schema_version: ORIGIN_SCHEMA,
            entry_id: "manual-entry".to_string(),
            entry_name: "手动来源".to_string(),
            parts: Vec::new(),
            installed_at: "2026-01-01T00:00:00Z".to_string(),
            confidence: Some(CONF_MANUAL.to_string()),
            source_url: None,
            evidence: vec!["manual".to_string()],
            inferred_at: None,
            manual_at: Some("2026-12-01T00:00:00Z".to_string()),
            channel: None,
        };
        write(&dir, &manual);

        let catalog_entry = entry(
            vec![part(
                "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/archive/main/eratw-sub-modding-main.zip",
                Some("111"),
                None,
            )],
            None,
            None,
        );
        let catalog_page = page(vec![catalog_entry]);

        let result =
            backfill_from_evidence(&dir, &evidence(), &catalog_page).expect("已有记录应直接返回");
        assert_eq!(result.entry_id, "manual-entry");
        assert_eq!(result.confidence.as_deref(), Some(CONF_MANUAL));
        let on_disk = read(&dir).expect("手动记录仍在");
        assert_eq!(on_disk.entry_id, "manual-entry");
        assert_eq!(on_disk.confidence.as_deref(), Some(CONF_MANUAL));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sample_instance(id: &str) -> StoredInstance {
        StoredInstance {
            schema_version: store::INSTANCE_SCHEMA_VERSION,
            id: id.to_string(),
            name: format!("实例 {id}"),
            adapter_id: "test-adapter".to_string(),
            game_id: "test-game".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            source_root: None,
            isolation: "shared".to_string(),
            state: "ready".to_string(),
            base_id: None,
            overlay_mode: "legacy".to_string(),
            save_policy: "legacy".to_string(),
            executable: crate::engine::store::StoredExecutable {
                relative_path: "game.exe".to_string(),
                args: Vec::new(),
                env: Default::default(),
                window_mode: "hidden".to_string(),
                sha256: None,
            },
            runtime: None,
            content: Default::default(),
            locale: None,
            encoding: None,
            save_roots: Vec::new(),
            content_roots: Vec::new(),
            executable_trust: None,
            launch_count: 0,
            last_launched_at: None,
            last_exit: None,
            notes: None,
            tags: None,
        }
    }

    // 风险：批量检查中一个实例 panic/失败会拖垮整批，其余实例没有结论。
    #[test]
    fn batch_check_single_failure_does_not_pollute_others() {
        let instances = vec![
            sample_instance("a"),
            sample_instance("b"),
            sample_instance("c"),
        ];
        let cancel = AtomicBool::new(false);
        let progress = |_done: u64, _total: u64| {};
        let results = batch_collect(&instances, &cancel, &progress, |instance| {
            if instance.id == "b" {
                panic!("模拟单实例检查失败");
            }
            InstanceUpdateDto {
                instance_id: instance.id.clone(),
                instance_name: instance.name.clone(),
                state: LATEST.to_string(),
                confidence: None,
                inferred: false,
                reason: None,
                action: None,
                entry_id: None,
                entry_name: None,
                installed_at: None,
                latest_updated_at: None,
                evidence: Vec::new(),
                checked_at: "2026-12-14T00:00:00Z".to_string(),
                error: None,
            }
        });

        assert_eq!(results.len(), 3);
        let by_id: std::collections::HashMap<_, _> = results
            .into_iter()
            .map(|d| (d.instance_id.clone(), d))
            .collect();
        assert_eq!(by_id["a"].state, LATEST);
        assert_eq!(by_id["c"].state, LATEST);
        assert_eq!(by_id["b"].state, UNKNOWN);
        assert_eq!(by_id["b"].reason.as_deref(), Some(REASON_CHECK_FAILED));
        assert_eq!(by_id["b"].action.as_deref(), Some(ACTION_RETRY_CHECK));
    }

    // 风险：旧 origin.json 缺新字段时迁移丢数据或重复迁移产生副作用。
    #[test]
    fn old_origin_without_confidence_migrates_idempotently() {
        let dir = temp_dir("migrate");
        let v1 = r#"{"schemaVersion":1,"entryId":"e1","entryName":"老条目","parts":[{"url":"https://x/a.zip","sha1":"111","into":null}],"installedAt":"2026-01-01T00:00:00Z"}"#;
        std::fs::write(path_of(&dir), v1).unwrap();

        let first = read(&dir).expect("旧记录可读");
        assert_eq!(first.confidence.as_deref(), Some(CONF_INFERRED));
        assert_eq!(first.entry_id, "e1");
        assert_eq!(first.entry_name, "老条目");
        assert_eq!(first.parts.len(), 1);
        assert_eq!(first.installed_at, "2026-01-01T00:00:00Z");

        // 幂等：迁移结果再迁移一次完全不变。
        let second = migrate(first.clone());
        assert_eq!(second, first);

        // 写回后再读：schema 抬升、数据不丢、confidence 仍为 inferred。
        write(&dir, &first);
        let reread = read(&dir).expect("写回后可读");
        assert_eq!(reread.schema_version, ORIGIN_SCHEMA);
        assert_eq!(reread.confidence.as_deref(), Some(CONF_INFERRED));
        assert_eq!(reread.entry_name, "老条目");
        assert_eq!(reread.parts.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：未来版本 origin.json 被当当前记录评估，或被事后推断回填降级覆盖。
    #[test]
    fn future_origin_is_rejected_and_never_backfilled_over() {
        let dir = temp_dir("future");
        let future = r#"{"schemaVersion":99,"entryId":"e1","entryName":"未来来源","parts":[],"installedAt":"2026-01-01T00:00:00Z"}"#;
        std::fs::write(path_of(&dir), future).unwrap();

        let err = read_checked(&dir).expect_err("未来来源必须拒绝");
        assert_eq!(err.code, ErrorCode::SchemaUnsupported.as_str());
        // 宽容包装 read 仍返回 None（旧契约）；生产检查路径走 read_checked。
        assert!(read(&dir).is_none());

        // 即使证据足以推断，回填也不得覆盖未来文件。
        let catalog_entry = entry(
            vec![part(
                "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/archive/main/eratw-sub-modding-main.zip",
                Some("111"),
                None,
            )],
            Some("https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/archive/main/eratw-sub-modding-main.zip"),
            None,
        );
        let catalog_page = page(vec![catalog_entry]);
        let result = backfill_from_evidence(&dir, &evidence(), &catalog_page);
        assert!(result.is_none(), "未来来源不得被推断回填覆盖");
        let raw = std::fs::read_to_string(path_of(&dir)).unwrap();
        assert!(
            raw.contains("\"schemaVersion\":99"),
            "未来 origin.json 原文必须保留"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /* ------------------------- 既有指纹/结论测试 ------------------------- */

    fn origin(parts: Vec<PartFingerprint>, installed_at: &str) -> OriginDto {
        OriginDto {
            schema_version: ORIGIN_SCHEMA,
            entry_id: "eratw-snake-full".to_string(),
            entry_name: "eraTW 画蛇添足".to_string(),
            parts,
            installed_at: installed_at.to_string(),
            confidence: Some(CONF_RECORDED.to_string()),
            source_url: None,
            evidence: Vec::new(),
            inferred_at: None,
            manual_at: None,
            channel: Some(crate::engine::catalog::CHANNEL_STABLE.to_string()),
        }
    }

    fn fingerprint(url: &str, sha1: &str, into: Option<&str>) -> PartFingerprint {
        PartFingerprint {
            url: url.to_string(),
            sha1: Some(sha1.to_string()),
            into: into.map(str::to_string),
        }
    }

    // 风险：开发版实例拿稳定包的指纹去比，于是每个开发版永远显示「有新版本」；
    // 或者反过来把开发分支的 HEAD 当成稳定版结论，玩家按提示下了一遍又没变化。
    #[test]
    fn dev_channel_compares_against_dev_head() {
        let sha_a = "a".repeat(40);
        let sha_b = "b".repeat(40);
        let dev_entry = CatalogEntryDto {
            dev: Some(crate::engine::catalog::DevChannelDto {
                provider: "gitlab".to_string(),
                repo: "era-games-zh/touhou/eratw-sub-modding".to_string(),
                branch: "develop".to_string(),
                head_sha: Some(sha_a.clone()),
                head_day: Some("2026-12-14".to_string()),
            }),
            ..entry(
                vec![part(
                    &format!(
                        "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/archive/{sha_a}/eratw-sub-modding-{sha_a}.zip"
                    ),
                    Some("111"),
                    None,
                )],
                None,
                None,
            )
        };
        let catalog_page = page(vec![dev_entry.clone()]);
        let dev_origin = origin(
            vec![fingerprint(&dev_entry.parts[0].url, "111", None)],
            "2026-12-14T00:00:00Z",
        )
        .with_channel(crate::engine::catalog::CHANNEL_DEV);

        let dto = evaluate_origin(sample_dto("i-dev"), &dev_origin, Some(&catalog_page));
        assert_eq!(dto.state, LATEST, "装的就是开发分支 HEAD，不能说有新版本");
        assert!(dto.evidence.iter().any(|code| code == "dev-channel"));

        // 开发分支往前走了：结论要变成可更新，并报开发分支的日期。
        let moved = CatalogEntryDto {
            dev: Some(crate::engine::catalog::DevChannelDto {
                head_sha: Some(sha_b),
                head_day: Some("2026-12-15".to_string()),
                ..dev_entry.dev.clone().unwrap()
            }),
            ..dev_entry
        };
        let dto = evaluate_origin(sample_dto("i-dev"), &dev_origin, Some(&page(vec![moved])));
        assert_eq!(dto.state, UPDATE_AVAILABLE);
        assert_eq!(dto.latest_updated_at.as_deref(), Some("2026-12-15"));
    }

    fn sample_dto(instance_id: &str) -> InstanceUpdateDto {
        InstanceUpdateDto {
            instance_id: instance_id.to_string(),
            instance_name: "eraTW".to_string(),
            state: UNKNOWN.to_string(),
            confidence: None,
            inferred: false,
            reason: None,
            action: None,
            entry_id: None,
            entry_name: None,
            installed_at: None,
            latest_updated_at: None,
            evidence: Vec::new(),
            checked_at: "2026-12-15T00:00:00Z".to_string(),
            error: None,
        }
    }

    #[test]
    fn same_parts_read_as_latest() {
        let origin = origin(
            vec![fingerprint("https://x/a.zip", "111", None)],
            "2026-09-01T00:00:00Z",
        );
        let entry = entry(
            vec![part("https://x/a.zip", Some("111"), None)],
            Some("https://x/a.zip"),
            None,
        );
        assert_eq!(verdict(&origin, &entry), LATEST);
    }

    #[test]
    fn changed_sha1_reads_as_outdated() {
        let origin = origin(
            vec![fingerprint("https://x/a.zip", "111", None)],
            "2026-09-01T00:00:00Z",
        );
        let entry = entry(
            vec![part("https://x/a.zip", Some("222"), None)],
            Some("https://x/a.zip"),
            None,
        );
        assert_eq!(verdict(&origin, &entry), OUTDATED);
    }

    // 风险：清单取不到时单实例结论若变成命令 Err，详情页只剩通用错误面，
    // 「刷新清单」这个唯一可执行动作永远出不来（玩家没有下一步可点）。
    #[test]
    fn missing_page_degrades_to_refresh_action_instead_of_error() {
        let origin = origin(
            vec![fingerprint("https://x/a.zip", "111", None)],
            "2026-09-01T00:00:00Z",
        );
        let dto = InstanceUpdateDto {
            instance_id: "i1".to_string(),
            instance_name: "实例一".to_string(),
            state: UNKNOWN.to_string(),
            confidence: None,
            inferred: false,
            reason: None,
            action: None,
            entry_id: None,
            entry_name: None,
            installed_at: None,
            latest_updated_at: None,
            evidence: Vec::new(),
            checked_at: "2026-12-14T00:00:00Z".to_string(),
            error: None,
        };
        let out = evaluate_origin(dto, &origin, None);
        assert_eq!(out.state, UNKNOWN);
        assert_eq!(out.reason.as_deref(), Some(REASON_CATALOG_UNAVAILABLE));
        assert_eq!(out.action.as_deref(), Some(ACTION_REFRESH_CATALOG));
        // 来源信息仍要带出来：玩家得知道这条结论是对哪个来源说的。
        assert_eq!(out.entry_name.as_deref(), Some("eraTW 画蛇添足"));
    }

    #[test]
    fn added_asset_part_reads_as_outdated() {
        let origin = origin(
            vec![fingerprint("https://x/code.zip", "111", None)],
            "2026-09-01T00:00:00Z",
        );
        let entry = entry(
            vec![
                part("https://x/code.zip", Some("111"), None),
                part("https://x/assets.zip", Some("333"), Some("resources")),
            ],
            Some("https://x/code.zip"),
            None,
        );
        assert_eq!(verdict(&origin, &entry), OUTDATED);
    }

    // 风险：全量素材主地址从 GitGud 迁到静态镜像并补上 sha1 后，旧指纹（GitGud 地址、
    // 无 sha1）被判成「可更新」，所有老实例被弹假更新提示重新下载 839 MB。
    #[test]
    fn moved_part_mirror_and_added_sha1_keep_old_install_latest() {
        let mut static_part = part(
            "https://eratw-android.asia/updates/packages/eratw-resources-aaaa.zip",
            Some("7e144632342acb989f2f3a8a1bea16dd0c1ad39f"),
            Some("resources"),
        );
        static_part.mirrors =
            vec!["https://gitgud.io/dominare/eratw-resources/-/archive/aaaa/x.zip".to_string()];
        let entry = entry(
            vec![part("https://x/code.zip", Some("333"), None), static_part],
            None,
            None,
        );
        let old_origin = origin(
            vec![
                fingerprint("https://x/code.zip", "333", None),
                PartFingerprint {
                    url: "https://gitgud.io/dominare/eratw-resources/-/archive/aaaa/x.zip"
                        .to_string(),
                    sha1: None,
                    into: Some("resources".to_string()),
                },
            ],
            "2026-09-01T00:00:00Z",
        );
        assert_eq!(
            verdict_state(&old_origin, &entry),
            LATEST,
            "同一份字节换了主地址/补了摘要不能算更新"
        );

        let wrong_sha = origin(
            vec![
                fingerprint("https://x/code.zip", "333", None),
                PartFingerprint {
                    url: "https://gitgud.io/dominare/eratw-resources/-/archive/aaaa/x.zip"
                        .to_string(),
                    sha1: Some("0000000000000000000000000000000000000000".to_string()),
                    into: Some("resources".to_string()),
                },
            ],
            "2026-09-01T00:00:00Z",
        );
        assert_eq!(verdict_state(&wrong_sha, &entry), UPDATE_AVAILABLE);
    }

    #[test]
    fn read_of_missing_or_broken_file_is_unknown() {
        let dir = temp_dir("missing");
        assert!(read(&dir).is_none());
        std::fs::write(path_of(&dir), "{not json").unwrap();
        assert!(read(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：开发版实例手动指定来源时把渠道与钉住的 commit 冲掉，检查更新立刻拿稳定
    // 指纹去比并弹出假的「可更新」。
    #[test]
    fn manual_source_keeps_dev_channel_and_pinned_parts() {
        let sha_a = "a".repeat(40);
        let dev_entry = CatalogEntryDto {
            dev: Some(crate::engine::catalog::DevChannelDto {
                provider: "gitlab".to_string(),
                repo: "era-games-zh/touhou/eratw-sub-modding".to_string(),
                branch: "develop".to_string(),
                head_sha: Some(sha_a.clone()),
                head_day: Some("2026-12-14".to_string()),
            }),
            ..entry(
                vec![part(
                    &format!(
                        "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/archive/{sha_a}/eratw-sub-modding-{sha_a}.zip"
                    ),
                    Some("111"),
                    None,
                )],
                None,
                None,
            )
        };
        let catalog_page = page(vec![dev_entry.clone()]);
        let previous = origin(
            vec![fingerprint(&dev_entry.parts[0].url, "111", None)],
            "2026-12-14T00:00:00Z",
        )
        .with_channel(crate::engine::catalog::CHANNEL_DEV);

        let dto = manual_entry_origin(&dev_entry, "2026-12-14T00:00:00Z", Some(&previous));
        assert_eq!(dto.confidence.as_deref(), Some(CONF_MANUAL));
        assert_eq!(
            dto.channel.as_deref(),
            Some(crate::engine::catalog::CHANNEL_DEV)
        );
        assert_eq!(dto.parts, previous.parts);
        let out = evaluate_origin(sample_dto("i-dev-manual"), &dto, Some(&catalog_page));
        assert_eq!(out.state, LATEST, "手动指定来源不该把开发版变成假更新");
    }
}
