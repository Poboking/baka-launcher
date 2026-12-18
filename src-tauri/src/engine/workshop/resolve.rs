//! 依赖、冲突、加载顺序与 `content.lock.json`（`DESIGN.md` §10.3）。
//!
//! 原则：**能解析就给出确定的一组，解析不了就在装之前拒**——不做"先装上再试"，
//! 也不静默降级到某个旧版本。同一份索引 + 同一组已装包 ⇒ 同一份锁文件。
//!
//! 版本语义只实现工坊真正用得到的那一小块：主.次.补 + 预发布后缀，
//! 要求串支持 `*`、精确、`^`、`~`、`>=` `>` `<=` `<` `=`，多个用逗号连成 AND。
//! 不实现 OR、通配符中段、npm 的 `x` 段——包里写了就报"要求串无法解析"，不猜。

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::index::IndexPackageDto;
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::LauncherLayout;

/// 3 = 锁记下装包时那份索引的 `generatedAt`（v2 照读，缺的字段是 `None`）。
pub(crate) const LOCK_SCHEMA: u32 = 3;
const LOCK_FILE: &str = "content.lock.json";
/// 回溯节点上限：正常包图远小于这个数；超了说明图病态，直接拒而不是挂住 UI。
const MAX_NODES: usize = 4096;

/* ------------------------------- 版本 ------------------------------- */

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// 预发布后缀（`-beta.1` 里的 `beta.1`）；空 = 正式版。
    pub pre: String,
}

impl Version {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let (core, pre) = match raw.split_once('-') {
            Some((core, pre)) => (core, pre.to_string()),
            None => (raw, String::new()),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().unwrap_or("0").parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then(self.minor.cmp(&other.minor))
            .then(self.patch.cmp(&other.patch))
            // 有预发布后缀的版本**低于**同号正式版（`1.0.0-beta < 1.0.0`）。
            .then(match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 一条要求（AND 链里的一段）。
#[derive(Debug, Clone)]
enum Clause {
    Any,
    Exact(Version),
    Caret(Version),
    Tilde(Version),
    Gte(Version),
    Gt(Version),
    Lte(Version),
    Lt(Version),
}

#[derive(Debug, Clone)]
pub(crate) struct VersionReq {
    raw: String,
    clauses: Vec<Clause>,
}

impl VersionReq {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let text = if raw.is_empty() { "*" } else { raw };
        let mut clauses = Vec::new();
        for part in text.split(',') {
            let part = part.trim();
            if part.is_empty() || part == "*" {
                clauses.push(Clause::Any);
                continue;
            }
            let (op, rest) = if let Some(rest) = part.strip_prefix(">=") {
                (">=", rest)
            } else if let Some(rest) = part.strip_prefix("<=") {
                ("<=", rest)
            } else if let Some(rest) = part.strip_prefix('>') {
                (">", rest)
            } else if let Some(rest) = part.strip_prefix('<') {
                ("<", rest)
            } else if let Some(rest) = part.strip_prefix('^') {
                ("^", rest)
            } else if let Some(rest) = part.strip_prefix('~') {
                ("~", rest)
            } else if let Some(rest) = part.strip_prefix('=') {
                ("=", rest)
            } else {
                ("=", part)
            };
            let version = Version::parse(rest)?;
            clauses.push(match op {
                ">=" => Clause::Gte(version),
                ">" => Clause::Gt(version),
                "<=" => Clause::Lte(version),
                "<" => Clause::Lt(version),
                "^" => Clause::Caret(version),
                "~" => Clause::Tilde(version),
                _ => Clause::Exact(version),
            });
        }
        Some(Self {
            raw: text.to_string(),
            clauses,
        })
    }

    pub(crate) fn matches(&self, version: &Version) -> bool {
        self.clauses.iter().all(|clause| match clause {
            Clause::Any => true,
            Clause::Exact(want) => version == want,
            // `^1.2.3`：同主版本内不降级（0.x 按次版本收，和 cargo 一致）。
            Clause::Caret(want) => {
                if want.major == 0 {
                    version.major == 0 && version.minor == want.minor && version >= want
                } else {
                    version.major == want.major && version >= want
                }
            }
            // `~1.2.3`：同主.次版本内不降级。
            Clause::Tilde(want) => {
                version.major == want.major && version.minor == want.minor && version >= want
            }
            Clause::Gte(want) => version >= want,
            Clause::Gt(want) => version > want,
            Clause::Lte(want) => version <= want,
            Clause::Lt(want) => version < want,
        })
    }

    pub(crate) fn raw(&self) -> &str {
        &self.raw
    }
}

/* ------------------------------- 锁文件 ------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LockPackageDto {
    pub id: String,
    pub version: String,
    pub sha256: String,
    pub load_order: i64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// 从哪个源装的；锁是唯一真相，来源也留在真相里。
    #[serde(default)]
    pub source_id: String,
    /// 验签通过后才知道的签名者 id；旧锁没有这一项，读回来是空串。
    #[serde(default)]
    pub signer: String,
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentLockDto {
    pub schema_version: u32,
    pub instance_id: String,
    pub resolved_at: String,
    /// 这一次解析用的索引是哪一版（`index.json` 的 `generatedAt`）。
    ///
    /// 只做记录，不参与判定：事后要能回答"这个包是从哪一天的清单里挑出来的"，
    /// 否则索引一换，谁都不知道装进去的版本当时算不算新。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_generated_at: Option<String>,
    #[serde(default)]
    pub packages: Vec<LockPackageDto>,
}

pub(crate) fn lock_path(layout: &LauncherLayout, instance_id: &str) -> LauncherResult<PathBuf> {
    Ok(layout.instance_root(instance_id)?.join(LOCK_FILE))
}

pub(crate) fn read_lock(
    layout: &LauncherLayout,
    instance_id: &str,
) -> LauncherResult<Option<ContentLockDto>> {
    let path = lock_path(layout, instance_id)?;
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = std::fs::read(&path).map_err(|err| io_failure("读取内容锁", &path, &err))?;
    let lock: ContentLockDto = serde_json::from_slice(&bytes)
        .map_err(|err| internal("内容锁无法解析").detail(err.to_string()))?;
    // 只拒绝"比我新"的锁；旧版本靠 serde 默认值补齐，不需要改写文件。
    if lock.schema_version > LOCK_SCHEMA {
        return Err(
            LauncherErrorDto::new(ErrorCode::SchemaUnsupported, "内容锁版本不受支持")
                .detail(format!("读到 {}", lock.schema_version)),
        );
    }
    Ok(Some(lock))
}

pub(crate) fn write_lock(
    layout: &LauncherLayout,
    instance_id: &str,
    lock: &ContentLockDto,
) -> LauncherResult<()> {
    let path = lock_path(layout, instance_id)?;
    let bytes = serde_json::to_vec_pretty(lock)
        .map_err(|err| internal("序列化内容锁失败").detail(err.to_string()))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &bytes).map_err(|err| io_failure("写入内容锁", &tmp, &err))?;
    std::fs::rename(&tmp, &path).map_err(|err| io_failure("替换内容锁", &path, &err))
}

/* ------------------------------- 解析 ------------------------------- */

fn fail(message: &str, detail: String) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::PluginDependency, message).detail(detail)
}

struct Graph<'a> {
    by_id: BTreeMap<&'a str, Vec<&'a IndexPackageDto>>,
}

impl<'a> Graph<'a> {
    fn new(index: &'a [IndexPackageDto]) -> Self {
        let mut by_id: BTreeMap<&str, Vec<&IndexPackageDto>> = BTreeMap::new();
        for package in index {
            by_id.entry(package.id.as_str()).or_default().push(package);
        }
        for versions in by_id.values_mut() {
            // 高版本优先：同一个 id 先在最新版上试，失败再往下降。
            versions.sort_by(|a, b| {
                match (Version::parse(&b.version), Version::parse(&a.version)) {
                    (Some(left), Some(right)) => left.cmp(&right),
                    _ => a.version.cmp(&b.version).reverse(),
                }
            });
        }
        Self { by_id }
    }

    fn conflicts(
        &self,
        candidate: &IndexPackageDto,
        selected: &BTreeMap<&str, &'a IndexPackageDto>,
    ) -> Option<String> {
        for other in selected.values() {
            if candidate.conflicts.iter().any(|id| id == &other.id) {
                return Some(format!("{} 与 {} 声明冲突", candidate.id, other.id));
            }
            if other.conflicts.iter().any(|id| id == &candidate.id) {
                return Some(format!("{} 与 {} 声明冲突", other.id, candidate.id));
            }
        }
        None
    }
}

/// 解析一组"要装什么"：返回**按加载顺序排好**的锁包列表。
///
/// `wanted` 是玩家勾选的包 id；已装包（`installed`）不参与解析，只用来在结果里保留
/// 它们的顺序与启用状态——解析器不替玩家决定"顺手升级别人"。
pub(crate) fn resolve(
    index: &[IndexPackageDto],
    wanted: &[String],
) -> LauncherResult<Vec<LockPackageDto>> {
    let graph = Graph::new(index);
    let mut selected: BTreeMap<&str, &IndexPackageDto> = BTreeMap::new();
    let mut problem: Option<LauncherErrorDto> = None;

    let mut pending: Vec<(String, VersionReq, String)> = Vec::new();
    for id in wanted {
        pending.push((
            id.clone(),
            VersionReq::parse("*").expect("通配要求"),
            "玩家选择".to_string(),
        ));
    }
    // 深度优先 + 回溯：先把最急的一条要求钉死，冲突就退回去换下一个版本。
    let mut nodes = 0usize;
    // 当前展开栈：栈内 id 再次被要求就是依赖环（A↔B 这类互依），必须在建任务前拒。
    let mut stack = Vec::new();
    if !solve(
        &graph,
        &mut selected,
        &pending,
        &mut nodes,
        &mut problem,
        &mut stack,
    ) {
        return Err(
            problem.unwrap_or_else(|| fail("依赖无法满足", "解析器没有找到可行组合".to_string()))
        );
    }

    let mut packages: Vec<LockPackageDto> = selected
        .values()
        .map(|package| LockPackageDto {
            id: package.id.clone(),
            version: package.version.clone(),
            sha256: package.sha256.to_ascii_lowercase(),
            load_order: package.load_order,
            enabled: true,
            // 解析只认索引内容，不认来源：源与签名者由安装编排在验签后补上。
            source_id: String::new(),
            signer: String::new(),
        })
        .collect();
    packages.sort_by(|a, b| a.load_order.cmp(&b.load_order).then(a.id.cmp(&b.id)));
    if packages.is_empty() {
        return Err(fail("没有选中任何包", "wanted 为空".to_string()));
    }
    Ok(packages)
}

fn solve<'a>(
    graph: &Graph<'a>,
    selected: &mut BTreeMap<&'a str, &'a IndexPackageDto>,
    pending: &[(String, VersionReq, String)],
    nodes: &mut usize,
    problem: &mut Option<LauncherErrorDto>,
    stack: &mut Vec<String>,
) -> bool {
    *nodes += 1;
    if *nodes > MAX_NODES {
        problem.get_or_insert_with(|| fail("依赖图过于复杂", format!("超过 {MAX_NODES} 个节点")));
        return false;
    }
    let Some(((id, req, from), rest)) = pending.split_first() else {
        return true;
    };

    // 依赖环：要求的 id 正在当前展开栈上（A→B→A）。已选短路在这之后，
    // 否则环会被"已选且版本匹配"静默吞掉，装完才在运行期炸。
    if stack.contains(id) {
        let chain = stack
            .iter()
            .cloned()
            .chain(std::iter::once(id.clone()))
            .collect::<Vec<_>>()
            .join(" → ");
        problem.get_or_insert_with(|| fail("循环依赖", format!("依赖链绕回自身：{chain}")));
        return false;
    }

    if let Some(chosen) = selected.get(id.as_str()) {
        let version = Version::parse(&chosen.version);
        let ok = version.as_ref().map(|v| req.matches(v)).unwrap_or(false);
        if ok {
            return solve(graph, selected, rest, nodes, problem, stack);
        }
        problem.get_or_insert_with(|| {
            fail(
                "依赖版本不满足",
                format!("{from} 要 {id} {}，已选 {}", req.raw(), chosen.version),
            )
        });
        return false;
    }

    let Some(versions) = graph.by_id.get(id.as_str()) else {
        problem.get_or_insert_with(|| {
            fail(
                "缺少依赖",
                format!("{from} 要 {id} {}，索引里没有这个包", req.raw()),
            )
        });
        return false;
    };

    let mut tried = 0usize;
    for candidate in versions {
        let Some(version) = Version::parse(&candidate.version) else {
            continue;
        };
        if !req.matches(&version) {
            continue;
        }
        tried += 1;
        if let Some(reason) = graph.conflicts(candidate, selected) {
            problem.get_or_insert_with(|| fail("包冲突", reason));
            continue;
        }
        // 循环依赖：候选的依赖里绕回自己，直接跳过这一版（不是全局失败）。
        if candidate.requires.iter().any(|need| need.id == *id) {
            problem.get_or_insert_with(|| fail("循环依赖", format!("{} 依赖自己", candidate.id)));
            continue;
        }
        selected.insert(candidate.id.as_str(), candidate);
        stack.push(candidate.id.clone());
        let mut next: Vec<(String, VersionReq, String)> = rest.to_vec();
        for need in &candidate.requires {
            let Some(need_req) = VersionReq::parse(&need.version) else {
                problem.get_or_insert_with(|| {
                    fail(
                        "依赖要求无法解析",
                        format!("{} 要 {} {}", candidate.id, need.id, need.version),
                    )
                });
                stack.pop();
                selected.remove(candidate.id.as_str());
                return false;
            };
            next.push((need.id.clone(), need_req, candidate.id.clone()));
        }
        if solve(graph, selected, &next, nodes, problem, stack) {
            stack.pop();
            return true;
        }
        stack.pop();
        selected.remove(candidate.id.as_str());
    }
    if tried == 0 {
        let available: Vec<&str> = versions.iter().map(|p| p.version.as_str()).collect();
        problem.get_or_insert_with(|| {
            fail(
                "版本不满足",
                format!(
                    "{from} 要 {id} {}，源里只有 [{}]",
                    req.raw(),
                    available.join("、")
                ),
            )
        });
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(id: &str, version: &str, order: i64, requires: &[(&str, &str)]) -> IndexPackageDto {
        IndexPackageDto {
            id: id.to_string(),
            name: id.to_string(),
            version: version.to_string(),
            kind: "mod".to_string(),
            game_id: "eratw".to_string(),
            description: String::new(),
            author: None,
            license: None,
            homepage: None,
            tags: Vec::new(),
            capabilities: Vec::new(),
            download_url: format!("https://example.invalid/{id}-{version}.zip"),
            sha256: "b".repeat(64),
            size: 1,
            load_order: order,
            requires: requires
                .iter()
                .map(|(id, version)| super::super::index::IndexRequirementDto {
                    id: id.to_string(),
                    version: version.to_string(),
                })
                .collect(),
            conflicts: Vec::new(),
            updated_at: None,
            extra: serde_json::Map::new(),
        }
    }

    /// 风险：依赖取到不满足范围的版本还照装，游戏起来就是一堆 ERB 报错。
    #[test]
    fn requirements_pick_the_highest_satisfying_version() {
        let index = vec![
            package("core", "1.0.0", 0, &[]),
            package("core", "1.4.2", 0, &[]),
            package("core", "2.0.0", 0, &[]),
            package("voices", "1.0.0", 10, &[("core", "^1.2")]),
        ];
        let picked = resolve(&index, &["voices".to_string()]).expect("可解析");
        let core = picked.iter().find(|p| p.id == "core").expect("带上 core");
        assert_eq!(
            core.version, "1.4.2",
            "2.0.0 不满足 ^1.2，1.4.2 是最高可行版"
        );
        assert_eq!(picked.last().unwrap().id, "voices", "loadOrder 大的在后");
    }

    /// 风险：缺依赖就此装上，玩家只会在启动后看到一个具体错误，且不知道缺什么。
    #[test]
    fn missing_dependency_is_refused_before_install() {
        let index = vec![package("voices", "1.0.0", 1, &[("core", "^1.2")])];
        let err = resolve(&index, &["voices".to_string()]).expect_err("缺依赖必须拒");
        assert_eq!(err.code, ErrorCode::PluginDependency.as_str());
        assert!(err.message.contains("缺少依赖"), "{}", err.message);
    }

    /// 风险：范围永远满足不了的组合被"尽力而为"放过去，装完才知道坏了。
    #[test]
    fn unsatisfiable_range_is_refused() {
        let index = vec![
            package("core", "1.0.0", 0, &[]),
            package("voices", "1.0.0", 1, &[("core", ">=9.0")]),
        ];
        let err = resolve(&index, &["voices".to_string()]).expect_err("版本不满足必须拒");
        assert!(err.message.contains("版本不满足"), "{}", err.message);
        assert_eq!(err.code, ErrorCode::PluginDependency.as_str());
    }

    /// 风险：声明冲突的两个包一起装，运行期谁覆盖谁不可预测。
    #[test]
    fn declared_conflicts_are_refused() {
        let mut a = package("voices-a", "1.0.0", 1, &[]);
        a.conflicts = vec!["voices-b".to_string()];
        let index = vec![a, package("voices-b", "1.0.0", 2, &[])];
        let err = resolve(&index, &["voices-a".to_string(), "voices-b".to_string()])
            .expect_err("冲突必须拒");
        assert!(err.message.contains("冲突"), "{}", err.message);
    }

    /// 风险：A↔B 互依环被"已选短路"静默放行，装完运行期才炸；DESIGN §10.3 要求解析期拒环。
    #[test]
    fn mutual_dependency_cycle_is_refused() {
        let a = package("cyc-a", "1.0.0", 1, &[("cyc-b", "*")]);
        let b = package("cyc-b", "1.0.0", 2, &[("cyc-a", "*")]);
        let index = vec![a, b];
        let err = resolve(&index, &["cyc-a".to_string()]).expect_err("互依环必须在建任务前拒");
        assert_eq!(err.code, ErrorCode::PluginDependency.as_str());
        assert!(err.message.contains("循环依赖"), "{}", err.message);
    }

    /// 风险：三环 A→B→C→A 同样不能漏网（展开栈检测覆盖任意长度环）。
    #[test]
    fn longer_dependency_cycle_is_refused() {
        let a = package("cyc3-a", "1.0.0", 1, &[("cyc3-b", "*")]);
        let b = package("cyc3-b", "1.0.0", 2, &[("cyc3-c", "*")]);
        let c = package("cyc3-c", "1.0.0", 3, &[("cyc3-a", "*")]);
        let index = vec![a, b, c];
        let err = resolve(&index, &["cyc3-a".to_string()]).expect_err("三环必须拒");
        assert!(err.message.contains("循环依赖"), "{}", err.message);
    }

    /// 版本序：预发布低于正式版；`~` 只收同主次。
    #[test]
    fn version_ordering_and_ranges() {
        let beta = Version::parse("1.0.0-beta").unwrap();
        let stable = Version::parse("1.0.0").unwrap();
        assert!(beta < stable);
        assert!(VersionReq::parse("~1.0.0")
            .unwrap()
            .matches(&Version::parse("1.0.9").unwrap()));
        assert!(!VersionReq::parse("~1.0.0")
            .unwrap()
            .matches(&Version::parse("1.1.0").unwrap()));
        assert!(VersionReq::parse(">=1.0,<2")
            .unwrap()
            .matches(&Version::parse("1.9.9").unwrap()));
        assert!(!VersionReq::parse(">=1.0,<2")
            .unwrap()
            .matches(&Version::parse("2.0.0").unwrap()));
        assert!(VersionReq::parse("").unwrap().matches(&beta));
    }
}
