//! 工坊搜索（`DESIGN.md` §10.2 的本地索引）。
//!
//! **不引 SQLite**：索引是"源给的一份签名 JSON"，最多万级条目；载进内存做子串匹配，
//! 1 万条一次全扫在毫秒量级，而 SQLite（bundled）会给安装包多背几 MB、还要多一条
//! 打开/迁移/损坏恢复的生命周期。真正的成本在**下载与解压**，不在这一层。
//! 代价是索引不持久化成库：删缓存就靠下一次同步重建——这正好是我们想要的"缓存不是真相"。
//!
//! 排序刻意简单可解释：名字前缀 > 名字包含 > 标签 > 描述；同分按包名。

use std::sync::OnceLock;

use super::index::IndexPackageDto;

/// 一次搜索的上限：UI 只虚拟化几十行，回太多只是浪费 IPC。
const DEFAULT_LIMIT: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) struct Score(u8);

/// 预先把每个包的检索字段小写化。键击搜索每改一个字都会跑一遍匹配，
/// 若每次都在循环里 `to_ascii_lowercase()`，1 万包就是 4–6 万次分配；
/// 这份索引随签名缓存常驻，只在索引重载时构建一次。名字/包 id 每次都要查，
/// 建索引时直接备好；标签与描述按需小写并缓存，避免首查为命中的高优先级
/// 字段白白复制万条描述，后续同一字段仍复用同一份结果。
pub(crate) struct SearchIndex {
    docs: Vec<SearchDoc>,
}

struct SearchDoc {
    name: String,
    id: String,
    tags: OnceLock<Vec<String>>,
    description: OnceLock<String>,
}

impl SearchIndex {
    pub(crate) fn new(packages: &[IndexPackageDto]) -> Self {
        Self {
            docs: packages
                .iter()
                .map(|package| SearchDoc {
                    name: package.name.to_ascii_lowercase(),
                    id: package.id.to_ascii_lowercase(),
                    tags: OnceLock::new(),
                    description: OnceLock::new(),
                })
                .collect(),
        }
    }

    fn score_of(doc: &SearchDoc, package: &IndexPackageDto, needle: &str) -> Option<Score> {
        if doc.name.starts_with(needle) || doc.id.starts_with(needle) {
            return Some(Score(4));
        }
        if doc.name.contains(needle) || doc.id.contains(needle) {
            return Some(Score(3));
        }
        let tags = doc.tags.get_or_init(|| {
            package
                .tags
                .iter()
                .map(|tag| tag.to_ascii_lowercase())
                .collect()
        });
        if tags.iter().any(|tag| tag.contains(needle)) {
            return Some(Score(2));
        }
        let description = doc
            .description
            .get_or_init(|| package.description.to_ascii_lowercase());
        if description.contains(needle) {
            return Some(Score(1));
        }
        None
    }

    /// 在已加载的索引上搜索；`query` 为空 = 全列（按加载顺序）。
    pub(crate) fn search(
        &self,
        packages: &[IndexPackageDto],
        query: &str,
        game_id: Option<&str>,
        kind: Option<&str>,
        limit: Option<usize>,
    ) -> Vec<IndexPackageDto> {
        debug_assert_eq!(packages.len(), self.docs.len());
        let needle = query.trim().to_ascii_lowercase();
        let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, 1000);
        let mut buckets: [Vec<(usize, &IndexPackageDto)>; 5] = Default::default();
        for (position, (package, doc)) in packages.iter().zip(&self.docs).enumerate() {
            if let Some(game) = game_id.filter(|game| !game.is_empty()) {
                if package.game_id != game {
                    continue;
                }
            }
            if let Some(kind) = kind.filter(|kind| !kind.is_empty()) {
                if package.kind != kind {
                    continue;
                }
            }
            let score = if needle.is_empty() {
                Some(Score(0))
            } else {
                Self::score_of(doc, package, &needle)
            };
            if let Some(score) = score {
                buckets[score.0 as usize].push((position, package));
            }
        }
        let rank = |left: &(usize, &IndexPackageDto), right: &(usize, &IndexPackageDto)| {
            left.1
                .id
                .cmp(&right.1.id)
                .then_with(|| right.1.version.cmp(&left.1.version))
                .then_with(|| left.0.cmp(&right.0))
        };
        let mut out = Vec::with_capacity(limit.min(packages.len()));
        for bucket in buckets.iter_mut().rev() {
            let remaining = limit - out.len();
            if remaining == 0 {
                break;
            }
            if bucket.len() > remaining {
                bucket.select_nth_unstable_by(remaining - 1, rank);
                bucket.truncate(remaining);
            }
            bucket.sort_unstable_by(rank);
            out.extend(bucket.iter().map(|(_, package)| (*package).clone()));
        }
        out
    }
}

/// 在已加载的索引上搜索；`query` 为空 = 全列（按加载顺序）。测试用一次性入口。
#[cfg(test)]
pub(crate) fn search(
    packages: &[IndexPackageDto],
    query: &str,
    game_id: Option<&str>,
    kind: Option<&str>,
    limit: Option<usize>,
) -> Vec<IndexPackageDto> {
    let index = SearchIndex::new(packages);
    index.search(packages, query, game_id, kind, limit)
}

/// 装之前才需要的那一条（详情页用；同 id 取最高版本）。
pub(crate) fn find<'a>(
    packages: &'a [IndexPackageDto],
    id: &str,
    version: Option<&str>,
) -> Option<&'a IndexPackageDto> {
    match version {
        Some(version) => packages
            .iter()
            .find(|package| package.id == id && package.version == version),
        None => packages
            .iter()
            .filter(|package| package.id == id)
            .max_by(|left, right| left.version.cmp(&right.version)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(id: &str, name: &str, description: &str, tags: &[&str]) -> IndexPackageDto {
        IndexPackageDto {
            id: id.to_string(),
            name: name.to_string(),
            version: "1.0.0".to_string(),
            kind: "mod".to_string(),
            game_id: "eratw".to_string(),
            description: description.to_string(),
            author: None,
            license: None,
            homepage: None,
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            capabilities: Vec::new(),
            download_url: format!("https://example.invalid/{id}.zip"),
            sha256: "c".repeat(64),
            size: 1,
            load_order: 0,
            requires: Vec::new(),
            conflicts: Vec::new(),
            updated_at: None,
            extra: serde_json::Map::new(),
        }
    }

    /// 风险：搜索结果顺序不稳定，同一 query 两次刷新列表跳动。
    #[test]
    fn search_ranks_name_before_description_and_is_stable() {
        let packages = vec![
            package("koujou", "口上集", "追加口上合集", &["口上"]),
            package("voice", "音声包", "很多口上", &[]),
            package("ui", "界面整备", "配色与字体", &["ui"]),
        ];
        let first = search(&packages, "口上", None, None, None);
        assert_eq!(first[0].id, "koujou", "名字命中排在描述命中之前");
        let second = search(&packages, "口上", None, None, None);
        assert_eq!(
            first.iter().map(|p| p.id.clone()).collect::<Vec<_>>(),
            second.iter().map(|p| p.id.clone()).collect::<Vec<_>>()
        );
        assert_eq!(search(&packages, "", None, None, None).len(), 3);
    }

    /// 性能闸：1 万条全扫必须远低于一帧（这条测试防的是"以后不小心写成 O(n²)"）。
    #[test]
    fn ten_thousand_packages_search_fast() {
        let packages: Vec<IndexPackageDto> = (0..10_000)
            .map(|index| {
                let mut package = package(
                    &format!("pack-{index}"),
                    &format!("包 {index}"),
                    "这是一段描述，用来模拟真实索引里的正文",
                    &["eratw", "口上"],
                );
                package.load_order = index;
                package
            })
            .collect();
        let started = std::time::Instant::now();
        let hits = search(&packages, "口上", Some("eratw"), None, Some(50));
        let elapsed = started.elapsed();
        assert_eq!(hits.len(), 50);
        assert!(
            elapsed < std::time::Duration::from_millis(50),
            "1 万条搜索耗时 {elapsed:?}，超出 50 ms"
        );
    }
}
