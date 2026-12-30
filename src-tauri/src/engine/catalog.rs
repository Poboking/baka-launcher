//! era 宇宙 wiki 的 release 清单（catalog）。
//!
//! 只做一件事：把 wiki 的展示页变成稳定的结构化清单，落一份缓存。
//! 链接是否还活着、包能不能装，留给安装阶段再验；这里不替玩家做可用性承诺。
//!
//! 结构对不上时**不猜**：缺字段的条目照样返回，同时进 `warnings`，让前端能显示
//! "这条缺下载地址"，而不是整页解析失败。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::paths::LauncherLayout;
use super::EmitFn;
use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::download::{read_bounded_bytes, BoundedReadError};

const SOURCE: &str = "https://erag.eu.org";
/// 站上三个世界观分页各挂一批游戏，同一个 `div.era-game-box` 结构，全都要。
const SERIES: &[&str] = &["touhou", "doujin", "original"];
const MAX_HTML_BYTES: u64 = 4 * 1024 * 1024;
const CACHE_NAME: &str = "zh";
/// 清单缓存有效期：过期后先把旧列表返回给玩家，后台静默刷新（stale-while-revalidate）。
/// 6 小时：官方索引变动不频繁，既不让玩家长期看旧表，也避免每次打开都长时间联网等待。
const CACHE_TTL_MS: u64 = 6 * 60 * 60 * 1000;
/// 缓存文件信封版本（与清单内容 revision `CATALOG_REVISION` 正交）：持久化结构/内容契约升级时 +1。
/// 读取端严格比对版本与契约字段，不匹配直接当无缓存处理（回退种子/前台上游），绝不猜着读旧结构。
/// 旧裸 JSON 无此字段，按 legacy 迁移为「过期但可用」，绝不一升级就清空。
const CACHE_SCHEMA_VERSION: u32 = 2;
/// 当前信封契约下 `page` 必须显式携带的字段：缺字段 = 旧契约缓存，不能按 `serde(default)` 当空值吞掉。
const CACHE_REQUIRED_PAGE_KEYS: &[&str] = &["recommendations"];

/// 打印文本的语言分类。`zh*` 三档是「汉化进度」，其余是原语种。
///
/// 只由 `lang.json` 里的行计数推出（见 `classify_lang`）；样品不够就一个都不给，
/// 宁可不标，也不给玩家一个假的「已汉化」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LangTag {
    ZhFull,
    ZhMost,
    ZhSome,
    /// 中文但帖子未注明汉化完整度（网盘游戏目录常见）。不冒充「已汉化」。
    Zh,
    Ja,
    En,
    Ko,
}

/// 「中文 era 游戏全收录计划」的 gitgud 组：wiki 只挂了 16 个单 zip，
/// 组里还有 70 多个游戏仓（东方 / 同人 / 原创），每个都能直接取分支归档。
const GITGUD_GROUP: u32 = 45718;
const GITGUD_ROOT: &str = "https://gitgud.io";
/// 主组之外还能直接跑的三个小组：era-games（英文开发/整合）、eraKR（韩文）、
/// eracorrection（英文修正版）。这三组混着字体/口上仓，靠 `project_has_engine` 筛。
const GITGUD_EXTRA_GROUPS: &[u32] = &[8167, 157913, 67163];

/// GitHub 上能直接跑的整合仓（仓库根就有 emuera exe、ERB/CSV 齐全）。
/// 归档走 codeload：和 gitgud 的 `/-/archive/` 一样是现成 zip，不用 API 鉴权。
struct GitHubGame {
    repo: &'static str,
    branch: &'static str,
    name: &'static str,
    /// 默认 id 是 `gh-<仓库末段 slug>`；两个不同作者的同名仓（`eratohok`）会撞，
    /// 撞的时候在表里显式写一个。
    id: Option<&'static str>,
}

const GITHUB_GAMES: &[GitHubGame] = &[
    GitHubGame {
        repo: "syf097/ErArk",
        branch: "main",
        name: "Era 明日方舟",
        id: None,
    },
    GitHubGame {
        repo: "fubuki11/era-Koumakan-protoNTR-Flow",
        branch: "main",
        name: "era 红魔馆 protoNTR·Flow",
        id: None,
    },
    GitHubGame {
        repo: "DeusSeuca/eratohok",
        branch: "main",
        name: "eratohoK 中文版",
        id: None,
    },
    GitHubGame {
        repo: "CatQOh/eraBEMANI",
        branch: "本体",
        name: "eraBEMANI",
        id: None,
    },
    GitHubGame {
        repo: "minus010001/eraTW_Self_Pregnancy",
        branch: "master-1",
        name: "eraTW 自孕版",
        id: None,
    },
    GitHubGame {
        repo: "01BreadGuy10/eratw-with-llm",
        branch: "main",
        name: "eraTW LLM 版",
        id: None,
    },
    GitHubGame {
        repo: "cobaltmist/eraMegaten_KR",
        branch: "main",
        name: "eraMegaten 韩文版",
        id: None,
    },
    GitHubGame {
        repo: "N1142/eraAkumaMaid0.214",
        branch: "main",
        name: "eraAkumaMaid 0.214",
        id: None,
    },
    GitHubGame {
        repo: "RspHimajing/eraTohoTW",
        branch: "自分用",
        name: "eratohoTW 自分用",
        id: None,
    },
    GitHubGame {
        repo: "pkqqbd/eraTW",
        branch: "master",
        name: "eraTW 暮时雨版",
        id: None,
    },
    GitHubGame {
        repo: "tlsdbstn/eraTWKR",
        branch: "master",
        name: "eraTW 韩文版",
        id: None,
    },
    GitHubGame {
        repo: "k3is1/TWKR-Textbung",
        branch: "master",
        name: "eratoho TWKR",
        id: None,
    },
    GitHubGame {
        repo: "wamekukyouzin/eratohoK",
        branch: "develop",
        name: "eratohoK",
        id: Some("gh-wamekukyouzin-eratohok"),
    },
    GitHubGame {
        repo: "ammonia1815/EratohoRK",
        branch: "master",
        name: "eratohoЯeverse 韩文版",
        id: None,
    },
    GitHubGame {
        repo: "fffdsa/eratohok-personal-mod",
        branch: "main",
        name: "eratohok 个人魔改版",
        id: None,
    },
    GitHubGame {
        repo: "1204851570/era",
        branch: "master",
        name: "eraTW TW Plus",
        // 仓名只有 `era`，默认 id 会变成 `gh-era`，看不出是什么游戏。
        id: Some("gh-eratw-tw-plus"),
    },
    GitHubGame {
        repo: "SecretU4/eraLAO",
        branch: "master",
        name: "eraLAO",
        id: None,
    },
];

/// Era Games Wiki（英文圈）的自动构建表：`zips/*.zip` 直链，覆盖中文目录没有的一批游戏。
const EN_WIKI_PAGE: &str = "https://wiki.eragames.rip/index.php/Main_Page";
const EN_WIKI_ZIPS: &str = "https://wiki.eragames.rip/zips/";

/// 英文 wiki 上只收中文目录缺的 12 个游戏；同名的英化构建（eraTW / eraMegaten /
/// eraAkumaMaid / eratohoK 等）中文目录里已有更贴近玩家的版本，不再收第二张同名卡片。
/// 表值 = 展示名；`-eng-dev` / `-eng-release` / `-master` 后缀决定 `version`。
const EN_WIKI_GAMES: &[(&str, &str)] = &[
    ("eraMaou", "eraMaou"),
    ("eraQueen", "eraQueen"),
    ("eratohoTW", "eratohoTW"),
    ("eraMegatenP", "eraMegatenP"),
    ("eraTW-GENESIS-ReStart", "eraTW GENESIS ReStart"),
    ("eratohoreverse-pedy", "eratohoЯeverse pedy"),
    ("eraWiz", "eraWiz"),
    ("eraKamihama", "eraKamihama"),
    ("eraPaS", "eraPaS"),
    ("eraVIPRPG", "eraVIPRPG"),
    ("eraImasPOFA", "eraImasPOFA"),
    ("eratohoLiG", "eratohoLiG"),
];

/// wiki 自动构建的后缀 → 变体名。只在这个方向查，认不出的后缀不猜。
const EN_WIKI_BUILDS: &[(&str, &str)] = &[
    ("-eng-translation", "English"),
    ("-eng-release", "English release"),
    ("-eng-dev", "English dev"),
    ("-master", "master"),
];

const CATALOG_REVISION: u32 = 16;
/// 远端快照信封版本（与缓存信封 `CACHE_SCHEMA_VERSION`、清单内容 `CATALOG_REVISION` 正交）。
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;
const REMOTE_SOURCES: [&str; 2] = [
    "https://eratw-android.asia/updates/catalog/latest.json",
    "https://eratw-android.asia/updates/catalog/catalog.v1.json",
];
const MAX_POINTER_BYTES: usize = 64 * 1024;
pub const MAX_CATALOG_BYTES: usize = 2 * 1024 * 1024;
const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const BUNDLED_CATALOG: &str = include_str!("../../data/catalog-seed.v1.json");
/// 特别推荐台账：线上快照生成时并入清单；改这一份并重新发布快照即可增删客户端的推荐条目。
const RECOMMENDATIONS_FILE: &str = include_str!("../../data/recommendations.v1.json");

/// 条目的健康标签。目前只有一种：**已失效**——下载地址已经不存在（上游删包、仓库改名、
/// 作者清空 Release）。它不进清单正文，由 `catalog/dead.json` 台账叠加（见 [`mark_dead`]），
/// 因为"失效"是玩家这边观测到的事实，刷新清单不该把它抹掉。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EntryFlag {
    Dead,
}

/// 死链台账：`entryId → { reason, at }`。单独一份文件，清单缓存整页替换时不受影响。
const DEAD_FILE: &str = "dead.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeadRecord {
    /// 人话原因（HTTP 状态与地址），只用于提示。
    reason: String,
    /// 记下来的时刻（ISO），用于将来做"多久没再验证"的过期。
    at: String,
}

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
    /// 来源列表（§20 / §21）：按顺序尝试，每项先 Resolve/Materialize 成暂存文件，
    /// 再走既有解包/校验/事务。空 = 用 `parts` / `download_url` 的旧路径。
    #[serde(default)]
    pub sources: Vec<crate::core::source::SourceRef>,
    /// 这条目对应的游戏定义 id（`games/<id>.json`）；缺省 = `eratw`。
    #[serde(default)]
    pub game_id: Option<String>,
    /// 打印文本的语言。`None` = 样品不够，界面不标（不猜）。
    #[serde(default)]
    pub lang: Option<LangTag>,
    /// 仓库直链条目的开发分支。`None` = 没有独立开发通道 —— 要么是 wiki 发布包，
    /// 要么条目本来就跟分支 HEAD 走（再给一个「抢先体验」开关等于给玩家一个假选择）。
    #[serde(default)]
    pub dev: Option<DevChannelDto>,
    /// 健康标签（`dead` = 已失效）。老缓存没有这个字段，`default` 兜住 = 正常。
    #[serde(default)]
    pub flags: Vec<EntryFlag>,
    /// 失效原因（HTTP 状态 + 地址）。不参与判定，界面只用来写提示。
    #[serde(default)]
    pub dead_reason: Option<String>,
}

/// 一个条目的开发通道：开发分支 + 最近一次刷新时取到的 HEAD。
///
/// 界面只在 `dev` 存在时提供「开发版」；装的时候用 `resolve_channel` 现场重取 HEAD，
/// 所以玩家点下去拿到的是**这一刻**的开发分支，而不是 6 小时前清单里的那个 commit。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevChannelDto {
    /// `gitlab` / `github`：只影响归档地址怎么拼。
    pub provider: String,
    /// 仓库路径（GitLab `group/sub/repo`，GitHub `owner/repo`）。
    pub repo: String,
    pub branch: String,
    /// 清单刷新时取到的 HEAD；取不到就是 `None`（界面只说「开发分支」，不编日期）。
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub head_day: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPartDto {
    pub url: String,
    pub sha1: Option<String>,
    /// 解到游戏根的哪个子目录；`None` = 游戏根（代码包）。
    pub into: Option<String>,
    pub label: Option<String>,
    /// 同一部件的备用下载地址：与主地址是同一份字节（同一 `sha1`），主地址失败后依次尝试。
    /// 旧清单没有该字段时为空（serde default），行为与单地址完全一致。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
}

/// 特别推荐：清单顶层的一条推荐，`entry_id` 指向某个条目（同名组即整张卡片）。
/// 跟着线上快照一起下发，增删推荐只改快照不改客户端；玩家叉掉后本地记住不再出现。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogRecommendationDto {
    pub entry_id: String,
    pub note: String,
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
    /// 特别推荐条目（`entryId` + 推荐评语）。老缓存/老快照没有这个字段，`default` 兜住 = 无推荐。
    #[serde(default)]
    pub recommendations: Vec<CatalogRecommendationDto>,
}

/// 返回给前端的视图：在清单正文外带来源与新鲜度，避免和正文里的上游 `source` 冲突。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogViewDto {
    #[serde(flatten)]
    pub page: CatalogPageDto,
    /// bundled / cache / remote
    pub origin: String,
    pub stale: bool,
}

/// 远端不可变快照与本地内置种子的统一信封。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogSnapshotFile {
    schema_version: u32,
    #[serde(flatten)]
    page: CatalogPageDto,
}

/// 远端 `latest.json` 指针。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPointer {
    pub schema_version: u32,
    #[serde(default)]
    pub revision: Option<u32>,
    #[serde(default)]
    pub generated_at: Option<String>,
    pub path: String,
    pub sha256: String,
    #[serde(default)]
    pub bytes: Option<u64>,
    #[serde(default)]
    pub content_hash: Option<String>,
}

/// 生成器产物：一份不可变快照 + 指向它的指针。
#[derive(Debug, Clone)]
pub struct BuiltSnapshot {
    pub snapshot_rel_path: String,
    pub snapshot_bytes: Vec<u8>,
    pub pointer: CatalogPointer,
    pub pointer_bytes: Vec<u8>,
    pub content_hash: String,
    pub revision: u32,
    pub entry_count: usize,
}

/// 只看东方向页面的测试入口；生产路径按世界观分页各跑一次 `parse_series`。
#[cfg(test)]
pub fn parse(html: &str) -> Result<CatalogPageDto, String> {
    parse_series(html, "touhou")
}

fn fail(message: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::Internal, message)
}

fn cache_path(layout: &LauncherLayout) -> PathBuf {
    layout
        .root()
        .join("catalog")
        .join(format!("{CACHE_NAME}.json"))
}

fn dead_file(layout: &LauncherLayout) -> PathBuf {
    layout.root().join("catalog").join(DEAD_FILE)
}

fn read_dead(layout: &LauncherLayout) -> std::collections::BTreeMap<String, DeadRecord> {
    super::store::read_json(&dead_file(layout), "死链台账")
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// 记一条「已失效」。同一个 id 重复记只更新原因：台账是事实，不是事件流。
///
/// 只在**确定的**失效上调用（HTTP 404 / 410）。断网、限流、超时都会自己好，
/// 记进来反而会让一次网络抖动永久污名化一个条目。
pub fn mark_dead(layout: &LauncherLayout, entry_id: &str, reason: &str) -> LauncherResult<()> {
    let mut ledger = read_dead(layout);
    ledger.insert(
        entry_id.to_string(),
        DeadRecord {
            reason: reason.to_string(),
            at: super::iso_now(),
        },
    );
    super::store::write_json(&dead_file(layout), &ledger)
}

/// 把台账叠到清单上：清单正文一个字不动，只补 `flags` / `deadReason`。
///
/// 读台账失败（文件损坏）就当没有台账——标错一条"已失效"比不标更糟。
fn decorate(layout: &LauncherLayout, page: CatalogPageDto) -> CatalogPageDto {
    let mut page = page;
    // 爬虫目录里的网盘游戏直接并进在线安装清单：同一份列表、同一套搜索/分组/安装链路。
    super::era_games::merge_into_catalog_page(layout, &mut page);
    let ledger = read_dead(layout);
    apply_ledger(&mut page, &ledger);
    page
}

fn apply_ledger(
    page: &mut CatalogPageDto,
    ledger: &std::collections::BTreeMap<String, DeadRecord>,
) {
    if ledger.is_empty() {
        return;
    }
    for entry in &mut page.entries {
        if let Some(record) = ledger.get(&entry.id) {
            if !entry.flags.contains(&EntryFlag::Dead) {
                entry.flags.push(EntryFlag::Dead);
            }
            entry.dead_reason = Some(record.reason.clone());
        }
    }
}

/// 落盘缓存信封：把「写入时间 + 持久化版本」和清单正文包在一起。
///
/// 旧版本缓存直接是 `CatalogPageDto`（裸对象，没有 `schemaVersion`/`cachedAt`），
/// 读取时按 [`CacheFile::Legacy`] 迁移：`cachedAt=0` 视为已过期，但正文原样保留、绝不清空。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogCacheFile {
    schema_version: u32,
    cached_at: u64,
    /// 最近写入缓存的远端快照 sha256；用于指针比对，命中则跳过快照下载。
    #[serde(default)]
    snapshot_sha256: Option<String>,
    page: CatalogPageDto,
}

#[derive(Debug, Clone)]
struct CachedCatalog {
    page: CatalogPageDto,
    /// Unix 毫秒；旧缓存迁移为 0（必然过期）。
    cached_at: u64,
}

#[derive(Debug, Clone)]
struct CachedEntry {
    cached: CachedCatalog,
    snapshot_sha256: Option<String>,
}

/// 兼容两种落盘形状：新信封 / 旧裸清单。untagged 按字段有无区分，旧文件无需迁移写回。
#[derive(Deserialize)]
#[serde(untagged)]
enum CacheFile {
    Current(CatalogCacheFile),
    Legacy(CatalogPageDto),
}

fn normalize_page_sources(page: &mut CatalogPageDto) {
    for entry in &mut page.entries {
        for source in &mut entry.sources {
            source.normalize_provider();
        }
    }
}

fn read_cache_entry(layout: &LauncherLayout) -> Option<CachedEntry> {
    let raw = std::fs::read(cache_path(layout)).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let file: CacheFile = serde_json::from_value(value.clone()).ok()?;
    let mut entry = match file {
        CacheFile::Current(envelope) => {
            // 信封 schemaVersion 严格比对：旧契约缓存直接丢弃，不让 TTL 把它当成新鲜表挡住新数据。
            if envelope.schema_version != CACHE_SCHEMA_VERSION {
                return None;
            }
            // 契约字段必须显式存在：缺 `recommendations` 是旧快照/旧缓存，不能当「没有推荐」用。
            let page_obj = value.get("page")?.as_object()?;
            if CACHE_REQUIRED_PAGE_KEYS
                .iter()
                .any(|key| !page_obj.contains_key(*key))
            {
                return None;
            }
            CachedEntry {
                cached: CachedCatalog {
                    page: envelope.page,
                    cached_at: envelope.cached_at,
                },
                snapshot_sha256: envelope.snapshot_sha256,
            }
        }
        // 旧缓存无版本号/写入时间：按迁移规则视为时间 0（过期但可用），不丢弃正文。
        CacheFile::Legacy(page) => CachedEntry {
            cached: CachedCatalog { page, cached_at: 0 },
            snapshot_sha256: None,
        },
    };
    // 旧缓存里的 provider 别名也收敛一次，避免升级后旧缓存条目仍无法自动安装。
    normalize_page_sources(&mut entry.cached.page);
    // 清单内容来源 revision 太旧（加了新来源）仍按无缓存处理，强制当场更新一次；
    // 这与持久化信封版本是两回事，不影响旧缓存正文的迁移保留。
    (entry.cached.page.revision >= CATALOG_REVISION).then_some(entry)
}

#[cfg(test)]
fn read_cache(layout: &LauncherLayout) -> Option<CachedCatalog> {
    read_cache_entry(layout).map(|entry| entry.cached)
}

fn is_eratw_entry(entry: &CatalogEntryDto) -> bool {
    let hay = format!("{} {}", entry.id, entry.name).to_ascii_lowercase();
    hay.contains("eratw") || hay.contains("eratheworld")
}

fn entry_game_id(entry: &CatalogEntryDto) -> String {
    entry.game_id.clone().unwrap_or_else(|| {
        if is_eratw_entry(entry) {
            "eratw"
        } else {
            "emuera"
        }
        .to_string()
    })
}

/// 旧实例可能被错误写成 `eratw`（早期安装入口缺省回落到 eraTW）：按来源条目 id、
/// 来源目录段或实例名在本机缓存/内置清单里找回真实 `gameId`。只读本地，不联网。
pub fn instance_catalog_game_id(
    layout: &LauncherLayout,
    entry_id: &str,
    source_root: Option<&str>,
    name: &str,
) -> Option<String> {
    let mut pages = Vec::new();
    if let Some(cached) = read_cache_entry(layout) {
        pages.push(cached.cached.page);
    }
    if let Ok(bundled) = bundled_catalog() {
        pages.push(bundled);
    }
    let lookup = |pred: &dyn Fn(&CatalogEntryDto) -> bool| -> Option<String> {
        pages
            .iter()
            .flat_map(|page| page.entries.iter())
            .find(|entry| pred(entry))
            .map(entry_game_id)
    };
    let wanted = entry_id.trim();
    if !wanted.is_empty() {
        if let Some(game_id) = lookup(&|entry| entry.id == wanted) {
            return Some(game_id);
        }
    }
    if let Some(root) = source_root {
        let parts: std::collections::HashSet<&str> = root
            .split(['/', '\\'])
            .filter(|part| !part.is_empty())
            .collect();
        if let Some(game_id) = lookup(&|entry| parts.contains(entry.id.as_str())) {
            return Some(game_id);
        }
    }
    let wanted_name = name.trim();
    if !wanted_name.is_empty() {
        return lookup(&|entry| {
            let entry_name = entry.name.trim();
            !entry_name.is_empty() && entry_name == wanted_name
        });
    }
    None
}

#[cfg(test)]
fn write_cache(layout: &LauncherLayout, page: &CatalogPageDto) -> LauncherResult<()> {
    write_cache_with_snapshot(layout, page, None)
}

fn write_cache_with_snapshot(
    layout: &LauncherLayout,
    page: &CatalogPageDto,
    snapshot_sha256: Option<String>,
) -> LauncherResult<()> {
    let path = cache_path(layout);
    let dir = path.parent().ok_or_else(|| fail("catalog 缓存路径无效"))?;
    std::fs::create_dir_all(dir).map_err(|e| fail(format!("创建 catalog 目录失败：{e}")))?;
    let envelope = CatalogCacheFile {
        schema_version: CACHE_SCHEMA_VERSION,
        cached_at: super::unix_ms() as u64,
        snapshot_sha256: snapshot_sha256.map(|sha| sha.to_ascii_lowercase()),
        page: page.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&envelope)
        .map_err(|e| fail(format!("序列化 catalog 失败：{e}")))?;
    // 同目录临时文件写完再原子替换：并发刷新或写盘失败都不会把旧缓存截成半截（AGENTS §7）。
    static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("catalog");
    let tmp = dir.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        WRITE_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::write(&tmp, &bytes).map_err(|e| fail(format!("写入 catalog 缓存失败：{e}")))?;
    if let Err(err) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(fail(format!("替换 catalog 缓存失败：{err}")));
    }
    Ok(())
}

/// 缓存是否仍在 TTL 内。`now_ms` 由调用方注入，判定不依赖真实时钟（测试可钉边界）。
fn cache_is_fresh(cached_at: u64, now_ms: u128) -> bool {
    let age = now_ms.saturating_sub(u128::from(cached_at));
    age < u128::from(CACHE_TTL_MS)
}

/// UI 打开清单时的调度决策（纯函数，不碰网络/时钟）。
enum LoadPlan {
    /// 缓存新鲜：直接返回，零网络。
    Fresh,
    /// 缓存过期但可用：先返回旧列表，后台静默刷新。
    Stale,
    /// 无缓存但有内置种子：先返回种子，后台静默刷新。
    Seed,
    /// 无可用缓存/种子，或显式 force：前台刷新（force 跳过 TTL）。
    Foreground,
}

#[cfg(test)]
fn plan_for(cached: Option<&CachedCatalog>, force: bool, now_ms: u128) -> LoadPlan {
    if force {
        return LoadPlan::Foreground;
    }
    match cached {
        Some(cached) if cache_is_fresh(cached.cached_at, now_ms) => LoadPlan::Fresh,
        Some(_) => LoadPlan::Stale,
        None => LoadPlan::Foreground,
    }
}

fn plan_for_with_seed(
    cached: Option<&CachedCatalog>,
    force: bool,
    now_ms: u128,
    has_seed: bool,
) -> LoadPlan {
    if force {
        return LoadPlan::Foreground;
    }
    match cached {
        Some(cached) if cache_is_fresh(cached.cached_at, now_ms) => LoadPlan::Fresh,
        Some(_) => LoadPlan::Stale,
        None if has_seed => LoadPlan::Seed,
        None => LoadPlan::Foreground,
    }
}

fn schema_error(detail: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::SchemaUnsupported, "游戏清单版本不支持").detail(detail)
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

fn validate_snapshot_page(page: &CatalogPageDto) -> LauncherResult<()> {
    if page.revision < CATALOG_REVISION {
        return Err(schema_error(format!(
            "revision={} expected>={CATALOG_REVISION}",
            page.revision
        )));
    }
    if page.fetched_at.trim().is_empty() {
        return Err(fail("游戏清单缺少 fetchedAt"));
    }
    if page.entries.is_empty() {
        return Err(fail("游戏清单没有可用条目"));
    }
    let mut seen = std::collections::HashSet::with_capacity(page.entries.len());
    for entry in &page.entries {
        if entry.id.trim().is_empty() || entry.name.trim().is_empty() {
            return Err(fail("游戏清单存在缺少 id/name 的条目"));
        }
        if !seen.insert(entry.id.as_str()) {
            return Err(fail(format!("游戏清单存在重复 id：{}", entry.id)));
        }
    }
    let mut recommended = std::collections::HashSet::with_capacity(page.recommendations.len());
    for rec in &page.recommendations {
        let entry_id = rec.entry_id.trim();
        if entry_id.is_empty() || rec.note.trim().is_empty() {
            return Err(fail("游戏清单的特别推荐缺少 entryId/note"));
        }
        if !recommended.insert(entry_id) {
            return Err(fail(format!("游戏清单存在重复推荐：{entry_id}")));
        }
    }
    Ok(())
}

fn parse_snapshot_bytes(bytes: &[u8]) -> LauncherResult<CatalogPageDto> {
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(fail("游戏清单体积超过上限"));
    }
    let file: CatalogSnapshotFile = serde_json::from_slice(bytes)
        .map_err(|err| fail("游戏清单无法解析").detail(err.to_string()))?;
    if file.schema_version != SNAPSHOT_SCHEMA_VERSION {
        return Err(schema_error(format!(
            "schemaVersion={} expected={SNAPSHOT_SCHEMA_VERSION}",
            file.schema_version
        )));
    }
    let mut page = file.page;
    normalize_page_sources(&mut page);
    validate_snapshot_page(&page)?;
    Ok(page)
}

/// 内置种子只解析一次；坏种子不能把界面打成错误，调用方会降级到前台刷新。
pub fn bundled_catalog() -> LauncherResult<CatalogPageDto> {
    static BUNDLED: std::sync::OnceLock<Result<CatalogPageDto, String>> =
        std::sync::OnceLock::new();
    let parsed = BUNDLED.get_or_init(|| {
        parse_snapshot_bytes(BUNDLED_CATALOG.as_bytes())
            .map_err(|err| format!("{}：{:?}", err.message, err.detail))
    });
    parsed
        .clone()
        .map_err(|detail| fail("内置游戏清单无法解析").detail(detail))
}

/// 随包发布的特别推荐（就是快照生成器并入清单的那一份）。
/// 坏配置直接报错而不是静默清空：推荐可以空，但不能「以为发了、实际没发」。
pub fn bundled_recommendations() -> LauncherResult<Vec<CatalogRecommendationDto>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RecommendationFile {
        recommendations: Vec<CatalogRecommendationDto>,
    }
    serde_json::from_str::<RecommendationFile>(RECOMMENDATIONS_FILE)
        .map(|file| file.recommendations)
        .map_err(|err| fail("内置特别推荐无法解析").detail(err.to_string()))
}

/// 内容指纹：只覆盖 revision 与按 id 排序后的条目，不受抓取时间/条目顺序影响。
pub fn content_hash(page: &CatalogPageDto) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct HashDoc<'a> {
        revision: u32,
        entries: &'a [CatalogEntryDto],
        #[serde(default)]
        recommendations: &'a [CatalogRecommendationDto],
    }
    let mut entries = page.entries.clone();
    entries.sort_by(|left, right| left.id.cmp(&right.id));
    let doc = HashDoc {
        revision: page.revision,
        entries: &entries,
        recommendations: &page.recommendations,
    };
    let bytes = serde_json::to_vec(&doc).unwrap_or_default();
    crate::engine::trust::sha256_bytes(&bytes)
}

/// 生成器：把抓取结果规范成稳定快照字节和 `latest.json` 指针。
pub fn build_snapshot(mut page: CatalogPageDto, stamp: &str) -> LauncherResult<BuiltSnapshot> {
    page.entries.sort_by(|left, right| left.id.cmp(&right.id));
    normalize_page_sources(&mut page);
    validate_snapshot_page(&page)?;
    let safe_stamp: String = stamp
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .collect();
    if safe_stamp.is_empty() {
        return Err(fail("快照时间戳为空或不合法"));
    }
    let content_hash = content_hash(&page);
    let revision = page.revision;
    let entry_count = page.entries.len();
    let fetched_at = page.fetched_at.clone();
    let snapshot_file = CatalogSnapshotFile {
        schema_version: SNAPSHOT_SCHEMA_VERSION,
        page,
    };
    let mut snapshot_bytes = serde_json::to_vec(&snapshot_file)
        .map_err(|err| fail("序列化游戏清单失败").detail(err.to_string()))?;
    snapshot_bytes.push(b'\n');
    let sha256 = crate::engine::trust::sha256_bytes(&snapshot_bytes);
    let short = &sha256[..12];
    let snapshot_rel_path = format!("v1/snapshots/{safe_stamp}-{short}.json");
    let pointer = CatalogPointer {
        schema_version: SNAPSHOT_SCHEMA_VERSION,
        revision: Some(revision),
        generated_at: Some(fetched_at),
        path: snapshot_rel_path.clone(),
        sha256: sha256.clone(),
        bytes: Some(snapshot_bytes.len() as u64),
        content_hash: Some(content_hash.clone()),
    };
    let mut pointer_bytes = serde_json::to_vec_pretty(&pointer)
        .map_err(|err| fail("序列化清单指针失败").detail(err.to_string()))?;
    pointer_bytes.push(b'\n');
    Ok(BuiltSnapshot {
        snapshot_rel_path,
        snapshot_bytes,
        pointer,
        pointer_bytes,
        content_hash,
        revision,
        entry_count,
    })
}

fn parse_pointer(bytes: &[u8]) -> Result<CatalogPointer, String> {
    if bytes.len() > MAX_POINTER_BYTES {
        return Err("latest.json 体积异常".to_string());
    }
    let pointer: CatalogPointer =
        serde_json::from_slice(bytes).map_err(|err| format!("latest.json 无效：{err}"))?;
    if pointer.schema_version != SNAPSHOT_SCHEMA_VERSION {
        return Err(format!(
            "latest.json schemaVersion={} 不受支持",
            pointer.schema_version
        ));
    }
    if let Some(revision) = pointer.revision {
        if revision < CATALOG_REVISION {
            return Err(format!(
                "latest.json revision={revision} 过旧（需要>={CATALOG_REVISION}）"
            ));
        }
    }
    if !valid_snapshot_path(&pointer.path) {
        return Err(format!("latest.json 快照路径不合法：{}", pointer.path));
    }
    let sha = pointer.sha256.trim();
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("latest.json sha256 不合法".to_string());
    }
    if let Some(expected) = pointer.bytes {
        if expected > MAX_CATALOG_BYTES as u64 {
            return Err(format!("latest.json bytes={expected} 超过上限"));
        }
    }
    if let Some(hash) = pointer.content_hash.as_deref() {
        let hash = hash.trim();
        if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("latest.json contentHash 不合法".to_string());
        }
    }
    Ok(pointer)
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

/// 组里的 75 个项目按 `last_activity_at` 倒序；wiki 那 16 个是"打包好的发布版"，
/// 这里的每个仓是"可以直接取分支归档"的开发树 —— 两边交叉，玩家能选到 wiki 里没有的
/// 游戏（同人 / 原创）和更新的版本。
/// 归档地址：`<根>/<项目路径>/-/archive/<分支>/<末段>-<分支>.zip`。
///
/// 分支名可能带 `/`（`game/eng-development`）或大写（`Reborn`），归档文件名必须与
/// 分支逐字一致 —— GitLab 两种写法都实测 200。
fn gitgud_archive(path: &str, branch: &str) -> Option<String> {
    let path_ok = !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
        && !path
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..");
    let branch_ok =
        !branch.is_empty() && !branch.trim().is_empty() && !branch.contains(['?', '#', '%', '\\']);
    if !path_ok || !branch_ok {
        return None;
    }
    let leaf = path.rsplit('/').next()?;
    // 空格在路径里必须转义，否则 curl/reqwest 把它当成请求行结束。
    let encoded_branch = branch.replace(' ', "%20");
    Some(format!(
        "{GITGUD_ROOT}/{path}/-/archive/{encoded_branch}/{leaf}-{encoded_branch}.zip"
    ))
}

/// 一个 gitgud（GitLab）项目的最小投影。原始 JSON 只解析一遍，主组与追加组各按
/// 自己的规则决定要不要、怎么出条目。
struct GitgudProject {
    id: u64,
    path: String,
    name: String,
    branch: String,
    web: String,
    activity: String,
}

fn gitgud_projects(body: &str) -> Result<Vec<GitgudProject>, String> {
    let root: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let list = root.as_array().ok_or("era 宇宙索引不是数组")?;
    Ok(list
        .iter()
        .filter_map(|item| {
            let text = |key: &str| item.get(key).and_then(|value| value.as_str()).unwrap_or("");
            let (path, name, branch) = (
                text("path_with_namespace"),
                text("name"),
                text("default_branch"),
            );
            if path.is_empty() || name.is_empty() || branch.is_empty() {
                return None;
            }
            Some(GitgudProject {
                id: item.get("id").and_then(|value| value.as_u64()).unwrap_or(0),
                path: path.to_string(),
                name: name.to_string(),
                branch: branch.to_string(),
                web: text("web_url").to_string(),
                activity: text("last_activity_at").to_string(),
            })
        })
        .collect())
}

impl GitgudProject {
    fn leaf(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.name)
    }

    fn display_name(&self) -> &str {
        match self.leaf() {
            "erablue_resort" => "era碧蓝度假村（erablue_resort）",
            _ => self.name.trim(),
        }
    }

    fn into_entry(&self, author: &str) -> Option<CatalogEntryDto> {
        let download_url = gitgud_archive(&self.path, &self.branch)?;
        Some(CatalogEntryDto {
            id: format!("gg-{}", slug(self.leaf())),
            name: self.display_name().to_string(),
            version: Some(self.branch.clone()),
            author: Some(author.to_string()),
            description: String::new(),
            file_name: Some(format!("{}-{}.zip", self.leaf(), self.branch)),
            size: None,
            updated_at: self.activity.get(..10).map(str::to_string),
            download_url: Some(download_url),
            sha1: None,
            commit_url: Some(self.web.clone()),
            parts: Vec::new(),
            sources: Vec::new(),
            game_id: None,
            lang: None,
            dev: None,
            flags: Vec::new(),
            dead_reason: None,
        })
    }
}

/// 主组里的 Rorona 仓库有 Reborn / master / Japanese 三条可直接取用的分支：
/// 保持既有 `gg-rorona` 作为默认 Reborn，另外两条显式拆出，避免玩家只看到其中一版。
fn rorona_entries(project: &GitgudProject) -> Vec<CatalogEntryDto> {
    let variants: [(&str, &str, &str, &str, LangTag); 3] = [
        (
            "gg-rorona",
            "Reborn",
            "Reborn · 私家版",
            "完全汉化基础上追加大量内容的私家版。",
            LangTag::ZhFull,
        ),
        (
            "gg-rorona-zh",
            "master",
            "master · 完全汉化",
            "完全汉化版。",
            LangTag::ZhFull,
        ),
        (
            "gg-rorona-ja",
            "Japanese",
            "Japanese · 日文原版",
            "日文原版。",
            LangTag::Ja,
        ),
    ];
    variants
        .into_iter()
        .filter_map(|(id, branch, version, description, lang)| {
            let download_url = gitgud_archive(&project.path, branch)?;
            Some(CatalogEntryDto {
                id: id.to_string(),
                name: project.display_name().to_string(),
                version: Some(version.to_string()),
                author: Some("中文 era 宇宙".to_string()),
                description: description.to_string(),
                file_name: Some(format!("{}-{}.zip", project.leaf(), branch)),
                size: None,
                updated_at: project.activity.get(..10).map(str::to_string),
                download_url: Some(download_url),
                sha1: None,
                commit_url: Some(project.web.clone()),
                parts: Vec::new(),
                sources: Vec::new(),
                game_id: Some("emuera".to_string()),
                lang: Some(lang),
                dev: None,
                flags: Vec::new(),
                dead_reason: None,
            })
        })
        .collect()
}

/// 解析 GitLab `groups/:id/projects` 的响应（主组：中文 era 宇宙）。
///
/// 字体仓（`meta` 组）不是游戏；`eratw-sub-modding` 走内置的三变体（它要拼素材包），
/// 这两类在这里跳过，不做半成品条目。
fn parse_gitgud(body: &str) -> Result<Vec<CatalogEntryDto>, String> {
    let projects = gitgud_projects(body)?;
    let mut entries = Vec::new();
    for project in projects.iter().filter(|project| {
        !project.path.starts_with("era-games-zh/meta/")
            && !project.path.ends_with("/eratw-sub-modding")
    }) {
        if project.path == "era-games-zh/doujin/Rorona" {
            entries.append(&mut rorona_entries(project));
            continue;
        }
        // 源码仓只有文档，可玩整合包在 Release；由 curated_entries 挂载。
        if project.path == "era-games-zh/original/era-maou-redux" {
            continue;
        }
        if let Some(entry) = project.into_entry("中文 era 宇宙") {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// 追加组里不是游戏的东西：元信息/字体仓、NAS 安装器、组 profile。
fn is_extra_game(project: &GitgudProject) -> bool {
    let path = project.path.as_str();
    if path.contains("/meta/") || path.ends_with("/meta") {
        return false;
    }
    if path.contains("gitlab-profile") || path.contains("InstallNAS") {
        return false;
    }
    if path.ends_with("/eratw-sub-modding") {
        return false;
    }
    gitgud_archive(path, &project.branch).is_some()
}

/// 引擎文件名口径：清单侧只能看文件名（不下载就看不到内容），因此仍按 `emuera*.exe` 认。
///
/// 改名引擎（`eraQueenA+.exe`）在**装完之后**由 `games` 侧的取证探测器认出来，
/// 但清单收录阶段看不到内容，这类仓库会被当成"没有引擎"而不上架——这是已知的窄口。
fn is_engine(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("emuera") && lower.ends_with(".exe")
}

/// 一层目录里同时有 emuera 引擎和 `ERB/` 才算能跑。
///
/// 只认引擎不够：eraMegaten 这类仓把 ERB 塞在 `Data/` 里，从仓库根启动 Emuera 找不到
/// 脚本，装了也是一开就退。宁可不收，也不让玩家下载几百 MB 换一个打不开的游戏。
fn has_engine_and_erb(items: &[(String, bool)]) -> bool {
    let engine = items
        .iter()
        .any(|(name, is_dir)| !*is_dir && is_engine(name));
    let erb = items
        .iter()
        .any(|(name, is_dir)| *is_dir && name.eq_ignore_ascii_case("erb"));
    engine && erb
}

/// 追加组里的仓能不能直接跑：根目录齐活，或者整棵树包在一个目录里（eratohok 这类）。
async fn project_is_runnable(client: &reqwest::Client, project: &GitgudProject) -> bool {
    let Some(top) = gitgud_tree(client, project, None).await else {
        return false;
    };
    if has_engine_and_erb(&top) {
        return true;
    }
    let dirs: Vec<&String> = top
        .iter()
        .filter(|(_, is_dir)| *is_dir)
        .map(|(name, _)| name)
        .collect();
    if dirs.len() != 1 {
        return false;
    }
    match gitgud_tree(client, project, Some(dirs[0])).await {
        Some(children) => has_engine_and_erb(&children),
        None => false,
    }
}

async fn gitgud_tree(
    client: &reqwest::Client,
    project: &GitgudProject,
    path: Option<&str>,
) -> Option<Vec<(String, bool)>> {
    // 手工拼 query：分支名里有 `/`（`game/eng-development`）、目录名里有空格，
    // 交给 Url 的 query_pairs_mut 编码，别自己拼字符串。
    let mut url = reqwest::Url::parse(&format!(
        "{GITGUD_ROOT}/api/v4/projects/{}/repository/tree",
        project.id
    ))
    .ok()?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("per_page", "100");
        query.append_pair("ref", &project.branch);
        if let Some(path) = path {
            query.append_pair("path", path);
        }
    }
    // 目录树 JSON 只含文件名/类型，流式累计 4 MiB 封顶，避免被巨型响应整包缓冲。
    let bytes = read_bounded_bytes(client, url.as_str(), MAX_HTML_BYTES as usize, None)
        .await
        .ok()?;
    let list: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let items = list.as_array()?;
    Some(
        items
            .iter()
            .filter_map(|item| {
                let name = item.get("name")?.as_str()?.to_string();
                let kind = item.get("type")?.as_str()?;
                Some((name, kind == "tree"))
            })
            .collect(),
    )
}

const SNAKE_NAME: &str = "eraTW 画蛇添足";
const SNAKE_CODE: &str =
    "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/archive/main/eratw-sub-modding-main.zip";
/// 官方 `resources.lock` 指向的全量素材（4482 文件 / 839 MB 归档）：立绘、背景、差分都在里面。
/// 那个仓的顶层就是主仓 `resources/` 的整目录快照，所以落点是 `resources/`。
const SNAKE_ASSETS_FULL: &str =
    "https://gitgud.io/dominare/eratw-resources/-/archive/resources-clean/eratw-resources-resources-clean.zip";
/// 画蛇版自己的 BGI 素材库（220 MB 归档）：`BGI.csv` + 角色编号目录 + 通用背景。
/// 它的顶层是 `BGI.csv`、`00`…`1x`、`通用` —— 也就是主仓 `resources/BGI/` 的内容，
/// 差一级落点，游戏就找不到立绘表了。
const SNAKE_ASSETS_LITE: &str =
    "https://codeload.github.com/Paradox-Phenomenon/eratw-sub-modding-BGI_Resource/zip/refs/heads/main";

/// 分支归档会随分支漂移：同一个 URL 今天与下个月是两个包，玩家也无从判断自己装的是哪一版。
/// 清单刷新时抓一次远端 HEAD，把地址钉到 commit —— 内容固定，`updatedAt` 也终于是真的。
#[derive(Debug, Clone, Default)]
struct SnakeHeads {
    code: Option<SnakeHead>,
    full: Option<SnakeHead>,
    lite: Option<SnakeHead>,
    /// 开发分支（`develop`）的 HEAD。蛇版的稳定包钉在 `main`，玩家想抢先体验的
    /// 就是这一支 —— 它每天都在动，所以只能在装的那一刻现取。
    dev: Option<SnakeHead>,
    /// 全量素材的权威版本：代码分支 `resources.lock` 里的 `repo + commit`。
    /// 有它就按它钉归档；读不到才退回 `resources-clean` 分支 HEAD。
    full_lock: Option<ResourcesLockPin>,
}

/// `resources.lock` 钉死的一份素材快照。只认 GitLab 仓库 + 40 位 commit，
/// 不认分支名：上游会删旧素材分支（`res/bionic-4chars-20261202` 已删），
/// 但对应 commit 仍在仓库历史里，按 commit 取的归档依然可下载。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResourcesLockPin {
    project: String,
    commit: String,
}

impl ResourcesLockPin {
    fn archive_url(&self) -> Option<String> {
        gitgud_archive(&self.project, &self.commit)
    }
}

#[derive(Debug, Clone)]
struct SnakeHead {
    sha: String,
    /// 提交日期（`YYYY-MM-DD`），给玩家看的那一天。
    day: String,
}

const SNAKE_CODE_PROJECT: &str = "era-games-zh/touhou/eratw-sub-modding";
const SNAKE_CODE_BRANCH: &str = "main";
/// 蛇版的开发分支：`main` 是发布用的稳定树，`develop` 是作者每天在推的那一支。
const SNAKE_DEV_BRANCH: &str = "develop";
const SNAKE_FULL_PROJECT: &str = "dominare/eratw-resources";
const SNAKE_FULL_BRANCH: &str = "resources-clean";
const SNAKE_LITE_REPO: &str = "Paradox-Phenomenon/eratw-sub-modding-BGI_Resource";
const SNAKE_LITE_BRANCH: &str = "main";
const SNAKE_LOCK_FILE: &str = "resources.lock";
/// 静态分发包镜像前缀（Cloudflare R2 `baka-content` 的 `packages/`，经内容 Worker 提供 Range）。
/// 文件名必须带锁定 commit：同 commit 内容不可变，可永久缓存。
const SNAKE_STATIC_PACKAGES_BASE: &str = "https://eratw-android.asia/updates/packages/";
/// 已发布到静态镜像的代码归档：`(code commit, zip SHA-1)`，只做兜底。
/// GitGud 直连在部分网络下会被拦截或限流，代码包没有跨 host 备用源时整条安装会卡在 0 B；
/// 静态包与 GitGud 归档是同一份 zip 字节，sha1 对两个候选地址都成立。
const SNAKE_STATIC_CODE: &[(&str, &str)] = &[
    // 当前 main HEAD（2026-11-17，99,534,159 B 归档）。
    (
        "5ff5a7758e0032d21b233f9f290fbe9695bf4b3b",
        "79bee0182330a20f6dc2174b5e0adf39a3881660",
    ),
];

/// 已发布到静态镜像的全量素材归档：`(resources.lock commit, zip SHA-1)`，只做兜底。
/// 静态包与 GitGud 归档是**同一份 zip 字节**，所以 sha1 对两个候选地址都成立。
/// 上游更新 `resources.lock` 后，新 commit 不在表里 → 清单退回纯 GitGud 地址（下载器已单连接+
/// 长退避），等发布脚本上传新静态包后再把新条目加进这张表。蛇版更新频繁，静态包不追新，
/// 只在 GitGud 限流/不可用时作为同字节兜底（见 [`snake_entries`]）。
const SNAKE_STATIC_FULL_ASSETS: &[(&str, &str)] = &[
    // 当前 resources.lock 钉的 commit（2026-11-17，815,528,907 B 归档）。
    (
        "8e76751ffbb5412bccce5db7d282423515b419ba",
        "43bd1a0a485c9b26e9319150ad5658011ae87947",
    ),
    // 旧反馈里的归档 commit，保留静态镜像避免老缓存再次撞 GitGud 限流。
    (
        "a5e29b504c8422a2b0e3724dfd6bb70db1c07089",
        "7e144632342acb989f2f3a8a1bea16dd0c1ad39f",
    ),
];

/// 锁定的代码 commit 若已发布静态包，返回 `(静态包地址, SHA-1)`。
fn snake_static_code(commit: &str) -> Option<(String, String)> {
    SNAKE_STATIC_CODE
        .iter()
        .find(|(pinned, _)| pinned.eq_ignore_ascii_case(commit))
        .map(|(pinned, sha1)| {
            (
                format!("{SNAKE_STATIC_PACKAGES_BASE}eratw-sub-modding-{pinned}.zip"),
                (*sha1).to_string(),
            )
        })
}

/// 锁定的全量素材 commit 若已发布静态包，返回 `(静态包地址, SHA-1)`。
fn snake_static_full_assets(commit: &str) -> Option<(String, String)> {
    SNAKE_STATIC_FULL_ASSETS
        .iter()
        .find(|(pinned, _)| pinned.eq_ignore_ascii_case(commit))
        .map(|(pinned, sha1)| {
            (
                format!("{SNAKE_STATIC_PACKAGES_BASE}eratw-resources-{pinned}.zip"),
                (*sha1).to_string(),
            )
        })
}

/// 蛇版条目里素材包的候选集合：`url` 为主地址，`mirrors` 为同字节备用地址。
struct SnakeAssets {
    url: String,
    sha1: Option<String>,
    mirrors: Vec<String>,
    label: &'static str,
    into: &'static str,
}

/// 蛇版每个条目都是「代码包 + 素材包」两个部件：代码库单独一个 zip 只有 ERB 与引擎，
/// 素材库单独一个 zip 只有图 —— 缺一个都开不了游戏，绝不能让玩家自己拼文件夹。
fn snake_variant(
    id: &str,
    variant: &str,
    description: &str,
    size: &str,
    assets: SnakeAssets,
    heads: &SnakeHeads,
) -> CatalogEntryDto {
    let SnakeAssets {
        url,
        sha1,
        mirrors,
        label,
        into,
    } = assets;
    // 钉了 commit 就用 commit，没钉到（离线/接口挂了）退回分支归档：地址仍然可用，
    // 只是这次清单不承诺"内容固定"。
    let code_url = match heads.code.as_ref() {
        Some(head) => {
            gitgud_archive(SNAKE_CODE_PROJECT, &head.sha).unwrap_or_else(|| SNAKE_CODE.to_string())
        }
        None => SNAKE_CODE.to_string(),
    };
    // 代码包同样带上静态兜底：GitGud 直连不通时直接切到同字节镜像。
    let (code_sha1, code_mirrors) = match heads
        .code
        .as_ref()
        .and_then(|head| snake_static_code(&head.sha))
    {
        Some((static_url, sha1)) => (Some(sha1), vec![static_url]),
        None => (None, Vec::new()),
    };
    CatalogEntryDto {
        id: id.to_string(),
        name: SNAKE_NAME.to_string(),
        version: Some(variant.to_string()),
        author: Some("中文 era 宇宙".to_string()),
        description: description.to_string(),
        file_name: None,
        size: Some(size.to_string()),
        updated_at: heads
            .code
            .as_ref()
            .or(heads.full.as_ref())
            .map(|head| head.day.clone()),
        download_url: None,
        sha1: None,
        commit_url: Some("https://gitgud.io/era-games-zh/touhou/eratw-sub-modding".to_string()),
        parts: vec![
            CatalogPartDto {
                url: code_url,
                sha1: code_sha1,
                into: None,
                label: Some("代码".to_string()),
                mirrors: code_mirrors,
            },
            CatalogPartDto {
                url,
                sha1,
                into: Some(into.to_string()),
                label: Some(label.to_string()),
                mirrors,
            },
        ],
        sources: Vec::new(),
        game_id: Some("eratw".to_string()),
        lang: None,
        dev: heads.dev.as_ref().map(|head| DevChannelDto {
            provider: "gitlab".to_string(),
            repo: SNAKE_CODE_PROJECT.to_string(),
            branch: SNAKE_DEV_BRANCH.to_string(),
            head_sha: Some(head.sha.clone()),
            head_day: Some(head.day.clone()),
        }),
        flags: Vec::new(),
        dead_reason: None,
    }
}

/// 两个变体共用同一个 `name`，前端按名字分组 → 一个卡片里两个「版本」。
/// 只剩全量素材 / 轻量立绘两种：都带代码库，装完即可启动，不存在「仅代码」这种半成品。
///
/// `size` 只写素材与代码合起来的实测量：2026-12-14 逐包下载对过，
/// 代码包 98,459,775 B + 全量素材 839,486,076 B ≈ 938 MB；
/// 代码包 + BGI 素材 220 MB ≈ 319 MB。写小了玩家会以为下错了东西。
/// 「代码 + 素材」这种构成由 `parts` 的 label 说，不在这里重复一遍。
fn snake_entries(heads: &SnakeHeads) -> Vec<CatalogEntryDto> {
    // 素材包优先按代码分支 `resources.lock` 的 repo + commit 钉；锁读不到时才退回
    // `resources-clean` 分支 HEAD。两者都取不到才用写死的分支归档地址碰运气。
    // 主地址永远是上游 GitGud 归档（锁定 commit，永远最新）；命中已发布的静态包时，
    // 只把静态镜像放进 mirrors 做兜底，sha1 照写（两边是同一份 zip 字节）。
    // 静态包不追 upstream 更新：锁更新到未发布 commit 时 mirrors 为空，直接走 GitGud。
    // lock 与分支 HEAD 两种钉法都过静态包表：GitGud API 抖动读不到 lock 时，
    // 只要分支 HEAD 恰好是已发布的 commit，同样能带上兜底镜像。
    let (full_commit, full_fallback) = match heads.full_lock.as_ref() {
        Some(pin) => (
            (pin.project == SNAKE_FULL_PROJECT).then(|| pin.commit.clone()),
            pin.archive_url(),
        ),
        None => (
            heads.full.as_ref().map(|head| head.sha.clone()),
            heads
                .full
                .as_ref()
                .and_then(|head| gitgud_archive(SNAKE_FULL_PROJECT, &head.sha)),
        ),
    };
    let full_assets = match (
        full_commit.and_then(|commit| snake_static_full_assets(&commit)),
        full_fallback,
    ) {
        (Some((static_url, sha1)), Some(gitgud)) => SnakeAssets {
            url: gitgud,
            sha1: Some(sha1),
            mirrors: vec![static_url],
            label: "全量素材",
            into: "resources",
        },
        // 上游地址都取不到（lock 损坏/分支 HEAD 拉不到）时静态包只能自己当主地址。
        (Some((static_url, sha1)), None) => SnakeAssets {
            url: static_url,
            sha1: Some(sha1),
            mirrors: Vec::new(),
            label: "全量素材",
            into: "resources",
        },
        (None, Some(gitgud)) => SnakeAssets {
            url: gitgud,
            sha1: None,
            mirrors: Vec::new(),
            label: "全量素材",
            into: "resources",
        },
        (None, None) => SnakeAssets {
            url: SNAKE_ASSETS_FULL.to_string(),
            sha1: None,
            mirrors: Vec::new(),
            label: "全量素材",
            into: "resources",
        },
    };
    let lite_assets = SnakeAssets {
        url: heads
            .lite
            .as_ref()
            .map(|head| github_archive(SNAKE_LITE_REPO, &head.sha))
            .unwrap_or_else(|| SNAKE_ASSETS_LITE.to_string()),
        sha1: None,
        mirrors: Vec::new(),
        label: "BGI 立绘",
        into: "resources/BGI",
    };
    vec![
        snake_variant(
            "eratw-snake-full",
            "蛇版 · 全量素材",
            "全量素材：立绘、差分、背景与音效一次装齐。",
            "938 MB",
            full_assets,
            heads,
        ),
        snake_variant(
            "eratw-snake-lite",
            "蛇版 · 轻量立绘",
            "只带 BGI 立绘与通用背景，体积约为全量版的三分之一。",
            "319 MB",
            lite_assets,
            heads,
        ),
    ]
}

/// codeload 也接受 commit：`/zip/<sha>` 与 `/zip/refs/heads/<branch>` 同一个接口。
fn github_archive(repo: &str, sha: &str) -> String {
    format!("https://codeload.github.com/{repo}/zip/{sha}")
}

/// 三支上游 HEAD（代码 / 全量素材 / BGI 素材 / 开发分支）+ 主分支的素材锁。
/// 任何一支取不到都不影响出清单：全量素材优先用 `resources.lock` 的 repo+commit，
/// 锁读不到才退回 `resources-clean` 分支 HEAD；开发通道取不到 HEAD 就缺席。
async fn snake_heads(client: reqwest::Client) -> SnakeHeads {
    let code = gitgud_head(&client, SNAKE_CODE_PROJECT, SNAKE_CODE_BRANCH).await;
    let full_lock = gitgud_lock(&client, SNAKE_CODE_PROJECT, SNAKE_CODE_BRANCH).await;
    // 锁已经钉死 commit 时不必再碰素材分支 HEAD：那一支将来被删或改名也不影响出清单。
    let full = if full_lock.is_some() {
        None
    } else {
        gitgud_head(&client, SNAKE_FULL_PROJECT, SNAKE_FULL_BRANCH).await
    };
    let lite = github_head(&client, SNAKE_LITE_REPO, SNAKE_LITE_BRANCH).await;
    let dev = gitgud_head(&client, SNAKE_CODE_PROJECT, SNAKE_DEV_BRANCH).await;
    SnakeHeads {
        code,
        full,
        lite,
        dev,
        full_lock,
    }
}

/// 读代码分支的 `resources.lock` 并解析成可钉的素材版本。
async fn gitgud_lock(
    client: &reqwest::Client,
    project: &str,
    branch: &str,
) -> Option<ResourcesLockPin> {
    let branch_ok = !branch.is_empty()
        && branch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
    if !branch_ok {
        return None;
    }
    let encoded = project.replace('/', "%2F");
    let url = format!(
        "{GITGUD_ROOT}/api/v4/projects/{encoded}/repository/files/{SNAKE_LOCK_FILE}/raw?ref={branch}"
    );
    let body = get_text(client, &url).await?;
    parse_resources_lock(&body)
}

/// 解析 `resources.lock`（version 1）：只认 `https://gitgud.io/<project>[.git]`
/// 的仓库地址 + 40 位 hex commit；别的形状整份不认，交给调用方退回既有兜底。
fn parse_resources_lock(body: &str) -> Option<ResourcesLockPin> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    if value.get("version")?.as_u64()? != 1 {
        return None;
    }
    let project = gitgud_project_from_repo(value.get("repo")?.as_str()?)?;
    let commit = value.get("commit")?.as_str()?;
    if !is_full_sha(commit) {
        return None;
    }
    let pin = ResourcesLockPin {
        project,
        commit: commit.to_ascii_lowercase(),
    };
    // 归档地址拼不出来等于没钉到。
    pin.archive_url()?;
    Some(pin)
}

fn gitgud_project_from_repo(repo: &str) -> Option<String> {
    let repo = repo.trim().trim_end_matches('/');
    let rest = repo.strip_prefix("https://gitgud.io/")?;
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    if rest.contains(['?', '#', '@', '%', '\\', ' ']) {
        return None;
    }
    let path_ok = !rest.is_empty()
        && rest.contains('/')
        && rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
        && !rest
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..");
    path_ok.then(|| rest.to_string())
}

fn is_full_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit())
}

async fn gitgud_head(client: &reqwest::Client, project: &str, branch: &str) -> Option<SnakeHead> {
    // 项目路径进 API 前必须整段转义（`/` 是路径分隔符）。
    let encoded = project.replace('/', "%2F");
    let url = format!(
        "{GITGUD_ROOT}/api/v4/projects/{encoded}/repository/commits?ref_name={branch}&per_page=1"
    );
    let body = get_text(client, &url).await?;
    let root: serde_json::Value = serde_json::from_str(&body).ok()?;
    let first = root.as_array()?.first()?;
    head_from(
        first.get("id")?.as_str()?,
        first.get("committed_date")?.as_str()?,
    )
}

/// GitHub 取 HEAD 走 atom 而不是 REST API：api.github.com 有 60 次/小时的匿名限额，
/// 一小时内反复刷新清单就会撞 403（实测就是这么丢的 lite 的 commit）。atom 无需鉴权、
/// 国内也到得了，只要解析第一个 `<entry>`。
async fn github_head(client: &reqwest::Client, repo: &str, branch: &str) -> Option<SnakeHead> {
    let url = format!("https://github.com/{repo}/commits/{branch}.atom");
    let body = get_text(client, &url).await?;
    atom_head(&body)
}

/// 从 atom feed 里取第一条提交的 sha 与时间。
fn atom_head(body: &str) -> Option<SnakeHead> {
    let entry = body.split("<entry>").nth(1)?;
    let marker = entry.find("Grit::Commit/")? + "Grit::Commit/".len();
    let sha: String = entry[marker..]
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    let stamp = entry
        .split("<updated>")
        .nth(1)?
        .split("</updated>")
        .next()?;
    head_from(&sha, stamp.trim())
}

/// 只要 40 位 sha + 可解析日期；别的形状一律当没取到 —— 半个 sha 拼出来的地址是 404。
fn head_from(sha: &str, stamp: &str) -> Option<SnakeHead> {
    let sha_ok = is_full_sha(sha);
    // 外部 API 文本按字符截取；坏日期里的多字节字符若按字节切片会 panic。
    let day: String = stamp.trim().chars().take(10).collect();
    let day_ok = day.chars().count() == 10 && day.bytes().all(|b| b.is_ascii());
    if !sha_ok || !day_ok {
        return None;
    }
    Some(SnakeHead {
        sha: sha.to_ascii_lowercase(),
        day,
    })
}

async fn get_text(client: &reqwest::Client, url: &str) -> Option<String> {
    // atom feed 只取首个 entry；流式累计 4 MiB，声明长度预检与无长度累计都在接收中收口。
    let bytes = read_bounded_bytes(client, url, MAX_HTML_BYTES as usize, None)
        .await
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// 从清单里取一条**可安装**的条目：命令面只认 `entryId`，地址与 SHA-1 都从这份
/// 缓存清单里取（§1.5）。缺下载地址在这里当场拒，别等任务跑到工作线程才发现。
///
/// 安装与「按原意图重试」共用这一处：重试不是另开一条路径，它就是要装同一条条目。
pub fn entry_of(page: &CatalogPageDto, entry_id: &str) -> LauncherResult<CatalogEntryDto> {
    let entry = page
        .entries
        .iter()
        .find(|entry| entry.id == entry_id)
        .cloned()
        .ok_or_else(|| {
            // 条目下线 ≠ 包坏了：重试时最常撞到这一档，说成「安装包无效」会把人引向网络。
            LauncherErrorDto::new(ErrorCode::CatalogMissing, "清单里没有这个游戏")
                .detail(format!("entryId={entry_id}"))
                .with_retryable(true)
        })?;
    // 已失效条目在界面上禁 install，但详情页里失败任务的"重试"仍会带同一 entryId 回来：
    // 这里必须同样拒绝，否则重试会反复撞 404 且把台账越写越旧。
    if entry.flags.contains(&EntryFlag::Dead) {
        return Err(LauncherErrorDto::new(ErrorCode::SourceGone, "来源已失效")
            .detail(
                entry
                    .dead_reason
                    .clone()
                    .unwrap_or_else(|| format!("entryId={entry_id} 已标记失效")),
            )
            .with_retryable(false));
    }
    // 单包条目看 `downloadUrl`，多部件条目（代码 + 素材）看 `parts`，来源条目看 `sources`。
    if entry.download_url.is_none() && entry.parts.is_empty() && entry.sources.is_empty() {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "该条目缺少下载地址")
                .with_retryable(true),
        );
    }
    Ok(entry)
}

/// 安装渠道。`stable` 就是条目本身；`dev` 是仓库的开发分支。
pub const CHANNEL_STABLE: &str = "stable";
pub const CHANNEL_DEV: &str = "dev";

/// 归档地址里的 commit：GitLab `/-/archive/<sha>/`、GitHub `/zip/<sha>`，两种都是
/// 40 位十六进制。取不到就是分支归档（那一条不承诺内容固定）。
pub fn sha_in_url(url: &str) -> Option<String> {
    url.split(|c: char| !c.is_ascii_hexdigit())
        .find(|token| token.len() == 40 && token.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|token| token.to_ascii_lowercase())
}

/// 开发分支此刻的 HEAD；GitLab 走 commit 列表、GitHub 走 atom（同 `github_head`）。
async fn head_of(
    client: &reqwest::Client,
    provider: &str,
    repo: &str,
    branch: &str,
) -> Option<SnakeHead> {
    match provider {
        "gitlab" => gitgud_head(client, repo, branch).await,
        "github" => github_head(client, repo, branch).await,
        _ => None,
    }
}

/// 把条目解析成具体一次的安装：`stable` 原样返回，`dev` 把代码包重新钉到开发分支 HEAD。
///
/// 为什么装的时候还要再取一次 HEAD：清单有 6 小时 TTL，而开发分支按天在动。玩家点
/// 「抢先体验」的那一刻想要的显然是**此刻**的那一版，不是早上的。
///
/// 取不到不猜：退回清单里记着的那颗 commit（它一定存在），连那颗都没有就报错 ——
/// 静默装成稳定版是最坏的结果（玩家以为装了新版，玩到的却是旧的）。
pub async fn resolve_channel(
    entry: &CatalogEntryDto,
    channel: &str,
) -> LauncherResult<CatalogEntryDto> {
    if channel != CHANNEL_DEV {
        return Ok(entry.clone());
    }
    let dev = entry.dev.clone().ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::CatalogMissing, "这个条目没有开发版")
            .detail(format!("entryId={} branch=missing", entry.id))
            .with_retryable(false)
    })?;
    let client = client()?;
    let fresh = head_of(&client, &dev.provider, &dev.repo, &dev.branch).await;
    // 开发版的素材也跟代码走同一份 `resources.lock`：作者按哪份素材测的，玩家就装哪份。
    // 只取此刻的锁来配此刻的 HEAD；任一边取不到就整体沿用清单里已钉好的版本，不混搭。
    let mut assets_url = None;
    if dev.provider == "gitlab" {
        if fresh.is_some() {
            match gitgud_lock(&client, &dev.repo, &dev.branch).await {
                Some(pin) => assets_url = pin.archive_url(),
                None => crate::blog!("[launcher] 开发版 resources.lock 读取失败，素材沿用清单版本"),
            }
        } else {
            crate::blog!("[launcher] 开发分支 HEAD 读取失败，代码与素材沿用清单版本");
        }
    }
    let head = fresh.or_else(|| {
        dev.head_sha.clone().map(|sha| SnakeHead {
            sha,
            day: dev.head_day.clone().unwrap_or_default(),
        })
    });
    let Some(head) = head else {
        return Err(
            LauncherErrorDto::new(ErrorCode::Internal, "暂时取不到开发版的最新提交")
                .detail(format!("repo={} branch={}", dev.repo, dev.branch))
                .with_retryable(true),
        );
    };
    pin_dev(entry, &dev, head, assets_url)
}

/// 把开发分支的 HEAD 与素材锁钉进条目（纯函数，不联网）。
///
/// 代码包钉到开发分支 HEAD；全量素材包（`into == "resources"`）钉到开发分支
/// `resources.lock` 的 repo + commit —— 分仓不等于各装各的，素材必须对得上作者测的那一份。
/// 轻量 BGI 素材不在 `resources.lock` 里，保持原地址；锁取不到时 `assets_url` 为 `None`，
/// 沿用清单里已经钉好的素材版本。
fn pin_dev(
    entry: &CatalogEntryDto,
    dev: &DevChannelDto,
    head: SnakeHead,
    assets_url: Option<String>,
) -> LauncherResult<CatalogEntryDto> {
    let code_url = match dev.provider.as_str() {
        "gitlab" => gitgud_archive(&dev.repo, &head.sha),
        "github" => Some(github_archive(&dev.repo, &head.sha)),
        _ => None,
    }
    .ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::Internal, "开发版地址拼不出来")
            .detail(format!("repo={} sha={}", dev.repo, head.sha))
    })?;

    let (code_sha1, code_mirrors) = if dev.provider == "gitlab" && dev.repo == SNAKE_CODE_PROJECT {
        match snake_static_code(&head.sha) {
            Some((static_url, sha1)) => (Some(sha1), vec![static_url]),
            None => (None, Vec::new()),
        }
    } else {
        (None, Vec::new())
    };

    let mut resolved = entry.clone();
    match resolved.parts.iter_mut().find(|part| part.into.is_none()) {
        Some(part) => {
            part.url = code_url.clone();
            part.sha1 = code_sha1.clone();
            part.mirrors = code_mirrors.clone();
        }
        None => {
            resolved.download_url = Some(code_url.clone());
            resolved.sha1 = code_sha1;
        }
    }
    if let Some(assets_url) = assets_url {
        if let Some(part) = resolved
            .parts
            .iter_mut()
            .find(|part| part.into.as_deref() == Some("resources"))
        {
            // 换到新锁的素材 commit 后，旧快照的 sha1 与静态镜像都不能留在新地址上。
            let (asset_sha1, asset_mirrors) = sha_in_url(&assets_url)
                .and_then(|commit| snake_static_full_assets(&commit))
                .map(|(static_url, sha1)| (Some(sha1), vec![static_url]))
                .unwrap_or((None, Vec::new()));
            part.url = assets_url;
            part.sha1 = asset_sha1;
            part.mirrors = asset_mirrors;
        }
    }
    resolved.dev = Some(DevChannelDto {
        head_sha: Some(head.sha.clone()),
        head_day: (!head.day.is_empty()).then(|| head.day.clone()),
        ..dev.clone()
    });
    if let Some(day) = resolved.dev.as_ref().and_then(|dev| dev.head_day.clone()) {
        resolved.updated_at = Some(day);
    }
    Ok(resolved)
}

fn id_of(name: &str, file: Option<&str>, index: usize, series: &str) -> String {
    let from_file = file
        .and_then(|file| {
            file.strip_suffix(".zip")
                .or_else(|| file.strip_suffix(".ZIP"))
        })
        .map(slug)
        .filter(|id| !id.is_empty());
    let from_name = slug(name);
    if let Some(id) = from_file.or((!from_name.is_empty()).then_some(from_name)) {
        return id;
    }
    format!("{series}-{index}")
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
    (raw.len() == 40 && raw.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| raw.to_ascii_lowercase())
}

/// 解析 wiki 页面。字段缺失不抛错，进 `warnings`。
///
/// `series` 是世界观分页（touhou / doujin / original）；同一个解析器跑三页，
/// 页与页之间只有出处不同。
fn parse_series(html: &str, series: &str) -> Result<CatalogPageDto, String> {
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
        let meta_text =
            text_of(node, &Selector::parse("div.era-game-meta").unwrap()).unwrap_or_default();
        let updated_at = text_of(node, &update_sel)
            .map(|text| text.trim_start_matches("最后更新于").trim().to_string());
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
            id: id_of(&name, file_name.as_deref(), index, series),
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
            sources: Vec::new(),
            game_id: None,
            lang: None,
            dev: None,
            flags: Vec::new(),
            dead_reason: None,
        });
    }

    if entries.is_empty() {
        return Err("页面里没有找到任何游戏条目".to_string());
    }

    Ok(CatalogPageDto {
        source: SOURCE.to_string(),
        series: series.to_string(),
        fetched_at: crate::engine::iso_now(),
        etag: None,
        entries,
        warnings,
        revision: CATALOG_REVISION,
        recommendations: Vec::new(),
    })
}

struct RefreshSnapshot {
    page: CatalogPageDto,
    origin: &'static str,
}

enum SnapshotSourceOutcome {
    Updated {
        page: CatalogPageDto,
        snapshot_sha: String,
    },
    Unchanged {
        snapshot_sha: String,
    },
}

enum RefreshOutcome {
    Updated {
        page: CatalogPageDto,
        snapshot_sha: String,
    },
    Unchanged {
        snapshot_sha: String,
    },
}

/// 操作面（安装 / 重试 / 更新检查）用的清单读取：
/// - `force`：跳过缓存前台联网刷新；
/// - 否则有可用缓存就直接返回（**不**做 TTL 后台刷新——安装解析不该被后台网络打断）；
/// - 无缓存先回退内置种子，仍没有才前台抓取。
pub async fn page(layout: &LauncherLayout, force: bool) -> LauncherResult<CatalogPageDto> {
    let page = page_unwrapped(layout, force).await?;
    Ok(decorate(layout, page))
}

async fn page_unwrapped(layout: &LauncherLayout, force: bool) -> LauncherResult<CatalogPageDto> {
    if !force {
        if let Some(entry) = read_cache_entry(layout) {
            return Ok(entry.cached.page);
        }
        if let Ok(seed) = bundled_catalog() {
            return Ok(seed);
        }
    }
    Ok(foreground_refresh(layout).await?.page)
}

/// 前台抓取并落盘：force 跳过 TTL、无缓存且种子不可用时走这里。
async fn foreground_refresh(layout: &LauncherLayout) -> LauncherResult<RefreshSnapshot> {
    let known_sha = read_cache_entry(layout).and_then(|entry| entry.snapshot_sha256);
    match fetch_remote_snapshot(known_sha.as_deref()).await? {
        RefreshOutcome::Updated { page, snapshot_sha } => {
            write_cache_with_snapshot(layout, &page, Some(snapshot_sha))?;
            Ok(RefreshSnapshot {
                page,
                origin: "remote",
            })
        }
        RefreshOutcome::Unchanged { snapshot_sha } => {
            let entry = read_cache_entry(layout).ok_or_else(|| fail("本地游戏清单缓存不存在"))?;
            write_cache_with_snapshot(layout, &entry.cached.page, Some(snapshot_sha))?;
            Ok(RefreshSnapshot {
                page: entry.cached.page,
                origin: "cache",
            })
        }
    }
}

fn catalog_view(page: CatalogPageDto, origin: &str, stale: bool) -> CatalogViewDto {
    CatalogViewDto {
        page,
        origin: origin.to_string(),
        stale,
    }
}

/// 玩家打开清单界面的入口：TTL + stale-while-revalidate + 内置种子兜底。
///
/// - 缓存新鲜：立即返回，同时后台静默校验一次远端指针（变了就换表，失败不打扰界面）；
/// - 缓存过期：立即返回旧数据，同时后台并发刷新，成功后静默替换缓存并发 `baka:catalog`；
/// - 无缓存但种子可用：立即返回内置种子并后台刷新；
/// - 无缓存且种子不可用，或 `force`：前台刷新（force 跳过 TTL，玩家明确要最新）。
///
/// `in_flight` 去重：同一时刻只允许一个后台刷新，避免反复打开界面并发打远端。
pub async fn load_for_ui(
    layout: &LauncherLayout,
    force: bool,
    emit: Option<EmitFn>,
    in_flight: Arc<AtomicBool>,
) -> LauncherResult<CatalogViewDto> {
    let view = load_for_ui_unwrapped(layout, force, emit, in_flight).await?;
    Ok(CatalogViewDto {
        page: decorate(layout, view.page),
        origin: view.origin,
        stale: view.stale,
    })
}

async fn load_for_ui_unwrapped(
    layout: &LauncherLayout,
    force: bool,
    emit: Option<EmitFn>,
    in_flight: Arc<AtomicBool>,
) -> LauncherResult<CatalogViewDto> {
    let cached = read_cache_entry(layout);
    let now_ms = super::unix_ms();
    let seed = bundled_catalog().ok();
    let plan = plan_for_with_seed(
        cached.as_ref().map(|entry| &entry.cached),
        force,
        now_ms,
        seed.is_some(),
    );
    match plan {
        LoadPlan::Fresh => {
            // 决策与缓存读取一致：Fresh 必有缓存；理论不可达，兜底走前台而不是 panic。
            let Some(entry) = cached else {
                let refreshed = foreground_refresh(layout).await?;
                return Ok(catalog_view(refreshed.page, refreshed.origin, false));
            };
            // TTL 内也不把缓存当永久真相：后台轻量校验一次远端指针；失败静默（新鲜数据照常可用）。
            spawn_background_refresh(layout.clone(), emit, in_flight, true);
            Ok(catalog_view(entry.cached.page, "cache", false))
        }
        LoadPlan::Stale => {
            let Some(entry) = cached else {
                let refreshed = foreground_refresh(layout).await?;
                return Ok(catalog_view(refreshed.page, refreshed.origin, false));
            };
            let stale = entry.cached.page.clone();
            spawn_background_refresh(layout.clone(), emit, in_flight, false);
            Ok(catalog_view(stale, "cache", true))
        }
        LoadPlan::Seed => {
            let Some(seed_page) = seed else {
                let refreshed = foreground_refresh(layout).await?;
                return Ok(catalog_view(refreshed.page, refreshed.origin, false));
            };
            spawn_background_refresh(layout.clone(), emit, in_flight, false);
            Ok(catalog_view(seed_page, "bundled", true))
        }
        LoadPlan::Foreground => {
            let refreshed = foreground_refresh(layout).await?;
            Ok(catalog_view(refreshed.page, refreshed.origin, false))
        }
    }
}

/// 清单/仓库接口共用的客户端（20 秒超时；rustls provider 进程内只安一次）。
pub(crate) fn client() -> LauncherResult<reqwest::Client> {
    // `reqwest` 的 rustls 后端不带默认 provider，进程内只安一次。
    #[allow(deprecated)] // rustls 0.23 的 provider 安装入口尚未有稳定替代。
    let _ = rustls::crypto::ring::default_provider().install_default();
    crate::engine::http::with_system_proxy(reqwest::Client::builder())
        .user_agent("baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)")
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| fail(format!("创建 HTTP 客户端失败：{e}")))
}

/// 快照读取专用客户端：连接 4 秒、总超时 10 秒，别让指针/快照请求拖住界面。
fn snapshot_client() -> LauncherResult<reqwest::Client> {
    #[allow(deprecated)] // rustls 0.23 的 provider 安装入口尚未有稳定替代。
    let _ = rustls::crypto::ring::default_provider().install_default();
    crate::engine::http::with_system_proxy(reqwest::Client::builder())
        .user_agent("baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)")
        .connect_timeout(std::time::Duration::from_secs(4))
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(|e| fail(format!("创建 HTTP 客户端失败：{e}")))
}

fn known_snapshot_sha(known_sha: Option<&str>) -> Option<String> {
    known_sha
        .map(|sha| sha.trim().to_ascii_lowercase())
        .filter(|sha| sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()))
}

async fn fetch_snapshot_from_source(
    client: &reqwest::Client,
    source_url: &str,
    known_sha: Option<&str>,
) -> Result<SnapshotSourceOutcome, String> {
    let bytes = read_bounded_bytes(client, source_url, MAX_CATALOG_BYTES, Some(FETCH_TIMEOUT))
        .await
        .map_err(|err| err.to_string())?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|err| format!("JSON 无效：{err}"))?;
    let is_pointer = value.get("path").is_some() || value.get("sha256").is_some();
    if !is_pointer {
        let page = parse_snapshot_bytes(&bytes)
            .map_err(|err| format!("{}（{:?}）", err.message, err.detail))?;
        let snapshot_sha = crate::engine::trust::sha256_bytes(&bytes);
        if known_snapshot_sha(known_sha).as_deref() == Some(snapshot_sha.as_str()) {
            return Ok(SnapshotSourceOutcome::Unchanged { snapshot_sha });
        }
        return Ok(SnapshotSourceOutcome::Updated { page, snapshot_sha });
    }

    let pointer = parse_pointer(&bytes)?;
    let pointer_sha = pointer.sha256.trim().to_ascii_lowercase();
    if known_snapshot_sha(known_sha).as_deref() == Some(pointer_sha.as_str()) {
        return Ok(SnapshotSourceOutcome::Unchanged {
            snapshot_sha: pointer_sha,
        });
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
    if !actual.eq_ignore_ascii_case(&pointer_sha) {
        return Err(format!(
            "快照 sha256 不符：期望 {} 实际 {actual}",
            pointer.sha256
        ));
    }
    let page = parse_snapshot_bytes(&snapshot)
        .map_err(|err| format!("{}（{:?}）", err.message, err.detail))?;
    if let Some(expected) = pointer.content_hash.as_deref() {
        let actual = content_hash(&page);
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!(
                "快照 contentHash 与指针不符：期望 {} 实际 {actual}",
                expected.trim()
            ));
        }
    }
    if let Some(expected) = pointer.revision {
        if expected != page.revision {
            return Err(format!(
                "快照 revision 与指针不符：指针 {expected} 快照 {}",
                page.revision
            ));
        }
    }
    Ok(SnapshotSourceOutcome::Updated {
        page,
        snapshot_sha: pointer_sha,
    })
}

async fn fetch_remote_snapshot(known_sha: Option<&str>) -> LauncherResult<RefreshOutcome> {
    let client = snapshot_client()?;
    let mut failures = Vec::new();
    for source in REMOTE_SOURCES {
        match fetch_snapshot_from_source(&client, source, known_sha).await {
            Ok(SnapshotSourceOutcome::Updated { page, snapshot_sha }) => {
                return Ok(RefreshOutcome::Updated { page, snapshot_sha })
            }
            Ok(SnapshotSourceOutcome::Unchanged { snapshot_sha }) => {
                return Ok(RefreshOutcome::Unchanged { snapshot_sha })
            }
            Err(message) => failures.push(format!("{source}: {message}")),
        }
    }
    Err(
        LauncherErrorDto::new(ErrorCode::SourceNetwork, "无法更新游戏清单")
            .detail(failures.join("；")),
    )
}

/// 实际联网抓取并合并清单（不读缓存、不写缓存）；供快照生成器与 ignored 实网测试使用。
pub async fn scrape_upstream() -> LauncherResult<CatalogPageDto> {
    let client = client()?;

    // 画蛇添足排最前：它是东方这边玩家最常指名要的那个版本，且 wiki 里没有。
    // 三支 HEAD 与三页 wiki 并行取：钉 commit 不该把「取清单」从 3 秒拖成 5 秒。
    let heads = tokio::spawn(snake_heads(client.clone()));
    let mut entries: Vec<CatalogEntryDto> = Vec::new();
    let mut warnings = Vec::new();
    let mut wiki_ok = 0usize;

    for series in SERIES {
        let url = format!("{SOURCE}/{series}/");
        match fetch_series(&client, &url, series).await {
            Ok(mut page) => {
                wiki_ok += page.entries.len();
                warnings.append(&mut page.warnings);
                entries.append(&mut page.entries);
            }
            // 单个世界观分页挂了不该拖垮整张清单：另外两页还是能看。
            Err(message) => warnings.push(format!("{series} 页：{message}")),
        }
    }
    if wiki_ok == 0 {
        return Err(fail(format!(
            "三个世界观分页都没取到：{}",
            warnings.join("；")
        )));
    }

    // era 宇宙群组与英文 wiki 都是**软失败**：中文 wiki 拿到就够用，别的源挂了不该整页报错。
    match fetch_gitgud(&client).await {
        Ok(mut more) => entries.append(&mut more),
        Err(message) => warnings.push(message),
    }
    match fetch_en_wiki(&client).await {
        Ok(mut more) => entries.append(&mut more),
        Err(message) => warnings.push(message),
    }
    entries.append(&mut github_entries());
    entries.append(&mut erauma_entries());
    entries.append(&mut curated_entries());

    // 同一个游戏可能同时出现在 wiki 与群组里（名字不同、id 不同，允许）；
    // 真正重复的是同一 id：先到的（画蛇添足、wiki）赢。
    let mut unique: Vec<CatalogEntryDto> = Vec::with_capacity(entries.len());
    let mut seen = std::collections::HashSet::new();
    for entry in entries {
        if seen.insert(entry.id.clone()) {
            unique.push(entry);
        }
    }
    let heads = heads.await.unwrap_or_default();
    if heads.full_lock.is_none() {
        warnings.push("画蛇添足全量素材锁读取失败，已退回 resources-clean 分支".to_string());
    }
    let snake = snake_entries(&heads);
    assign_game_ids(&mut unique);
    unique.splice(0..0, snake);
    apply_lang(&mut unique);

    Ok(CatalogPageDto {
        source: SOURCE.to_string(),
        series: "zh".to_string(),
        fetched_at: crate::engine::iso_now(),
        etag: None,
        entries: unique,
        warnings,
        revision: CATALOG_REVISION,
        recommendations: bundled_recommendations()?,
    })
}

/// 后台刷新并发闸复位：任务结束（含 panic）后放行下一次。
struct RefreshGuard {
    in_flight: Arc<AtomicBool>,
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        self.in_flight.store(false, Ordering::Release);
    }
}

/// 过期缓存/内置种子的后台静默刷新：同一时刻只放一个；成功/失败都经 [`settle_background_snapshot`] 落地。
/// `quiet` 用于 TTL 内新鲜缓存的指针校验：失败与「远端未变」不打扰界面，只有真的换了表才通知。
fn spawn_background_refresh(
    layout: LauncherLayout,
    emit: Option<EmitFn>,
    in_flight: Arc<AtomicBool>,
    quiet: bool,
) {
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tokio::spawn(async move {
        let _guard = RefreshGuard { in_flight };
        let known_sha = read_cache_entry(&layout).and_then(|entry| entry.snapshot_sha256);
        let result = fetch_remote_snapshot(known_sha.as_deref()).await;
        settle_background_snapshot(&layout, &result, emit.as_ref(), quiet);
    });
}

/// 新后台刷新结果落地：内容变了替换缓存并报 changed=true；指针未变只刷新 cachedAt。
/// `quiet`：远端未变或抓取失败时不发事件，避免 TTL 内校验在离线下反复提示失败、或把前端带成循环刷新。
fn settle_background_snapshot(
    layout: &LauncherLayout,
    result: &LauncherResult<RefreshOutcome>,
    emit: Option<&EmitFn>,
    quiet: bool,
) {
    let outcome: LauncherResult<(String, usize, bool)> = match result {
        Ok(RefreshOutcome::Updated { page, snapshot_sha }) => {
            write_cache_with_snapshot(layout, page, Some(snapshot_sha.clone()))
                .map(|_| (page.fetched_at.clone(), page.entries.len(), true))
        }
        Ok(RefreshOutcome::Unchanged { snapshot_sha }) => match read_cache_entry(layout) {
            Some(entry) => {
                write_cache_with_snapshot(layout, &entry.cached.page, Some(snapshot_sha.clone()))
                    .map(|_| {
                        (
                            entry.cached.page.fetched_at.clone(),
                            entry.cached.page.entries.len(),
                            false,
                        )
                    })
            }
            None => Err(fail("本地游戏清单缓存不存在")),
        },
        Err(err) => Err(err.clone()),
    };
    let quiet_silence = quiet
        && match &outcome {
            Ok((_, _, changed)) => !*changed,
            Err(_) => true,
        };
    if quiet_silence {
        return;
    }
    let Some(emit) = emit else {
        return;
    };
    match outcome {
        Ok((fetched_at, count, changed)) => emit(
            super::EVENT_CATALOG,
            json!({
                "ok": true,
                "stale": false,
                "origin": if changed { "remote" } else { "cache" },
                "changed": changed,
                "fetchedAt": fetched_at,
                "entryCount": count,
            }),
        ),
        Err(err) => emit(
            super::EVENT_CATALOG,
            json!({
                "stale": true,
                "ok": false,
                "errorCode": err.code,
                "error": err.message,
                "detail": err.detail,
            }),
        ),
    }
}

/// 后台刷新结果落地：成功才替换缓存并发 `baka:catalog`；失败保留旧缓存，只发 stale 事件。
///
/// 抓取失败时不调用 `write_cache`，旧文件原样保留，界面继续显示旧列表；
/// 原始错误码/消息/详情进事件 payload，供前端折叠的技术详情展示。
#[cfg(test)]
fn settle_background(
    layout: &LauncherLayout,
    result: &LauncherResult<CatalogPageDto>,
    emit: Option<&EmitFn>,
) {
    // 抓取失败走 Err 分支、不写盘；写盘失败也落到错误分支，旧缓存不被清空。
    let outcome: LauncherResult<(String, usize)> = match result {
        Ok(page) => {
            write_cache(layout, page).map(|_| (page.fetched_at.clone(), page.entries.len()))
        }
        Err(err) => Err(err.clone()),
    };
    let Some(emit) = emit else {
        return;
    };
    match outcome {
        Ok((fetched_at, count)) => emit(
            super::EVENT_CATALOG,
            json!({
                "fetchedAt": fetched_at,
                "stale": false,
                "entryCount": count,
            }),
        ),
        Err(err) => emit(
            super::EVENT_CATALOG,
            json!({
                "stale": true,
                "ok": false,
                "errorCode": err.code,
                "error": err.message,
                "detail": err.detail,
            }),
        ),
    }
}

/// 取一个世界观分页并解析。响应体积设上限：出错的页面可能是几百 MB 的迷宫页。
async fn fetch_series(
    client: &reqwest::Client,
    url: &str,
    series: &str,
) -> Result<CatalogPageDto, String> {
    let bytes = read_bounded_bytes(client, url, MAX_HTML_BYTES as usize, None)
        .await
        .map_err(|err| match err {
            BoundedReadError::Limit { .. } => "页面超过 4 MB，拒绝解析".to_string(),
            BoundedReadError::Status(status) => format!("HTTP {status}"),
            BoundedReadError::Read(err) => format!("读取响应失败：{err}"),
            BoundedReadError::Connect(err) => format!("抓取失败：{err}"),
        })?;
    let body = String::from_utf8(bytes).map_err(|err| format!("读取响应失败：{err}"))?;
    parse_series(&body, series)
}

/// `groups/:id/projects?include_subgroups=true`：主组一次拿全 75 个仓。
async fn fetch_gitgud(client: &reqwest::Client) -> Result<Vec<CatalogEntryDto>, String> {
    // 同一个项目可能被几个组共享（eraAS 就同时挂在两个组里），按 id 去重，
    // 先到的（主组）赢。
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<CatalogEntryDto> = Vec::new();
    let mut push = |entry: CatalogEntryDto| {
        if seen.insert(entry.id.clone()) {
            out.push(entry);
        }
    };
    for entry in parse_gitgud(&gitgud_group_body(client, GITGUD_GROUP).await?)? {
        push(entry);
    }
    for group in GITGUD_EXTRA_GROUPS {
        // 追加组各自软失败：一组挂了不影响主组和别的组。
        let Ok(body) = gitgud_group_body(client, *group).await else {
            continue;
        };
        let Ok(projects) = gitgud_projects(&body) else {
            continue;
        };
        for project in projects.iter().filter(|item| is_extra_game(item)) {
            if !project_is_runnable(client, project).await {
                continue;
            }
            if let Some(entry) = project.into_entry("era 社区") {
                push(entry);
            }
        }
    }
    Ok(out)
}

async fn gitgud_group_body(client: &reqwest::Client, group: u32) -> Result<String, String> {
    let url = format!(
        "{GITGUD_ROOT}/api/v4/groups/{group}/projects?include_subgroups=true&per_page=100&order_by=last_activity_at"
    );
    let bytes = read_bounded_bytes(client, &url, MAX_HTML_BYTES as usize, None)
        .await
        .map_err(|err| match err {
            BoundedReadError::Limit { .. } => "era 宇宙索引超过 4 MB，拒绝解析".to_string(),
            BoundedReadError::Status(status) => format!("取 era 宇宙索引失败：HTTP {status}"),
            BoundedReadError::Read(err) => format!("读取 era 宇宙索引失败：{err}"),
            BoundedReadError::Connect(err) => format!("取 era 宇宙索引失败：{err}"),
        })?;
    String::from_utf8(bytes).map_err(|err| format!("读取 era 宇宙索引失败：{err}"))
}

/// codeload 的路径段只认 ASCII：分支名里有中文（`eraBEMANI` 的 `本体`）时直接拼进 URL
/// 会被 reqwest 拒掉。逐字节百分号编码，非 ASCII 才动，其它原样保留。
fn encode_ref(branch: &str) -> String {
    let mut out = String::with_capacity(branch.len() + 8);
    for byte in branch.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

fn github_entries() -> Vec<CatalogEntryDto> {
    GITHUB_GAMES
        .iter()
        .filter_map(|game| {
            let (owner, leaf) = game.repo.split_once('/')?;
            Some(CatalogEntryDto {
                id: game
                    .id
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("gh-{}", slug(leaf))),
                name: game.name.to_string(),
                version: Some(game.branch.to_string()),
                author: Some(owner.to_string()),
                description: String::new(),
                file_name: Some(format!("{leaf}-{}.zip", game.branch)),
                size: None,
                updated_at: None,
                download_url: Some(format!(
                    "https://codeload.github.com/{}/zip/refs/heads/{}",
                    game.repo,
                    encode_ref(game.branch)
                )),
                sha1: None,
                commit_url: Some(format!("https://github.com/{}", game.repo)),
                parts: Vec::new(),
                sources: Vec::new(),
                game_id: None,
                lang: None,
                dev: None,
                flags: Vec::new(),
                dead_reason: None,
            })
        })
        .collect()
}

/// 取英文 wiki 主页面并解析自动构建表。软失败：wiki 挂了不影响中文目录。
async fn fetch_en_wiki(client: &reqwest::Client) -> Result<Vec<CatalogEntryDto>, String> {
    let bytes = read_bounded_bytes(client, EN_WIKI_PAGE, MAX_HTML_BYTES as usize, None)
        .await
        .map_err(|err| match err {
            BoundedReadError::Limit { .. } => "英文 wiki 页面超过 4 MB，拒绝解析".to_string(),
            BoundedReadError::Status(status) => format!("取英文 wiki 清单失败：HTTP {status}"),
            BoundedReadError::Read(err) => format!("读取英文 wiki 清单失败：{err}"),
            BoundedReadError::Connect(err) => format!("抓取英文 wiki 清单失败：{err}"),
        })?;
    let body = String::from_utf8(bytes).map_err(|err| format!("读取英文 wiki 清单失败：{err}"))?;
    parse_en_wiki(&body)
}

/// 解析 `wiki.eragames.rip` 主页面上的自动构建表：每行 `a[href^="/zips/"]` + 日期 + 大小。
/// 只收 [`EN_WIKI_GAMES`] 里的游戏；重复 id（同名不同大小写）留更新时间较新的那条。
fn parse_en_wiki(html: &str) -> Result<Vec<CatalogEntryDto>, String> {
    let document = Html::parse_document(html);
    let link_sel = Selector::parse("a[href^=\"/zips/\"]").map_err(|e| e.to_string())?;
    let cell_sel = Selector::parse("td").map_err(|e| e.to_string())?;
    let mut by_id: HashMap<String, CatalogEntryDto> = HashMap::new();
    for link in document.select(&link_sel) {
        let Some(href) = link.attr("href") else {
            continue;
        };
        let Some(file) = href.strip_prefix("/zips/") else {
            continue;
        };
        if file.contains('/')
            || file.contains("..")
            || file.chars().any(|c| c.is_control() || c.is_whitespace())
            || !file.to_ascii_lowercase().ends_with(".zip")
        {
            continue;
        }
        let Some(mut entry) = en_wiki_entry(file) else {
            continue;
        };
        // 表格行：文件名 / `DD.MM.YYYY HH:MM` / `5416.67kB`；缺格只丢对应字段。
        if let Some(row) = link
            .ancestors()
            .filter_map(scraper::ElementRef::wrap)
            .find(|node| node.value().name() == "tr")
        {
            let cells: Vec<String> = row
                .select(&cell_sel)
                .map(|cell| cell.text().collect::<String>().trim().to_string())
                .collect();
            entry.updated_at = cells.get(1).and_then(|text| wiki_date(text));
            entry.size = cells.get(2).and_then(|text| wiki_size(text));
        }
        match by_id.get(&entry.id) {
            Some(existing) if existing.updated_at >= entry.updated_at => {}
            _ => {
                by_id.insert(entry.id.clone(), entry);
            }
        }
    }
    if by_id.is_empty() {
        return Err("英文 wiki 没有解析到可收录的构建".to_string());
    }
    let mut out: Vec<CatalogEntryDto> = by_id.into_values().collect();
    out.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(out)
}

/// 一个 zip 文件名 → 条目；不在 [`EN_WIKI_GAMES`] 的表里就返回 `None`。
fn en_wiki_entry(file: &str) -> Option<CatalogEntryDto> {
    let lower = file.to_ascii_lowercase();
    if !lower.ends_with(".zip") {
        return None;
    }
    // 先确认后缀再切：短文件名直接减 ".zip".len() 会在 debug 下下溢 panic。
    let stem = file.get(..file.len() - ".zip".len())?;
    if stem.is_empty() {
        return None;
    }
    let (base, version) = split_en_build(stem);
    let (_, name) = EN_WIKI_GAMES
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(base))?;
    Some(CatalogEntryDto {
        id: format!("en-{}", slug(stem)),
        name: name.to_string(),
        version: version.map(str::to_string),
        author: Some("Era Games Wiki".to_string()),
        description: "来自 Era Games Wiki 的自动构建。".to_string(),
        file_name: Some(file.to_string()),
        size: None,
        updated_at: None,
        download_url: Some(format!("{EN_WIKI_ZIPS}{file}")),
        sha1: None,
        commit_url: Some("https://wiki.eragames.rip/".to_string()),
        parts: Vec::new(),
        sources: Vec::new(),
        game_id: None,
        // 只有 `-eng-*` 构建能确定是英化版；`-master` 可能是日文原版，不标。
        lang: lower.contains("-eng-").then_some(LangTag::En),
        dev: None,
        flags: Vec::new(),
        dead_reason: None,
    })
}

fn split_en_build(stem: &str) -> (&str, Option<&str>) {
    for (suffix, label) in EN_WIKI_BUILDS {
        // wiki 上存在全大写的构建名（`...-MASTER.ZIP`）：后缀匹配不区分大小写。
        let Some(start) = stem.len().checked_sub(suffix.len()) else {
            continue;
        };
        if !stem.is_char_boundary(start) || !stem[start..].eq_ignore_ascii_case(suffix) {
            continue;
        }
        let base = &stem[..start];
        if !base.is_empty() {
            return (base, Some(label));
        }
    }
    (stem, None)
}

/// `18.06.2026 18:48` → `2026-06-18`；已是 ISO 日期就取前 10 位。别的形状当没给。
fn wiki_date(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.len() >= 10 && text.as_bytes()[4] == b'-' && text.as_bytes()[7] == b'-' {
        let day: String = text.chars().take(10).collect();
        return (day.chars().count() == 10 && day.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
            .then_some(day);
    }
    let head = text.split_whitespace().next()?;
    let mut parts = head.split('.');
    let day = parts.next()?;
    let month = parts.next()?;
    let year = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let numeric =
        |value: &str, len: usize| value.len() == len && value.bytes().all(|b| b.is_ascii_digit());
    if !numeric(day, 2) || !numeric(month, 2) || !numeric(year, 4) {
        return None;
    }
    Some(format!("{year}-{month}-{day}"))
}

/// `5416.67kB` / `88 MB` → 人话体积（10 MB 以下保留一位小数）。
fn wiki_size(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let (number, unit) = if let Some(number) = lower.strip_suffix("kb") {
        (number, "kb")
    } else if let Some(number) = lower.strip_suffix("mb") {
        (number, "mb")
    } else if let Some(number) = lower.strip_suffix("gb") {
        (number, "gb")
    } else {
        return None;
    };
    let value: f64 = number.trim().parse().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let mb = match unit {
        "kb" => value / 1024.0,
        "mb" => value,
        _ => value * 1024.0,
    };
    Some(if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else if mb >= 10.0 {
        format!("{:.0} MB", mb)
    } else {
        format!("{:.1} MB", mb)
    })
}

/// 内置在线条目：官方只在 MEGA 分发的 EraUma 3.304。
///
/// 游戏包（加密 7z，密码在 `games/erauma.json`）与资源包分属两个来源，由安装流水线
/// 按 `into` 分别落位；`gameId = erauma` 决定 `game/` 封套、存档根与 EraElectron 5.1.0。
/// 条目 id、大小与 SHA-1 于 2026-12-16 从官方 MEGA 文件夹实测固化。
pub(super) fn erauma_entries() -> Vec<CatalogEntryDto> {
    use crate::core::source::{SourceKind, SourceRef, SOURCE_SCHEMA_VERSION};
    let mega = |id: &str,
                url: &str,
                file_id: &str,
                sha1: &str,
                into: Option<&str>,
                label: &str,
                size: u64| SourceRef {
        schema_version: SOURCE_SCHEMA_VERSION,
        id: id.to_string(),
        kind: SourceKind::Mega,
        provider: "mega".to_string(),
        url: url.to_string(),
        passcode: None,
        file_id: Some(file_id.to_string()),
        sha1: Some(sha1.to_string()),
        into: into.map(str::to_string),
        label: Some(label.to_string()),
        size: Some(size),
    };
    vec![CatalogEntryDto {
        id: "erauma".to_string(),
        name: "EraUma".to_string(),
        version: Some("3.304".to_string()),
        author: Some("愛若駑馬".to_string()),
        description: "era 宇宙的文字冒险游戏，使用 EraElectron 引擎。".to_string(),
        file_name: None,
        size: Some("424 MB".to_string()),
        updated_at: Some("2026-11-29".to_string()),
        download_url: None,
        sha1: None,
        commit_url: Some("https://gitgud.io/umaera/erauma".to_string()),
        parts: Vec::new(),
        sources: vec![
            mega(
                "game",
                "https://mega.nz/folder/AVMxyCbY#BVWz4KsDWTlxzNCQVnsfJw",
                "xd03CSJD",
                "0ba01e0ae0c91dbfa9c6132d1d9b9b55772d0f3d",
                None,
                "游戏包",
                9_345_591,
            ),
            mega(
                "res",
                "https://mega.nz/file/QVM12IAT#rpJoVlf9lbyPUnozV6KJUzgI8e2XSLzvl6YnIhuXY1Y",
                "QVM12IAT",
                "206623aaf8a77a4d9f6b672d3721c83680c2037a",
                Some("res"),
                "资源包",
                434_544_284,
            ),
        ],
        game_id: Some("erauma".to_string()),
        lang: None,
        dev: None,
        flags: Vec::new(),
        dead_reason: None,
    }]
}

/// 额外内置收录：截图 / 社群渠道确认、但上游自动抓取覆盖不到的版本。
///
/// Emuera 通用条目显式标 `emuera`；只有 eraTW 系列才使用 `eratw` 与口上资源入口。
pub(super) fn curated_entries() -> Vec<CatalogEntryDto> {
    use crate::core::source::{SourceKind, SourceRef, SOURCE_SCHEMA_VERSION};
    let direct = |id: &str,
                  kind: SourceKind,
                  provider: &str,
                  url: &str,
                  passcode: Option<&str>,
                  file_id: Option<&str>,
                  sha1: Option<&str>,
                  into: Option<&str>,
                  label: &str,
                  size: Option<u64>| SourceRef {
        schema_version: SOURCE_SCHEMA_VERSION,
        id: id.to_string(),
        kind,
        provider: provider.to_string(),
        url: url.to_string(),
        passcode: passcode.map(str::to_string),
        file_id: file_id.map(str::to_string),
        sha1: sha1.map(str::to_string),
        into: into.map(str::to_string),
        label: Some(label.to_string()),
        size,
    };
    let mega_url = "https://mega.nz/folder/SEszAQ7D#TCg6tyTbrzU7N6Ah90KR4Q";
    let base = |id: &str, name: &str| CatalogEntryDto {
        id: id.to_string(),
        name: name.to_string(),
        version: None,
        author: None,
        description: String::new(),
        file_name: None,
        size: None,
        updated_at: None,
        download_url: None,
        sha1: None,
        commit_url: None,
        parts: Vec::new(),
        sources: Vec::new(),
        game_id: Some("emuera".to_string()),
        lang: None,
        dev: None,
        flags: Vec::new(),
        dead_reason: None,
    };

    let mut azurlane = base("eraazurlane", "EraAzurLane");
    azurlane.version = Some("0.8.5".to_string());
    azurlane.author = Some("Werenor".to_string());
    azurlane.description = "碧蓝航线同人 era 游戏，使用 EraElectron 引擎。".to_string();
    azurlane.updated_at = Some("2026-12-18".to_string());
    azurlane.download_url =
        Some("https://gitgud.io/ereal/game/-/archive/release/game-release.zip".to_string());
    azurlane.file_name = Some("game-release.zip".to_string());
    azurlane.commit_url = Some("https://gitgud.io/ereal/game".to_string());
    azurlane.game_id = Some("eraazurlane".to_string());

    let mut mistera = base("mistera", "MistERA");
    mistera.version = Some("261213v2".to_string());
    mistera.author = Some("OSyukari".to_string());
    mistera.description = "Unity 制作的文字模拟经营游戏，仿 era 玩法（测试版）。".to_string();
    mistera.size = Some("247 MB".to_string());
    mistera.updated_at = Some("2026-12-13".to_string());
    mistera.download_url = Some(
        "https://github.com/OSyukari/MistERA/releases/download/261213v2/MistEra-261213v2.7z"
            .to_string(),
    );
    mistera.file_name = Some("MistEra-261213v2.7z".to_string());
    mistera.commit_url = Some("https://github.com/OSyukari/MistERA".to_string());
    mistera.game_id = Some("mistera".to_string());

    let mut kancolle = base("erakancolle-sj-v090", "EraKanColle+SJ");
    kancolle.version = Some("v0.90 社群改版".to_string());
    kancolle.author = Some("Cotrail_".to_string());
    kancolle.description =
        "eraKanColle+SJ 1.034 社群改版 v0.90：331 舰娘、943 件装备。".to_string();
    kancolle.size = Some("38 MB".to_string());
    kancolle.updated_at = Some("2026-11-27".to_string());
    kancolle.download_url = Some(
        "https://gitgud.io/api/v4/projects/53506/uploads/68dfb6bc509bd52d7ba34ef1f0a67083/eraKanColle_v0.90.zip"
            .to_string(),
    );
    kancolle.sha1 = Some("7fbaf2b7adb5b9871b182677a96ea2469b1f1e7".to_string());
    kancolle.file_name = Some("eraKanColle_v0.90.zip".to_string());
    kancolle.commit_url = Some("https://gitgud.io/C0trail/erakancolle".to_string());

    let mut erablue = base("erablue-resort-zh", "era碧蓝度假村（erablue_resort）");
    erablue.version = Some("v0.111 汉化测试1.611版".to_string());
    erablue.description =
        "erablue_resort 中文版：游戏本体 + 截至 11 月 18 日的图像包，解压密码 era。".to_string();
    erablue.size = Some("2.43 GB".to_string());
    erablue.commit_url = Some(mega_url.to_string());
    erablue.sources = vec![
        direct(
            "game-mega",
            SourceKind::Mega,
            "mega",
            mega_url,
            None,
            Some("7McW2TYY"),
            Some("5fe29e2608016ea652fce24292f9c5c6e5bfa2db"),
            None,
            "游戏本体",
            Some(70_197_089),
        ),
        direct(
            "game-baidu",
            SourceKind::Netdisk,
            "baidu",
            "https://pan.baidu.com/s/1VYH8x9bOUL5JIB_01EZocA",
            Some("s6ui"),
            None,
            None,
            None,
            "百度网盘",
            None,
        ),
        direct(
            "resources-mega",
            SourceKind::Mega,
            "mega",
            mega_url,
            None,
            Some("qNsySLLQ"),
            None,
            Some("resources"),
            "图像包",
            Some(2_540_357_498),
        ),
    ];
    erablue.game_id = Some("emuera".to_string());
    erablue.lang = Some(LangTag::ZhSome);

    let mut maou = base("gg-era-maou-redux", "魔王 Redux");
    maou.version = Some("v1.5.0".to_string());
    maou.author = Some("Lizabove".to_string());
    maou.description =
        "基于 EraElectron 的成人文字经营与调教游戏，含九层迷宫、魔城经营与多周目继承。".to_string();
    maou.size = Some("333 MB".to_string());
    maou.updated_at = Some("2026-12-16".to_string());
    maou.download_url = Some(
        "https://github.com/Lizabove/era-maou-rebuild-public-release/releases/download/v1.5.0/maou-redux-1.5.0-win-x64.zip"
            .to_string(),
    );
    maou.file_name = Some("maou-redux-1.5.0-win-x64.zip".to_string());
    maou.commit_url = Some("https://gitgud.io/era-games-zh/original/era-maou-redux".to_string());
    maou.game_id = Some("eramaoured".to_string());
    maou.lang = Some(LangTag::ZhFull);

    vec![azurlane, mistera, kancolle, erablue, maou]
}

/// 由 `tools/lang-probe.py` 生成：条目 id → ERB 里 PRINT/MES 字符串的行计数。
///
/// 采样只读远程 zip 的目录区与十来份 ERB（CDN 支持 Range），不下整包；表跟着版本
/// 走，运行时零网络。没探到的条目就不出标签 —— 一个猜出来的「已汉化」比不标更坏：
/// 玩家会为一个打不开的汉化版排半天队。
const LANG_TABLE: &str = include_str!("../../fixtures/catalog/lang.json");

#[derive(Debug, Clone, Copy, Default, Deserialize)]
struct ScriptCounts {
    zh: u32,
    ja: u32,
    en: u32,
    ko: u32,
}

#[derive(Deserialize)]
struct LangTable {
    entries: HashMap<String, ScriptCounts>,
}

fn lang_table() -> LangTable {
    serde_json::from_str(LANG_TABLE).unwrap_or(LangTable {
        entries: HashMap::new(),
    })
}

/// 行计数 → 标签。阈值写在这里，只有这一处。
///
/// 日文里必然混着假名，中文里基本没有 —— 所以「有假名」几乎等价于「这句没汉化」。
/// 韩文、英文先按整包占比判：era-games 那批是英化版，原文残留再多也不该标成日语。
fn classify_lang(counts: &ScriptCounts) -> Option<LangTag> {
    let total = counts.zh + counts.ja + counts.en + counts.ko;
    // 样品太少时一句话就能翻盘，宁可不标。
    if total < 30 {
        return None;
    }
    let share = |n: u32| n as f32 / total as f32;
    if share(counts.ko) >= 0.5 {
        return Some(LangTag::Ko);
    }
    if share(counts.en) >= 0.5 {
        return Some(LangTag::En);
    }
    if counts.ja == 0 {
        return (counts.zh > 0).then_some(LangTag::ZhFull);
    }
    let done = counts.zh as f32 / (counts.zh + counts.ja) as f32;
    Some(if done >= 0.85 {
        LangTag::ZhFull
    } else if done >= 0.55 {
        LangTag::ZhMost
    } else if done >= 0.20 {
        LangTag::ZhSome
    } else {
        LangTag::Ja
    })
}

/// 未显式声明 gameId 的条目：eraTW 系列继续走 `eratw`（只有它挂口上资源），
/// 其余通用 Emuera 游戏归到 `emuera`，避免被误认成 eraTW 后显示不匹配的口上入口。
fn assign_game_ids(entries: &mut [CatalogEntryDto]) {
    for entry in entries {
        if entry.game_id.is_some() {
            continue;
        }
        entry.game_id = Some(
            if is_eratw_entry(entry) {
                "eratw"
            } else {
                "emuera"
            }
            .to_string(),
        );
    }
}

fn apply_lang(entries: &mut [CatalogEntryDto]) {
    let table = lang_table();
    for entry in entries {
        // 探测表没有结论时保留条目自带的静态提示（如 wiki `-eng-*` 构建 = 英文），
        // 不要把已知事实擦回 None。
        if let Some(tag) = table
            .entries
            .get(&entry.id)
            .copied()
            .and_then(|c| classify_lang(&c))
        {
            entry.lang = Some(tag);
        }
    }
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
        assert_eq!(
            game.sha1.as_deref(),
            Some("c575bdbb2a9b9997f03e08f6e9b3072b52840bd5")
        );
        assert_eq!(
            game.download_url.as_deref(),
            Some("https://cdn.erag.eu.org/eraTheWorld.zip")
        );
        assert!(game
            .commit_url
            .as_deref()
            .unwrap_or("")
            .contains("37cb45cf"));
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
        assert!(entries.iter().any(|e| e
            .download_url
            .as_deref()
            .unwrap_or("")
            .ends_with("/erafl-main.zip")));
    }

    // 风险：蛇版两个变体的部件顺序/落点错了，素材会解到游戏根、把代码树搅乱；
    // 或者少掉代码包，装出来的是「有图没程序」的半成品。
    #[test]
    fn snake_variants_carry_code_and_assets_into_distinct_slots() {
        let entries = snake_entries(&SnakeHeads::default());
        assert_eq!(entries.len(), 2, "只留全量素材与轻量立绘两种");
        for entry in &entries {
            assert_eq!(
                entry.name, "eraTW 画蛇添足",
                "两个变体靠 name 分组，必须同名"
            );
            assert_eq!(entry.parts.len(), 2, "每个变体都必须自带代码库与素材库");
            assert_eq!(entry.parts[0].url, SNAKE_CODE, "代码包必须排第一");
            assert!(entry.parts[0].into.is_none(), "代码包落在游戏根");
            assert!(
                entry.parts[1].into.is_some(),
                "素材包落子目录，不能糊在根上"
            );
            assert!(entry.download_url.is_none(), "多部件条目不再用单包地址");
        }
        let full = entries.iter().find(|e| e.id == "eratw-snake-full").unwrap();
        assert_eq!(full.parts[1].into.as_deref(), Some("resources"));
        let lite = entries.iter().find(|e| e.id == "eratw-snake-lite").unwrap();
        assert_eq!(
            lite.parts[1].into.as_deref(),
            Some("resources/BGI"),
            "BGI 库的顶层就是 resources/BGI 的内容"
        );
    }

    // 风险：钉 commit 写成了「把 sha 塞进分支名的位置」，或 HEAD 取不到时地址退化成空/坏 URL，
    // 结果是蛇版这一条永远装不上；反过来，没钉到还硬报一个假的更新时间，玩家会以为有新内容。
    #[test]
    fn snake_entries_pin_commits_and_fall_back_to_branch_urls() {
        let sha = "a".repeat(40);
        let heads = SnakeHeads {
            code: Some(SnakeHead {
                sha: sha.clone(),
                day: "2026-12-01".to_string(),
            }),
            full: None,
            lite: None,
            dev: None,
            full_lock: None,
        };
        let entries = snake_entries(&heads);
        let full = entries.iter().find(|e| e.id == "eratw-snake-full").unwrap();
        assert_eq!(
            full.parts[1].url, SNAKE_ASSETS_FULL,
            "素材包没 HEAD 时回落分支归档"
        );
        assert_eq!(
            full.updated_at.as_deref(),
            Some("2026-12-01"),
            "更新日期取 commit 日期"
        );
        for entry in &entries {
            assert!(
                entry.parts[0].url.contains(&sha)
                    && entry.parts[0]
                        .url
                        .ends_with(&format!("eratw-sub-modding-{sha}.zip")),
                "代码包地址必须钉到 commit"
            );
            assert!(!entry.description.is_empty(), "安装页要显示简介，不能留空");
        }
        assert!(
            snake_entries(&SnakeHeads::default())[0]
                .updated_at
                .is_none(),
            "一支 HEAD 都没取到时不编造更新时间"
        );
        assert!(
            head_from("abc", "2026-12-01T00:00:00Z").is_none(),
            "短 sha 不能拼地址"
        );
        // 走 atom 而不是 REST：api.github.com 的匿名限额会把 lite 那一支的 pin 静默丢掉。
        let feed = r#"<feed><entry><id>tag:github.com,2008:Grit::Commit/9f1c2d3e4a5b6c7d8e9f0a1b2c3d4e5f60718293</id><updated>2026-11-17T07:12:00Z</updated></entry><entry><id>tag:github.com,2008:Grit::Commit/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa</id><updated>2026-11-10T00:00:00Z</updated></entry></feed>"#;
        let head = atom_head(feed).expect("第一条 entry 要能解出来");
        assert_eq!(head.sha, "9f1c2d3e4a5b6c7d8e9f0a1b2c3d4e5f60718293");
        assert_eq!(head.day, "2026-11-17");
    }

    fn test_entry(id: &str) -> CatalogEntryDto {
        CatalogEntryDto {
            id: id.to_string(),
            name: id.to_string(),
            version: None,
            author: None,
            description: String::new(),
            file_name: None,
            size: None,
            updated_at: None,
            download_url: Some("https://example.com/x.zip".to_string()),
            sha1: None,
            commit_url: None,
            parts: Vec::new(),
            sources: Vec::new(),
            game_id: None,
            lang: None,
            dev: None,
            flags: Vec::new(),
            dead_reason: None,
        }
    }

    // 风险：追加组里混着字体/口上/安装器仓，全部收下会让玩家点进去必然拿到
    // "安装包里没有游戏程序"。
    #[test]
    fn extra_groups_drop_non_game_projects() {
        let body = r#"[
          {"id":1,"name":"eramegaten_p","path_with_namespace":"eraKR/eramegaten_p","default_branch":"master","web_url":"w","last_activity_at":"2026-11-30T10:00:00.000Z"},
          {"id":2,"name":"InstallNAS","path_with_namespace":"eracorrection/meta/InstallNAS","default_branch":"master","web_url":"w","last_activity_at":"2026-11-29T10:00:00.000Z"},
          {"id":3,"name":"gitlab-profile","path_with_namespace":"eracorrection/gitlab-profile","default_branch":"main","web_url":"w","last_activity_at":"2026-11-28T10:00:00.000Z"},
          {"id":4,"name":"eraAS","path_with_namespace":"era-games/eraAS","default_branch":"game/eng-development","web_url":"w","last_activity_at":"2026-11-27T10:00:00.000Z"}
        ]"#;
        let projects = gitgud_projects(body).unwrap();
        let kept: Vec<&str> = projects
            .iter()
            .filter(|project| is_extra_game(project))
            .map(|project| project.name.as_str())
            .collect();
        assert_eq!(kept, vec!["eramegaten_p", "eraAS"]);
        let as_entry = projects[3].into_entry("era 社区").unwrap();
        assert_eq!(
            as_entry.download_url.as_deref(),
            Some("https://gitgud.io/era-games/eraAS/-/archive/game/eng-development/eraAS-game/eng-development.zip"),
            "带斜杠的分支名必须原样进归档路径"
        );
    }

    // 风险：分支名带中文（`eraBEMANI` 的 `本体`）时把原字符直接拼进 codeload URL ——
    // reqwest 拒发非法 URL，条目永远停在「下载失败」，玩家看不出是地址编错了。
    #[test]
    fn cjk_branch_is_percent_encoded_in_codeload_url() {
        let entry = github_entries()
            .into_iter()
            .find(|e| e.name == "eraBEMANI")
            .expect("eraBEMANI 必须在清单里");
        // 版本标签是给人读的：编码只许出现在地址里。
        assert_eq!(entry.version.as_deref(), Some("本体"));
        let url = entry.download_url.as_deref().unwrap_or_default();
        assert!(url.ends_with("/%E6%9C%AC%E4%BD%93"), "{url}");
        assert!(!url.contains("本体"), "地址里不许出现原始多字节字符：{url}");
    }

    // 风险：GitHub 整合仓的 codeload 地址拼错，条目点下去 404；或两个同末段名的仓
    // 撞了 id，后一条被 `validate_snapshot_page` 的重复 id 检查整页打回。
    #[test]
    fn github_entries_use_codeload_archives() {
        let entries = github_entries();
        assert_eq!(entries.len(), GITHUB_GAMES.len());
        let ark = entries
            .iter()
            .find(|e| e.name.contains("明日方舟"))
            .unwrap();
        assert_eq!(ark.id, "gh-erark");
        assert_eq!(
            ark.download_url.as_deref(),
            Some("https://codeload.github.com/syf097/ErArk/zip/refs/heads/main")
        );
        assert_eq!(ark.author.as_deref(), Some("syf097"));
        assert!(entries.iter().all(|e| e.parts.is_empty()));
        let unique: std::collections::HashSet<&str> =
            entries.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(unique.len(), entries.len(), "github 条目 id 必须唯一");
        let official = entries
            .iter()
            .find(|e| e.name == "eratohoK")
            .expect("官方 eratohoK 必须在表里");
        assert_eq!(official.id, "gh-wamekukyouzin-eratohok");
        assert!(official
            .download_url
            .as_deref()
            .unwrap()
            .ends_with("/zip/refs/heads/develop"));
        let jibun = entries
            .iter()
            .find(|e| e.name == "eratohoTW 自分用")
            .unwrap();
        assert!(jibun.download_url.as_deref().unwrap().is_ascii());
    }

    // 风险：英文 wiki 的表格结构变了（日期/大小列换了位置）或把不在白名单的包也放进来，
    // 清单里就会出现一大堆没有体积、或者同游戏重复的条目。
    #[test]
    fn en_wiki_parses_whitelisted_builds_and_cells() {
        let html = r#"<table>
          <tr class="head"><th>File</th><th>Date</th><th>Size</th></tr>
          <tr class="body">
            <td><a href="/zips/eratohoTW-eng-dev.zip">eratohoTW-eng-dev.zip</a></td>
            <td style="text-align:right">18.06.2026 18:48</td>
            <td style="text-align:right">82015.54kB</td>
          </tr>
          <tr class="body">
            <td><a href="/zips/eraMaou-master.zip">eraMaou-master.zip</a></td>
            <td>02.01.2026 19:12</td>
            <td>5416.67kB</td>
          </tr>
          <tr class="body">
            <td><a href="/zips/eratohoTW-eng-release.zip">eratohoTW-eng-release.zip</a></td>
            <td>18.06.2026 18:48</td>
            <td>75366.09kB</td>
          </tr>
          <tr class="body">
            <td><a href="/zips/eraMegaten-master.zip">eraMegaten-master.zip</a></td>
            <td>08.11.2025 15:50</td>
            <td>180000kB</td>
          </tr>
          <tr class="body">
            <td><a href="/zips/../evil.zip">evil.zip</a></td>
            <td>01.01.2026 00:00</td>
            <td>1kB</td>
          </tr>
        </table>"#;
        let entries = parse_en_wiki(html).unwrap();
        assert_eq!(entries.len(), 3, "白名单之外的构建必须跳过");
        let dev = entries
            .iter()
            .find(|e| e.id == "en-eratohotw-eng-dev")
            .unwrap();
        assert_eq!(dev.name, "eratohoTW");
        assert_eq!(dev.version.as_deref(), Some("English dev"));
        assert_eq!(dev.lang, Some(LangTag::En));
        assert_eq!(dev.updated_at.as_deref(), Some("2026-06-18"));
        assert_eq!(dev.size.as_deref(), Some("80 MB"));
        assert_eq!(
            dev.download_url.as_deref(),
            Some("https://wiki.eragames.rip/zips/eratohoTW-eng-dev.zip")
        );
        let base = entries
            .iter()
            .find(|e| e.id == "en-eramaou-master")
            .unwrap();
        assert_eq!(base.version.as_deref(), Some("master"));
        assert_eq!(base.size.as_deref(), Some("5.3 MB"));
        assert_eq!(base.lang, None, "master 构建可能是日文原版，不能瞎标英文");
        assert!(!entries.iter().any(|e| e.id.contains("evil")));
    }

    // 风险：同一个构建在 wiki 上大小写两份（eraOCG2 / eraocg2）时 id 相同，
    // 去重若随手拿来一条，可能留下已停更的旧包。
    #[test]
    fn en_wiki_duplicate_id_keeps_the_newer_row() {
        let html = r#"<table>
          <tr><td><a href="/zips/eraPaS-master.zip">a</a></td><td>05.05.2020 10:00</td><td>100kB</td></tr>
          <tr><td><a href="/zips/ERAPAS-master.ZIP">b</a></td><td>05.05.2024 10:00</td><td>200kB</td></tr>
        </table>"#;
        let entries = parse_en_wiki(html).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].updated_at.as_deref(), Some("2024-05-05"));
        assert_eq!(
            entries[0].download_url.as_deref(),
            Some("https://wiki.eragames.rip/zips/ERAPAS-master.ZIP")
        );
    }

    // 风险：非法/过短文件名先做 `len - 4` 切片会在 debug 下下溢 panic，把整页目录抓取带崩；
    // 大小写不同的 `-ENG-` 构建也会漏标英文。
    #[test]
    fn en_wiki_entry_rejects_short_names_without_panicking() {
        for bad in ["", "a", "ab", "abc", "zip", ".zip"] {
            assert!(en_wiki_entry(bad).is_none(), "{bad:?} 不该成条目");
        }
        let entry = en_wiki_entry("eratohoTW-ENG-dev.zip").expect("白名单内应成条目");
        assert_eq!(entry.lang, Some(LangTag::En));
    }

    // 风险：`apply_lang` 用探测表把条目自带的语言提示清成 None，英文构建又变成无标签。
    #[test]
    fn apply_lang_keeps_static_hint_when_probe_misses() {
        let mut entries = vec![CatalogEntryDto {
            id: "en-no-probe".into(),
            name: "英文构建".into(),
            version: None,
            author: None,
            description: String::new(),
            file_name: None,
            size: None,
            updated_at: None,
            download_url: Some("https://example.invalid/a.zip".into()),
            sha1: None,
            commit_url: None,
            parts: Vec::new(),
            sources: Vec::new(),
            game_id: None,
            lang: Some(LangTag::En),
            dev: None,
            flags: Vec::new(),
            dead_reason: None,
        }];
        apply_lang(&mut entries);
        assert_eq!(entries[0].lang, Some(LangTag::En));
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

    // 风险：全量素材不跟代码分支的 `resources.lock` 走，玩家装到作者没测过的素材组合；
    // 或已经拿到锁时还去碰资源分支 HEAD（分支一删清单就挂），或把 BGI 轻量素材也覆盖掉。
    #[test]
    fn snake_full_assets_follow_resources_lock() {
        let lock_sha = "d".repeat(40);
        let entries = snake_entries(&SnakeHeads {
            code: None,
            full: Some(SnakeHead {
                sha: "f".repeat(40),
                day: "2026-12-18".to_string(),
            }),
            lite: None,
            dev: None,
            full_lock: Some(ResourcesLockPin {
                project: "dominare/eratw-resources".to_string(),
                commit: lock_sha.clone(),
            }),
        });
        let full = entries.iter().find(|e| e.id == "eratw-snake-full").unwrap();
        assert_eq!(
            full.parts[1].url,
            format!(
                "https://gitgud.io/dominare/eratw-resources/-/archive/{lock_sha}/eratw-resources-{lock_sha}.zip"
            ),
            "有 resources.lock 时必须钉到锁里的 repo + commit，而不是分支 HEAD"
        );
        let lite = entries.iter().find(|e| e.id == "eratw-snake-lite").unwrap();
        assert_eq!(
            lite.parts[1].url, SNAKE_ASSETS_LITE,
            "轻量 BGI 素材不在 resources.lock 里，不能被全量锁覆盖"
        );
    }

    // 风险：把静态包当主地址会让高频更新的蛇版被钉死在旧快照；或兜底镜像漏配/sha1 写错，
    // GitGud 429 时没有同字节备用源，或下载校验必失败。
    #[test]
    fn snake_full_assets_use_static_package_as_fallback_mirror() {
        let (commit, sha1) = SNAKE_STATIC_FULL_ASSETS[0];
        let upstream = format!(
            "https://gitgud.io/dominare/eratw-resources/-/archive/{commit}/eratw-resources-{commit}.zip"
        );
        let static_url = format!("{SNAKE_STATIC_PACKAGES_BASE}eratw-resources-{commit}.zip");
        let entries = snake_entries(&SnakeHeads {
            code: None,
            full: None,
            lite: None,
            dev: None,
            full_lock: Some(ResourcesLockPin {
                project: SNAKE_FULL_PROJECT.to_string(),
                commit: commit.to_string(),
            }),
        });
        let full = entries.iter().find(|e| e.id == "eratw-snake-full").unwrap();
        let part = &full.parts[1];
        assert_eq!(part.url, upstream, "主地址必须仍是上游 GitGud 归档");
        assert_eq!(
            part.sha1.as_deref(),
            Some(sha1),
            "静态包与上游是同一份字节，sha1 两边都成立"
        );
        assert_eq!(
            part.mirrors,
            vec![static_url.clone()],
            "静态包只能放在 mirrors 当兜底"
        );
        assert_eq!(part.into.as_deref(), Some("resources"));

        // 别的项目即使撞上同一 commit 也不能套用 dominare 的静态包。
        let other_project = snake_entries(&SnakeHeads {
            full_lock: Some(ResourcesLockPin {
                project: "someone/other".to_string(),
                commit: commit.to_string(),
            }),
            ..SnakeHeads::default()
        });
        let other = other_project
            .iter()
            .find(|e| e.id == "eratw-snake-full")
            .unwrap();
        assert!(
            other.parts[1].url.contains("gitgud.io"),
            "{}",
            other.parts[1].url
        );
        assert!(other.parts[1].sha1.is_none());
        assert!(other.parts[1].mirrors.is_empty());

        // lock 读不到、但资源分支 HEAD 正好是已发布的 commit：GitGud 主地址 + 静态包兜底。
        let by_head = snake_entries(&SnakeHeads {
            full: Some(SnakeHead {
                sha: commit.to_string(),
                day: "2026-12-20".to_string(),
            }),
            ..SnakeHeads::default()
        });
        let by_head_full = by_head.iter().find(|e| e.id == "eratw-snake-full").unwrap();
        assert_eq!(by_head_full.parts[1].url, upstream);
        assert_eq!(by_head_full.parts[1].sha1.as_deref(), Some(sha1));
        assert_eq!(by_head_full.parts[1].mirrors, vec![static_url]);
        // 分支 HEAD 是未发布的 commit 时仍只走 GitGud，不能拿旧静态包冒充新素材。
        let unpublished = snake_entries(&SnakeHeads {
            full: Some(SnakeHead {
                sha: "b".repeat(40),
                day: "2026-12-21".to_string(),
            }),
            ..SnakeHeads::default()
        });
        let unpublished_full = unpublished
            .iter()
            .find(|e| e.id == "eratw-snake-full")
            .unwrap();
        assert!(unpublished_full.parts[1].url.contains("gitgud.io"));
        assert!(unpublished_full.parts[1].sha1.is_none());
        assert!(unpublished_full.parts[1].mirrors.is_empty());
    }

    // 风险：代码包只挂 GitGud 直链，受限网络下整条安装 0 B 失败；
    // 或 dev 换提交后旧静态镜像/sha1 残留，拿旧字节配新地址导致校验必失败。
    #[test]
    fn snake_code_uses_static_package_as_fallback_mirror() {
        let (commit, sha1) = SNAKE_STATIC_CODE[0];
        let static_url = format!("{SNAKE_STATIC_PACKAGES_BASE}eratw-sub-modding-{commit}.zip");
        let entries = snake_entries(&SnakeHeads {
            code: Some(SnakeHead {
                sha: commit.to_string(),
                day: "2026-11-17".to_string(),
            }),
            ..SnakeHeads::default()
        });
        for entry in &entries {
            let part = &entry.parts[0];
            assert!(part.url.contains(commit), "主地址仍是 GitGud 钉 commit 归档");
            assert_eq!(part.sha1.as_deref(), Some(sha1), "静态代码包与主地址同字节");
            assert_eq!(
                part.mirrors,
                vec![static_url.clone()],
                "静态包只能放 mirrors 当兜底"
            );
            assert!(part.into.is_none());
        }
        let unpublished = snake_entries(&SnakeHeads {
            code: Some(SnakeHead {
                sha: "b".repeat(40),
                day: String::new(),
            }),
            ..SnakeHeads::default()
        });
        assert!(unpublished[0].parts[0].sha1.is_none());
        assert!(unpublished[0].parts[0].mirrors.is_empty());

        let full = entries.iter().find(|e| e.id == "eratw-snake-full").unwrap();
        let dev = DevChannelDto {
            provider: "gitlab".to_string(),
            repo: SNAKE_CODE_PROJECT.to_string(),
            branch: "dev".to_string(),
            head_sha: None,
            head_day: None,
        };
        let pinned = pin_dev(
            full,
            &dev,
            SnakeHead {
                sha: commit.to_string(),
                day: "2026-11-17".to_string(),
            },
            None,
        )
        .unwrap();
        assert_eq!(pinned.parts[0].sha1.as_deref(), Some(sha1));
        assert_eq!(pinned.parts[0].mirrors, vec![static_url]);
        let moved = pin_dev(
            full,
            &dev,
            SnakeHead {
                sha: "c".repeat(40),
                day: "2026-12-30".to_string(),
            },
            None,
        )
        .unwrap();
        assert!(moved.parts[0].sha1.is_none(), "换提交后旧 sha1 不能留");
        assert!(moved.parts[0].mirrors.is_empty(), "换提交后旧静态镜像不能留");
    }

    // 风险：锁解析太松（接受任意域名/短 sha）会把玩家导向非预期归档；
    // 太严（不认 .git 后缀或多余字段）又会在上游小改格式后静默退回旧分支。
    #[test]
    fn resources_lock_parses_repo_and_commit_and_rejects_bad_shapes() {
        let sha = "a5e29b504c8422a2b0e3724dfd6bb70db1c07089";
        let body = format!(
            r#"{{"version":1,"repo":"https://gitgud.io/dominare/eratw-resources.git","branch":"res/x","commit":"{sha}","files":4499}}"#
        );
        let pin = parse_resources_lock(&body).expect("合法锁必须能解析");
        assert_eq!(pin.project, "dominare/eratw-resources");
        assert_eq!(pin.commit, sha);
        assert_eq!(
            pin.archive_url().unwrap(),
            format!(
                "https://gitgud.io/dominare/eratw-resources/-/archive/{sha}/eratw-resources-{sha}.zip"
            )
        );
        assert!(
            parse_resources_lock(&format!(
                r#"{{"version":1,"repo":"https://gitgud.io/dominare/eratw-resources","commit":"{sha}"}}"#
            ))
            .is_some(),
            "仓库地址不带 .git 也要认"
        );
        for bad in [
            format!(
                r#"{{"version":2,"repo":"https://gitgud.io/dominare/eratw-resources.git","commit":"{sha}"}}"#
            ),
            format!(
                r#"{{"version":1,"repo":"https://evil.example/dominare/eratw-resources.git","commit":"{sha}"}}"#
            ),
            format!(
                r#"{{"version":1,"repo":"https://gitgud.io/dominare/eratw-resources.git?x=1","commit":"{sha}"}}"#
            ),
            r#"{"version":1,"repo":"https://gitgud.io/dominare/eratw-resources.git","commit":"abc"}"#
                .to_string(),
        ] {
            assert!(parse_resources_lock(&bad).is_none(), "坏锁不能放行：{bad}");
        }
    }

    // 风险：开发版把代码钉到 develop、素材却还留在稳定版的快照上（作者没测过的组合）；
    // 或锁读不到时素材地址被清空/换错；或轻量变体的 BGI 素材被全量锁覆盖。
    #[test]
    fn dev_channel_pins_code_and_full_assets_from_lock() {
        let entry = snake_entries(&SnakeHeads {
            code: Some(SnakeHead {
                sha: "b".repeat(40),
                day: "2026-11-17".to_string(),
            }),
            full: None,
            lite: None,
            dev: Some(SnakeHead {
                sha: "a".repeat(40),
                day: "2026-12-14".to_string(),
            }),
            full_lock: None,
        });
        let full = entry.iter().find(|e| e.id == "eratw-snake-full").unwrap();
        assert_eq!(
            full.dev
                .as_ref()
                .and_then(|dev| dev.head_day.clone())
                .as_deref(),
            Some("2026-12-14"),
            "清单里要带上开发分支的日期，界面才有得显示"
        );

        let dev = full.dev.clone().unwrap();
        let dev_head = SnakeHead {
            sha: "c".repeat(40),
            day: "2026-12-15".to_string(),
        };
        let lock_sha = "e".repeat(40);
        let lock_asset_url = format!(
            "https://gitgud.io/dominare/eratw-resources/-/archive/{lock_sha}/eratw-resources-{lock_sha}.zip"
        );
        let pinned = pin_dev(full, &dev, dev_head.clone(), Some(lock_asset_url.clone())).unwrap();
        assert!(
            pinned.parts[0].url.contains(&"c".repeat(40)),
            "代码包必须钉到开发分支 HEAD"
        );
        assert_eq!(
            pinned.parts[1].url, lock_asset_url,
            "全量素材包必须跟开发分支 resources.lock 的 repo + commit 走"
        );
        assert_eq!(pinned.updated_at.as_deref(), Some("2026-12-15"));
        assert!(sha_in_url(&pinned.parts[0].url).is_some());

        // 锁取不到：沿用清单里已钉好的素材版本，不能清空或乱换。
        let no_lock = pin_dev(full, &dev, dev_head.clone(), None).unwrap();
        assert_eq!(no_lock.parts[1].url, full.parts[1].url);

        // 轻量变体的 BGI 素材不归 resources.lock 管，不能被全量锁覆盖。
        let lite = entry.iter().find(|e| e.id == "eratw-snake-lite").unwrap();
        let pinned_lite =
            pin_dev(lite, &dev, dev_head.clone(), Some(lock_asset_url.clone())).unwrap();
        assert_eq!(pinned_lite.parts[1].url, lite.parts[1].url);

        // 单包条目（没有 parts）走 downloadUrl 那一路，也不能漏。
        let single = CatalogEntryDto {
            parts: Vec::new(),
            download_url: Some("https://example.com/x.zip".to_string()),
            sha1: Some("111".to_string()),
            ..test_entry("gg-x")
        };
        let single = pin_dev(
            &single,
            &DevChannelDto {
                provider: "gitlab".to_string(),
                repo: "era-games-zh/touhou/eratw-sub-modding".to_string(),
                branch: "develop".to_string(),
                head_sha: None,
                head_day: None,
            },
            SnakeHead {
                sha: "0".repeat(40),
                day: "2026-12-15".to_string(),
            },
            None,
        )
        .unwrap();
        assert!(single.download_url.unwrap().contains(&"0".repeat(40)));
        assert!(single.sha1.is_none(), "换了包地址，旧 sha1 必须一起作废");
    }

    fn counts(zh: u32, ja: u32, en: u32, ko: u32) -> ScriptCounts {
        ScriptCounts { zh, ja, en, ko }
    }

    // 风险：分级阈值挑错，界面会把「只汉化了一小半」的游戏标成「已汉化」，
    // 玩家为它排半天下载，进游戏发现大半还是日文。
    #[test]
    fn classify_lang_by_chinese_share() {
        assert_eq!(classify_lang(&counts(100, 5, 0, 0)), Some(LangTag::ZhFull));
        assert_eq!(classify_lang(&counts(100, 40, 0, 0)), Some(LangTag::ZhMost));
        assert_eq!(classify_lang(&counts(40, 120, 0, 0)), Some(LangTag::ZhSome));
        assert_eq!(classify_lang(&counts(10, 200, 0, 0)), Some(LangTag::Ja));
        // 英化版：原文残留再多也不该盖成日语。
        assert_eq!(classify_lang(&counts(10, 0, 40, 0)), Some(LangTag::En));
        assert_eq!(classify_lang(&counts(5, 5, 0, 60)), Some(LangTag::Ko));
        // 样品不够，一个都不给。
        assert_eq!(classify_lang(&counts(20, 0, 0, 0)), None);
    }

    // 风险：`lang.json` 生成时被截断/写坏，整张表悄悄变空，界面从此一个标签都不出，
    // 而且没人看得出来 —— 少个胶囊不会报错。
    #[test]
    fn lang_table_is_well_formed() {
        let table = lang_table();
        assert!(
            table.entries.len() >= 60,
            "语言表只有 {} 条，探测脚本多半没跑完",
            table.entries.len()
        );
        for (id, item) in &table.entries {
            assert!(!id.is_empty(), "条目 id 不能为空");
            assert!(
                item.zh + item.ja + item.en + item.ko > 0,
                "{id} 全是零计数，不该留在表里"
            );
            assert!(
                classify_lang(item).is_some(),
                "{id} 样品不足以分类，不该留在表里"
            );
        }
    }

    // 风险：只解析东方向那一页，另外两个世界观分页的游戏永远进不了清单。
    #[test]
    fn parses_doujin_and_original_pages_too() {
        let html = r#"
        <div class=era-game-box>
          <h3 class=era-game-title><span><b>同人游戏甲</b></span></h3>
          <div class=era-game-desc>说明</div>
          <div class=era-game-meta><span><code>doujin-a.zip</code>(12 MB)</span></div>
          <div class=era-game-content><button onclick='window.open("https://cdn.erag.eu.org/doujin-a.zip")'></button></div>
        </div>
        <div class=era-game-box>
          <h3 class=era-game-title><span><b>原创游戏乙</b></span></h3>
          <div class=era-game-desc>说明</div>
          <div class=era-game-meta><span><code>original-b.zip</code>(30 MB)</span></div>
          <div class=era-game-content><button onclick='window.open("https://cdn.erag.eu.org/original-b.zip")'></button></div>
        </div>
        </main>"#;
        let page = parse_series(html, "doujin").unwrap();
        assert_eq!(page.series, "doujin");
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[0].id, "doujin-a");
        assert_eq!(page.entries[1].id, "original-b");
        assert_eq!(page.entries[1].size.as_deref(), Some("30 MB"));
    }

    // 风险：表里查不到的条目被标上标签（或反之），等于给玩家编造语言信息。
    #[test]
    fn apply_lang_only_tags_known_entries() {
        let table = lang_table();
        let known = table
            .entries
            .iter()
            .next()
            .map(|(id, _)| id.clone())
            .expect("语言表不能是空的");
        let mut entries = vec![
            CatalogEntryDto {
                id: known,
                name: "已知".into(),
                version: None,
                author: None,
                description: String::new(),
                file_name: None,
                size: None,
                updated_at: None,
                download_url: None,
                sha1: None,
                commit_url: None,
                parts: Vec::new(),
                sources: Vec::new(),
                game_id: None,
                lang: None,
                dev: None,
                flags: Vec::new(),
                dead_reason: None,
            },
            CatalogEntryDto {
                id: "no-such-game".into(),
                name: "没探过".into(),
                version: None,
                author: None,
                description: String::new(),
                file_name: None,
                size: None,
                updated_at: None,
                download_url: None,
                sha1: None,
                commit_url: None,
                parts: Vec::new(),
                sources: Vec::new(),
                game_id: None,
                lang: None,
                dev: None,
                flags: Vec::new(),
                dead_reason: None,
            },
        ];
        apply_lang(&mut entries);
        assert!(entries[0].lang.is_some(), "表里有的必须出标签");
        assert!(entries[1].lang.is_none(), "表里没有的必须留空");
    }

    /// 真网络冒烟（默认不跑）：`cargo test --lib live_wiki -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_wiki_fetch_and_cache() {
        let root = std::env::temp_dir().join(format!("baka-catalog-{}", std::process::id()));
        let layout = LauncherLayout::new(&root);
        ensure_root(&layout).unwrap();

        let first = tauri::async_runtime::block_on(scrape_upstream()).expect("抓取 wiki");
        // wiki 16 条 + 画蛇添足 3 变体 + 群组其余仓（≥60）+ 追加组 + GitHub 整合仓。
        assert!(
            first.entries.len() > 95,
            "合并后条目数 {}",
            first.entries.len()
        );
        assert!(first
            .entries
            .iter()
            .any(|entry| entry.name == "eraThe World"));
        assert!(first
            .entries
            .iter()
            .any(|entry| entry.id == "eratw-snake-full"));
        let snake = first
            .entries
            .iter()
            .find(|entry| entry.id == "eratw-snake-full")
            .unwrap();
        let dev = snake.dev.as_ref().expect("蛇版必须带开发通道");
        assert_eq!(dev.branch, "develop");
        assert!(
            dev.head_sha.as_deref().is_some_and(|sha| sha.len() == 40),
            "开发分支 HEAD 没取到，界面上的「开发版」会变成一个假开关"
        );
        assert!(
            sha_in_url(&snake.parts[1].url).is_some()
                && !snake.parts[1].url.contains("/archive/resources-clean/"),
            "稳定版全量素材必须钉到 main 的 resources.lock commit：{}",
            snake.parts[1].url
        );
        let dev_entry = tauri::async_runtime::block_on(resolve_channel(snake, CHANNEL_DEV))
            .expect("解析开发通道");
        assert!(
            dev_entry.parts[0]
                .url
                .contains(dev.head_sha.as_deref().expect("开发分支 HEAD 已断言存在")),
            "开发版代码包应钉到 develop HEAD"
        );
        assert!(
            sha_in_url(&dev_entry.parts[1].url).is_some()
                && !dev_entry.parts[1].url.contains("/archive/resources-clean/"),
            "开发版全量素材应钉到 develop 的 resources.lock commit：{}",
            dev_entry.parts[1].url
        );
        eprintln!(
            "蛇版素材：稳定 {} / 开发 {}",
            snake.parts[1].url, dev_entry.parts[1].url
        );
        assert!(first
            .entries
            .iter()
            .any(|entry| entry.id.starts_with("gg-")));
        assert!(first
            .entries
            .iter()
            .any(|entry| entry.id.starts_with("gh-")));
        eprintln!("条目 {}，警告 {:?}", first.entries.len(), first.warnings);
        for entry in first
            .entries
            .iter()
            .filter(|entry| entry.id.starts_with("gg-") || entry.id.starts_with("gh-"))
        {
            eprintln!("  {} {}", entry.id, entry.name);
        }

        let built = build_snapshot(first.clone(), "2026-12-18T00-00-00").expect("构建快照");
        assert!(!built.snapshot_bytes.is_empty());
        assert_eq!(built.entry_count, first.entries.len());
        assert!(parse_snapshot_bytes(&built.snapshot_bytes).is_ok());
        assert!(valid_snapshot_path(&built.snapshot_rel_path));

        write_cache_with_snapshot(&layout, &first, Some(built.pointer.sha256.clone())).unwrap();
        let cached = tauri::async_runtime::block_on(page(&layout, false)).expect("读缓存");
        assert_eq!(cached.entries.len(), first.entries.len());
        assert_eq!(cached.fetched_at, first.fetched_at);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 真网络冒烟（默认不跑）：`cargo test --lib live_snapshot -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_snapshot_fetch() {
        let page =
            tauri::async_runtime::block_on(fetch_remote_snapshot(None)).expect("读取线上快照");
        let (entry_count, revision) = match page {
            RefreshOutcome::Updated { page, .. } => (page.entries.len(), page.revision),
            RefreshOutcome::Unchanged { .. } => (0, 0),
        };
        assert!(entry_count > 90, "线上快照条目数 {entry_count}");
        assert!(revision >= CATALOG_REVISION);
    }

    // 风险：v10 清单的 sources/gameId 被 serde 丢掉，或旧缓存缺字段读失败，网盘条目会退化成「缺下载地址」。
    #[test]
    fn v10_sources_and_game_id_roundtrip_and_legacy_cache_still_parses() {
        let source = crate::core::source::SourceRef {
            schema_version: crate::core::source::SOURCE_SCHEMA_VERSION,
            id: "primary".to_string(),
            kind: crate::core::source::SourceKind::Mega,
            provider: "mega".to_string(),
            url: "https://mega.nz/file/ABC#key".to_string(),
            passcode: None,
            file_id: Some("ABC".to_string()),
            sha1: None,
            into: None,
            label: None,
            size: None,
        };
        let entry = CatalogEntryDto {
            sources: vec![source.clone()],
            game_id: Some("erauma".to_string()),
            ..test_entry("source-only")
        };
        let page = CatalogPageDto {
            source: SOURCE.to_string(),
            series: "zh".to_string(),
            fetched_at: "2026-12-16T00:00:00Z".to_string(),
            etag: None,
            entries: vec![entry],
            warnings: Vec::new(),
            revision: CATALOG_REVISION,
            recommendations: Vec::new(),
        };
        let encoded = serde_json::to_string(&page).unwrap();
        let decoded: CatalogPageDto = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.entries[0].sources, vec![source]);
        assert_eq!(decoded.entries[0].game_id.as_deref(), Some("erauma"));
        assert!(entry_of(&decoded, "source-only").is_ok());

        let legacy: CatalogEntryDto = serde_json::from_str(
            r#"{"id":"old","name":"Old","description":"","downloadUrl":"https://example.com/a.zip"}"#,
        )
        .unwrap();
        assert!(legacy.sources.is_empty());
        assert!(legacy.game_id.is_none());
        assert!(entry_of(
            &CatalogPageDto {
                entries: vec![legacy],
                ..decoded
            },
            "old",
        )
        .is_ok());

        // 风险：死链条目只在列表界面禁用，重试路径仍放行 —— 玩家会对着 404 无限重试。
        let mut dead = test_entry("dead-entry");
        dead.flags = vec![EntryFlag::Dead];
        dead.dead_reason = Some("https://example.com/a.zip 返回 HTTP 404".to_string());
        let err = entry_of(
            &CatalogPageDto {
                source: SOURCE.to_string(),
                series: "zh".to_string(),
                fetched_at: "2026-12-16T00:00:00Z".to_string(),
                etag: None,
                entries: vec![dead],
                warnings: Vec::new(),
                revision: CATALOG_REVISION,
                recommendations: Vec::new(),
            },
            "dead-entry",
        )
        .unwrap_err();
        assert_eq!(err.code, "LAUNCHER_SOURCE_GONE");
        assert!(!err.retryable, "死链不可重试");
    }

    static TTL_TEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_layout(tag: &str) -> LauncherLayout {
        let n = TTL_TEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("baka-catalog-ttl-{}-{tag}-{n}", std::process::id()));
        LauncherLayout::new(&dir)
    }

    fn test_cached(cached_at: u64) -> CachedCatalog {
        CachedCatalog {
            page: CatalogPageDto {
                source: SOURCE.to_string(),
                series: "zh".to_string(),
                fetched_at: "2026-12-14T00:00:00Z".to_string(),
                etag: None,
                entries: vec![test_entry("gg-x")],
                warnings: Vec::new(),
                revision: CATALOG_REVISION,
                recommendations: Vec::new(),
            },
            cached_at,
        }
    }

    // 风险：TTL 单位/边界判错，会让新鲜缓存被反复联网（违背零网络红线），或过期缓存永不刷新。
    #[test]
    fn cache_freshness_uses_ttl_and_injected_clock() {
        let ttl = u128::from(CACHE_TTL_MS);
        assert!(cache_is_fresh(1_000_000, 1_000_000 + ttl - 1));
        assert!(!cache_is_fresh(1_000_000, 1_000_000 + ttl), "满 TTL 即过期");
        assert!(cache_is_fresh(1_000_000, 1_000_000), "刚写入必新鲜");
        // 时钟回拨（cached_at 在未来）按新鲜处理，saturating_sub 不产生负 age。
        assert!(cache_is_fresh(2_000_000, 1_000_000));
    }

    // 风险：过期缓存若走前台 await 刷新，玩家打开清单会被长时间联网阻塞；必须先返回旧数据。
    #[test]
    fn load_plan_returns_stale_without_waiting_for_refresh() {
        let fresh = test_cached(1_000);
        let stale = test_cached(1);
        assert!(matches!(
            plan_for(Some(&fresh), false, 1_000 + u128::from(CACHE_TTL_MS) - 1),
            LoadPlan::Fresh
        ));
        assert!(matches!(
            plan_for(Some(&stale), false, 1_000 + u128::from(CACHE_TTL_MS)),
            LoadPlan::Stale
        ));
        assert!(
            matches!(plan_for(Some(&fresh), true, 1_000), LoadPlan::Foreground),
            "force 跳过 TTL 走前台"
        );
        assert!(
            matches!(plan_for(None, false, 1_000), LoadPlan::Foreground),
            "无缓存必须前台抓取"
        );
    }

    // 风险：后台刷新失败若清空/覆盖缓存，玩家会看到空列表或报错弹窗；失败必须保留旧文件并标 stale。
    #[test]
    fn background_refresh_failure_keeps_old_cache_and_emits_stale() {
        let layout = temp_layout("fail");
        ensure_root(&layout).unwrap();
        let old = test_cached(0).page;
        write_cache(&layout, &old).unwrap();
        let written = read_cache(&layout).expect("写入后必须能读回");
        assert!(written.cached_at > 0);
        // 落盘必须是带 schemaVersion/cachedAt 的信封，正文嵌在 page 里。
        let envelope: serde_json::Value =
            serde_json::from_slice(&std::fs::read(cache_path(&layout)).unwrap()).unwrap();
        assert_eq!(
            envelope["schemaVersion"],
            serde_json::json!(CACHE_SCHEMA_VERSION)
        );
        assert!(envelope["cachedAt"].as_u64().unwrap() > 0);
        assert!(envelope["page"]["entries"].is_array());
        let before = std::fs::read(cache_path(&layout)).unwrap();

        let events: Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = events.clone();
        let emit: crate::engine::EmitFn =
            Arc::new(move |event, payload| sink.lock().unwrap().push((event.to_string(), payload)));

        let err = LauncherErrorDto::new(ErrorCode::Internal, "模拟抓取失败");
        settle_background(&layout, &Err(err), Some(&emit));

        let after = std::fs::read(cache_path(&layout)).unwrap();
        assert_eq!(before, after, "刷新失败不得改写/清空缓存文件");
        let kept = read_cache(&layout).expect("旧缓存必须仍可读");
        assert_eq!(kept.page.entries.len(), old.entries.len());

        let recorded = events.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, crate::engine::EVENT_CATALOG);
        assert_eq!(recorded[0].1["stale"], serde_json::json!(true));
        assert_eq!(recorded[0].1["ok"], serde_json::json!(false));
        assert_eq!(
            recorded[0].1["errorCode"],
            serde_json::json!("LAUNCHER_INTERNAL")
        );
        assert_eq!(recorded[0].1["error"], serde_json::json!("模拟抓取失败"));

        let _ = std::fs::remove_dir_all(layout.root());
    }

    // 风险：旧版缓存是裸 CatalogPageDto（无 schemaVersion/cachedAt），升级后若反序列化失败被清空，
    // 老玩家的清单要重新联网全量抓取；迁移必须视为「过期但可用」，正文原样保留。
    #[test]
    fn legacy_cache_without_schema_version_stays_usable() {
        let layout = temp_layout("legacy");
        ensure_root(&layout).unwrap();
        std::fs::create_dir_all(cache_path(&layout).parent().unwrap()).unwrap();
        let legacy_json = serde_json::json!({
            "source": SOURCE, "series": "zh", "fetchedAt": "2026-12-10T00:00:00Z",
            "etag": null, "warnings": [], "revision": CATALOG_REVISION,
            "entries": [{
                "id": "eratheworld", "name": "eraThe World", "version": null, "author": null,
                "description": "", "fileName": null, "size": null, "updatedAt": null,
                "downloadUrl": "https://cdn.example/x.zip", "sha1": null, "commitUrl": null,
                "parts": [], "lang": null
            }]
        });
        std::fs::write(
            cache_path(&layout),
            serde_json::to_vec_pretty(&legacy_json).unwrap(),
        )
        .unwrap();

        let cached = read_cache(&layout).expect("旧缓存必须仍能读出，不能清空");
        assert_eq!(cached.cached_at, 0, "无写入时间按 0 处理 → 必然过期");
        assert_eq!(cached.page.entries.len(), 1);
        assert_eq!(cached.page.entries[0].id, "eratheworld");
        assert!(
            !cache_is_fresh(cached.cached_at, crate::engine::unix_ms()),
            "旧缓存视为过期"
        );

        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：死链台账只在某一次装载里叠上，下一次打开清单就丢 —— 玩家仍看到「可装」，
    /// 点下去再吃一次 404，然后永远不知道自己该放弃这条。
    #[test]
    fn dead_ledger_is_applied_on_every_load() {
        let dir = crate::engine::tests::TestDir::new("catalog-dead");
        let layout = LauncherLayout::new(dir.path());
        assert!(read_dead(&layout).is_empty(), "新布局不该有台账");

        mark_dead(
            &layout,
            "gg-eraidle",
            "https://example.com/x.zip 返回 HTTP 404",
        )
        .expect("记台账");

        let page = CatalogPageDto {
            source: SOURCE.to_string(),
            series: "touhou".to_string(),
            fetched_at: crate::engine::iso_now(),
            etag: None,
            entries: vec![test_entry("gg-eraidle"), test_entry("eratohot")],
            warnings: Vec::new(),
            revision: CATALOG_REVISION,
            recommendations: Vec::new(),
        };
        let page = decorate(&layout, page);
        let dead = &page.entries[0];
        assert!(dead.flags.contains(&EntryFlag::Dead), "{dead:?}");
        assert!(
            dead.dead_reason
                .as_deref()
                .unwrap_or_default()
                .contains("404"),
            "{dead:?}"
        );
        assert!(page.entries[1].flags.is_empty(), "别的条目不该被牵连");

        // 序列化形状是前端判据：`flags: ["dead"]` 才点亮标签。
        let text = serde_json::to_string(&page).expect("序列化");
        assert!(text.contains("\"dead\""), "{text}");
    }

    /// 风险：老缓存（没有 `flags` 字段）被当成结构不符整页丢弃 —— 升级后玩家打开清单是空的。
    #[test]
    fn legacy_cache_without_flags_still_parses() {
        let text = r#"{"source":"https://erag.eu.org","series":"touhou","fetchedAt":"x","etag":null,
            "entries":[{"id":"a","name":"A","version":null,"author":null,"description":"",
            "fileName":null,"size":null,"updatedAt":null,"downloadUrl":null,"sha1":null,
            "commitUrl":null}],"warnings":[],"revision":8}"#;
        let page: CatalogPageDto = serde_json::from_str(text).expect("老缓存必须能读");
        assert!(page.entries[0].flags.is_empty());
        assert!(page.entries[0].dead_reason.is_none());
    }

    fn snapshot_payload(page: &CatalogPageDto, schema: u32) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": schema,
            "source": page.source,
            "series": page.series,
            "fetchedAt": page.fetched_at,
            "etag": page.etag,
            "entries": page.entries,
            "warnings": page.warnings,
            "revision": page.revision,
        }))
        .unwrap()
    }

    // 风险：无缓存又没接上种子时，玩家打开在线安装会退回前台阻塞；种子分支必须立即命中。
    #[test]
    fn seed_plan_returns_bundled_without_network() {
        assert!(matches!(
            plan_for_with_seed(None, false, 1_000, true),
            LoadPlan::Seed
        ));
        assert!(matches!(
            plan_for_with_seed(None, false, 1_000, false),
            LoadPlan::Foreground
        ));
        assert!(matches!(
            plan_for_with_seed(None, true, 1_000, true),
            LoadPlan::Foreground
        ));
    }

    // 风险：内置种子丢失/损坏或被 release 剥离时，冷启动只剩联网失败；种子必须始终可解析且非空。
    #[test]
    fn bundled_seed_is_valid_and_current() {
        let page = bundled_catalog().expect("内置种子必须可解析");
        assert!(!page.entries.is_empty());
        assert!(page.revision >= CATALOG_REVISION);
        assert!(BUNDLED_CATALOG.len() <= MAX_CATALOG_BYTES);
        let rebuilt = build_snapshot(page, "2026-12-18T00-00-00Z").expect("种子必须能重新打包");
        assert!(parse_snapshot_bytes(&rebuilt.snapshot_bytes).is_ok());
    }

    // 风险：快照路径逃逸、sha 伪造或旧 revision 被接受，会把错误/恶意清单写进缓存。
    #[test]
    fn pointer_validation_rejects_bad_paths_sha_and_old_revision() {
        let valid = serde_json::json!({
            "schemaVersion": SNAPSHOT_SCHEMA_VERSION,
            "revision": CATALOG_REVISION,
            "generatedAt": "2026-12-18T00:00:00Z",
            "path": "v1/snapshots/2026-12-18T00-00-00-abcdef123456.json",
            "sha256": "a".repeat(64),
            "bytes": 100,
            "contentHash": "b".repeat(64),
        });
        assert!(parse_pointer(&serde_json::to_vec(&valid).unwrap()).is_ok());

        let cases = [
            ("path", serde_json::json!("v1/snapshots/../evil.json")),
            ("path", serde_json::json!("/v1/snapshots/a.json")),
            ("path", serde_json::json!("v1/other/a.json")),
            ("sha256", serde_json::json!("abc")),
            ("schemaVersion", serde_json::json!(2)),
            ("revision", serde_json::json!(CATALOG_REVISION - 1)),
            ("bytes", serde_json::json!(MAX_CATALOG_BYTES as u64 + 1)),
            ("contentHash", serde_json::json!("not-a-hash")),
        ];
        for (field, value) in cases {
            let mut broken = valid.clone();
            broken[field] = value;
            assert!(
                parse_pointer(&serde_json::to_vec(&broken).unwrap()).is_err(),
                "字段 {field} 的坏值必须被拒"
            );
        }
    }

    // 风险：坏信封/旧 revision/重复 id 的快照替换掉好缓存，界面会直接空白或出现重复条目。
    #[test]
    fn snapshot_parse_rejects_bad_schema_old_revision_and_duplicates() {
        let page = test_cached(0).page;
        assert!(parse_snapshot_bytes(&snapshot_payload(&page, SNAPSHOT_SCHEMA_VERSION)).is_ok());

        let bad_schema = parse_snapshot_bytes(&snapshot_payload(&page, 2)).expect_err("坏 schema");
        assert_eq!(bad_schema.code, ErrorCode::SchemaUnsupported.as_str());

        let mut old = page.clone();
        old.revision = CATALOG_REVISION - 1;
        assert!(parse_snapshot_bytes(&snapshot_payload(&old, SNAPSHOT_SCHEMA_VERSION)).is_err());

        let mut dup = page.clone();
        let again = dup.entries[0].clone();
        dup.entries.push(again);
        assert!(parse_snapshot_bytes(&snapshot_payload(&dup, SNAPSHOT_SCHEMA_VERSION)).is_err());
    }

    // 风险：内容哈希受条目顺序/抓取时间影响，会让「内容没变」也每次重下快照。
    #[test]
    fn content_hash_and_snapshot_ignore_entry_order() {
        let page = test_cached(0).page;
        let mut reordered = page.clone();
        reordered.entries.push(test_entry("zz-another"));
        reordered.entries.reverse();
        reordered.fetched_at = "2099-01-01T00:00:00Z".to_string();

        let mut sorted = page.clone();
        sorted.entries.push(test_entry("zz-another"));
        assert_eq!(content_hash(&sorted), content_hash(&reordered));

        let built_a = build_snapshot(sorted, "2026-12-18T00-00-00").unwrap();
        let built_b = build_snapshot(reordered, "2026-12-18T00-00-00").unwrap();
        assert_eq!(built_a.content_hash, built_b.content_hash);
        assert!(valid_snapshot_path(&built_a.pointer.path));
        let parsed = serde_json::from_slice::<serde_json::Value>(&built_a.snapshot_bytes).unwrap();
        assert_eq!(
            parsed["schemaVersion"],
            serde_json::json!(SNAPSHOT_SCHEMA_VERSION)
        );
        assert_eq!(
            built_a.pointer.bytes,
            Some(built_a.snapshot_bytes.len() as u64)
        );
        assert_eq!(
            built_a.pointer.sha256,
            crate::engine::trust::sha256_bytes(&built_a.snapshot_bytes)
        );
    }

    // 风险：推荐不进 content_hash，线上增删推荐时指纹不变，发布脚本整轮跳过 → 客户端永远收不到新推荐。
    #[test]
    fn recommendation_roundtrips_and_changes_content_hash() {
        let plain = test_cached(0).page;
        assert!(serde_json::from_str::<CatalogPageDto>(r#"{"source":"s","series":"zh","fetchedAt":"t","etag":null,"entries":[],"warnings":[],"revision":15}"#)
            .is_ok_and(|page| page.recommendations.is_empty()));

        let mut with_rec = plain.clone();
        with_rec.recommendations = vec![CatalogRecommendationDto {
            entry_id: "eratw-snake-full".to_string(),
            note: "推荐评语".to_string(),
        }];
        assert_ne!(content_hash(&plain), content_hash(&with_rec));
        assert!(bundled_recommendations().is_ok());

        let encoded = serde_json::to_string(&with_rec).unwrap();
        let decoded: CatalogPageDto = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.recommendations, with_rec.recommendations);

        let mut duplicated = with_rec.clone();
        duplicated
            .recommendations
            .push(decoded.recommendations[0].clone());
        assert!(validate_snapshot_page(&duplicated).is_err());
    }

    // 风险：缓存信封新增 snapshotSha 后，旧缓存（没有该字段）若读不回来，升级后首次打开会丢列表。
    #[test]
    fn cache_snapshot_sha_roundtrip_and_old_envelope_without_sha_still_reads() {
        let layout = temp_layout("sha");
        ensure_root(&layout).unwrap();
        let page = test_cached(0).page;
        let sha = "c".repeat(64);
        write_cache_with_snapshot(&layout, &page, Some(sha.clone())).unwrap();
        let entry = read_cache_entry(&layout).expect("写入后必须能读回");
        assert_eq!(entry.snapshot_sha256.as_deref(), Some(sha.as_str()));
        assert_eq!(entry.cached.page.entries.len(), page.entries.len());

        // 模拟旧信封：没有 snapshotSha256 字段。
        let old_envelope = serde_json::json!({
            "schemaVersion": CACHE_SCHEMA_VERSION,
            "cachedAt": 1_000u64,
            "page": page,
        });
        std::fs::write(
            cache_path(&layout),
            serde_json::to_vec(&old_envelope).unwrap(),
        )
        .unwrap();
        let old = read_cache_entry(&layout).expect("旧信封必须仍可读");
        assert!(old.snapshot_sha256.is_none());
        assert!(old.cached.cached_at == 1_000);

        let _ = std::fs::remove_dir_all(layout.root());
    }

    // 风险：旧实例被写成 eratw 后，非 eraTW 游戏（如 eraQueenA）继续露出「口上与补丁」入口。
    #[test]
    fn legacy_eratw_instance_resolves_real_catalog_game_id() {
        let layout = temp_layout("legacy-game-id");
        ensure_root(&layout).unwrap();
        assert_eq!(
            instance_catalog_game_id(
                &layout,
                "eraqueena",
                Some(r"D:\BakaLauncher\install\eraqueena\part-0"),
                "eraQueenA+人外拓展版"
            )
            .as_deref(),
            Some("emuera")
        );
        assert_eq!(
            instance_catalog_game_id(&layout, "", Some(r"D:\BakaLauncher\install\eraqueena"), "")
                .as_deref(),
            Some("emuera")
        );
        assert_eq!(
            instance_catalog_game_id(&layout, "", None, "eraQueenA+人外拓展版").as_deref(),
            Some("emuera")
        );
        assert_eq!(
            instance_catalog_game_id(&layout, "eratw-snake-full", None, "eraTW 画蛇添足")
                .as_deref(),
            Some("eratw")
        );
        assert_eq!(
            instance_catalog_game_id(&layout, "gg-eratw", None, "eraTW").as_deref(),
            Some("eratw")
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    // 风险：旧缓存缺 recommendations 但 revision 仍被接受，TTL 内直接返回旧表 → 重装也不清数据目录，特别推荐永远不出现。
    #[test]
    fn cache_without_recommendations_is_discarded_for_bundled_seed() {
        let layout = temp_layout("recommendations-cache");
        ensure_root(&layout).unwrap();
        let mut old = test_cached(0).page;
        old.revision = CATALOG_REVISION - 1;
        old.recommendations = Vec::new();
        write_cache(&layout, &old).unwrap();
        assert!(read_cache_entry(&layout).is_none());

        let seed = bundled_catalog().expect("内置种子必须可解析");
        assert_eq!(seed.revision, CATALOG_REVISION);
        let rec = seed
            .recommendations
            .first()
            .expect("内置种子必须带特别推荐");
        assert_eq!(rec.entry_id, "eratw-snake-full");
        assert!(!rec.note.trim().is_empty());
        assert!(seed.entries.iter().any(|entry| entry.id == rec.entry_id));
        let _ = std::fs::remove_dir_all(layout.root());
    }

    // 风险：信封 schemaVersion 不校验 / 缺 recommendations 被当空数组，旧契约缓存会在 TTL 内一直顶掉带特别推荐的新表。
    #[test]
    fn stale_contract_cache_envelopes_are_rejected() {
        let layout = temp_layout("cache-contract");
        ensure_root(&layout).unwrap();
        std::fs::create_dir_all(cache_path(&layout).parent().unwrap()).unwrap();
        let page = test_cached(0).page;

        // 旧信封版本：直接丢弃。
        let old_schema = serde_json::json!({
            "schemaVersion": CACHE_SCHEMA_VERSION - 1,
            "cachedAt": crate::engine::unix_ms(),
            "page": page,
        });
        std::fs::write(
            cache_path(&layout),
            serde_json::to_vec(&old_schema).unwrap(),
        )
        .unwrap();
        assert!(read_cache_entry(&layout).is_none());

        // 版本对但 page 缺契约字段：同样丢弃，不按空推荐吞掉。
        let mut page_without_recs = serde_json::to_value(&page).unwrap();
        page_without_recs
            .as_object_mut()
            .unwrap()
            .remove("recommendations");
        let missing = serde_json::json!({
            "schemaVersion": CACHE_SCHEMA_VERSION,
            "cachedAt": crate::engine::unix_ms(),
            "page": page_without_recs,
        });
        std::fs::write(cache_path(&layout), serde_json::to_vec(&missing).unwrap()).unwrap();
        assert!(read_cache_entry(&layout).is_none());

        // 当前契约：必须能读回。
        write_cache(&layout, &page).unwrap();
        assert!(read_cache_entry(&layout).is_some());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    // 风险：TTL 内新鲜缓存的后台指针校验若对未变/失败也发事件，离线下会反复报错或把前端带成刷新循环。
    #[test]
    fn quiet_fresh_verification_emits_only_on_real_change() {
        let layout = temp_layout("quiet-refresh");
        ensure_root(&layout).unwrap();
        let page = test_cached(0).page;
        write_cache_with_snapshot(&layout, &page, Some("a".repeat(64))).unwrap();
        let events: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = events.clone();
        let emit: crate::engine::EmitFn =
            Arc::new(move |_event, payload| sink.lock().unwrap().push(payload));

        let err = LauncherErrorDto::new(ErrorCode::Internal, "离线");
        settle_background_snapshot(&layout, &Err(err), Some(&emit), true);
        assert!(events.lock().unwrap().is_empty(), "失败必须静默");

        let unchanged = Ok(RefreshOutcome::Unchanged {
            snapshot_sha: "a".repeat(64),
        });
        settle_background_snapshot(&layout, &unchanged, Some(&emit), true);
        assert!(
            events.lock().unwrap().is_empty(),
            "远端未变不得触发前端重取"
        );

        let changed = Ok(RefreshOutcome::Updated {
            page,
            snapshot_sha: "b".repeat(64),
        });
        settle_background_snapshot(&layout, &changed, Some(&emit), true);
        let recorded = events.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0]["changed"], serde_json::json!(true));
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
