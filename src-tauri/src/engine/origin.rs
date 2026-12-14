//! **安装来源记录**：这个实例装上的是哪一版、从哪条清单条目来。
//!
//! 为什么要有它：实例目录里只有文件，文件不记得自己从哪个 URL、哪个 commit 下来。
//! 没有这份记录，「检查更新」只能靠猜（比对修改时间、比体积），而猜错的代价是
//! 让玩家重装一个其实没变的 900 MB 包，或者以为不用更新。
//!
//! 只写实例目录下的一个 JSON：不碰游戏文件、不动 `schemaVersion`（它不是实例身份，
//! 是事后补的一条旁注；老实例没有它时「检查更新」明确说"无法检查"）。

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::catalog::CatalogEntryDto;

pub const ORIGIN_FILE: &str = "origin.json";
const ORIGIN_SCHEMA: u32 = 1;

/// 一个包的指纹：装的时候下载的是哪个地址、内容是什么。
///
/// 两项都要：GitHub 源的 URL 里嵌着 commit，作者重推代码就是新 URL 同样的 sha1 可能变；
/// 而纯 CDN 源的 URL 稳定，只有 sha1 会变。只比一项就会漏掉另一类更新。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartFingerprint {
    pub url: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub into: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OriginDto {
    pub schema_version: u32,
    pub entry_id: String,
    pub entry_name: String,
    pub parts: Vec<PartFingerprint>,
    pub installed_at: String,
}

/// 检查更新的结论。字符串而不是枚举：它直接进 IPC，前端按这几个词查文案。
pub const LATEST: &str = "latest";
pub const OUTDATED: &str = "outdated";
pub const UNKNOWN: &str = "unknown";
pub const GONE: &str = "gone";

impl OriginDto {
    /// 从清单条目生成记录。`parts` 为空（单包条目）时退回 `download_url` + `sha1`，
    /// 和安装时实际下载的东西保持一致。
    pub fn of(entry: &CatalogEntryDto, installed_at: String) -> Self {
        Self {
            schema_version: ORIGIN_SCHEMA,
            entry_id: entry.id.clone(),
            entry_name: entry.name.clone(),
            parts: fingerprints_of(entry),
            installed_at,
        }
    }
}

pub fn path_of(instance_dir: &Path) -> std::path::PathBuf {
    instance_dir.join(ORIGIN_FILE)
}

/// 读来源记录；没有或读不动都是 `None`（老实例、手改坏的 JSON）。
///
/// 「检查更新」能接受"不知道"，但不能接受"猜"。
pub fn read(instance_dir: &Path) -> Option<OriginDto> {
    let text = std::fs::read_to_string(path_of(instance_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 写来源记录。**失败不报错**：它只是旁注，安装本身已经成功了，
/// 为了写不进一条旁注而让整条安装失败是本末倒置。
pub fn write(instance_dir: &Path, origin: &OriginDto) {
    let Ok(text) = serde_json::to_string_pretty(origin) else {
        return;
    };
    if let Err(err) = std::fs::write(path_of(instance_dir), text) {
        eprintln!(
            "[launcher] 安装来源记录写入失败（不影响游戏）：{}：{err}",
            instance_dir.display()
        );
    }
}

/// 比对：这份记录对应的版本，和清单上现在这一条，是不是同一个。
///
/// 保守取向：任何一处对不上都算"有新版本"。误报更新的代价是玩家多看一眼，
/// 漏报的代价是他一直玩着半年前的版本还以为是最新的。
pub fn verdict(origin: &OriginDto, entry: &CatalogEntryDto) -> &'static str {
    if origin.parts == fingerprints_of(entry) {
        LATEST
    } else {
        OUTDATED
    }
}

fn fingerprints_of(entry: &CatalogEntryDto) -> Vec<PartFingerprint> {
    if entry.parts.is_empty() {
        return entry
            .download_url
            .as_ref()
            .map(|url| {
                vec![PartFingerprint {
                    url: url.clone(),
                    sha1: entry.sha1.clone(),
                    into: None,
                }]
            })
            .unwrap_or_default();
    }
    entry
        .parts
        .iter()
        .map(|part| PartFingerprint {
            url: part.url.clone(),
            sha1: part.sha1.clone(),
            into: part.into.clone(),
        })
        .collect()
}

/// 把清单条目记到实例目录；实例目录不在就跳过（不该为了旁注去建目录）。
pub fn record(instance_dir: &Path, entry: &CatalogEntryDto) -> LauncherResult<()> {
    if !instance_dir.is_dir() {
        return Err(
            LauncherErrorDto::new(ErrorCode::InstanceNotFound, "实例目录不存在")
                .detail(instance_dir.display().to_string()),
        );
    }
    write(
        instance_dir,
        &OriginDto::of(entry, crate::engine::iso_now()),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::catalog::CatalogPartDto;

    fn entry(parts: Vec<CatalogPartDto>, url: Option<&str>, sha1: Option<&str>) -> CatalogEntryDto {
        CatalogEntryDto {
            id: "eratw-snake-full".to_string(),
            name: "eraTW 画蛇添足".to_string(),
            version: None,
            author: None,
            description: String::new(),
            file_name: None,
            size: None,
            updated_at: Some("2026-11-17".to_string()),
            download_url: url.map(str::to_string),
            sha1: sha1.map(str::to_string),
            commit_url: None,
            parts,
            lang: None,
        }
    }

    fn part(url: &str, sha1: &str, into: Option<&str>) -> CatalogPartDto {
        CatalogPartDto {
            url: url.to_string(),
            sha1: Some(sha1.to_string()),
            into: into.map(str::to_string),
            label: None,
        }
    }

    #[test]
    fn same_parts_read_as_latest() {
        // 风险：把"没变"读成"有新版本"，会让玩家为一个 900 MB 的包白跑一遍下载。
        let code = part("https://example/archive/abc.zip", "111", None);
        let media = part("https://example/assets.zip", "222", Some("resources"));
        let current = entry(vec![code.clone(), media.clone()], None, None);
        let origin = OriginDto::of(&current, "2026-11-18T00:00:00Z".to_string());
        assert_eq!(verdict(&origin, &current), LATEST);
    }

    #[test]
    fn commit_bump_in_url_reads_as_outdated() {
        // 风险：作者重推了代码（URL 里的 commit 变了、sha1 还没同步更新），却被判成最新。
        let before = entry(
            vec![part("https://example/archive/aaa.zip", "111", None)],
            None,
            None,
        );
        let after = entry(
            vec![part("https://example/archive/bbb.zip", "111", None)],
            None,
            None,
        );
        let origin = OriginDto::of(&before, "2026-11-18T00:00:00Z".to_string());
        assert_eq!(verdict(&origin, &after), OUTDATED);
    }

    #[test]
    fn single_package_entry_falls_back_to_download_url() {
        // 风险：单包条目（没有 parts）记录成空指纹，任何清单都被判成"有新版本"。
        let single = entry(Vec::new(), Some("https://example/game.zip"), Some("333"));
        let origin = OriginDto::of(&single, "2026-11-18T00:00:00Z".to_string());
        assert_eq!(origin.parts.len(), 1);
        assert_eq!(verdict(&origin, &single), LATEST);
    }

    #[test]
    fn read_of_missing_or_broken_file_is_unknown() {
        // 风险：老实例没有来源文件时报错，把详情页变成一张错误面。
        let dir = std::env::temp_dir().join(format!(
            "baka-origin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(read(&dir).is_none());
        std::fs::write(path_of(&dir), "{ 这不是 json").unwrap();
        assert!(read(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}