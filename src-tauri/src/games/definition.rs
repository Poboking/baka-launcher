//! `games/<id>.json`：游戏定义，游戏知识的唯一成文处。
//!
//! 三条硬约束：
//! 1. **编译期嵌入**（`include_str!`）：启动零 IO、零扫盘、零联网，符合 §13 启动预算；
//! 2. **落地前自检**：根路径必须相对且无 `..`、包类型必须已知、驱动 id 必须自洽，
//!    坏定义一律 fail-closed（宁可这个游戏不可用，也不带着半懂的定义去写盘）；
//! 3. **只写盘上事实**：候选可执行体、目录布局、运行时、目录清单条目。
//!    任何"eraTW 才有的行为分支"都不许出现在这里——那是驱动的事，不是定义的事。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::engine::paths;

/// 内容包类型白名单（P5-0 冻结前的宽松集合，与 `src/lib/era.ts` 的声明同源）。
pub const KNOWN_PACK_KINDS: [&str; 6] = ["script", "mod", "patch", "data", "resource", "plugin"];

/* ------------------------------- 形状 ------------------------------- */

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameDefinition {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub executable: ExecutableRule,
    pub layout: LayoutRule,
    pub runtime: RuntimeRule,
    #[serde(default)]
    pub install: InstallRule,
    #[serde(default)]
    pub catalog: Option<CatalogRule>,
}

/// 安装期布局规则（只写盘上事实，不写游戏行为分支）：
/// - `basePrefix`：解包后把整棵游戏树包进这个前缀目录（如 EraUma 的 `game/`）；
/// - `executableFromRuntime`：可执行体由运行时包提供，游戏目录里没有 exe，
///   安装时不要探测/注入内置引擎。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallRule {
    #[serde(default)]
    pub base_prefix: Option<String>,
    #[serde(default)]
    pub executable_from_runtime: bool,
    /// 官方发行包是加密 7z 时的解压密码（公开口令，只用于本游戏官方包）。
    #[serde(default)]
    pub archive_password: Option<String>,
}

/// 根层候选可执行体的识别规则：前缀 / 后缀决定"哪些算候选"，
/// `known` 决定"哪些档位已知"（顺序即展示顺序）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutableRule {
    pub prefix: String,
    pub suffix: String,
    /// 候选 id 前缀（`eratw-lazyloading-x64` 的 `eratw`）。
    #[serde(default)]
    pub id_prefix: String,
    #[serde(default)]
    pub known: Vec<KnownExecutable>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownExecutable {
    pub id: String,
    pub file: String,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutRule {
    #[serde(default)]
    pub save_roots: Vec<RootRule>,
    #[serde(default)]
    pub content_roots: Vec<RootRule>,
}

/// 一个目录根（存档根 / 内容根）。宿主只读 `id` / `relativePath` / `accepts` /
/// `writableInShared`，其余字段原样透传给实例清单。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RootRule {
    pub id: String,
    #[serde(default)]
    pub label: String,
    pub relative_path: String,
    /// 存档根的格式标记（`emuera`）；内容根不用。
    #[serde(default)]
    pub format: Option<String>,
    /// 内容根接受的内容包类型；空 = 不接受任何包。
    #[serde(default)]
    pub accepts: Vec<String>,
    #[serde(default)]
    pub writable_in_shared: bool,
    /// 内容根的落盘合并方式。空 = 普通覆盖；`csv-rows` = 按物理行追加并去重。
    #[serde(default)]
    pub merge_mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeRule {
    pub default: String,
    #[serde(default)]
    pub drivers: Vec<String>,
    /// 钉死的运行时版本（`None` = 用本机已装的最新/直接声明）；EraUma 钉 5.1.0。
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogRule {
    pub entry_id: String,
}

/* ------------------------------- 注册表 ------------------------------- */

/// 内嵌定义表。新增游戏只加一行（`include_str!` 编译期校验文件存在）。
const EMBEDDED: &[(&str, &str)] = &[
    ("eratw", include_str!("eratw.json")),
    ("emuera", include_str!("emuera.json")),
    ("erauma", include_str!("erauma.json")),
    ("eraazurlane", include_str!("eraazurlane.json")),
    ("eramaoured", include_str!("eramaoured.json")),
    ("mistera", include_str!("mistera.json")),
];

static REGISTRY: OnceLock<Result<BTreeMap<String, GameDefinition>, String>> = OnceLock::new();

fn parse_all() -> Result<BTreeMap<String, GameDefinition>, String> {
    let mut out = BTreeMap::new();
    for (file_stem, raw) in EMBEDDED {
        let def: GameDefinition = serde_json::from_str(raw)
            .map_err(|err| format!("游戏定义 games/{file_stem}.json 解析失败：{err}"))?;
        validate(&def).map_err(|err| format!("游戏定义 games/{file_stem}.json 不可用：{err}"))?;
        if def.id != *file_stem {
            return Err(format!(
                "游戏定义文件名与 id 不一致：games/{file_stem}.json 里写的是 `{}`",
                def.id
            ));
        }
        if out.insert(def.id.clone(), def).is_some() {
            return Err(format!("游戏定义 id 重复：{file_stem}"));
        }
    }
    if out.is_empty() {
        return Err("没有任何游戏定义".to_string());
    }
    Ok(out)
}

/// 全部定义（只解析一次；失败结果同样缓存，不反复读盘）。
pub fn all() -> Result<&'static BTreeMap<String, GameDefinition>, String> {
    REGISTRY
        .get_or_init(parse_all)
        .as_ref()
        .map_err(Clone::clone)
}

/// 按 id 取定义；未知 id 是错误，不是"用默认值"。
pub fn get(id: &str) -> Result<&'static GameDefinition, String> {
    all()?
        .get(id)
        .ok_or_else(|| format!("未知的游戏定义：{id}"))
}

/* ------------------------------- 自检 ------------------------------- */

fn valid_token(raw: &str) -> bool {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    raw.len() <= 64
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// 定义自检：**只判"能不能安全落地"**，不判产品偏好。
pub fn validate(def: &GameDefinition) -> Result<(), String> {
    if def.schema_version != 1 {
        return Err(format!("schemaVersion 只认 1，读到 {}", def.schema_version));
    }
    if !valid_token(&def.id) {
        return Err(format!("id 形状非法：{}", def.id));
    }
    if def.name.trim().is_empty() {
        return Err("name 不能为空".to_string());
    }
    let exec = &def.executable;
    if exec.prefix.trim().is_empty() {
        return Err("executable.prefix 不能为空".to_string());
    }
    if !exec.suffix.starts_with('.') || exec.suffix.len() < 2 {
        return Err(format!("executable.suffix 必须是扩展名：{}", exec.suffix));
    }
    let suffix = exec.suffix.to_ascii_lowercase();
    let mut known_ids = BTreeSet::new();
    let mut recommended = 0;
    for known in &exec.known {
        if !valid_token(&known.id) {
            return Err(format!("候选 id 形状非法：{}", known.id));
        }
        if !known_ids.insert(known.id.to_ascii_lowercase()) {
            return Err(format!("候选 id 重复：{}", known.id));
        }
        let file = known.file.to_ascii_lowercase();
        // 只要求"根层文件名 + 该扩展名"。引擎被作者改名（`eraQueenA+.exe`、`EraSQN.exe`）
        // 是常态，强制 `emuera*` 前缀会让这类游戏连定义都写不进去 —— 曾经就是这样，
        // 于是它们被塞了一份外来兜底引擎。前缀只用于自动发现，不用于限定已知档位。
        if !file.ends_with(&suffix) {
            return Err(format!(
                "候选 {} 的扩展名与识别规则不符（{suffix}）",
                known.file
            ));
        }
        if file.contains('/') || file.contains('\\') {
            return Err(format!("候选必须是根层文件名：{}", known.file));
        }
        if known.recommended {
            recommended += 1;
        }
    }
    if recommended > 1 {
        return Err("recommended 至多一个".to_string());
    }
    check_roots("saveRoots", &def.layout.save_roots, false)?;
    check_roots("contentRoots", &def.layout.content_roots, true)?;
    if def.runtime.drivers.is_empty() {
        return Err("runtime.drivers 不能为空".to_string());
    }
    if !def.runtime.drivers.contains(&def.runtime.default) {
        return Err(format!(
            "runtime.default `{}` 不在 drivers 里",
            def.runtime.default
        ));
    }
    if let Some(catalog) = def.catalog.as_ref() {
        if catalog.entry_id.trim().is_empty() {
            return Err("catalog.entryId 不能为空".to_string());
        }
    }
    if let Some(prefix) = def.install.base_prefix.as_deref() {
        let normalized = paths::normalize_relative(prefix)
            .map_err(|err| format!("install.basePrefix 不可用：{}", err.message))?;
        if normalized.is_empty() || normalized == "." {
            return Err("install.basePrefix 不能指向游戏根自己".to_string());
        }
    }
    if def.install.executable_from_runtime && def.runtime.version.is_none() {
        // 外部运行时没有内置兜底，钉版本是“装错版本就跑不起来”的防线。
        return Err("install.executableFromRuntime 必须同时声明 runtime.version".to_string());
    }
    if let Some(password) = def.install.archive_password.as_deref() {
        if password.is_empty() || password.len() > 256 || password.chars().any(char::is_control) {
            return Err("install.archivePassword 形状非法".to_string());
        }
    }
    Ok(())
}

fn check_roots(what: &str, roots: &[RootRule], content: bool) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    for root in roots {
        if !valid_token(&root.id) {
            return Err(format!("{what} 的 id 形状非法：{}", root.id));
        }
        if !ids.insert(root.id.to_ascii_lowercase()) {
            return Err(format!("{what} 的 id 重复：{}", root.id));
        }
        // 复用宿主同一把闸：相对、无 `..`、无盘符、无控制字符。
        let normalized = paths::normalize_relative(&root.relative_path)
            .map_err(|err| format!("{what}/{} 路径不可用：{}", root.id, err.message))?;
        if normalized.is_empty() || normalized == "." {
            return Err(format!("{what}/{} 不能指向游戏根自己", root.id));
        }
        if content {
            if root.accepts.is_empty() {
                return Err(format!("{what}/{} 必须声明 accepts", root.id));
            }
            for kind in &root.accepts {
                if !KNOWN_PACK_KINDS.contains(&kind.as_str()) {
                    return Err(format!("{what}/{} 的 accepts 含未知类型 {kind}", root.id));
                }
            }
            if let Some(mode) = root.merge_mode.as_deref() {
                if mode != "csv-rows" {
                    return Err(format!("{what}/{} 的 mergeMode 未知：{mode}", root.id));
                }
            }
        } else if root.merge_mode.is_some() {
            return Err(format!("{what}/{} 是存档根，不能声明 mergeMode", root.id));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 风险：内嵌定义写坏（路径逃逸 / 未知包类型）在运行时才炸，玩家看到的是"游戏不可用"。
    #[test]
    fn embedded_definitions_are_valid() {
        let all = all().expect("内嵌定义必须自洽");
        assert!(all.contains_key("eratw"));
        let eratw = all.get("eratw").unwrap();
        assert_eq!(eratw.runtime.default, "emuera");
        assert!(eratw
            .layout
            .content_roots
            .iter()
            .any(|root| root.id == "erb" && root.relative_path == "ERB"));
        assert!(eratw
            .layout
            .save_roots
            .iter()
            .any(|root| root.id == "saves" && root.relative_path == "sav"));
    }

    /// 风险：定义里出现 `..` 或绝对路径，把实例写域带出游戏根。
    #[test]
    fn traversal_in_definition_is_rejected() {
        let mut def = get("eratw").expect("内置定义").clone();
        def.layout.content_roots[0].relative_path = "../../etc".to_string();
        let err = validate(&def).expect_err("逃逸路径必须拒");
        assert!(err.contains("路径不可用"), "{err}");

        def.layout.content_roots[0].relative_path = "C:\\Windows".to_string();
        assert!(validate(&def).is_err(), "绝对路径必须拒");
    }

    /// 风险：未知内容包类型被写进 accepts，计划阶段反而放行不该装的包。
    #[test]
    fn unknown_pack_kind_is_rejected() {
        let mut def = get("eratw").expect("内置定义").clone();
        def.layout.content_roots[0].accepts.push("exe".to_string());
        let err = validate(&def).expect_err("未知类型必须拒");
        assert!(err.contains("未知类型"), "{err}");
    }

    /// 风险：候选表与识别规则脱节，探测永远返回空列表（玩家看到"没有可执行体"）。
    #[test]
    fn known_executables_follow_rule() {
        let def = get("eratw").expect("内置定义");
        assert!(!def.executable.known.is_empty());
        assert_eq!(
            def.executable
                .known
                .iter()
                .filter(|known| known.recommended)
                .count(),
            1,
            "必须有且只有一个推荐档位"
        );
    }

    #[test]
    fn unknown_game_is_an_error() {
        assert!(get("kotera-not-installed").is_err());
    }
}
