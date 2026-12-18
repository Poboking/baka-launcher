//! 仓库更新汇报：把开发分支的提交历史整理成玩家能读的一页。
//!
//! 每个上游仓的日志写法都不一样（有的写 CHANGELOG.md，有的只在提交信息里记），
//! 所以「读哪里」这件事必须逐仓登记，不能猜：`SOURCES` 是唯一入口，没登记的条目
//! 就是没有更新汇报（界面据此不显示入口，而不是给一张空页）。
//!
//! 首发只覆盖蛇版（`eratw-sub-modding` 的 `develop`）。那个仓的提交信息本身就是
//! 作者写给玩家看的改动说明（`feat(口上): …` / `fix(job): …`），按类型分组即可成页。
//!
//! 两条纪律：
//! - **报告是按分支算的，缓存也只缓存分支快照**：`已装 commit` 因人而异，不落缓存。
//! - **取不到就说取不到**：网络失败原样报错，不用旧缓存冒充「最新」；只有 TTL 内的
//!   缓存才会被直接返回（它本来就是 15 分钟内的同一份分支快照）。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::catalog;
use super::paths::LauncherLayout;
use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

/// 缓存信封版本：持久化结构变化时 +1（旧信封整体丢弃，重取一次即可）。
pub const SCHEMA_VERSION: u32 = 1;
/// 缓存保鲜期：15 分钟。开发分支按天在动，再长玩家就会看到「刚发的提交还没出现」。
const CACHE_TTL_MS: u64 = 15 * 60 * 1000;
/// 一次最多取多少条提交：够覆盖一周的正常节奏，再多也没人往下翻。
const MAX_COMMITS: usize = 40;
/// 响应体积上限（提交列表 JSON）。
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// 一个仓的汇报来源。登记即承诺：这些字段将来不许在运行时按条目名猜。
pub struct Source {
    pub entry_id: &'static str,
    pub provider: &'static str,
    pub repo: &'static str,
    pub branch: &'static str,
}

/// 首发覆盖蛇版两个变体（同一份代码仓、同一条开发分支）。
const SOURCES: &[Source] = &[
    Source {
        entry_id: "eratw-snake-full",
        provider: "gitlab",
        repo: "era-games-zh/touhou/eratw-sub-modding",
        branch: "develop",
    },
    Source {
        entry_id: "eratw-snake-lite",
        provider: "gitlab",
        repo: "era-games-zh/touhou/eratw-sub-modding",
        branch: "develop",
    },
];

pub fn source_of(entry_id: &str) -> Option<&'static Source> {
    SOURCES.iter().find(|source| source.entry_id == entry_id)
}

/// 有更新汇报的清单条目 id（界面据此决定要不要显示入口，一次 IPC 就够）。
pub fn supported_entries() -> Vec<&'static str> {
    SOURCES.iter().map(|source| source.entry_id).collect()
}

/// 一条改动。`kind` 是稳定码（`feature` / `fix` / `polish` / `other`），文案在前端。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogItemDto {
    pub sha: String,
    pub short: String,
    pub kind: String,
    /// 提交信息里的 scope（`口上` / `job` …）。玩家看得出「改的是哪块」。
    pub scope: Option<String>,
    /// 去掉类型前缀后的那句话。
    pub text: String,
    /// 提交日期 `YYYY-MM-DD`。
    pub day: String,
    pub url: String,
    /// 维护性提交（docs/chore/build/test）：不进列表，只计数。
    pub meta: bool,
}

/// 一页更新汇报。`behind` 是「已装的那颗 commit 之后又多了几条」。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangelogDto {
    pub schema_version: u32,
    pub entry_id: String,
    pub entry_name: Option<String>,
    pub provider: String,
    pub repo: String,
    pub branch: String,
    /// 仓库网页（玩家自己去看一眼的入口）。
    pub source_url: String,
    pub head_sha: Option<String>,
    pub head_day: Option<String>,
    /// 这个实例装的是哪颗 commit；`None` = 没装过 / 来源记录里没有 commit。
    pub installed_sha: Option<String>,
    /// 这颗 commit 来自哪条渠道（`stable` / `dev`）。发布版与开发分支不是同一条线，
    /// 按提交序比「落后几条」在跨分支时没有意义 —— 界面据此换一句话说。
    pub installed_channel: Option<String>,
    /// 已装 commit 之后的新提交条数；未装、或装的是发布版时为 0。
    pub behind: u32,
    /// 已装 commit 不在最近这批里（太久没更新），`behind` 只能报下限。
    pub truncated: bool,
    /// 被折叠的维护性提交条数。
    pub muted: u32,
    pub items: Vec<ChangelogItemDto>,
    pub fetched_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangelogCacheFile {
    schema_version: u32,
    cached_at: u64,
    branch: String,
    repo: String,
    fetched_at: String,
    commits: Vec<ChangelogItemDto>,
}

fn cache_path(layout: &LauncherLayout, entry_id: &str) -> Option<PathBuf> {
    super::paths::valid_component(entry_id).then(|| {
        layout
            .root()
            .join("cache")
            .join("changelog")
            .join(format!("{entry_id}.json"))
    })
}

fn read_cache(layout: &LauncherLayout, source: &Source, now_ms: u64) -> Option<ChangelogCacheFile> {
    let path = cache_path(layout, source.entry_id)?;
    let raw = std::fs::read(path).ok()?;
    let file: ChangelogCacheFile = serde_json::from_slice(&raw).ok()?;
    let fresh = file.schema_version == SCHEMA_VERSION
        && file.branch == source.branch
        && file.repo == source.repo
        && now_ms >= file.cached_at
        && now_ms - file.cached_at < CACHE_TTL_MS;
    fresh.then_some(file)
}

fn write_cache(
    layout: &LauncherLayout,
    source: &Source,
    commits: Vec<ChangelogItemDto>,
    fetched_at: &str,
) {
    let Some(path) = cache_path(layout, source.entry_id) else {
        return;
    };
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let file = ChangelogCacheFile {
        schema_version: SCHEMA_VERSION,
        cached_at: u64::try_from(super::unix_ms()).unwrap_or(u64::MAX),
        branch: source.branch.to_string(),
        repo: source.repo.to_string(),
        fetched_at: fetched_at.to_string(),
        commits,
    };
    // 缓存写坏不影响这次汇报：读的时候反序列化失败就按没有缓存处理。
    let Ok(bytes) = serde_json::to_vec_pretty(&file) else {
        return;
    };
    let _ = super::store::atomic_write(&path, &bytes);
}

/// GitLab `repository/commits` 的一条（只取用得到的字段）。
#[derive(Debug, Deserialize)]
struct GitlabCommit {
    id: String,
    title: String,
    committed_date: String,
    web_url: String,
}

/// 提交信息的类型前缀。`bugfix` / `hotfix` 是上游混用的写法，一并算 fix。
fn split_title(title: &str) -> (String, Option<String>, String) {
    let title = title.trim();
    let Some(colon) = title.find(':') else {
        return ("other".to_string(), None, title.to_string());
    };
    let head = &title[..colon];
    let text = title[colon + 1..].trim().to_string();
    // `feat(口上)!` 的感叹号在 scope 之后：先剥掉再取类型与 scope。
    let head = head.trim_end_matches('!');
    let (kind, scope) = match head.find('(') {
        Some(open) if head.ends_with(')') => (
            head[..open].trim(),
            Some(head[open + 1..head.len() - 1].trim().to_string()),
        ),
        _ => (head.trim(), None),
    };
    // 没有 scope 也不是已知类型（比如一句中文标题里带冒号）：这整行就是正文，
    // 不能把冒号前半句当类型吞掉。
    let kind = match kind {
        "feat" | "feature" => "feature",
        "fix" | "bugfix" | "hotfix" => "fix",
        "refactor" | "perf" | "style" | "polish" => "polish",
        "docs" | "doc" | "chore" | "build" | "ci" | "test" | "revert" => "meta",
        _ => "other",
    };
    if kind == "other" {
        return ("other".to_string(), None, title.to_string());
    }
    (
        kind.to_string(),
        scope.filter(|scope| !scope.is_empty()),
        if text.is_empty() {
            title.to_string()
        } else {
            text
        },
    )
}

fn day_of(stamp: &str) -> String {
    // 外部 API 文本按字符截取，不能按字节切片：坏日期里的多字节字符会让切片 panic。
    let day: String = stamp.chars().take(10).collect();
    if day.chars().count() == 10 && day.bytes().all(|b| b.is_ascii()) {
        day
    } else {
        String::new()
    }
}

fn item_of(commit: GitlabCommit) -> ChangelogItemDto {
    let (kind, scope, text) = split_title(&commit.title);
    ChangelogItemDto {
        short: commit.id.chars().take(8).collect(),
        sha: commit.id,
        scope,
        text,
        day: day_of(&commit.committed_date),
        url: commit.web_url,
        meta: kind == "meta",
        kind: if kind == "meta" {
            "other".to_string()
        } else {
            kind
        },
    }
}

fn source_url(repo: &str, branch: &str) -> String {
    format!("https://gitgud.io/{repo}/-/commits/{branch}")
}

/// 取分支最近的提交（GitLab）。GitHub 侧暂未登记来源，遇到就当场拒绝而不是给空页。
async fn fetch_commits(source: &Source) -> LauncherResult<Vec<ChangelogItemDto>> {
    if source.provider != "gitlab" {
        return Err(
            LauncherErrorDto::new(ErrorCode::Internal, "这个来源还不支持更新汇报")
                .detail(format!("provider={}", source.provider)),
        );
    }
    let client = catalog::client()?;
    let encoded = source.repo.replace('/', "%2F");
    let url = format!(
        "https://gitgud.io/api/v4/projects/{encoded}/repository/commits?ref_name={}&per_page={MAX_COMMITS}",
        source.branch
    );
    let bytes = super::download::read_bounded_bytes(&client, &url, MAX_BYTES, None)
        .await
        .map_err(|err| {
            LauncherErrorDto::new(ErrorCode::Internal, "取不到更新日志")
                .detail(format!("{url}：{err:?}"))
                .with_retryable(true)
        })?;
    let commits: Vec<GitlabCommit> = serde_json::from_slice(&bytes).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::Internal, "更新日志格式认不出来").detail(err.to_string())
    })?;
    Ok(commits.into_iter().map(item_of).collect())
}

/// 实例已装版本：commit + 它来自哪条渠道。
#[derive(Debug, Clone)]
pub struct Installed {
    pub sha: String,
    pub channel: String,
}

/// 组装一页汇报：缓存命中就直接用，`force` 才联网。
pub async fn report(
    layout: &LauncherLayout,
    entry_id: &str,
    entry_name: Option<String>,
    installed: Option<Installed>,
    force: bool,
) -> LauncherResult<ChangelogDto> {
    let source = source_of(entry_id).ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::CatalogMissing, "这个游戏没有更新汇报")
            .detail(format!("entryId={entry_id}"))
            .with_retryable(false)
    })?;
    let now_ms = super::unix_ms();
    let now_ms = u64::try_from(now_ms).unwrap_or(u64::MAX);
    let cached = if force {
        None
    } else {
        read_cache(layout, source, now_ms)
    };
    let (commits, fetched_at) = match cached {
        Some(file) => (file.commits, file.fetched_at),
        None => {
            let commits = fetch_commits(source).await?;
            let fetched_at = super::iso_now();
            write_cache(layout, source, commits.clone(), &fetched_at);
            (commits, fetched_at)
        }
    };

    // `behind` 只在同一条分支上算：发布版钉的是 `main` 的 commit，跟 `develop` 的提交序
    // 没有可比性 —— 跨分支报一个「落后 40 条」是在给玩家编一个不成立的数。
    let same_line = installed
        .as_ref()
        .filter(|installed| installed.channel == crate::engine::catalog::CHANNEL_DEV);
    let found = same_line.and_then(|installed| {
        commits
            .iter()
            .position(|item| item.sha.eq_ignore_ascii_case(&installed.sha))
    });
    let behind = match (same_line, found) {
        (Some(_), Some(index)) => index as u32,
        (Some(_), None) => MAX_COMMITS as u32,
        (None, _) => 0,
    };
    let truncated = same_line.is_some() && found.is_none();
    let muted = commits.iter().filter(|item| item.meta).count() as u32;
    let head = commits.first();
    Ok(ChangelogDto {
        schema_version: SCHEMA_VERSION,
        entry_id: source.entry_id.to_string(),
        entry_name,
        provider: source.provider.to_string(),
        repo: source.repo.to_string(),
        branch: source.branch.to_string(),
        source_url: source_url(source.repo, source.branch),
        head_sha: head.map(|item| item.sha.clone()),
        head_day: head.map(|item| item.day.clone()),
        installed_sha: installed.as_ref().map(|installed| installed.sha.clone()),
        installed_channel: installed.map(|installed| installed.channel),
        behind,
        truncated,
        muted,
        items: commits,
        fetched_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：类型前缀切错，整页汇报会被并成「其他」或把正文前半句当类型吃掉，
    // 玩家看到一堆 `feat(口上)…` 原文。
    #[test]
    fn splits_conventional_titles() {
        let (kind, scope, text) = split_title("feat(口上): A5/A6 补回移植遗漏定义");
        assert_eq!(kind, "feature");
        assert_eq!(scope.as_deref(), Some("口上"));
        assert_eq!(text, "A5/A6 补回移植遗漏定义");

        let (kind, scope, _) = split_title("fix(job): 帕露西工作量按工时修正");
        assert_eq!(kind, "fix");
        assert_eq!(scope.as_deref(), Some("job"));

        let (kind, _, text) = split_title("docs: 更新版本号并补充说明");
        assert_eq!(kind, "meta");
        assert_eq!(text, "更新版本号并补充说明");

        // 中文标题里带冒号不能把前半句当类型。
        let (kind, scope, text) = split_title("bugfix：败者食尘的兼容性修复；对话补丁的确认强调");
        assert_eq!(kind, "other");
        assert!(scope.is_none());
        assert!(text.starts_with("bugfix："));
    }

    // 风险：维护性提交混进列表，一页 40 条里 20 条是 docs/chore，真正的改动被冲掉。
    #[test]
    fn marks_maintenance_commits() {
        let item = item_of(GitlabCommit {
            id: "a".repeat(40),
            title: "chore(工具): 口上模板风格审计".to_string(),
            committed_date: "2026-12-14T23:03:52+08:00".to_string(),
            web_url: "https://example.com/c".to_string(),
        });
        assert!(item.meta);
        assert_eq!(item.short.len(), 8);
        assert_eq!(item.day, "2026-12-14");
    }

    // 风险：没登记来源的条目也返回空页，界面以为「没有更新」而玩家以为作者停更了。
    #[test]
    fn unknown_entry_has_no_source() {
        assert!(source_of("eratheworld").is_none());
        assert!(source_of("eratw-snake-full").is_some());
        assert_eq!(supported_entries().len(), 2);
    }

    /// 真网络冒烟（默认不跑）：`cargo test --lib live_snake -- --ignored --nocapture`
    ///
    /// 钉住三件只有真接口才验得出的事：项目路径转义、`committed_date` 的字段名、
    /// 第二遍必须命中缓存（不然每开一次面板就打一次上游）。
    #[test]
    #[ignore]
    fn live_snake_develop_commits() {
        let dir = std::env::temp_dir().join(format!("baka-changelog-{}", std::process::id()));
        let layout = LauncherLayout::new(&dir);
        let dto = tauri::async_runtime::block_on(report(
            &layout,
            "eratw-snake-full",
            Some("eraTW 画蛇添足".to_string()),
            None,
            true,
        ))
        .expect("拉更新日志");
        assert!(dto.items.len() > 5, "只拿到 {} 条", dto.items.len());
        assert!(dto.head_sha.is_some() && dto.head_day.is_some());
        assert!(dto.items.iter().any(|item| item.kind == "feature"));
        assert!(dto.muted > 0, "这批提交里应该有维护性提交");
        assert!(dto.fetched_at.len() >= 10);

        let cached =
            tauri::async_runtime::block_on(report(&layout, "eratw-snake-full", None, None, false))
                .expect("读缓存");
        assert_eq!(cached.fetched_at, dto.fetched_at, "第二遍必须走缓存");

        let _ = std::fs::remove_dir_all(&dir);
        eprintln!("{} 条提交，{} 条维护性", dto.items.len(), dto.muted);
    }
}
