//! 口上资源标签与评价（DESIGN.md §22，P9-3）。
//!
//! 边界：
//! - 只读固定 HTTPS 端点（快照 `…/updates/kojo/feedback.v1.json`，写接口 `…/kojo/feedback`），
//!   命令面不接受 URL / 任意路径；
//! - 身份、本机标签/评价/outbox、快照缓存全部落在数据根 `koujou/`，经 `store::write_json` 原子替换；
//! - 损坏文件按空状态处理并隔离为 `*.corrupt-<ts>`，保留坏文件，不崩；
//! - 写入先落本地并排队，立即返回；后台单 worker 按 outbox 顺序补发，失败退避、超限标记 failed；
//! - 事件 `baka:koujou-feedback` 只在同步成功时发，失败不发，避免 UI 重读循环。
//!
//! 词表（`feedback-schema.v1.json`）是标签分类的唯一权威；本模块不硬编码分类规则。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::paths::LauncherLayout;
use super::store;
use super::{unix_ms, EmitFn, EVENT_KOUJOU_FEEDBACK};
use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::download::read_bounded_bytes;

const SCHEMA_VERSION: u32 = 1;
const SNAPSHOT_SCHEMA_VERSION: u64 = 1;
const CACHE_TTL_MS: u64 = 12 * 60 * 60 * 1000;
const MAX_SNAPSHOT_BYTES: usize = 512 * 1024;
const MAX_REVIEW_CHARS: usize = 300;
const MAX_REVIEW_BYTES: usize = 1800;
const MAX_TAGS_PER_TARGET: usize = 16;
const MAX_SNAPSHOT_TAGS_PER_TARGET: usize = 256;
const CUSTOM_TAG_PREFIX: &str = "custom:";
const MAX_CUSTOM_TAGS: usize = 96;
const MAX_CUSTOM_TAG_LABEL_CHARS: usize = 12;
const MAX_OUTBOX_ATTEMPTS: u32 = 5;
const MAX_BACKOFF_MS: u64 = 5 * 60 * 1000;
/// 同一目标连续改标签的合并窗口：窗口内只把最后一次选择发给服务端。
/// 详情页/链接标签是"点一下切一次"的即时写，没有这个窗口时连点会撞服务端 30 次/分钟限流。
const TAG_SEND_MERGE_MS: u64 = 600;
/// 手动刷新（force）的最小间隔：缓存还新时不再重拉一遍全量快照（512KB）。
const FORCE_REFRESH_MIN_INTERVAL_MS: u64 = 30 * 1000;
/// 本机评价条数上限：超出时丢最旧的，防持久化文件与 outbox 无界增长。
const MAX_LOCAL_REVIEWS: usize = 200;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
/// 本机时钟相对服务器回拨/前跳的容忍窗口：超出未来偏移的 cachedAt 视为过期，避免永久新鲜。
const CLOCK_SKEW_MS: u64 = 5 * 60 * 1000;
/// Retry-After 秒数夹取：下限 1s 防止 0 造成紧循环，上限 5min 与退避封顶一致。
const RETRY_AFTER_FLOOR_SECS: u64 = 1;
const RETRY_AFTER_CAP_SECS: u64 = 300;

/// 公开聚合快照（R2 直读）。只以常量形式出现，不接受外部 URL。
const SNAPSHOT_URL: &str = "https://eratw-android.asia/updates/kojo/feedback.v1.json";
/// 写接口基址；子路径在发送时由固定片段拼接。
const WRITE_BASE_URL: &str = "https://eratw-android.asia/kojo/feedback";

const BUNDLED_SCHEMA: &str = include_str!("../../data/feedback-schema.v1.json");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackSchema {
    pub schema_version: u32,
    pub vocab_version: u32,
    #[serde(default)]
    pub categories: Vec<FeedbackCategory>,
    #[serde(default)]
    pub targets: Vec<FeedbackTargetDef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackCategory {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub tags: Vec<FeedbackTagDef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackTagDef {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackTargetDef {
    pub id: String,
    pub category: String,
    pub prefix: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KoujouFeedbackLoadDto {
    pub supported: bool,
    pub enabled: bool,
    pub schema: Option<FeedbackSchema>,
    pub generated_at: Option<String>,
    pub cached_at: Option<u64>,
    pub stale: bool,
    pub targets: Vec<FeedbackTargetState>,
    pub pending_count: u32,
}

impl KoujouFeedbackLoadDto {
    pub fn unsupported() -> Self {
        Self {
            supported: false,
            enabled: false,
            schema: None,
            generated_at: None,
            cached_at: None,
            stale: false,
            targets: Vec::new(),
            pending_count: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackTargetState {
    pub target_key: String,
    pub selected_tag_ids: Vec<String>,
    pub tags: Vec<FeedbackTagCount>,
    pub review_total: u32,
    pub reviews: Vec<FeedbackReview>,
    pub local_reviews: Vec<FeedbackLocalReview>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackTagCount {
    pub id: String,
    pub n: u32,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackReview {
    pub id: String,
    pub body: String,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackLocalReview {
    pub id: String,
    pub target_key: String,
    pub body: String,
    /// `pending` | `published` | `failed` | `deleted`
    pub status: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub fail_count: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KoujouFeedbackReportDto {
    pub reported: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdentityFile {
    schema_version: u32,
    install_id: String,
    created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct LocalTagState {
    tag_ids: Vec<String>,
    updated_at: u64,
    dirty: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalReviewRecord {
    id: String,
    target_key: String,
    body: String,
    status: String,
    created_at: u64,
    updated_at: u64,
    fail_count: u32,
    /// 首次 create 是否已被服务端 2xx 确认（pending 也算已受理）。
    /// 失败重试时据此区分：未 ack 重发 review_create（同 id 幂等），已 ack 改发 review_edit。
    #[serde(default)]
    created_ack: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutboxEntry {
    id: String,
    /// `tags` | `review_create` | `review_edit` | `review_delete` | `report`
    kind: String,
    target_key: String,
    review_id: Option<String>,
    payload: Value,
    attempts: u32,
    next_attempt_at: u64,
    created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct CustomTagRecord {
    id: String,
    label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct FeedbackLocalFile {
    schema_version: u32,
    #[serde(default)]
    tags: BTreeMap<String, LocalTagState>,
    #[serde(default)]
    reviews: BTreeMap<String, LocalReviewRecord>,
    #[serde(default)]
    outbox: Vec<OutboxEntry>,
    /// 玩家自定义标签：只在本机词表里生效，不上传服务端。
    #[serde(default)]
    custom_tags: Vec<CustomTagRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotTagCount {
    id: String,
    #[serde(default)]
    n: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotReview {
    id: String,
    body: String,
    #[serde(default)]
    created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SnapshotTarget {
    #[serde(default)]
    tags: Vec<SnapshotTagCount>,
    #[serde(default)]
    review_total: u32,
    #[serde(default)]
    reviews: Vec<SnapshotReview>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FeedbackSnapshot {
    schema_version: u32,
    #[serde(default)]
    vocab_version: u32,
    #[serde(default)]
    generated_at: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    targets: BTreeMap<String, SnapshotTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FeedbackCacheFile {
    schema_version: u32,
    cached_at: u64,
    vocab_version: u32,
    snapshot: FeedbackSnapshot,
}

/// 反馈后台运行时：outbox 补发单 worker、快照刷新 single-flight、本机文件读改写锁。
pub struct FeedbackRuntime {
    sync_guard: Arc<AtomicBool>,
    refresh_guard: Arc<AtomicBool>,
    wake: Arc<AtomicBool>,
    io: Arc<Mutex<()>>,
}

impl FeedbackRuntime {
    pub fn new() -> Self {
        Self {
            sync_guard: Arc::new(AtomicBool::new(false)),
            refresh_guard: Arc::new(AtomicBool::new(false)),
            wake: Arc::new(AtomicBool::new(false)),
            io: Arc::new(Mutex::new(())),
        }
    }

    /// 触发 outbox 补发；已有 worker 在跑时置唤醒位，worker 本轮结束后会再扫一次。
    pub fn kick_sync(self: &Arc<Self>, layout: LauncherLayout, emit: Option<EmitFn>) {
        if self
            .sync_guard
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.wake.store(true, Ordering::Release);
            return;
        }
        let runtime = self.clone();
        tokio::spawn(async move {
            let _guard = SyncGuard(runtime.sync_guard.clone());
            runtime.run_worker(layout, emit).await;
        });
    }
}

struct SyncGuard(Arc<AtomicBool>);

impl Drop for SyncGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn internal(message: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::Internal, message)
}

fn is_valid_install_id(value: &str) -> bool {
    // 服务端身份正则 ^[0-9a-f]{64}$：只收小写 hex，大写会被永久 400。
    value.len() == 64
        && value
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

fn new_event_id() -> String {
    new_review_id()
}

/// UUID v4 字符串（16 随机字节，版本/变体位按 RFC 4122 设置）。
fn new_review_id() -> String {
    let mut raw = [0u8; 16];
    if getrandom::fill(&mut raw).is_err() {
        // 极端情况下随机源不可用：退回时间+进程混合，仍保证本机唯一形态。
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        for (i, byte) in raw.iter_mut().enumerate() {
            *byte = (nanos >> (i % 8 * 8)) as u8 ^ (i as u8).wrapping_mul(0x9E);
        }
    }
    raw[6] = (raw[6] & 0x0F) | 0x40;
    raw[8] = (raw[8] & 0x3F) | 0x80;
    let hex = hex::encode(raw);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// 损坏文件隔离：改名保留坏文件（`.corrupt-<ms>`），不删除、不覆盖。
fn quarantine_corrupt(path: &std::path::Path) {
    if !path.exists() {
        return;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("feedback-file");
    let dest = path.with_file_name(format!("{name}.corrupt-{}", unix_ms()));
    let _ = std::fs::rename(path, &dest);
}

fn bundled_schema() -> Option<FeedbackSchema> {
    let schema: FeedbackSchema = serde_json::from_str(BUNDLED_SCHEMA).ok()?;
    if schema.schema_version != SCHEMA_VERSION {
        return None;
    }
    Some(schema)
}

fn is_custom_tag_id(id: &str) -> bool {
    id.starts_with(CUSTOM_TAG_PREFIX)
}

fn normalize_custom_tag_label(raw: &str) -> LauncherResult<String> {
    let label = raw.trim();
    if label.is_empty() {
        return Err(internal("标签名称不能为空"));
    }
    if label.chars().count() > MAX_CUSTOM_TAG_LABEL_CHARS {
        return Err(internal("标签名称过长"));
    }
    if label
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '<' | '>' | '/' | '\\'))
        || label.contains("://")
    {
        return Err(internal("标签名称含非法字符"));
    }
    Ok(label.to_string())
}

fn clean_custom_tags(records: Vec<CustomTagRecord>) -> Vec<CustomTagRecord> {
    let mut seen_ids = HashSet::new();
    let mut seen_labels = HashSet::new();
    let mut out = Vec::new();
    for record in records {
        if out.len() >= MAX_CUSTOM_TAGS {
            break;
        }
        if !is_custom_tag_id(&record.id) || !seen_ids.insert(record.id.clone()) {
            continue;
        }
        let Ok(label) = normalize_custom_tag_label(&record.label) else {
            continue;
        };
        let key = label.to_lowercase();
        if !seen_labels.insert(key) {
            continue;
        }
        out.push(CustomTagRecord {
            id: record.id,
            label,
        });
    }
    out
}

/// 把本机自定义标签注入可写的口上/补丁类目；链接状态类目保持固定词表。
fn schema_with_custom_tags(
    mut schema: FeedbackSchema,
    custom_tags: &[CustomTagRecord],
) -> FeedbackSchema {
    if custom_tags.is_empty() {
        return schema;
    }
    let defs: Vec<FeedbackTagDef> = custom_tags
        .iter()
        .map(|record| FeedbackTagDef {
            id: record.id.clone(),
            label: record.label.clone(),
            group: "自定义".to_string(),
            mode: "multi".to_string(),
            retired: None,
        })
        .collect();
    for category in &mut schema.categories {
        if matches!(category.id.as_str(), "kojo" | "patch") {
            category.tags.extend(defs.iter().cloned());
        }
    }
    schema
}

fn schema_with_local_custom(layout: &LauncherLayout) -> Option<FeedbackSchema> {
    let base = bundled_schema()?;
    let local = load_local_file(layout);
    Some(schema_with_custom_tags(base, &local.custom_tags))
}

/// 自定义标签只在本机生效：发往服务端的标签集合必须剔除 `custom:*`。
fn outbound_tag_ids(tag_ids: &[String]) -> Vec<String> {
    tag_ids
        .iter()
        .filter(|id| !is_custom_tag_id(id))
        .cloned()
        .collect()
}

fn new_custom_tag_id() -> String {
    let mut raw = [0u8; 8];
    if getrandom::fill(&mut raw).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        raw.copy_from_slice(&nanos.to_le_bytes());
    }
    format!("{CUSTOM_TAG_PREFIX}{}", hex::encode(raw))
}

fn cache_is_fresh(cached_at: u64) -> bool {
    cached_within(cached_at, CACHE_TTL_MS)
}

/// 缓存时间戳是否落在 `window_ms` 内。时钟回拨导致 cached_at 落在未来时，
/// 超过容忍窗口一律视为过期，避免 saturating_sub=0 永久新鲜。
fn cached_within(cached_at: u64, window_ms: u64) -> bool {
    let now = unix_ms() as u128;
    let cached = u128::from(cached_at);
    if cached > now + u128::from(CLOCK_SKEW_MS) {
        return false;
    }
    now.saturating_sub(cached) < u128::from(window_ms)
}

/// 读取或生成本机匿名 installId（32 字节随机的 64 位小写 hex）。只生成一次。
/// 任何错误/日志都不得携带 installId。
pub fn get_or_create_install_id(layout: &LauncherLayout) -> LauncherResult<String> {
    let path = layout.koujou_identity_file();
    if let Ok(bytes) = std::fs::read(&path) {
        if let Ok(file) = serde_json::from_slice::<IdentityFile>(&bytes) {
            if file.schema_version == SCHEMA_VERSION && is_valid_install_id(&file.install_id) {
                return Ok(file.install_id);
            }
        }
        quarantine_corrupt(&path);
    }
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw)
        .map_err(|err| internal("生成匿名身份失败").detail(err.to_string()))?;
    let install_id = hex::encode(raw);
    let file = IdentityFile {
        schema_version: SCHEMA_VERSION,
        install_id: install_id.clone(),
        created_at: unix_ms() as u64,
    };
    store::write_json(&path, &file)?;
    Ok(install_id)
}

fn load_local_file(layout: &LauncherLayout) -> FeedbackLocalFile {
    let path = layout.koujou_feedback_local_file();
    let Ok(bytes) = std::fs::read(&path) else {
        return FeedbackLocalFile::default();
    };
    match serde_json::from_slice::<FeedbackLocalFile>(&bytes) {
        Ok(mut file) if file.schema_version == SCHEMA_VERSION => {
            file.custom_tags = clean_custom_tags(file.custom_tags);
            // 空选择且未同步的标签状态没有保留价值，避免文件无限增长。
            file.tags
                .retain(|_, state| !state.tag_ids.is_empty() || state.dirty);
            file
        }
        _ => {
            quarantine_corrupt(&path);
            FeedbackLocalFile::default()
        }
    }
}

fn save_local_file(layout: &LauncherLayout, file: &FeedbackLocalFile) -> LauncherResult<()> {
    let mut file = file.clone();
    file.schema_version = SCHEMA_VERSION;
    trim_local_reviews(&mut file);
    store::write_json(&layout.koujou_feedback_local_file(), &file)
}

/// 本机评价超过上限时丢最旧的，并移除对应的待发写入。
/// 只在无账号、纯本机投稿的场景下生效：正常用量远达不到 200 条，这里防的是坏数据/长期积压把文件撑大。
fn trim_local_reviews(file: &mut FeedbackLocalFile) {
    if file.reviews.len() <= MAX_LOCAL_REVIEWS {
        return;
    }
    let mut ordered: Vec<(String, u64)> = file
        .reviews
        .iter()
        .map(|(id, review)| (id.clone(), review.created_at))
        .collect();
    ordered.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let drop_count = file.reviews.len() - MAX_LOCAL_REVIEWS;
    for (id, _) in ordered.into_iter().take(drop_count) {
        file.reviews.remove(&id);
    }
    let alive: std::collections::HashSet<String> = file.reviews.keys().cloned().collect();
    file.outbox.retain(|entry| match entry.review_id.as_deref() {
        // 举报指向远端评价（可能不在本机表里），不能按本地表裁剪。
        Some(id) if matches!(entry.kind.as_str(), "review_create" | "review_edit" | "review_delete") => {
            alive.contains(id)
        }
        _ => true,
    });
}

fn read_cache_file(layout: &LauncherLayout) -> Option<FeedbackCacheFile> {
    let path = layout.koujou_feedback_cache_file();
    // 文件不存在（首次）静默 None；读到字节但解析失败/版本不符都隔离坏文件，不崩、不覆盖证据。
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => return None,
    };
    match serde_json::from_slice::<FeedbackCacheFile>(&bytes) {
        Ok(file) if file.schema_version == SCHEMA_VERSION => Some(file),
        Ok(_) => {
            quarantine_corrupt(&path);
            None
        }
        Err(_) => {
            quarantine_corrupt(&path);
            None
        }
    }
}

fn write_cache_file(layout: &LauncherLayout, snapshot: &FeedbackSnapshot) -> LauncherResult<()> {
    let file = FeedbackCacheFile {
        schema_version: SCHEMA_VERSION,
        cached_at: unix_ms() as u64,
        vocab_version: snapshot.vocab_version,
        snapshot: snapshot.clone(),
    };
    store::write_json(&layout.koujou_feedback_cache_file(), &file)
}

/// 解析快照 generatedAt（RFC3339/ISO8601，支持 `Z` 与 `±HH:MM`、可选小数秒）为 epoch 秒。
/// 解析失败返回 None（调用方保守放行，避免因格式差异误拒合法快照）。
fn parse_generated_epoch(raw: Option<&str>) -> Option<i64> {
    let s = raw?.trim();
    let b = s.as_bytes();
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u32 = s.get(11..13)?.parse().ok()?;
    let minute: u32 = s.get(14..16)?.parse().ok()?;
    let second: u32 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut idx = 19;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
    }
    let tz = if idx < b.len() { &s[idx..] } else { "Z" };
    let offset_sec = parse_tz_offset(tz)?;
    let days = days_from_civil(year, month, day);
    Some(
        days * 86400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second)
            - offset_sec,
    )
}

fn parse_tz_offset(tz: &str) -> Option<i64> {
    if tz == "Z" || tz == "z" {
        return Some(0);
    }
    let sign = match tz.as_bytes().first() {
        Some(b'+') => 1,
        Some(b'-') => -1,
        _ => return None,
    };
    let digits: String = tz[1..]
        .chars()
        .filter(|c| *c == ':' || c.is_ascii_digit())
        .collect();
    let compact = digits.replace(':', "");
    if compact.len() != 4 {
        return None;
    }
    let hours: i64 = compact.get(0..2)?.parse().ok()?;
    let minutes: i64 = compact.get(2..4)?.parse().ok()?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60))
}

/// Howard Hinnant days-from-civil：公历日期 → 自 1970-01-01 的天数。
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y / 400 } else { (y - 399) / 400 };
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// 单调提交缓存：在 runtime.io 锁内比较 generatedAt，旧快照（并发乱序/CDN 倒退）拒绝覆盖；
/// 同代次允许刷新 cachedAt。返回是否实际写入。锁不跨 await。
fn commit_cache_file(
    layout: &LauncherLayout,
    snapshot: &FeedbackSnapshot,
    io: &Mutex<()>,
) -> LauncherResult<bool> {
    let _guard = io.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = read_cache_file(layout) {
        if let (Some(old), Some(new)) = (
            parse_generated_epoch(existing.snapshot.generated_at.as_deref()),
            parse_generated_epoch(snapshot.generated_at.as_deref()),
        ) {
            if new < old {
                return Ok(false);
            }
        }
    }
    write_cache_file(layout, snapshot)?;
    Ok(true)
}

fn validate_snapshot(snapshot: &FeedbackSnapshot) -> LauncherResult<()> {
    if snapshot.targets.len() > 500 {
        return Err(internal("反馈快照目标过多"));
    }
    for (key, target) in &snapshot.targets {
        if key.is_empty() || key.len() > 200 {
            return Err(internal("反馈快照目标键异常"));
        }
        if target.tags.len() > MAX_SNAPSHOT_TAGS_PER_TARGET || target.reviews.len() > 50 {
            return Err(internal("反馈快照条目过多"));
        }
        if target.review_total > 100_000_000 {
            return Err(internal("反馈快照计数异常"));
        }
        let mut seen_tags = HashSet::new();
        for tag in &target.tags {
            if tag.id.is_empty() || tag.id.len() > 64 || tag.n > 100_000_000 {
                return Err(internal("反馈快照标签异常"));
            }
            if !seen_tags.insert(tag.id.as_str()) {
                return Err(internal("反馈快照标签重复"));
            }
        }
        let mut seen_reviews = HashSet::new();
        for review in &target.reviews {
            if review.id.is_empty() || review.id.len() > 64 {
                return Err(internal("反馈快照评价标识异常"));
            }
            if !seen_reviews.insert(review.id.as_str()) {
                return Err(internal("反馈快照评价重复"));
            }
            // 与写入口同口径：码位 + UTF-8 字节双上限，拒绝 NUL/控制字符（保留换行）。
            if review.body.chars().count() > MAX_REVIEW_CHARS
                || review.body.len() > MAX_REVIEW_BYTES
                || review.body.chars().any(|c| c.is_control() && c != '\n')
            {
                return Err(internal("反馈快照评价内容异常"));
            }
        }
    }
    Ok(())
}

/// 解析远端快照：schemaVersion 必须为 1，体积/条目超限时拒绝（调用方保留旧缓存）。
fn parse_snapshot(bytes: &[u8]) -> LauncherResult<FeedbackSnapshot> {
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(internal("反馈快照过大"));
    }
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|err| internal("反馈快照无法解析").detail(err.to_string()))?;
    if value.get("schemaVersion").and_then(Value::as_u64) != Some(SNAPSHOT_SCHEMA_VERSION) {
        return Err(LauncherErrorDto::new(
            ErrorCode::SchemaUnsupported,
            "反馈快照版本不支持",
        ));
    }
    let snapshot: FeedbackSnapshot = serde_json::from_value(value)
        .map_err(|err| internal("反馈快照无法解析").detail(err.to_string()))?;
    validate_snapshot(&snapshot)?;
    Ok(snapshot)
}

/// 反馈专用 HTTP 客户端：固定 https 端点、4s 连接/10s 总超时、**不跟随重定向**。
/// 写请求若跟随 301/302 可能把 installId/body 转发到别的 host，或把 POST 改成 GET，故一律拒绝。
fn feedback_client() -> LauncherResult<Client> {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    crate::engine::http::with_system_proxy(Client::builder())
        .user_agent("baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)")
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(FETCH_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| internal("创建反馈 HTTP 客户端失败").detail(err.to_string()))
}

async fn fetch_snapshot(client: &Client) -> LauncherResult<FeedbackSnapshot> {
    let bytes = read_bounded_bytes(
        client,
        SNAPSHOT_URL,
        MAX_SNAPSHOT_BYTES,
        Some(FETCH_TIMEOUT),
    )
    .await
    .map_err(|err| {
        LauncherErrorDto::new(ErrorCode::SourceNetwork, "无法获取口上反馈快照")
            .detail(err.to_string())
    })?;
    parse_snapshot(&bytes)
}

fn spawn_background_snapshot(
    layout: LauncherLayout,
    emit: Option<EmitFn>,
    guard: Arc<AtomicBool>,
    io: Arc<Mutex<()>>,
) {
    if guard
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tokio::spawn(async move {
        let _guard = RefreshGuard(guard);
        let Ok(client) = feedback_client() else {
            return;
        };
        match fetch_snapshot(&client).await {
            Ok(snapshot) => {
                // 锁内单调比较 generatedAt，并发 force/后台刷新乱序完成也不会用旧快照覆盖新缓存。
                if commit_cache_file(&layout, &snapshot, &io).unwrap_or(false) {
                    if let Some(emit) = emit {
                        emit(
                            EVENT_KOUJOU_FEEDBACK,
                            json!({
                                "ok": true,
                                "cachedAt": unix_ms(),
                                "vocabVersion": snapshot.vocab_version,
                            }),
                        );
                    }
                }
            }
            // 失败不 emit：避免过期缓存 + 失败回调形成无限重读循环。
            Err(_) => {}
        }
    });
}

struct RefreshGuard(Arc<AtomicBool>);

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// 目标键形状闸：`kojo:<id>` / `patch:<id>` / `link:<resourceId>:l<12hex>`。
/// 只做结构校验（命令面不接受任意字符串拼路径/URL）；标签类目归属由词表判定。
fn validate_target_key(raw: &str) -> LauncherResult<String> {
    let key = raw.trim();
    // 与服务端/目录一致：资源 id 为 1–20 位数字（kojo:/patch:），linkId 为小写 `l` + 12 hex。
    let resource_id_ok = |rest: &str| {
        !rest.is_empty() && rest.len() <= 20 && rest.chars().all(|c| c.is_ascii_digit())
    };
    let link_id_ok = |link: &str| {
        link.len() == 13
            && link.starts_with('l')
            && link[1..]
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    };
    let ok = if let Some(rest) = key.strip_prefix("kojo:") {
        resource_id_ok(rest)
    } else if let Some(rest) = key.strip_prefix("patch:") {
        resource_id_ok(rest)
    } else if let Some(rest) = key.strip_prefix("link:") {
        match rest.rsplit_once(':') {
            Some((resource, link)) => {
                let resource_rest = resource
                    .strip_prefix("kojo:")
                    .or_else(|| resource.strip_prefix("patch:"))
                    .unwrap_or("");
                (resource.starts_with("kojo:") || resource.starts_with("patch:"))
                    && resource_id_ok(resource_rest)
                    && link_id_ok(link)
            }
            None => false,
        }
    } else {
        false
    };
    if !ok {
        return Err(internal("目标标识无效"));
    }
    Ok(key.to_string())
}

fn target_def_for<'a>(
    schema: &'a FeedbackSchema,
    target_key: &str,
) -> Option<&'a FeedbackTargetDef> {
    schema
        .targets
        .iter()
        .find(|def| !def.prefix.is_empty() && target_key.starts_with(&def.prefix))
}

/// 标签校验：必须属于当前目标类目、未退役、数量 ≤32、single 组互斥；去重保序。
fn validate_tag_ids(
    schema: &FeedbackSchema,
    target_key: &str,
    tag_ids: &[String],
) -> LauncherResult<Vec<String>> {
    let target_def =
        target_def_for(schema, target_key).ok_or_else(|| internal("目标不在反馈词表内"))?;
    let category = schema
        .categories
        .iter()
        .find(|c| c.id == target_def.category)
        .ok_or_else(|| internal("反馈词表类目缺失"))?;
    if tag_ids.len() > MAX_TAGS_PER_TARGET {
        return Err(internal("标签数量超出限制"));
    }
    let mut seen = HashSet::new();
    let mut single_groups: HashMap<&str, usize> = HashMap::new();
    let mut out = Vec::with_capacity(tag_ids.len());
    for raw in tag_ids {
        let id = raw.trim();
        if id.is_empty() || !seen.insert(id.to_string()) {
            continue;
        }
        let tag = category
            .tags
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| internal("标签不存在"))?;
        if tag.retired == Some(true) {
            return Err(internal("标签已下线"));
        }
        if tag.mode == "single" && !tag.group.is_empty() {
            let count = single_groups.entry(tag.group.as_str()).or_insert(0);
            *count += 1;
            if *count > 1 {
                return Err(internal("同一组标签只能选择一个"));
            }
        }
        out.push(id.to_string());
    }
    Ok(out)
}

fn validate_review_id(raw: &str) -> LauncherResult<String> {
    let id = raw.trim();
    // 服务端评价主键为 UUID；编辑/删除/举报路径只接受规范 UUID，避免任意字符串进 URL 路径。
    if !is_uuid_shape(id) {
        return Err(internal("评价标识无效"));
    }
    Ok(id.to_string())
}

/// 评价正文同口径校验：trim、CRLF→LF、≤300 码位且 ≤1800 UTF-8 字节、
/// 拒绝控制字符与 URL/HTML 标签。返回规范化后的正文。
fn normalize_review_body(raw: &str) -> LauncherResult<String> {
    let normalized = raw
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string();
    if normalized.is_empty() {
        return Err(internal("评价内容不能为空"));
    }
    if normalized.chars().count() > MAX_REVIEW_CHARS {
        return Err(internal("评价不能超过 300 字"));
    }
    if normalized.len() > MAX_REVIEW_BYTES {
        return Err(internal("评价内容过长"));
    }
    if normalized.chars().any(|c| c.is_control() && c != '\n') {
        return Err(internal("评价含非法字符"));
    }
    let lower = normalized.to_ascii_lowercase();
    if lower.contains("http://") || lower.contains("https://") {
        return Err(internal("评价不能包含链接"));
    }
    let mut chars = normalized.chars();
    while let Some(c) = chars.next() {
        if c == '<' {
            if let Some(next) = chars.next() {
                if next.is_ascii_alphabetic() || next == '/' {
                    return Err(internal("评价不能包含标签"));
                }
            }
        }
    }
    Ok(normalized)
}

fn normalize_reason(raw: &str) -> LauncherResult<String> {
    let reason = raw.trim().to_string();
    if reason.is_empty() || reason.chars().count() > 200 || reason.chars().any(char::is_control) {
        return Err(internal("举报理由无效"));
    }
    Ok(reason)
}

fn to_local_review_dto(record: &LocalReviewRecord) -> FeedbackLocalReview {
    FeedbackLocalReview {
        id: record.id.clone(),
        target_key: record.target_key.clone(),
        body: record.body.clone(),
        status: record.status.clone(),
        created_at: record.created_at,
        updated_at: record.updated_at,
        fail_count: record.fail_count,
    }
}

/// 枚举目录中的目标键：资源本身（`kojo:`/`patch:`）+ 带稳定 linkId 的链接。
/// 目录读取失败时返回空集，反馈仍可展示本机状态。
fn catalog_target_keys(layout: &LauncherLayout) -> Vec<String> {
    let catalog =
        super::koujou::cached_catalog(layout).or_else(|| super::koujou::bundled_catalog().ok());
    let Some(catalog) = catalog else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    for resource in &catalog.resources {
        if resource.id.starts_with("kojo:") || resource.id.starts_with("patch:") {
            keys.push(resource.id.clone());
        }
        for link in &resource.links {
            if let Some(link_id) = link.link_id.as_deref() {
                if !link_id.is_empty() {
                    keys.push(format!("link:{}:{link_id}", resource.id));
                }
            }
        }
    }
    keys
}

fn build_target_state(
    target_key: &str,
    cache: Option<&FeedbackCacheFile>,
    local: &FeedbackLocalFile,
) -> FeedbackTargetState {
    let snapshot_target = cache.and_then(|c| c.snapshot.targets.get(target_key));
    let selected_tag_ids = local
        .tags
        .get(target_key)
        .map(|state| state.tag_ids.clone())
        .unwrap_or_default();
    let tags = snapshot_target
        .map(|target| {
            target
                .tags
                .iter()
                .filter(|tag| tag.n > 0)
                .map(|tag| FeedbackTagCount {
                    id: tag.id.clone(),
                    n: tag.n,
                })
                .collect()
        })
        .unwrap_or_default();
    // 本地覆盖层遮蔽旧快照：同 id 评价若本机非 published（编辑待审/失败/已删除）或正文已变，
    // 旧快照正文不得再出现在公开列表（§22.1 先审后发；编辑退回 pending 后旧正文应立即摘除）。
    let local_by_id: HashMap<&str, &LocalReviewRecord> =
        local.reviews.values().map(|r| (r.id.as_str(), r)).collect();
    let mut shadowed = 0u32;
    let reviews = snapshot_target
        .map(|target| {
            target
                .reviews
                .iter()
                .filter_map(|review| {
                    if let Some(local_review) = local_by_id.get(review.id.as_str()) {
                        let conflict =
                            local_review.status != "published" || local_review.body != review.body;
                        if conflict {
                            shadowed += 1;
                            return None;
                        }
                    }
                    Some(FeedbackReview {
                        id: review.id.clone(),
                        body: review.body.clone(),
                        created_at: review.created_at,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    // 计数随本次被遮蔽的快照条目扣减，避免“总数”与可见列表不一致。
    let review_total = snapshot_target
        .map(|t| t.review_total.saturating_sub(shadowed))
        .unwrap_or(0);
    let mut local_reviews: Vec<FeedbackLocalReview> = local
        .reviews
        .values()
        .filter(|review| review.target_key == target_key)
        .map(to_local_review_dto)
        .collect();
    local_reviews.sort_by_key(|review| review.created_at);
    FeedbackTargetState {
        target_key: target_key.to_string(),
        selected_tag_ids,
        tags,
        review_total,
        reviews,
        local_reviews,
    }
}

fn build_load_dto(
    layout: &LauncherLayout,
    schema: Option<FeedbackSchema>,
    cache: Option<&FeedbackCacheFile>,
    local: &FeedbackLocalFile,
    stale: bool,
) -> KoujouFeedbackLoadDto {
    let mut keys: BTreeSet<String> = BTreeSet::new();
    for key in catalog_target_keys(layout) {
        keys.insert(key);
    }
    if let Some(cache) = cache {
        for key in cache.snapshot.targets.keys() {
            keys.insert(key.clone());
        }
    }
    for key in local.tags.keys() {
        keys.insert(key.clone());
    }
    for review in local.reviews.values() {
        keys.insert(review.target_key.clone());
    }

    let targets = keys
        .iter()
        .map(|key| build_target_state(key, cache, local))
        .collect();
    let pending_count = local.outbox.len() as u32
        + local
            .reviews
            .values()
            .filter(|review| review.status == "failed")
            .count() as u32;

    KoujouFeedbackLoadDto {
        supported: true,
        enabled: cache.and_then(|c| c.snapshot.enabled).unwrap_or(true),
        schema,
        generated_at: cache.and_then(|c| c.snapshot.generated_at.clone()),
        cached_at: cache.map(|c| c.cached_at),
        stale,
        targets,
        pending_count,
    }
}

/// 加载反馈面板：词表 + 本机覆盖层 + 远端快照缓存；过期/无缓存时后台 single-flight 刷新。
/// 任何网络失败都不阻塞返回，反馈与口上目录读取解耦。
pub async fn load_for_ui(
    layout: &LauncherLayout,
    force: bool,
    emit: Option<EmitFn>,
    runtime: Arc<FeedbackRuntime>,
) -> LauncherResult<KoujouFeedbackLoadDto> {
    // 身份生成失败不阻塞读侧（写操作会再次尝试并报错）。
    let _ = get_or_create_install_id(layout);

    if force {
        // 手动刷新也要有冷却：连点刷新时缓存还新就直接用，不再重拉全量快照（512KB）。
        let refreshed_recently = read_cache_file(layout)
            .map(|cache| cached_within(cache.cached_at, FORCE_REFRESH_MIN_INTERVAL_MS))
            .unwrap_or(false);
        if !refreshed_recently {
            if let Ok(client) = feedback_client() {
                if let Ok(snapshot) = fetch_snapshot(&client).await {
                    let _ = commit_cache_file(layout, &snapshot, &runtime.io);
                }
            }
        }
    } else {
        let fresh = read_cache_file(layout)
            .map(|cache| cache_is_fresh(cache.cached_at))
            .unwrap_or(false);
        if !fresh {
            spawn_background_snapshot(
                layout.clone(),
                emit.clone(),
                runtime.refresh_guard.clone(),
                runtime.io.clone(),
            );
        }
    }

    let cache = read_cache_file(layout);

    // 脏标签在面板打开时重新入队（标签保留 dirty，不丢选择）；
    // 只要 outbox 还有待发条目（含上次进程遗留、或本次新入队）就触发补发，
    // 否则重启后只展开面板不操作标签时，滞留条目会一直不发送。
    reenqueue_dirty_tags(layout, &runtime);
    let has_pending = {
        let _guard = runtime.io.lock().unwrap_or_else(|e| e.into_inner());
        !load_local_file(layout).outbox.is_empty()
    };
    if has_pending {
        runtime.kick_sync(layout.clone(), emit.clone());
    }
    // 快照已包含本机 pending 评价时收敛为 published。
    converge_pending_reviews(layout, &runtime, cache.as_ref());

    let local = {
        let _guard = runtime.io.lock().unwrap_or_else(|e| e.into_inner());
        load_local_file(layout)
    };
    let schema = bundled_schema().map(|base| schema_with_custom_tags(base, &local.custom_tags));
    let stale = cache
        .as_ref()
        .map(|c| !cache_is_fresh(c.cached_at))
        .unwrap_or(true);
    Ok(build_load_dto(
        layout,
        schema,
        cache.as_ref(),
        &local,
        stale,
    ))
}

fn reenqueue_dirty_tags(layout: &LauncherLayout, runtime: &FeedbackRuntime) -> bool {
    let _guard = runtime.io.lock().unwrap_or_else(|e| e.into_inner());
    let mut local = load_local_file(layout);
    let now = unix_ms() as u64;
    let mut changed = false;
    for (target_key, state) in &local.tags {
        if !state.dirty {
            continue;
        }
        let already_queued = local
            .outbox
            .iter()
            .any(|entry| entry.kind == "tags" && &entry.target_key == target_key);
        if already_queued {
            continue;
        }
        let payload_ids = outbound_tag_ids(&state.tag_ids);
        local.outbox.push(OutboxEntry {
            id: new_event_id(),
            kind: "tags".to_string(),
            target_key: target_key.clone(),
            review_id: None,
            payload: json!({ "targetKey": target_key, "tagIds": payload_ids }),
            attempts: 0,
            next_attempt_at: 0,
            created_at: now,
        });
        changed = true;
    }
    if changed {
        let _ = save_local_file(layout, &local);
    }
    changed
}

fn converge_pending_reviews(
    layout: &LauncherLayout,
    runtime: &FeedbackRuntime,
    cache: Option<&FeedbackCacheFile>,
) {
    let Some(cache) = cache else {
        return;
    };
    let _guard = runtime.io.lock().unwrap_or_else(|e| e.into_inner());
    let mut local = load_local_file(layout);
    let now = unix_ms() as u64;
    let mut changed = false;
    for review in local.reviews.values_mut() {
        if review.status != "pending" && review.status != "failed" {
            continue;
        }
        // 编辑退回待审后，旧快照在 Cron 刷新前仍含该 id 与旧正文；只有快照正文与本机
        // 当前正文一致（新评价已过审，或编辑已重新过审）才收敛为 published，避免把
        // “编辑待审”误判成已发布。
        let remote = cache
            .snapshot
            .targets
            .get(&review.target_key)
            .and_then(|target| target.reviews.iter().find(|r| r.id == review.id));
        let Some(remote) = remote else {
            continue;
        };
        if remote.body != review.body {
            continue;
        }
        review.status = "published".to_string();
        review.updated_at = now;
        changed = true;
        let before = local.outbox.len();
        local.outbox.retain(|entry| {
            !(entry.review_id.as_deref() == Some(review.id.as_str())
                && matches!(entry.kind.as_str(), "review_create" | "review_edit"))
        });
        if local.outbox.len() != before {
            changed = true;
        }
    }
    if changed {
        let _ = save_local_file(layout, &local);
    }
}

/// 快照 enabled:false（运维止血开关，§22.5）时写入口只读：不排队、不发请求，保留已有本地数据。
/// 无缓存（尚未拉到快照）时乐观放行，避免首屏无缓存时误锁。
fn feedback_writes_enabled(layout: &LauncherLayout) -> bool {
    match read_cache_file(layout) {
        Some(cache) => cache.snapshot.enabled != Some(false),
        None => true,
    }
}

fn ensure_writes_enabled(layout: &LauncherLayout) -> LauncherResult<()> {
    if feedback_writes_enabled(layout) {
        Ok(())
    } else {
        Err(internal("反馈功能已关闭"))
    }
}

pub fn set_tags(
    layout: &LauncherLayout,
    runtime: &Arc<FeedbackRuntime>,
    emit: Option<EmitFn>,
    target_key: &str,
    tag_ids: &[String],
) -> LauncherResult<FeedbackTargetState> {
    let schema = schema_with_local_custom(layout).ok_or_else(|| internal("反馈词表暂不可用"))?;
    set_tags_with_schema(layout, runtime, emit, &schema, target_key, tag_ids)
}

/// 新增本机自定义标签；返回注入后的新词表，不触发网络请求。
pub fn add_custom_tag(layout: &LauncherLayout, label: &str) -> LauncherResult<FeedbackSchema> {
    let label = normalize_custom_tag_label(label)?;
    let base = bundled_schema().ok_or_else(|| internal("反馈词表暂不可用"))?;
    let mut local = load_local_file(layout);
    if local.custom_tags.len() >= MAX_CUSTOM_TAGS {
        return Err(internal("自定义标签数量已达上限"));
    }
    let key = label.to_lowercase();
    let built_in_duplicate = base
        .categories
        .iter()
        .flat_map(|category| category.tags.iter())
        .any(|tag| tag.label.to_lowercase() == key);
    let custom_duplicate = local
        .custom_tags
        .iter()
        .any(|tag| tag.label.to_lowercase() == key);
    if built_in_duplicate || custom_duplicate {
        return Err(internal("标签已存在"));
    }
    local.custom_tags.push(CustomTagRecord {
        id: new_custom_tag_id(),
        label,
    });
    local.custom_tags = clean_custom_tags(local.custom_tags);
    save_local_file(layout, &local)?;
    Ok(schema_with_custom_tags(base, &local.custom_tags))
}

/// 删除本机自定义标签，并从本机已选标签里一并摘除；不改服务端已有票（自定义标签从未上传）。
pub fn delete_custom_tag(layout: &LauncherLayout, tag_id: &str) -> LauncherResult<FeedbackSchema> {
    let tag_id = tag_id.trim();
    if !is_custom_tag_id(tag_id) {
        return Err(internal("只能删除自定义标签"));
    }
    let base = bundled_schema().ok_or_else(|| internal("反馈词表暂不可用"))?;
    let mut local = load_local_file(layout);
    let before = local.custom_tags.len();
    local.custom_tags.retain(|tag| tag.id != tag_id);
    if local.custom_tags.len() == before {
        return Err(internal("自定义标签不存在"));
    }
    for state in local.tags.values_mut() {
        state.tag_ids.retain(|id| id != tag_id);
    }
    local
        .tags
        .retain(|_, state| !state.tag_ids.is_empty() || state.dirty);
    save_local_file(layout, &local)?;
    Ok(schema_with_custom_tags(base, &local.custom_tags))
}

pub(crate) fn set_tags_with_schema(
    layout: &LauncherLayout,
    runtime: &Arc<FeedbackRuntime>,
    emit: Option<EmitFn>,
    schema: &FeedbackSchema,
    target_key: &str,
    tag_ids: &[String],
) -> LauncherResult<FeedbackTargetState> {
    ensure_writes_enabled(layout)?;
    let target_key = validate_target_key(target_key)?;
    let valid_ids = validate_tag_ids(schema, &target_key, tag_ids)?;
    let payload_ids = outbound_tag_ids(&valid_ids);
    let now = unix_ms() as u64;

    let local = {
        let _guard = runtime.io.lock().unwrap_or_else(|e| e.into_inner());
        let mut local = load_local_file(layout);
        local.tags.insert(
            target_key.clone(),
            LocalTagState {
                tag_ids: valid_ids.clone(),
                updated_at: now,
                dirty: true,
            },
        );
        // 整组覆盖：同一目标的旧 tags 队列条目作废，只保留最新一组。
        local
            .outbox
            .retain(|entry| !(entry.kind == "tags" && entry.target_key == target_key));
        local.outbox.push(OutboxEntry {
            id: new_event_id(),
            kind: "tags".to_string(),
            target_key: target_key.clone(),
            review_id: None,
            payload: json!({ "targetKey": target_key, "tagIds": payload_ids }),
            attempts: 0,
            // 合并窗口：这 600ms 内的再次改选会替换掉本条目，只有最后一次真正发出。
            next_attempt_at: now.saturating_add(TAG_SEND_MERGE_MS),
            created_at: now,
        });
        save_local_file(layout, &local)?;
        local
    };

    runtime.kick_sync(layout.clone(), emit);
    let cache = read_cache_file(layout);
    Ok(build_target_state(&target_key, cache.as_ref(), &local))
}

/// 规范评价 id 必须是 UUID（服务端 `/reviews` 对非 UUID id 返回 400 review_id_invalid）。
fn is_uuid_shape(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    let dashes = [8usize, 13, 18, 23];
    if dashes.iter().any(|&i| bytes[i] != b'-') {
        return false;
    }
    bytes
        .iter()
        .enumerate()
        .all(|(i, b)| dashes.contains(&i) || b.is_ascii_hexdigit())
}

/// 提交评价的身份解析：规范 id 一律新 mint UUID；客户端乐观临时 id（如 `local-...`）
/// 只作为 clientEventId 幂等键。命中既有评价或同事件创建队列时幂等返回，不重复建单。
enum ReviewIdentity {
    Existing(LocalReviewRecord),
    Create {
        review_id: String,
        client_event_id: String,
    },
}

fn resolve_review_identity(
    client_review_id: Option<&str>,
    local: &FeedbackLocalFile,
) -> ReviewIdentity {
    let client_id = client_review_id.map(str::trim).filter(|id| !id.is_empty());
    if let Some(id) = client_id.filter(|id| is_uuid_shape(id)) {
        if let Some(existing) = local.reviews.get(id) {
            return ReviewIdentity::Existing(existing.clone());
        }
    }
    if let Some(event_id) = client_id {
        if let Some(entry) = local.outbox.iter().find(|entry| {
            entry.kind == "review_create"
                && entry.payload.get("clientEventId").and_then(Value::as_str) == Some(event_id)
        }) {
            if let Some(review_id) = entry.review_id.as_deref() {
                if let Some(existing) = local.reviews.get(review_id) {
                    return ReviewIdentity::Existing(existing.clone());
                }
            }
        }
    }
    let review_id = new_review_id();
    let client_event_id = client_id
        .map(str::to_string)
        .unwrap_or_else(|| review_id.clone());
    ReviewIdentity::Create {
        review_id,
        client_event_id,
    }
}

/// 失败评价重试计划：仅当本机记录 status=="failed" 时返回 (更新记录, 新队列条目)；
/// 其余状态返回 None（幂等，不重复入队、不复活 deleted）。
/// created_ack=false 表示 create 从未被服务端确认 → 重发 create（同 id + clientEventId 幂等）；
/// created_ack=true → 改发 edit。
fn plan_failed_retry(
    existing: &LocalReviewRecord,
    body: &str,
    target_key: &str,
    now: u64,
) -> Option<(LocalReviewRecord, OutboxEntry)> {
    if existing.status != "failed" {
        return None;
    }
    let mut record = existing.clone();
    record.body = body.to_string();
    record.status = "pending".to_string();
    record.fail_count = 0;
    record.updated_at = now;
    let kind = if record.created_ack {
        "review_edit"
    } else {
        "review_create"
    };
    let payload = if kind == "review_create" {
        json!({
            "id": record.id,
            "clientEventId": record.id,
            "targetKey": target_key,
            "body": body,
        })
    } else {
        json!({ "reviewId": record.id, "body": body })
    };
    let entry = OutboxEntry {
        id: new_event_id(),
        kind: kind.to_string(),
        target_key: target_key.to_string(),
        review_id: Some(record.id.clone()),
        payload,
        attempts: 0,
        next_attempt_at: 0,
        created_at: now,
    };
    Some((record, entry))
}

/// 编辑评价的本地状态迁移（纯函数，不碰文件/锁/worker）：
/// deleted 拒绝复活；在队 create 直接改写载荷；未确认 create 重发 create；已确认发 edit。
fn apply_edit_to_local(
    local: &mut FeedbackLocalFile,
    review_id: &str,
    body: &str,
    now: u64,
) -> LauncherResult<FeedbackLocalReview> {
    let record = local
        .reviews
        .get_mut(review_id)
        .ok_or_else(|| internal("找不到这条评价"))?;
    if record.status == "deleted" {
        return Err(internal("评价已删除，无法编辑"));
    }
    let target_key = record.target_key.clone();
    let created_ack = record.created_ack;
    record.body = body.to_string();
    record.status = "pending".to_string();
    record.updated_at = now;
    record.fail_count = 0;
    let dto = to_local_review_dto(record);

    let has_create = local.outbox.iter().any(|entry| {
        entry.kind == "review_create" && entry.review_id.as_deref() == Some(review_id)
    });
    if has_create {
        if let Some(create) = local.outbox.iter_mut().find(|entry| {
            entry.kind == "review_create" && entry.review_id.as_deref() == Some(review_id)
        }) {
            if let Some(object) = create.payload.as_object_mut() {
                object.insert("body".to_string(), json!(body));
            }
            create.attempts = 0;
            create.next_attempt_at = 0;
        }
    } else if !created_ack {
        local.outbox.retain(|entry| {
            !(entry.review_id.as_deref() == Some(review_id)
                && matches!(entry.kind.as_str(), "review_create" | "review_edit"))
        });
        local.outbox.push(OutboxEntry {
            id: new_event_id(),
            kind: "review_create".to_string(),
            target_key: target_key.clone(),
            review_id: Some(review_id.to_string()),
            payload: json!({
                "id": review_id,
                "clientEventId": review_id,
                "targetKey": target_key,
                "body": body,
            }),
            attempts: 0,
            next_attempt_at: 0,
            created_at: now,
        });
    } else {
        local.outbox.retain(|entry| {
            !(entry.kind == "review_edit" && entry.review_id.as_deref() == Some(review_id))
        });
        local.outbox.push(OutboxEntry {
            id: new_event_id(),
            kind: "review_edit".to_string(),
            target_key,
            review_id: Some(review_id.to_string()),
            payload: json!({ "reviewId": review_id, "body": body }),
            attempts: 0,
            next_attempt_at: 0,
            created_at: now,
        });
    }
    Ok(dto)
}

/// 删除评价的本地状态迁移（纯函数）：已 deleted 幂等返回 (dto, false)；
/// 否则置 deleted、清掉该评价全部待发条目，仅当 create 从未入队时补一条 review_delete。
fn apply_delete_to_local(
    local: &mut FeedbackLocalFile,
    review_id: &str,
    now: u64,
) -> LauncherResult<(FeedbackLocalReview, bool)> {
    let record = local
        .reviews
        .get_mut(review_id)
        .ok_or_else(|| internal("找不到这条评价"))?;
    if record.status == "deleted" {
        return Ok((to_local_review_dto(record), false));
    }
    record.status = "deleted".to_string();
    record.updated_at = now;
    let dto = to_local_review_dto(record);
    let target_key = record.target_key.clone();
    let had_create = local.outbox.iter().any(|entry| {
        entry.kind == "review_create" && entry.review_id.as_deref() == Some(review_id)
    });
    // in-flight 条目被移除后，worker 回包按 entry.id 重新定位落空即丢弃，不会 apply_success。
    local.outbox.retain(|entry| {
        entry.review_id.as_deref() != Some(review_id)
            || !matches!(
                entry.kind.as_str(),
                "review_create" | "review_edit" | "review_delete" | "report"
            )
    });
    if !had_create {
        local.outbox.push(OutboxEntry {
            id: new_event_id(),
            kind: "review_delete".to_string(),
            target_key,
            review_id: Some(review_id.to_string()),
            payload: json!({ "reviewId": review_id }),
            attempts: 0,
            next_attempt_at: 0,
            created_at: now,
        });
    }
    Ok((dto, true))
}

pub fn submit_review(
    layout: &LauncherLayout,
    runtime: &Arc<FeedbackRuntime>,
    emit: Option<EmitFn>,
    target_key: &str,
    body: &str,
    client_review_id: Option<String>,
) -> LauncherResult<FeedbackLocalReview> {
    ensure_writes_enabled(layout)?;
    let schema = bundled_schema().ok_or_else(|| internal("反馈词表暂不可用"))?;
    let target_key = validate_target_key(target_key)?;
    if target_def_for(&schema, &target_key).is_none() {
        return Err(internal("目标不在反馈词表内"));
    }
    let body = normalize_review_body(body)?;
    let now = unix_ms() as u64;

    let (record, enqueued) = {
        let _guard = runtime.io.lock().unwrap_or_else(|e| e.into_inner());
        let mut local = load_local_file(layout);
        // 规范 id 由本机 mint UUID；客户端临时 id 仅作幂等键，避免非 UUID 被服务端 400 拒绝。
        let identity = resolve_review_identity(client_review_id.as_deref(), &local);
        match identity {
            ReviewIdentity::Existing(existing) => {
                // 失败评价重试：未确认 create 重发、已确认改 edit；其余状态幂等不复活。
                if let Some((record, entry)) = plan_failed_retry(&existing, &body, &target_key, now)
                {
                    local.outbox.retain(|e| {
                        !(e.review_id.as_deref() == Some(record.id.as_str())
                            && matches!(e.kind.as_str(), "review_create" | "review_edit"))
                    });
                    local.outbox.push(entry);
                    local.reviews.insert(record.id.clone(), record.clone());
                    save_local_file(layout, &local)?;
                    (record, true)
                } else {
                    (existing, false)
                }
            }
            ReviewIdentity::Create {
                review_id,
                client_event_id,
            } => {
                let record = LocalReviewRecord {
                    id: review_id.clone(),
                    target_key: target_key.clone(),
                    body: body.clone(),
                    status: "pending".to_string(),
                    created_at: now,
                    updated_at: now,
                    fail_count: 0,
                    created_ack: false,
                };
                local.reviews.insert(review_id.clone(), record.clone());
                local.outbox.push(OutboxEntry {
                    id: new_event_id(),
                    kind: "review_create".to_string(),
                    target_key: target_key.clone(),
                    review_id: Some(review_id.clone()),
                    payload: json!({
                        "id": review_id,
                        "clientEventId": client_event_id,
                        "targetKey": target_key,
                        "body": body,
                    }),
                    attempts: 0,
                    next_attempt_at: 0,
                    created_at: now,
                });
                save_local_file(layout, &local)?;
                (record, true)
            }
        }
    };

    if enqueued {
        runtime.kick_sync(layout.clone(), emit);
    }
    Ok(to_local_review_dto(&record))
}

pub fn edit_review(
    layout: &LauncherLayout,
    runtime: &Arc<FeedbackRuntime>,
    emit: Option<EmitFn>,
    review_id: &str,
    body: &str,
) -> LauncherResult<FeedbackLocalReview> {
    ensure_writes_enabled(layout)?;
    let review_id = validate_review_id(review_id)?;
    let body = normalize_review_body(body)?;
    let now = unix_ms() as u64;

    let dto = {
        let _guard = runtime.io.lock().unwrap_or_else(|e| e.into_inner());
        let mut local = load_local_file(layout);
        let dto = apply_edit_to_local(&mut local, &review_id, &body, now)?;
        save_local_file(layout, &local)?;
        dto
    };

    runtime.kick_sync(layout.clone(), emit);
    Ok(dto)
}

pub fn delete_review(
    layout: &LauncherLayout,
    runtime: &Arc<FeedbackRuntime>,
    emit: Option<EmitFn>,
    review_id: &str,
) -> LauncherResult<FeedbackLocalReview> {
    ensure_writes_enabled(layout)?;
    let review_id = validate_review_id(review_id)?;
    let now = unix_ms() as u64;

    let (dto, should_kick) = {
        let _guard = runtime.io.lock().unwrap_or_else(|e| e.into_inner());
        let mut local = load_local_file(layout);
        let (dto, should_kick) = apply_delete_to_local(&mut local, &review_id, now)?;
        save_local_file(layout, &local)?;
        (dto, should_kick)
    };

    if should_kick {
        runtime.kick_sync(layout.clone(), emit);
    }
    Ok(dto)
}

pub fn report_review(
    layout: &LauncherLayout,
    runtime: &Arc<FeedbackRuntime>,
    emit: Option<EmitFn>,
    review_id: &str,
    reason: &str,
) -> LauncherResult<KoujouFeedbackReportDto> {
    ensure_writes_enabled(layout)?;
    let review_id = validate_review_id(review_id)?;
    let reason = normalize_reason(reason)?;
    let now = unix_ms() as u64;

    {
        let _guard = runtime.io.lock().unwrap_or_else(|e| e.into_inner());
        let mut local = load_local_file(layout);
        // 同一评价的待发举报合并为最新理由。
        local.outbox.retain(|entry| {
            !(entry.kind == "report" && entry.review_id.as_deref() == Some(review_id.as_str()))
        });
        local.outbox.push(OutboxEntry {
            id: new_event_id(),
            kind: "report".to_string(),
            target_key: String::new(),
            review_id: Some(review_id.clone()),
            payload: json!({ "reviewId": review_id, "reason": reason }),
            attempts: 0,
            next_attempt_at: 0,
            created_at: now,
        });
        save_local_file(layout, &local)?;
    }

    runtime.kick_sync(layout.clone(), emit);
    Ok(KoujouFeedbackReportDto { reported: true })
}

enum DeliverError {
    /// 可重试的非 2xx（5xx、408）或传输错误，走指数退避。
    Status,
    RateLimited(Option<u64>),
    Transport,
    /// 不可重试终态：4xx（除 408/429）、3xx（不跟随重定向）、未知 kind；立即移除并标终态。
    Rejected,
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?;
    let text = value.to_str().ok()?.trim();
    // 仅支持 delta-seconds；HTTP-date/非法值返回 None 由调用方走指数退避。
    // 夹到 [1s, 300s]：0 防止紧循环，超大值与退避封顶一致。
    let seconds = text.parse::<u64>().ok()?;
    Some(seconds.clamp(RETRY_AFTER_FLOOR_SECS, RETRY_AFTER_CAP_SECS))
}

fn backoff_ms(attempts: u32) -> u64 {
    let exponent = attempts.saturating_sub(1).min(8);
    let base = 1000u64.saturating_mul(1u64 << exponent).min(MAX_BACKOFF_MS);
    let now = unix_ms() as u64;
    let jitter = now % (base / 2 + 1);
    base.saturating_add(jitter).min(MAX_BACKOFF_MS)
}

/// 标签整组覆盖走 PUT（服务端 `/tags` 只接受 PUT，POST 为 404）；评价类写操作均为 POST。
fn http_method_for(kind: &str) -> reqwest::Method {
    if kind == "tags" {
        reqwest::Method::PUT
    } else {
        reqwest::Method::POST
    }
}

/// 纯函数状态分类：2xx 成功；429 限流；3xx 与 4xx（除 408）终态拒绝；408/5xx 可重试。
fn classify_deliver_status(status: u16, retry_after: Option<u64>) -> Result<(), DeliverError> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    if status == 429 {
        return Err(DeliverError::RateLimited(retry_after));
    }
    if (300..400).contains(&status) {
        return Err(DeliverError::Rejected);
    }
    if (400..500).contains(&status) && status != 408 {
        return Err(DeliverError::Rejected);
    }
    Err(DeliverError::Status)
}

async fn deliver_entry(
    client: &Client,
    install_id: &str,
    entry: &OutboxEntry,
) -> Result<(), DeliverError> {
    // 路径参数类条目（edit/delete/report）的 review_id 必须是规范 UUID；
    // 损坏/篡改的持久化条目直接终态，避免拼进 URL 路径或无限重试。
    if matches!(
        entry.kind.as_str(),
        "review_edit" | "review_delete" | "report"
    ) && entry
        .review_id
        .as_deref()
        .map_or(true, |id| !is_uuid_shape(id))
    {
        return Err(DeliverError::Rejected);
    }
    let (url, payload) = match entry.kind.as_str() {
        "tags" => (
            format!("{WRITE_BASE_URL}/tags"),
            json!({
                "schemaVersion": SCHEMA_VERSION,
                "installId": install_id,
                "targetKey": entry.target_key,
                "tagIds": entry.payload.get("tagIds").cloned().unwrap_or_else(|| json!([])),
            }),
        ),
        "review_create" => (
            format!("{WRITE_BASE_URL}/reviews"),
            json!({
                "schemaVersion": SCHEMA_VERSION,
                "installId": install_id,
                "id": entry.payload.get("id").cloned().unwrap_or(Value::Null),
                "clientEventId": entry.payload.get("clientEventId").cloned().unwrap_or(Value::Null),
                "targetKey": entry.target_key,
                "body": entry.payload.get("body").cloned().unwrap_or(Value::Null),
            }),
        ),
        "review_edit" => (
            format!(
                "{WRITE_BASE_URL}/reviews/{}/edit",
                entry.review_id.as_deref().unwrap_or("")
            ),
            json!({
                "schemaVersion": SCHEMA_VERSION,
                "installId": install_id,
                "body": entry.payload.get("body").cloned().unwrap_or(Value::Null),
            }),
        ),
        "review_delete" => (
            format!(
                "{WRITE_BASE_URL}/reviews/{}/delete",
                entry.review_id.as_deref().unwrap_or("")
            ),
            json!({ "schemaVersion": SCHEMA_VERSION, "installId": install_id }),
        ),
        "report" => (
            format!(
                "{WRITE_BASE_URL}/reviews/{}/report",
                entry.review_id.as_deref().unwrap_or("")
            ),
            json!({
                "schemaVersion": SCHEMA_VERSION,
                "installId": install_id,
                "reason": entry.payload.get("reason").cloned().unwrap_or(Value::Null),
            }),
        ),
        // 未知 kind 不允许无限留在队列：直接终态丢弃。
        _ => return Err(DeliverError::Rejected),
    };

    let response = client
        .request(http_method_for(&entry.kind), &url)
        .json(&payload)
        .send()
        .await
        .map_err(|_| DeliverError::Transport)?;
    classify_deliver_status(
        response.status().as_u16(),
        parse_retry_after(response.headers()),
    )
}

/// 成功投递后的本地状态收敛（条目本身由调用方从 outbox 移除）。
fn apply_success(local: &mut FeedbackLocalFile, entry: &OutboxEntry, now: u64) {
    match entry.kind.as_str() {
        "tags" => {
            if let Some(state) = local.tags.get_mut(&entry.target_key) {
                let delivered: Vec<String> = entry
                    .payload
                    .get("tagIds")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let matches_current = delivered == outbound_tag_ids(&state.tag_ids);
                // 旧 in-flight 条目成功时，若本地已被更快的连续点击改成新一组、或已有更新的
                // tags 队列条目，不能清掉新状态的 dirty，否则新选择会被误判为已同步。
                let newer_queued = local.outbox.iter().any(|e| {
                    e.kind == "tags" && e.target_key == entry.target_key && e.id != entry.id
                });
                if matches_current && !newer_queued {
                    state.dirty = false;
                    state.updated_at = now;
                }
            }
        }
        "review_create" => {
            if let Some(review_id) = &entry.review_id {
                if let Some(review) = local.reviews.get_mut(review_id) {
                    // 服务端已受理 create（pending），标记确认；后续失败重试走 edit 而非重复 create。
                    review.created_ack = true;
                    review.updated_at = now;
                }
            }
        }
        "review_edit" => {
            if let Some(review_id) = &entry.review_id {
                if let Some(review) = local.reviews.get_mut(review_id) {
                    review.status = "pending".to_string();
                    review.updated_at = now;
                }
            }
        }
        "review_delete" => {
            if let Some(review_id) = &entry.review_id {
                if let Some(review) = local.reviews.get_mut(review_id) {
                    review.status = "deleted".to_string();
                    review.updated_at = now;
                }
            }
        }
        // review_create 成功后保持 pending，等快照出现再收敛；report 无本地状态。
        _ => {}
    }
}

/// 超过最大重试次数后的终态：评价标 failed 并保留草稿；标签保留 dirty 待下次重试。
/// 服务端明确拒绝（4xx，例如旧 Worker 词表还不认识新增标签 id）时标签改为仅本机保留：
/// 选中态不回滚、不再无限重排队，等后续词表更新后下一次选择再同步。
fn apply_terminal_failure(local: &mut FeedbackLocalFile, entry: &OutboxEntry, rejected: bool) {
    match entry.kind.as_str() {
        "tags" => {
            let state = local
                .tags
                .entry(entry.target_key.clone())
                .or_insert_with(|| LocalTagState {
                    tag_ids: entry
                        .payload
                        .get("tagIds")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default(),
                    updated_at: 0,
                    dirty: true,
                });
            state.dirty = !rejected;
        }
        "review_create" | "review_edit" => {
            if let Some(review_id) = &entry.review_id {
                if let Some(review) = local.reviews.get_mut(review_id) {
                    review.status = "failed".to_string();
                    review.fail_count = entry.attempts;
                    review.updated_at = unix_ms() as u64;
                }
            }
        }
        _ => {}
    }
}

impl FeedbackRuntime {
    async fn run_worker(self: Arc<Self>, layout: LauncherLayout, emit: Option<EmitFn>) {
        let Ok(client) = feedback_client() else {
            return;
        };
        // 身份只在 worker 启动时取一次；失败则本轮不发送（条目保留，下次 kick 重试）。
        let Ok(install_id) = get_or_create_install_id(&layout) else {
            return;
        };
        loop {
            self.wake.store(false, Ordering::Release);

            let snapshot = {
                let _guard = self.io.lock().unwrap_or_else(|e| e.into_inner());
                load_local_file(&layout).outbox
            };
            if snapshot.is_empty() {
                // 关闭前再看一次唤醒位，堵住“空快照检查后、worker 退出前 kick 置位”的丢唤醒窗口。
                if self.wake.swap(false, Ordering::AcqRel) {
                    continue;
                }
                break;
            }
            let now = unix_ms() as u64;
            let mut delivered = 0u32;

            for entry in snapshot {
                if entry.next_attempt_at > now {
                    continue;
                }
                let result = deliver_entry(&client, &install_id, &entry).await;
                let (retry_after, rejected) = match &result {
                    Err(DeliverError::RateLimited(seconds)) => (*seconds, false),
                    Err(DeliverError::Rejected) => (None, true),
                    _ => (None, false),
                };
                let rate_limited = matches!(&result, Err(DeliverError::RateLimited(_)));
                let _guard = self.io.lock().unwrap_or_else(|e| e.into_inner());
                let mut local = load_local_file(&layout);
                let Some(index) = local.outbox.iter().position(|e| e.id == entry.id) else {
                    // 条目已被 delete/set_tags 等移除（含 in-flight 回包）：丢弃回包，不 apply_success。
                    continue;
                };
                match result {
                    Ok(()) => {
                        if entry.kind == "review_create" {
                            // in-flight create 发送期间本地正文被改写：服务端只受理了旧正文，
                            // 不能把改写后的 create 当成功移除；记为已确认并改发 edit。
                            let sent_body = entry.payload.get("body").and_then(Value::as_str);
                            let local_body = local.outbox[index]
                                .payload
                                .get("body")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            if let (Some(sent), Some(current)) = (sent_body, local_body) {
                                if sent != current {
                                    let review_id = entry.review_id.clone().unwrap_or_default();
                                    apply_success(&mut local, &entry, now);
                                    let next = &mut local.outbox[index];
                                    next.id = new_event_id();
                                    next.kind = "review_edit".to_string();
                                    next.payload =
                                        json!({ "reviewId": review_id, "body": current });
                                    next.attempts = 0;
                                    next.next_attempt_at = 0;
                                    let _ = save_local_file(&layout, &local);
                                    continue;
                                }
                            }
                        }
                        apply_success(&mut local, &entry, now);
                        local.outbox.remove(index);
                        delivered += 1;
                    }
                    Err(_) => {
                        let terminal = rejected || {
                            let entry = &mut local.outbox[index];
                            entry.attempts += 1;
                            entry.attempts >= MAX_OUTBOX_ATTEMPTS
                        };
                        if terminal {
                            // 克隆条目以避开与 local 的可变借用冲突；终态处理只读条目字段。
                            let entry = local.outbox[index].clone();
                            apply_terminal_failure(&mut local, &entry, rejected);
                            local.outbox.remove(index);
                        } else {
                            let delay = retry_after
                                .unwrap_or_else(|| backoff_ms(local.outbox[index].attempts));
                            let until = now.saturating_add(delay);
                            if rate_limited {
                                // 服务端按身份/来源限流：其余待发条目此刻继续上送只会把 429 拖长，
                                // 一并推迟到同一时刻，等窗口过去再按顺序补发。
                                for other in local.outbox.iter_mut() {
                                    if other.next_attempt_at < until {
                                        other.next_attempt_at = until;
                                    }
                                }
                            } else {
                                local.outbox[index].next_attempt_at = until;
                            }
                        }
                    }
                }
                let _ = save_local_file(&layout, &local);
            }

            if delivered > 0 {
                if let Some(emit) = &emit {
                    emit(
                        EVENT_KOUJOU_FEEDBACK,
                        json!({ "ok": true, "delivered": delivered }),
                    );
                }
            }
            if self.wake.load(Ordering::Acquire) {
                continue;
            }

            // 还有未到退避时间的条目：分片睡眠以响应唤醒，避免长睡占住 worker。
            let next_due = {
                let _guard = self.io.lock().unwrap_or_else(|e| e.into_inner());
                load_local_file(&layout)
                    .outbox
                    .iter()
                    .map(|entry| entry.next_attempt_at)
                    .min()
            };
            let Some(due) = next_due else {
                // 读空 outbox 后、退出前再查唤醒位，堵住并发 kick 在退出窗口内置位的丢唤醒。
                if self.wake.swap(false, Ordering::AcqRel) {
                    continue;
                }
                break;
            };
            let wait = due.saturating_sub(unix_ms() as u64).min(500);
            if wait > 0 {
                tokio::time::sleep(Duration::from_millis(wait)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_schema() -> FeedbackSchema {
        FeedbackSchema {
            schema_version: 1,
            vocab_version: 1,
            categories: vec![
                FeedbackCategory {
                    id: "kojo".to_string(),
                    label: "口上".to_string(),
                    tags: vec![
                        FeedbackTagDef {
                            id: "pure_love".to_string(),
                            label: "纯爱".to_string(),
                            group: "tone".to_string(),
                            mode: "multi".to_string(),
                            retired: None,
                        },
                        FeedbackTagDef {
                            id: "ntr".to_string(),
                            label: "NTR".to_string(),
                            group: "tone".to_string(),
                            mode: "multi".to_string(),
                            retired: None,
                        },
                        FeedbackTagDef {
                            id: "stable".to_string(),
                            label: "稳定".to_string(),
                            group: "quality".to_string(),
                            mode: "single".to_string(),
                            retired: None,
                        },
                        FeedbackTagDef {
                            id: "buggy".to_string(),
                            label: "BUG多".to_string(),
                            group: "quality".to_string(),
                            mode: "single".to_string(),
                            retired: None,
                        },
                        FeedbackTagDef {
                            id: "old_tag".to_string(),
                            label: "旧标签".to_string(),
                            group: "tone".to_string(),
                            mode: "multi".to_string(),
                            retired: Some(true),
                        },
                    ],
                },
                FeedbackCategory {
                    id: "patch".to_string(),
                    label: "补丁".to_string(),
                    tags: vec![FeedbackTagDef {
                        id: "recommended".to_string(),
                        label: "推荐".to_string(),
                        group: "quality".to_string(),
                        mode: "multi".to_string(),
                        retired: None,
                    }],
                },
                FeedbackCategory {
                    id: "link".to_string(),
                    label: "链接".to_string(),
                    tags: vec![
                        FeedbackTagDef {
                            id: "valid".to_string(),
                            label: "有效".to_string(),
                            group: "status".to_string(),
                            mode: "single".to_string(),
                            retired: None,
                        },
                        FeedbackTagDef {
                            id: "dead".to_string(),
                            label: "已失效".to_string(),
                            group: "status".to_string(),
                            mode: "single".to_string(),
                            retired: None,
                        },
                    ],
                },
            ],
            targets: vec![
                FeedbackTargetDef {
                    id: "kojo".to_string(),
                    category: "kojo".to_string(),
                    prefix: "kojo:".to_string(),
                },
                FeedbackTargetDef {
                    id: "patch".to_string(),
                    category: "patch".to_string(),
                    prefix: "patch:".to_string(),
                },
                FeedbackTargetDef {
                    id: "link".to_string(),
                    category: "link".to_string(),
                    prefix: "link:".to_string(),
                },
            ],
        }
    }

    // 风险：installId 重复生成 / 损坏文件不隔离 / 错误信息泄漏身份。
    #[test]
    fn install_id_generated_once_corrupt_quarantined_and_never_in_error() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let first = get_or_create_install_id(&layout).unwrap();
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(get_or_create_install_id(&layout).unwrap(), first);

        std::fs::write(layout.koujou_identity_file(), b"{broken").unwrap();
        let second = get_or_create_install_id(&layout).unwrap();
        assert_ne!(second, first);
        let corrupt_count = std::fs::read_dir(layout.koujou_data_dir())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".corrupt-"))
            .count();
        assert_eq!(corrupt_count, 1);

        let blocked = tempfile::tempdir().unwrap();
        let blocked_layout = LauncherLayout::new(blocked.path());
        let id = get_or_create_install_id(&blocked_layout).unwrap();
        std::fs::remove_dir_all(blocked_layout.koujou_data_dir()).unwrap();
        std::fs::write(blocked_layout.koujou_data_dir(), b"not-a-dir").unwrap();
        let err = get_or_create_install_id(&blocked_layout).unwrap_err();
        let serialized = serde_json::to_string(&err).unwrap();
        assert!(!serialized.contains(&id));
    }

    // 风险：标签校验放过未知/退役/跨类目/超量/single 互斥，服务端词表权威被绕过。
    #[test]
    fn tag_validation_rejects_unknown_retired_cross_category_over_limit_and_single_mutex() {
        let schema = test_schema();
        assert!(validate_tag_ids(&schema, "kojo:1", &["pure_love".into()]).is_ok());
        assert!(validate_tag_ids(&schema, "kojo:1", &["pure_love".into(), "ntr".into()]).is_ok());

        assert!(validate_tag_ids(&schema, "kojo:1", &["unknown".into()]).is_err());
        assert!(validate_tag_ids(&schema, "kojo:1", &["old_tag".into()]).is_err());
        assert!(validate_tag_ids(&schema, "kojo:1", &["valid".into()]).is_err());
        assert!(
            validate_tag_ids(&schema, "link:kojo:1:l0123456789ab", &["pure_love".into()]).is_err()
        );
        let too_many: Vec<String> = (0..17).map(|i| format!("pure_love{i}")).collect();
        assert!(validate_tag_ids(&schema, "kojo:1", &too_many).is_err());
        assert!(validate_tag_ids(&schema, "kojo:1", &["stable".into(), "buggy".into()]).is_err());
        assert!(validate_tag_ids(
            &schema,
            "link:kojo:1:l0123456789ab",
            &["valid".into(), "dead".into()]
        )
        .is_err());
        assert!(
            validate_tag_ids(&schema, "kojo:1", &["stable".into(), "pure_love".into()]).is_ok()
        );
    }

    // 风险：本地评价表与 outbox 无上限，坏数据/长期积压把文件撑大后每次标签点击都要整份重写。
    #[test]
    fn local_reviews_trim_keeps_newest_and_drops_orphan_outbox() {
        let mut file = FeedbackLocalFile::default();
        for i in 0..(MAX_LOCAL_REVIEWS as u64 + 5) {
            let id = format!("review-{i:04}");
            file.reviews.insert(
                id.clone(),
                LocalReviewRecord {
                    id: id.clone(),
                    target_key: "kojo:1".to_string(),
                    body: "正文".to_string(),
                    status: "published".to_string(),
                    created_at: i,
                    updated_at: i,
                    fail_count: 0,
                    created_ack: true,
                },
            );
        }
        let mut push_entry = |id: &str, kind: &str, review_id: Option<&str>| {
            file.outbox.push(OutboxEntry {
                id: id.to_string(),
                kind: kind.to_string(),
                target_key: "kojo:1".to_string(),
                review_id: review_id.map(str::to_string),
                payload: json!({}),
                attempts: 0,
                next_attempt_at: 0,
                created_at: 0,
            });
        };
        push_entry("e1", "review_create", Some("review-0000"));
        push_entry("e2", "review_edit", Some("review-0204"));
        push_entry("e3", "report", Some("remote-only-review"));
        push_entry("e4", "tags", None);

        trim_local_reviews(&mut file);

        assert_eq!(file.reviews.len(), MAX_LOCAL_REVIEWS);
        assert!(!file.reviews.contains_key("review-0000"));
        assert!(file.reviews.contains_key("review-0204"));
        // 被裁掉的本地评价不再重发；举报指向远端 id，不能误删；标签条目无关。
        assert_eq!(
            file.outbox.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["e2", "e3", "e4"]
        );
    }

    // 风险：force 刷新没有冷却或被未来时间戳骗过，连点刷新就反复拉 512KB 全量快照。
    #[test]
    fn force_refresh_window_respects_skew_and_boundary() {
        let now = unix_ms() as u64;
        assert!(cached_within(now, FORCE_REFRESH_MIN_INTERVAL_MS));
        assert!(!cached_within(now.saturating_sub(FORCE_REFRESH_MIN_INTERVAL_MS + 1), FORCE_REFRESH_MIN_INTERVAL_MS));
        assert!(!cached_within(now.saturating_add(CLOCK_SKEW_MS + 1), FORCE_REFRESH_MIN_INTERVAL_MS));
    }

    // 风险：targetKey 形状闸被绕过，命令把任意字符串送进 URL/路径拼接。
    #[test]
    fn target_key_shape_gate_rejects_escape_and_malformed() {
        assert!(validate_target_key("kojo:9876351692").is_ok());
        assert!(validate_target_key("patch:10291806069").is_ok());
        assert!(validate_target_key("link:kojo:9876351692:l9f2a1c3d4e5f").is_ok());
        assert!(validate_target_key("kojo:").is_err());
        assert!(validate_target_key("../etc/passwd").is_err());
        assert!(validate_target_key("kojo:1/../../x").is_err());
        assert!(validate_target_key("link:kojo:1:bad").is_err());
        assert!(validate_target_key("link:kojo:1:lZZZ").is_err());
        assert!(validate_target_key("https://evil.example/x").is_err());
    }

    // 风险：评价正文口径与服务端不一致（换行/长度/URL/控制字符/HTML）。
    #[test]
    fn review_body_normalization_and_rejection() {
        assert_eq!(
            normalize_review_body("  第一行\r\n第二行\r\n").unwrap(),
            "第一行\n第二行"
        );
        assert!(normalize_review_body("   ").is_err());
        assert!(normalize_review_body(&"字".repeat(301)).is_err());
        assert!(normalize_review_body("看 https://evil.example").is_err());
        assert!(normalize_review_body("看 HTTP://evil.example").is_err());
        assert!(normalize_review_body("<script>alert(1)</script>").is_err());
        assert!(normalize_review_body("a\u{0000}b").is_err());
        assert!(normalize_review_body("第一行\n第二行").is_ok());
    }

    // 风险：前端乐观临时 id（local-...）被当作规范评价 id 持久化并 POST，
    // 服务端 review_id_invalid 400，outbox 重试耗尽后评价永远 failed。
    #[test]
    fn submit_review_identity_mints_uuid_and_keeps_temp_id_as_event_key() {
        let local = FeedbackLocalFile::default();

        match resolve_review_identity(Some("local-1797513956883-n2j5fh"), &local) {
            ReviewIdentity::Create {
                review_id,
                client_event_id,
            } => {
                assert!(is_uuid_shape(&review_id));
                assert_eq!(client_event_id, "local-1797513956883-n2j5fh");
            }
            ReviewIdentity::Existing(_) => panic!("空本机状态不应命中既有评价"),
        }

        match resolve_review_identity(None, &local) {
            ReviewIdentity::Create {
                review_id,
                client_event_id,
            } => {
                assert!(is_uuid_shape(&review_id));
                assert_eq!(review_id, client_event_id);
            }
            ReviewIdentity::Existing(_) => panic!("空本机状态不应命中既有评价"),
        }

        let mut queued = FeedbackLocalFile::default();
        let existing_id = "11111111-1111-4111-8111-111111111111".to_string();
        queued.reviews.insert(
            existing_id.clone(),
            LocalReviewRecord {
                id: existing_id.clone(),
                target_key: "kojo:1".to_string(),
                body: "x".to_string(),
                status: "pending".to_string(),
                created_at: 1,
                updated_at: 1,
                fail_count: 0,
                created_ack: false,
            },
        );
        queued.outbox.push(OutboxEntry {
            id: "evt-1".to_string(),
            kind: "review_create".to_string(),
            target_key: "kojo:1".to_string(),
            review_id: Some(existing_id.clone()),
            payload: json!({ "clientEventId": "local-temp-1" }),
            attempts: 0,
            next_attempt_at: 0,
            created_at: 1,
        });
        match resolve_review_identity(Some("local-temp-1"), &queued) {
            ReviewIdentity::Existing(record) => assert_eq!(record.id, existing_id),
            ReviewIdentity::Create { .. } => panic!("同事件队列应幂等命中"),
        }

        match resolve_review_identity(Some(existing_id.as_str()), &queued) {
            ReviewIdentity::Existing(record) => assert_eq!(record.id, existing_id),
            ReviewIdentity::Create { .. } => panic!("已有 UUID 评价应幂等命中"),
        }
    }

    // 风险：远端快照损坏/非 1 版本时覆盖好缓存，导致面板空数据。
    #[test]
    fn corrupt_snapshot_is_rejected_and_old_cache_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let good = FeedbackSnapshot {
            schema_version: 1,
            vocab_version: 1,
            generated_at: Some("2026-12-17T12:00:00Z".to_string()),
            enabled: Some(true),
            targets: BTreeMap::new(),
        };
        write_cache_file(&layout, &good).unwrap();
        assert!(read_cache_file(&layout).is_some());

        assert!(parse_snapshot(b"{not json").is_err());
        assert!(parse_snapshot(br#"{"schemaVersion":99,"targets":{}}"#).is_err());
        assert!(parse_snapshot(&vec![b'x'; MAX_SNAPSHOT_BYTES + 1]).is_err());

        let cached = read_cache_file(&layout).unwrap();
        assert_eq!(cached.snapshot.vocab_version, 1);
        assert_eq!(
            cached.snapshot.generated_at.as_deref(),
            Some("2026-12-17T12:00:00Z")
        );
    }

    // 风险：本地标签/评价/outbox 合并优先级错误（远端覆盖本机未同步选择/待审评价）。
    #[test]
    fn local_overlay_takes_priority_over_remote_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let mut local = FeedbackLocalFile::default();
        local.tags.insert(
            "kojo:1".to_string(),
            LocalTagState {
                tag_ids: vec!["pure_love".to_string()],
                updated_at: 100,
                dirty: true,
            },
        );
        local.reviews.insert(
            "rev-1".to_string(),
            LocalReviewRecord {
                id: "rev-1".to_string(),
                target_key: "kojo:1".to_string(),
                body: "本机待审".to_string(),
                status: "pending".to_string(),
                created_at: 100,
                updated_at: 100,
                fail_count: 0,
                created_ack: false,
            },
        );
        save_local_file(&layout, &local).unwrap();

        let mut remote_targets = BTreeMap::new();
        remote_targets.insert(
            "kojo:1".to_string(),
            SnapshotTarget {
                tags: vec![SnapshotTagCount {
                    id: "ntr".to_string(),
                    n: 9,
                }],
                review_total: 2,
                reviews: vec![SnapshotReview {
                    id: "rev-pub".to_string(),
                    body: "公开评价".to_string(),
                    created_at: 90,
                }],
            },
        );
        let cache = FeedbackCacheFile {
            schema_version: 1,
            cached_at: 1000,
            vocab_version: 1,
            snapshot: FeedbackSnapshot {
                schema_version: 1,
                vocab_version: 1,
                generated_at: None,
                enabled: Some(true),
                targets: remote_targets,
            },
        };

        let reloaded = load_local_file(&layout);
        let state = build_target_state("kojo:1", Some(&cache), &reloaded);
        assert_eq!(state.selected_tag_ids, vec!["pure_love".to_string()]);
        assert_eq!(
            state.tags,
            vec![FeedbackTagCount {
                id: "ntr".to_string(),
                n: 9
            }]
        );
        assert_eq!(state.review_total, 2);
        assert_eq!(state.reviews.len(), 1);
        assert_eq!(state.local_reviews.len(), 1);
        assert_eq!(state.local_reviews[0].status, "pending");
    }

    // 风险：编辑评价退回待审后，旧快照在 Cron 刷新前仍含该 id 与旧正文，仅凭 id 命中会把
    // 编辑待审误收敛成 published；必须正文一致（重新过审）才提升。
    #[test]
    fn converge_edited_pending_waits_for_matching_snapshot_body() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let runtime = FeedbackRuntime::new();
        let rid = "11111111-1111-4111-8111-111111111111".to_string();
        let mut local = FeedbackLocalFile::default();
        local.reviews.insert(
            rid.clone(),
            LocalReviewRecord {
                id: rid.clone(),
                target_key: "kojo:1".to_string(),
                body: "编辑后正文".to_string(),
                status: "pending".to_string(),
                created_at: 1,
                updated_at: 1,
                fail_count: 0,
                created_ack: false,
            },
        );
        save_local_file(&layout, &local).unwrap();

        let cache_with = |body: &str| FeedbackCacheFile {
            schema_version: 1,
            cached_at: 1000,
            vocab_version: 1,
            snapshot: FeedbackSnapshot {
                schema_version: 1,
                vocab_version: 1,
                generated_at: None,
                enabled: Some(true),
                targets: {
                    let mut targets = BTreeMap::new();
                    targets.insert(
                        "kojo:1".to_string(),
                        SnapshotTarget {
                            tags: vec![],
                            review_total: 1,
                            reviews: vec![SnapshotReview {
                                id: rid.clone(),
                                body: body.to_string(),
                                created_at: 1,
                            }],
                        },
                    );
                    targets
                },
            },
        };

        converge_pending_reviews(&layout, &runtime, Some(&cache_with("旧正文")));
        assert_eq!(load_local_file(&layout).reviews[&rid].status, "pending");

        converge_pending_reviews(&layout, &runtime, Some(&cache_with("编辑后正文")));
        assert_eq!(load_local_file(&layout).reviews[&rid].status, "published");
    }

    // 风险：标签整组覆盖误用 POST 会被服务端 404 拒绝，outbox 重试耗尽后静默丢弃，标签永远同步不上。
    #[test]
    fn tags_use_put_while_review_writes_use_post() {
        assert_eq!(http_method_for("tags"), reqwest::Method::PUT);
        for kind in ["review_create", "review_edit", "review_delete", "report"] {
            assert_eq!(http_method_for(kind), reqwest::Method::POST);
        }
    }

    // 风险：DTO 字段名与前端 camelCase 契约漂移（§22.8 #22）。
    #[test]
    fn load_dto_round_trips_camel_case_fields() {
        let dto = KoujouFeedbackLoadDto {
            supported: true,
            enabled: true,
            schema: Some(test_schema()),
            generated_at: Some("2026-12-17T12:00:00Z".to_string()),
            cached_at: Some(123456),
            stale: false,
            targets: vec![FeedbackTargetState {
                target_key: "kojo:1".to_string(),
                selected_tag_ids: vec!["pure_love".to_string()],
                tags: vec![FeedbackTagCount {
                    id: "pure_love".to_string(),
                    n: 3,
                }],
                review_total: 1,
                reviews: vec![FeedbackReview {
                    id: "r1".to_string(),
                    body: "正文".to_string(),
                    created_at: 1,
                }],
                local_reviews: vec![FeedbackLocalReview {
                    id: "lr1".to_string(),
                    target_key: "kojo:1".to_string(),
                    body: "草稿".to_string(),
                    status: "pending".to_string(),
                    created_at: 1,
                    updated_at: 2,
                    fail_count: 0,
                }],
            }],
            pending_count: 2,
        };
        let value = serde_json::to_value(&dto).unwrap();
        let object = value.as_object().unwrap();
        for key in [
            "supported",
            "enabled",
            "schema",
            "generatedAt",
            "cachedAt",
            "stale",
            "targets",
            "pendingCount",
        ] {
            assert!(object.contains_key(key), "缺少 camelCase 字段 {key}");
        }
        let target = value["targets"][0].as_object().unwrap();
        for key in [
            "targetKey",
            "selectedTagIds",
            "tags",
            "reviewTotal",
            "reviews",
            "localReviews",
        ] {
            assert!(target.contains_key(key), "target 缺少 {key}");
        }
        let local_review = target["localReviews"][0].as_object().unwrap();
        for key in [
            "id",
            "targetKey",
            "body",
            "status",
            "createdAt",
            "updatedAt",
            "failCount",
        ] {
            assert!(local_review.contains_key(key), "localReview 缺少 {key}");
        }
        // 反序列化回 DTO（schema 部分）。
        let schema: FeedbackSchema = serde_json::from_value(value["schema"].clone()).unwrap();
        assert_eq!(schema.schema_version, 1);
        assert_eq!(schema.categories[0].tags[0].mode, "multi");
    }

    fn make_snapshot(
        generated_at: Option<&str>,
        enabled: Option<bool>,
        targets: BTreeMap<String, SnapshotTarget>,
    ) -> FeedbackSnapshot {
        FeedbackSnapshot {
            schema_version: 1,
            vocab_version: 1,
            generated_at: generated_at.map(str::to_string),
            enabled,
            targets,
        }
    }

    fn make_cache(
        generated_at: Option<&str>,
        enabled: Option<bool>,
        targets: BTreeMap<String, SnapshotTarget>,
    ) -> FeedbackCacheFile {
        FeedbackCacheFile {
            schema_version: 1,
            cached_at: 1000,
            vocab_version: 1,
            snapshot: make_snapshot(generated_at, enabled, targets),
        }
    }

    fn make_review(
        id: &str,
        target: &str,
        body: &str,
        status: &str,
        ack: bool,
    ) -> LocalReviewRecord {
        LocalReviewRecord {
            id: id.to_string(),
            target_key: target.to_string(),
            body: body.to_string(),
            status: status.to_string(),
            created_at: 1,
            updated_at: 1,
            fail_count: 0,
            created_ack: ack,
        }
    }

    fn make_outbox_entry(
        kind: &str,
        target: &str,
        review_id: Option<&str>,
        payload: Value,
    ) -> OutboxEntry {
        OutboxEntry {
            id: new_event_id(),
            kind: kind.to_string(),
            target_key: target.to_string(),
            review_id: review_id.map(str::to_string),
            payload,
            attempts: 0,
            next_attempt_at: 0,
            created_at: 1,
        }
    }

    // 风险：失败评价“重试”是死按钮——Existing 命中后不重新入队；且未 ack 的 create 重试应幂等重发 create，
    // 已 ack 的失败编辑应改发 edit，不能对不存在的评价发 edit 404。
    #[test]
    fn failed_retry_requeues_create_when_unacked_and_edit_when_acked() {
        let rid = "11111111-1111-4111-8111-111111111111";
        let unacked = make_review(rid, "kojo:1", "旧正文", "failed", false);
        let (rec, entry) =
            plan_failed_retry(&unacked, "新正文", "kojo:1", 100).expect("failed 应可重试");
        assert_eq!(rec.status, "pending");
        assert_eq!(rec.fail_count, 0);
        assert_eq!(rec.body, "新正文");
        assert_eq!(entry.kind, "review_create");
        assert_eq!(entry.review_id.as_deref(), Some(rid));
        assert_eq!(entry.payload["id"], rid);
        assert_eq!(entry.payload["clientEventId"], rid);
        assert_eq!(entry.payload["body"], "新正文");

        let acked = make_review(rid, "kojo:1", "旧正文", "failed", true);
        let (_, edit) = plan_failed_retry(&acked, "新正文", "kojo:1", 100).unwrap();
        assert_eq!(edit.kind, "review_edit");
        assert_eq!(edit.payload["reviewId"], rid);

        for status in ["pending", "published", "deleted"] {
            let rec = make_review(rid, "kojo:1", "b", status, true);
            assert!(plan_failed_retry(&rec, "b", "kojo:1", 100).is_none());
        }
    }

    // 风险：deleted 评价被 edit 本地复活并发送；delete 不清待发 edit/create 导致乱序复活；重复 delete 重复发请求。
    #[test]
    fn edit_rejects_deleted_and_delete_clears_pending_entries_and_idempotent() {
        let rid = "22222222-2222-4222-8222-222222222222";
        let mut local = FeedbackLocalFile::default();
        local.reviews.insert(
            rid.to_string(),
            make_review(rid, "kojo:1", "正文", "published", true),
        );
        local.outbox.push(make_outbox_entry(
            "review_edit",
            "kojo:1",
            Some(rid),
            json!({ "reviewId": rid, "body": "x" }),
        ));
        local.outbox.push(make_outbox_entry(
            "report",
            "kojo:1",
            Some(rid),
            json!({ "reviewId": rid, "reason": "spam" }),
        ));

        let (dto, kick) = apply_delete_to_local(&mut local, rid, 100).unwrap();
        assert!(kick);
        assert_eq!(dto.status, "deleted");
        assert!(local
            .outbox
            .iter()
            .all(|e| { e.review_id.as_deref() != Some(rid) || e.kind == "review_delete" }));
        assert_eq!(local.outbox.len(), 1);
        assert_eq!(local.outbox[0].kind, "review_delete");

        let before = local.outbox.len();
        let (dto2, kick2) = apply_delete_to_local(&mut local, rid, 101).unwrap();
        assert!(!kick2);
        assert_eq!(dto2.status, "deleted");
        assert_eq!(local.outbox.len(), before);

        assert!(apply_edit_to_local(&mut local, rid, "复活正文", 102).is_err());
        assert_eq!(local.outbox.len(), before);
    }

    // 风险：create 仍在队列（从未发出）时 delete 又发一条 review_delete，造成冗余/乱序。
    #[test]
    fn delete_with_pending_create_does_not_emit_delete() {
        let rid = "22222222-2222-4222-8222-222222222222";
        let mut local = FeedbackLocalFile::default();
        local.reviews.insert(
            rid.to_string(),
            make_review(rid, "kojo:1", "b", "pending", false),
        );
        local.outbox.push(make_outbox_entry(
            "review_create",
            "kojo:1",
            Some(rid),
            json!({ "id": rid }),
        ));
        let (_, kick) = apply_delete_to_local(&mut local, rid, 1).unwrap();
        assert!(kick);
        assert!(local.outbox.is_empty());
        assert_eq!(local.reviews[rid].status, "deleted");
    }

    // 风险：编辑在队 create 时另起一条 edit，先建后改两条队列乱序。
    #[test]
    fn edit_rewrites_queued_create_body_instead_of_second_entry() {
        let rid = "22222222-2222-4222-8222-222222222222";
        let mut local = FeedbackLocalFile::default();
        local.reviews.insert(
            rid.to_string(),
            make_review(rid, "kojo:1", "旧", "pending", false),
        );
        local.outbox.push(make_outbox_entry(
            "review_create",
            "kojo:1",
            Some(rid),
            json!({ "id": rid, "body": "旧" }),
        ));
        apply_edit_to_local(&mut local, rid, "新", 1).unwrap();
        assert_eq!(local.outbox.len(), 1);
        assert_eq!(local.outbox[0].kind, "review_create");
        assert_eq!(local.outbox[0].payload["body"], "新");
        assert_eq!(local.reviews[rid].status, "pending");
    }

    // 风险：编辑待审/删除后旧快照同 id 旧正文仍出现在公开列表（本地 overlay 未遮蔽），review_total 与列表不一致。
    #[test]
    fn snapshot_old_body_shadowed_by_local_pending_or_deleted_and_kept_when_published_match() {
        let rid = "33333333-3333-4333-8333-333333333333";
        let mut targets = BTreeMap::new();
        targets.insert(
            "kojo:1".to_string(),
            SnapshotTarget {
                tags: vec![],
                review_total: 2,
                reviews: vec![
                    SnapshotReview {
                        id: rid.to_string(),
                        body: "旧正文".to_string(),
                        created_at: 1,
                    },
                    SnapshotReview {
                        id: "other".to_string(),
                        body: "他人评价".to_string(),
                        created_at: 1,
                    },
                ],
            },
        );
        let cache = make_cache(Some("2026-12-17T12:00:00Z"), Some(true), targets);

        let mut local_pending = FeedbackLocalFile::default();
        local_pending.reviews.insert(
            rid.to_string(),
            make_review(rid, "kojo:1", "新正文", "pending", true),
        );
        let state = build_target_state("kojo:1", Some(&cache), &local_pending);
        assert_eq!(state.reviews.len(), 1);
        assert_eq!(state.reviews[0].id, "other");
        assert_eq!(state.review_total, 1);

        let mut local_deleted = FeedbackLocalFile::default();
        local_deleted.reviews.insert(
            rid.to_string(),
            make_review(rid, "kojo:1", "旧正文", "deleted", true),
        );
        let state_deleted = build_target_state("kojo:1", Some(&cache), &local_deleted);
        assert_eq!(state_deleted.reviews.len(), 1);
        assert_eq!(state_deleted.review_total, 1);

        let mut local_published = FeedbackLocalFile::default();
        local_published.reviews.insert(
            rid.to_string(),
            make_review(rid, "kojo:1", "旧正文", "published", true),
        );
        let state_pub = build_target_state("kojo:1", Some(&cache), &local_published);
        assert_eq!(state_pub.reviews.len(), 2);
        assert_eq!(state_pub.review_total, 2);
    }

    // 风险：系统时钟回拨时 cached_at > now，saturating_sub=0 被误判永久新鲜；小幅未来偏移应容忍。
    #[test]
    fn cache_freshness_tolerates_small_clock_skew_but_rejects_future_and_old() {
        let now = unix_ms() as u64;
        assert!(cache_is_fresh(now));
        assert!(cache_is_fresh(now.saturating_sub(60_000)));
        assert!(!cache_is_fresh(now.saturating_sub(CACHE_TTL_MS + 60_000)));
        assert!(!cache_is_fresh(now + CLOCK_SKEW_MS + 60_000));
        assert!(cache_is_fresh(now + 60_000));
    }

    // 风险：缓存 JSON 损坏时静默 None 且不隔离坏证据；隔离后必须能继续写入。
    #[test]
    fn corrupt_cache_is_quarantined_and_subsequent_write_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        std::fs::create_dir_all(layout.koujou_data_dir()).unwrap();
        std::fs::write(layout.koujou_feedback_cache_file(), b"{broken json").unwrap();
        assert!(read_cache_file(&layout).is_none());
        let quarantined = std::fs::read_dir(layout.koujou_data_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(quarantined, "损坏缓存必须隔离为 .corrupt-* 而非静默删除");

        let good = make_snapshot(Some("2026-12-17T12:00:00Z"), Some(true), BTreeMap::new());
        write_cache_file(&layout, &good).unwrap();
        let read = read_cache_file(&layout).unwrap();
        assert_eq!(
            read.snapshot.generated_at.as_deref(),
            Some("2026-12-17T12:00:00Z")
        );
    }

    // 风险：并发 force/background 刷新或 CDN 旧 generatedAt 快照乱序完成，旧数据覆盖新缓存。
    #[test]
    fn cache_commit_rejects_older_generation_and_allows_equal_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let io = Arc::new(Mutex::new(()));
        let snap = |sec: &str| make_snapshot(Some(sec), Some(true), BTreeMap::new());

        assert!(commit_cache_file(&layout, &snap("2026-12-17T12:00:00Z"), &io).unwrap());
        assert!(commit_cache_file(&layout, &snap("2026-12-17T13:00:00Z"), &io).unwrap());
        assert_eq!(
            read_cache_file(&layout)
                .unwrap()
                .snapshot
                .generated_at
                .as_deref(),
            Some("2026-12-17T13:00:00Z")
        );
        assert!(!commit_cache_file(&layout, &snap("2026-12-17T11:00:00Z"), &io).unwrap());
        assert_eq!(
            read_cache_file(&layout)
                .unwrap()
                .snapshot
                .generated_at
                .as_deref(),
            Some("2026-12-17T13:00:00Z")
        );
        assert!(commit_cache_file(&layout, &snap("2026-12-17T13:00:00Z"), &io).unwrap());
    }

    #[test]
    fn cache_commit_under_concurrent_out_of_order_writes_never_regresses() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let io = Arc::new(Mutex::new(()));
        let mut handles = Vec::new();
        for gen in 10..18u32 {
            let layout = layout.clone();
            let io = io.clone();
            handles.push(std::thread::spawn(move || {
                let snap = make_snapshot(
                    Some(&format!("2026-12-17T12:{gen:02}:00Z")),
                    Some(true),
                    BTreeMap::new(),
                );
                commit_cache_file(&layout, &snap, &io).unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let final_gen = read_cache_file(&layout)
            .unwrap()
            .snapshot
            .generated_at
            .unwrap();
        assert_eq!(final_gen, "2026-12-17T12:17:00Z");
    }

    // 风险：Retry-After 为 0 导致紧循环、超大值与退避封顶不一致、HTTP-date/负数被误解析。
    #[test]
    fn retry_after_clamps_and_ignores_http_date_and_negative() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("0"),
        );
        assert_eq!(parse_retry_after(&headers), Some(1));
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("999999"),
        );
        assert_eq!(parse_retry_after(&headers), Some(300));
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("12"),
        );
        assert_eq!(parse_retry_after(&headers), Some(12));
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("-1"),
        );
        assert_eq!(parse_retry_after(&headers), None);
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert_eq!(parse_retry_after(&headers), None);
    }

    // 风险：3xx 被跟随/误报成功；400/404 等不可重试错误仍退避 5 次；408/5xx 应重试。
    #[test]
    fn deliver_status_classification_matches_retry_policy() {
        assert!(classify_deliver_status(200, None).is_ok());
        assert!(classify_deliver_status(204, None).is_ok());
        assert!(matches!(
            classify_deliver_status(429, Some(5)),
            Err(DeliverError::RateLimited(Some(5)))
        ));
        assert!(matches!(
            classify_deliver_status(302, None),
            Err(DeliverError::Rejected)
        ));
        assert!(matches!(
            classify_deliver_status(400, None),
            Err(DeliverError::Rejected)
        ));
        assert!(matches!(
            classify_deliver_status(404, None),
            Err(DeliverError::Rejected)
        ));
        assert!(matches!(
            classify_deliver_status(408, None),
            Err(DeliverError::Status)
        ));
        assert!(matches!(
            classify_deliver_status(500, None),
            Err(DeliverError::Status)
        ));
        assert!(matches!(
            classify_deliver_status(503, None),
            Err(DeliverError::Status)
        ));
    }

    // 风险：target/installId/reviewId 形状与服务端不一致（大写 hex、超长资源 id、非 UUID 评价 id）导致必拒 400。
    #[test]
    fn target_and_install_id_shapes_match_server() {
        assert!(validate_target_key("kojo:12345678901234567890").is_ok());
        assert!(validate_target_key("kojo:123456789012345678901").is_err());
        assert!(validate_target_key("kojo:abc").is_err());
        assert!(validate_target_key("patch:12345678901234567890").is_ok());
        assert!(validate_target_key("link:kojo:10622133450:l013f28b9d52f").is_ok());
        assert!(validate_target_key("link:kojo:10622133450:lABCDEF123456").is_err());
        assert!(validate_target_key("link:kojo:1:l0123456789ab").is_ok());

        assert!(is_valid_install_id(&"a".repeat(64)));
        assert!(!is_valid_install_id(&"A".repeat(64)));
        assert!(!is_valid_install_id(&"a".repeat(63)));
        assert!(!is_valid_install_id(&"a".repeat(65)));

        assert!(validate_review_id("11111111-1111-4111-8111-111111111111").is_ok());
        assert!(validate_review_id("local-1797513956883-n2j5fh").is_err());
    }

    // 风险：快照 enabled:false 时写命令仍入队发送，持续 503 重试风暴；应只读、不排队、不丢本地数据。
    #[test]
    fn disabled_snapshot_blocks_writes_without_enqueue_or_request() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let runtime = Arc::new(FeedbackRuntime::new());
        let disabled = make_snapshot(Some("2026-12-17T12:00:00Z"), Some(false), BTreeMap::new());
        write_cache_file(&layout, &disabled).unwrap();
        assert!(!feedback_writes_enabled(&layout));
        assert!(ensure_writes_enabled(&layout).is_err());

        let schema = test_schema();
        let err = set_tags_with_schema(
            &layout,
            &runtime,
            None,
            &schema,
            "kojo:1",
            &["pure_love".to_string()],
        );
        assert!(err.is_err());
        assert!(load_local_file(&layout).outbox.is_empty());
        assert!(load_local_file(&layout).tags.is_empty());
    }

    #[test]
    fn enabled_absent_or_true_allows_write_gate() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        assert!(feedback_writes_enabled(&layout));
        let enabled = make_snapshot(None, Some(true), BTreeMap::new());
        write_cache_file(&layout, &enabled).unwrap();
        assert!(feedback_writes_enabled(&layout));
    }

    // 风险：自定义标签被当成服务端 id 发出导致旧 Worker 拒收，或成功回包后因本地多出
    // 自定义 id 而永远 dirty；删除后还会残留在选中态里。
    #[test]
    fn custom_tag_is_local_only_and_survives_delete_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let schema = add_custom_tag(&layout, "我的XP").unwrap();
        let custom_id = load_local_file(&layout).custom_tags[0].id.clone();
        assert!(custom_id.starts_with("custom:"));
        for category in &schema.categories {
            let present = category.tags.iter().any(|tag| tag.id == custom_id);
            assert_eq!(present, matches!(category.id.as_str(), "kojo" | "patch"));
        }
        assert!(add_custom_tag(&layout, "我的xp").is_err(), "标签重复应被拒");
        assert!(add_custom_tag(&layout, "   ").is_err());
        assert!(add_custom_tag(&layout, "1234567890123").is_err());

        assert_eq!(
            outbound_tag_ids(&["pure_love".to_string(), custom_id.clone()]),
            vec!["pure_love".to_string()]
        );
        let mut local = FeedbackLocalFile::default();
        local.tags.insert(
            "kojo:1".to_string(),
            LocalTagState {
                tag_ids: vec!["pure_love".to_string(), custom_id.clone()],
                updated_at: 1,
                dirty: true,
            },
        );
        let entry = make_outbox_entry("tags", "kojo:1", None, json!({ "tagIds": ["pure_love"] }));
        apply_success(&mut local, &entry, 100);
        assert!(!local.tags["kojo:1"].dirty, "自定义标签不应阻止同步收敛");

        let mut rejected_local = FeedbackLocalFile::default();
        rejected_local.tags.insert(
            "kojo:1".to_string(),
            LocalTagState {
                tag_ids: vec!["k_yuri".to_string()],
                updated_at: 1,
                dirty: true,
            },
        );
        apply_terminal_failure(
            &mut rejected_local,
            &make_outbox_entry("tags", "kojo:1", None, json!({ "tagIds": ["k_yuri"] })),
            true,
        );
        assert_eq!(rejected_local.tags["kojo:1"].tag_ids, vec!["k_yuri"]);
        assert!(!rejected_local.tags["kojo:1"].dirty);

        let after_delete = delete_custom_tag(&layout, &custom_id).unwrap();
        assert!(after_delete
            .categories
            .iter()
            .all(|category| category.tags.iter().all(|tag| tag.id != custom_id)));
        assert!(load_local_file(&layout).custom_tags.is_empty());
        assert!(
            delete_custom_tag(&layout, &custom_id).is_err(),
            "重复删除应报错"
        );
        assert!(
            delete_custom_tag(&layout, "pure_love").is_err(),
            "预置标签不可删"
        );
    }

    // 风险：快速连续 set_tags 时旧 in-flight 成功回包把新状态 dirty 误清；已有更新队列条目时也不能清。
    #[test]
    fn tags_success_does_not_clear_dirty_when_stale_or_newer_queued() {
        let target = "kojo:1";
        let mut local = FeedbackLocalFile::default();
        local.tags.insert(
            target.to_string(),
            LocalTagState {
                tag_ids: vec!["b".to_string()],
                updated_at: 1,
                dirty: true,
            },
        );
        let old = make_outbox_entry("tags", target, None, json!({ "tagIds": ["a"] }));
        apply_success(&mut local, &old, 100);
        assert!(local.tags[target].dirty, "旧载荷与当前不一致时不得清 dirty");

        let mut local2 = FeedbackLocalFile::default();
        local2.tags.insert(
            target.to_string(),
            LocalTagState {
                tag_ids: vec!["b".to_string()],
                updated_at: 1,
                dirty: true,
            },
        );
        let current = make_outbox_entry("tags", target, None, json!({ "tagIds": ["b"] }));
        apply_success(&mut local2, &current, 100);
        assert!(!local2.tags[target].dirty);

        let mut local3 = FeedbackLocalFile::default();
        local3.tags.insert(
            target.to_string(),
            LocalTagState {
                tag_ids: vec!["b".to_string()],
                updated_at: 1,
                dirty: true,
            },
        );
        let old_entry = make_outbox_entry("tags", target, None, json!({ "tagIds": ["b"] }));
        let newer = make_outbox_entry("tags", target, None, json!({ "tagIds": ["b", "ntr"] }));
        local3.outbox.push(newer);
        apply_success(&mut local3, &old_entry, 100);
        assert!(
            local3.tags[target].dirty,
            "存在更新的 tags 队列条目时不得清 dirty"
        );
    }

    // 风险：reenqueue_dirty_tags 与 worker 竞态/重复调用导致同一目标重复入队。
    #[test]
    fn reenqueue_dirty_tags_is_idempotent_and_does_not_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let layout = LauncherLayout::new(dir.path());
        let runtime = FeedbackRuntime::new();
        let mut local = FeedbackLocalFile::default();
        local.tags.insert(
            "kojo:1".to_string(),
            LocalTagState {
                tag_ids: vec!["pure_love".to_string()],
                updated_at: 1,
                dirty: true,
            },
        );
        save_local_file(&layout, &local).unwrap();
        assert!(reenqueue_dirty_tags(&layout, &runtime));
        assert_eq!(load_local_file(&layout).outbox.len(), 1);
        assert!(!reenqueue_dirty_tags(&layout, &runtime));
        assert_eq!(load_local_file(&layout).outbox.len(), 1);
    }

    // 风险：快照重复 review/tag id、控制字符、超字节正文等防御性输入被放行，污染公开列表。
    #[test]
    fn validate_snapshot_rejects_duplicate_ids_control_chars_and_oversize() {
        let base = || FeedbackSnapshot {
            schema_version: 1,
            vocab_version: 1,
            generated_at: None,
            enabled: Some(true),
            targets: BTreeMap::new(),
        };
        assert!(validate_snapshot(&base()).is_ok());

        let mut dup_review = base();
        let mut t = SnapshotTarget::default();
        t.reviews = vec![
            SnapshotReview {
                id: "r1".to_string(),
                body: "a".to_string(),
                created_at: 1,
            },
            SnapshotReview {
                id: "r1".to_string(),
                body: "b".to_string(),
                created_at: 1,
            },
        ];
        dup_review.targets.insert("kojo:1".to_string(), t);
        assert!(validate_snapshot(&dup_review).is_err());

        let mut dup_tag = base();
        let mut t2 = SnapshotTarget::default();
        t2.tags = vec![
            SnapshotTagCount {
                id: "x".to_string(),
                n: 1,
            },
            SnapshotTagCount {
                id: "x".to_string(),
                n: 2,
            },
        ];
        dup_tag.targets.insert("kojo:1".to_string(), t2);
        assert!(validate_snapshot(&dup_tag).is_err());

        let mut ctrl = base();
        let mut t3 = SnapshotTarget::default();
        t3.reviews = vec![SnapshotReview {
            id: "r".to_string(),
            body: "a\u{0000}b".to_string(),
            created_at: 1,
        }];
        ctrl.targets.insert("kojo:1".to_string(), t3);
        assert!(validate_snapshot(&ctrl).is_err());

        let mut newline_ok = base();
        let mut t4 = SnapshotTarget::default();
        t4.reviews = vec![SnapshotReview {
            id: "r".to_string(),
            body: "第一行\n第二行".to_string(),
            created_at: 1,
        }];
        newline_ok.targets.insert("kojo:1".to_string(), t4);
        assert!(validate_snapshot(&newline_ok).is_ok());

        let mut big = base();
        let mut t5 = SnapshotTarget::default();
        t5.reviews = vec![SnapshotReview {
            id: "r".to_string(),
            body: "字".repeat(MAX_REVIEW_BYTES + 1),
            created_at: 1,
        }];
        big.targets.insert("kojo:1".to_string(), t5);
        assert!(validate_snapshot(&big).is_err());
    }
}
