//! 补丁资源（`category = "patch"`）的通用落点识别。
//!
//! 网盘补丁没有统一规范：可能按 ERA 标准目录打包、可能散装脚本/图片、可能多层包装、
//! 可能同时塞入多个版本。这里的原则是**能确定才自动装**：
//!
//! 1. 出现 `ERB` / `CSV` / `resources` / `plugins` / `sound` / `font` 目录锚点时按锚点落位；
//! 2. 散装脚本按「现有文件路径 → 唯一文件名 → 函数重合度」识别覆盖目标，新脚本按原相对路径放进 ERB；
//! 3. 散装素材按「现有文件路径/唯一文件名 → 既有子目录 → 原相对路径」识别；
//! 4. 多版本目录按目录名线索（正式/测试、蛇版/原版、PC/手机、适配版本）打分选一套，不把多套叠装；
//! 5. 可执行文件/安装脚本、完整游戏分支、根目录配置、只覆盖现有文件少量函数的脚本等
//!    无法安全判断的情况一律返回 `Manual`，由调用方保留压缩包与解压目录让玩家手动安装。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::core::error::LauncherResult;

#[derive(Debug, Clone)]
pub(crate) struct PatchRoot {
    pub id: String,
    pub relative_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PatchFile {
    pub root_id: String,
    pub relative: String,
    pub source_path: PathBuf,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PatchPlan {
    Ready {
        files: Vec<PatchFile>,
        skipped: usize,
    },
    Manual {
        reason: String,
    },
}

pub(crate) struct PatchRequest<'a> {
    pub game_root: &'a Path,
    pub roots: &'a [PatchRoot],
    pub resource_name: &'a str,
    pub resource_summary: &'a str,
    pub game_type: &'a str,
    pub game_version: &'a str,
}

/* ------------------------------ 目录逻辑 ------------------------------ */

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Logical {
    Erb,
    Csv,
    Resources,
    Plugins,
    Sound,
    Font,
}

const LOGICAL_ROOTS: [Logical; 6] = [
    Logical::Erb,
    Logical::Csv,
    Logical::Resources,
    Logical::Plugins,
    Logical::Sound,
    Logical::Font,
];

impl Logical {
    fn key(self) -> &'static str {
        match self {
            Self::Erb => "ERB",
            Self::Csv => "CSV",
            Self::Resources => "resources",
            Self::Plugins => "plugins",
            Self::Sound => "sound",
            Self::Font => "font",
        }
    }

    fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::Erb => &["erb"],
            Self::Csv => &["csv"],
            Self::Resources => &["resources", "resource"],
            Self::Plugins => &["plugins", "plugin", "插件"],
            Self::Sound => &["sound", "sounds", "音频", "音效"],
            Self::Font => &["font", "fonts", "字体"],
        }
    }

    fn from_segment(segment: &str) -> Option<Self> {
        let lower = segment.trim().to_lowercase();
        LOGICAL_ROOTS
            .iter()
            .copied()
            .find(|root| root.aliases().iter().any(|alias| *alias == lower))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnchorClass {
    Logical(Logical),
    Save,
    Ignored,
}

fn anchor_of(segment: &str) -> Option<AnchorClass> {
    if let Some(logical) = Logical::from_segment(segment) {
        return Some(AnchorClass::Logical(logical));
    }
    let lower = segment.trim().to_lowercase();
    if matches!(lower.as_str(), "sav" | "save" | "saves" | "存档") {
        return Some(AnchorClass::Save);
    }
    if matches!(
        lower.as_str(),
        "docs" | "doc" | "bad" | "logs" | "log" | "backup" | "backups" | "__macosx"
    ) {
        return Some(AnchorClass::Ignored);
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Script,
    Csv,
    Image,
    Audio,
    Font,
    PluginLib,
    PluginData,
    Doc,
    Exec,
    Archive,
    Other,
}

fn is_script_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".erb")
        || lower.ends_with(".erh")
        || lower.ends_with(".emu")
        || lower.ends_with(".er")
}

fn classify_path(path: &str) -> FileKind {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if is_script_path(name) {
        return FileKind::Script;
    }
    let ext = name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    match ext {
        "csv" | "tsv" => FileKind::Csv,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico" | "svg" | "avif" => {
            FileKind::Image
        }
        "wav" | "ogg" | "mp3" | "mid" | "midi" | "flac" | "opus" | "m4a" => FileKind::Audio,
        "ttf" | "otf" | "ttc" | "woff" | "woff2" => FileKind::Font,
        "dll" | "so" | "dylib" => FileKind::PluginLib,
        "xml" | "db" | "sqlite" | "pdb" | "config" | "ini" | "json" => FileKind::PluginData,
        "exe" | "msi" | "bat" | "cmd" | "ps1" | "vbs" | "wsf" | "scr" | "com" | "sh" | "py"
        | "jar" => FileKind::Exec,
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" => FileKind::Archive,
        "txt" | "md" | "markdown" | "nfo" | "pdf" | "doc" | "docx" | "rtf" | "html" | "htm"
        | "chm" | "url" | "lnk" | "log" | "xlsx" | "xls" | "psd" | "sai" | "xcf" | "clip"
        | "blend" | "aup3" => FileKind::Doc,
        _ => {
            if name.starts_with("readme")
                || name.starts_with("说明")
                || name.starts_with("安装说明")
                || name.starts_with("使用说明")
                || name.starts_with("更新日志")
            {
                FileKind::Doc
            } else {
                FileKind::Other
            }
        }
    }
}

fn is_ignored_archive_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower == ".ds_store"
        || lower == "thumbs.db"
        || lower == "desktop.ini"
        || lower == ".gitkeep"
        || lower.ends_with(".bak")
        || lower.ends_with(".old")
        || lower.ends_with(".orig")
        || lower.ends_with(".tmp")
        || lower.ends_with('~')
        || lower.starts_with("~$")
}

fn is_root_config(rel: &str) -> bool {
    if rel.contains('/') {
        return false;
    }
    let lower = rel.to_lowercase();
    lower == "emuera.config"
        || lower == "setting.json"
        || lower == "macro.txt"
        || lower == "reraconfig.toml"
        || lower.starts_with("lazyloading.")
}

fn is_ignored_variant_segment(segment: &str) -> bool {
    let lower = segment.trim().to_lowercase();
    matches!(
        lower.as_str(),
        "backup" | "backups" | "备份" | "备用" | "旧版" | "旧版本" | "old" | "废弃" | "未使用"
            | "disabled" | "__macosx"
    )
}

/* ------------------------------ 文本解析 ------------------------------ */

fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let (text, _, _) = encoding_rs::UTF_8.decode(bytes);
        return text.into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    let (text, _, _) = encoding_rs::SHIFT_JIS.decode(bytes);
    text.into_owned()
}

fn extract_functions(text: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim_start();
        if !line.starts_with('@') || line.starts_with("@@") {
            continue;
        }
        let rest = &line[1..];
        let name: String = rest
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != '(' && *c != ';')
            .collect();
        if !name.is_empty() {
            set.insert(name.to_lowercase());
        }
    }
    set
}

fn basename_lower(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_lowercase()
}

/* ------------------------------ 归档解析 ------------------------------ */

#[derive(Debug, Clone)]
struct ArchiveFile {
    rel: String,
    dirs: Vec<String>,
    name: String,
    path: PathBuf,
    size: u64,
    kind: FileKind,
    functions: BTreeSet<String>,
    anchor_index: Option<usize>,
    anchor_class: Option<AnchorClass>,
}

fn analyze_file(rel: &str, path: &Path) -> Option<ArchiveFile> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let rel = rel.replace('\\', "/");
    let rel = rel.trim_start_matches("./").to_string();
    if rel.is_empty() {
        return None;
    }
    let mut segments: Vec<&str> = rel.split('/').filter(|seg| !seg.is_empty()).collect();
    if segments.is_empty() {
        return None;
    }
    let name = segments.pop()?.to_string();
    if name.starts_with(".baka") || segments.iter().any(|seg| seg.starts_with(".baka")) {
        return None;
    }
    if is_ignored_archive_name(&name) {
        return None;
    }
    if segments
        .iter()
        .any(|seg| seg.eq_ignore_ascii_case("__MACOSX"))
    {
        return None;
    }
    let dirs: Vec<String> = segments.iter().map(|seg| (*seg).to_string()).collect();
    let kind = classify_path(&rel);
    let mut anchor_index = None;
    let mut anchor_class = None;
    for (index, segment) in dirs.iter().enumerate() {
        if let Some(class) = anchor_of(segment) {
            anchor_index = Some(index);
            anchor_class = Some(class);
            break;
        }
    }
    let functions = if kind == FileKind::Script {
        std::fs::read(path)
            .ok()
            .map(|bytes| extract_functions(&decode_text(&bytes)))
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    Some(ArchiveFile {
        rel,
        dirs,
        name,
        path: path.to_path_buf(),
        size: meta.len(),
        kind,
        functions,
        anchor_index,
        anchor_class,
    })
}

/* ------------------------------ 既有游戏索引 ------------------------------ */

#[derive(Debug, Clone)]
struct RootTarget {
    id: String,
    relative_path: String,
}

#[derive(Debug, Clone)]
struct BaseFile {
    rel: String,
    lower_rel: String,
    functions: BTreeSet<String>,
}

#[derive(Debug, Default)]
struct BaseRoot {
    files: Vec<BaseFile>,
    by_rel: BTreeMap<String, usize>,
    by_name: BTreeMap<String, Vec<usize>>,
}

#[derive(Debug)]
struct BaseIndex {
    roots: BTreeMap<Logical, BaseRoot>,
    function_map: BTreeMap<String, Vec<usize>>,
}

fn root_target(roots: &[PatchRoot], logical: Logical) -> Option<RootTarget> {
    roots
        .iter()
        .find(|root| {
            let id = root.id.trim();
            let relative = root.relative_path.trim();
            id.eq_ignore_ascii_case(logical.key())
                || relative.eq_ignore_ascii_case(logical.key())
                || logical
                    .aliases()
                    .iter()
                    .any(|alias| relative.eq_ignore_ascii_case(alias))
        })
        .map(|root| RootTarget {
            id: root.id.clone(),
            relative_path: root.relative_path.clone(),
        })
}

fn walk_base_files(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    if !root.is_dir() {
        return out;
    }
    let mut stack = vec![(root.to_path_buf(), String::new(), 0usize)];
    while let Some((dir, prefix, depth)) = stack.pop() {
        if depth > 14 || out.len() > 200_000 {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_lowercase();
            if lower == "__macosx" || lower == ".baka-debug" || lower == ".git" {
                continue;
            }
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if file_type.is_dir() {
                stack.push((path, rel, depth + 1));
            } else if file_type.is_file() {
                out.push((rel, path));
            }
        }
    }
    out
}

impl BaseIndex {
    fn build(req: &PatchRequest<'_>, need_functions: bool) -> Self {
        let mut roots = BTreeMap::new();
        let mut function_map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for logical in LOGICAL_ROOTS {
            let Some(target) = root_target(req.roots, logical) else {
                continue;
            };
            let mut base_root = BaseRoot::default();
            let scan_root = req.game_root.join(&target.relative_path);
            for (rel, path) in walk_base_files(&scan_root) {
                let lower_rel = rel.to_lowercase();
                let lower_name = basename_lower(&rel);
                let functions = if need_functions && logical == Logical::Erb && is_script_path(&rel)
                {
                    std::fs::read(&path)
                        .ok()
                        .map(|bytes| extract_functions(&decode_text(&bytes)))
                        .unwrap_or_default()
                } else {
                    BTreeSet::new()
                };
                let idx = base_root.files.len();
                base_root.by_rel.insert(lower_rel.clone(), idx);
                base_root
                    .by_name
                    .entry(lower_name)
                    .or_default()
                    .push(idx);
                if logical == Logical::Erb {
                    for func in &functions {
                        function_map.entry(func.clone()).or_default().push(idx);
                    }
                }
                base_root.files.push(BaseFile {
                    rel,
                    lower_rel,
                    functions,
                });
            }
            roots.insert(logical, base_root);
        }
        Self {
            roots,
            function_map,
        }
    }

    fn root(&self, logical: Logical) -> Option<&BaseRoot> {
        self.roots.get(&logical)
    }

    fn find_exact(&self, logical: Logical, hint: &str) -> Option<String> {
        let root = self.roots.get(&logical)?;
        let key = hint.replace('\\', "/").to_lowercase();
        let idx = root.by_rel.get(&key)?;
        Some(root.files[*idx].rel.clone())
    }

    fn suffix_match(&self, logical: Logical, hint: &str) -> Option<String> {
        let root = self.roots.get(&logical)?;
        let lower = hint.replace('\\', "/").to_lowercase();
        let suffix = format!("/{lower}");
        let mut found: Option<&str> = None;
        for file in &root.files {
            if file.lower_rel == lower || file.lower_rel.ends_with(&suffix) {
                if found.is_some() {
                    return None;
                }
                found = Some(file.rel.as_str());
            }
        }
        found.map(str::to_string)
    }

    fn unique_basename(&self, logical: Logical, hint: &str) -> Option<String> {
        let root = self.roots.get(&logical)?;
        let name = basename_lower(hint);
        let list = root.by_name.get(&name)?;
        if list.len() == 1 {
            Some(root.files[list[0]].rel.clone())
        } else {
            None
        }
    }

    fn has_subdir(&self, logical: Logical, segment: &str) -> bool {
        let Some(root) = self.roots.get(&logical) else {
            return false;
        };
        let prefix = format!("{}/", segment.to_lowercase());
        root.files.iter().any(|file| file.lower_rel.starts_with(&prefix))
    }

    /// 散装未知文件：只在全游戏有唯一同名文件（或全游戏唯一路径后缀）时才自动归位。
    fn find_unique_across_roots(&self, hint: &str) -> Option<(Logical, String)> {
        let lower = hint.replace('\\', "/").to_lowercase();
        let name = basename_lower(hint);
        let mut by_exact = Vec::new();
        let mut by_suffix = Vec::new();
        let mut by_name = Vec::new();
        for logical in LOGICAL_ROOTS {
            let Some(root) = self.roots.get(&logical) else {
                continue;
            };
            if let Some(idx) = root.by_rel.get(&lower) {
                by_exact.push((logical, root.files[*idx].rel.clone()));
            }
            let suffix = format!("/{lower}");
            for file in &root.files {
                if file.lower_rel == lower || file.lower_rel.ends_with(&suffix) {
                    by_suffix.push((logical, file.rel.clone()));
                }
            }
            if let Some(list) = root.by_name.get(&name) {
                for idx in list {
                    by_name.push((logical, root.files[*idx].rel.clone()));
                }
            }
        }
        for bucket in [by_exact, by_suffix, by_name] {
            if bucket.len() == 1 {
                return bucket.into_iter().next();
            }
            if !bucket.is_empty() {
                return None;
            }
        }
        None
    }
}

/* ------------------------------ 版本线索 ------------------------------ */

const OLD_MARKERS: &[&str] = &[
    "旧版",
    "旧版本",
    "老版本",
    "备份",
    "备用",
    "backup",
    "bak",
    "未使用",
    "未完成",
    "disabled",
    "废弃",
    "删除",
];
const TEST_MARKERS: &[&str] = &["测试版", "测试", "beta", "test", "体验版", "preview"];
const FORMAL_MARKERS: &[&str] = &["正式版", "正式", "release", "stable", "final", "发布"];
const SNAKE_MARKERS: &[&str] = &["蛇版", "画蛇添足", "snake"];
const ORIGINAL_MARKERS: &[&str] = &["原版", "original", "本家"];
const MOBILE_MARKERS: &[&str] = &["手机", "安卓", "android", "模拟器", "mobile", "phone"];
const PC_MARKERS: &[&str] = &["电脑", "pc", "windows", "win", "桌面"];

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn numeric_tokens(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let lower = text.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            let mut dotted = String::new();
            let mut digits = String::new();
            let mut last_was_dot = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch.is_ascii_digit() {
                    dotted.push(ch);
                    digits.push(ch);
                    last_was_dot = false;
                    i += 1;
                } else if ch == '.' && !last_was_dot && i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
                    dotted.push(ch);
                    last_was_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if i - start >= 1 {
                let trimmed = dotted.trim_matches('.').to_string();
                if trimmed.len() >= 3 {
                    out.insert(trimmed.clone());
                    out.insert(trimmed.replace('.', ""));
                }
            }
            out.insert(digits);
        } else {
            i += 1;
        }
    }
    out.retain(|token| token.len() >= 3);
    out
}

fn marker_score(lower: &str, req: &PatchRequest<'_>, include_size_bonus: bool) -> i32 {
    let mut score = 0i32;
    if contains_any(lower, OLD_MARKERS) {
        score -= 45;
    }
    if contains_any(lower, TEST_MARKERS) {
        score -= 14;
    }
    if contains_any(lower, FORMAL_MARKERS) {
        score += 18;
    }
    let game_type = req.game_type.to_lowercase();
    let is_snake = contains_any(lower, SNAKE_MARKERS);
    let is_original = contains_any(lower, ORIGINAL_MARKERS);
    if is_snake {
        if game_type.contains("snake") {
            score += 30;
        } else if game_type.contains("original") {
            score -= 22;
        }
    }
    if is_original {
        if game_type.contains("original") {
            score += 30;
        } else if game_type.contains("snake") {
            score -= 22;
        }
    }
    if contains_any(lower, MOBILE_MARKERS) {
        score -= 25;
    }
    if contains_any(lower, PC_MARKERS) {
        score += 10;
    }
    let version_tokens = numeric_tokens(req.game_version);
    if !version_tokens.is_empty() {
        let path_tokens = numeric_tokens(lower);
        if path_tokens.iter().any(|token| version_tokens.contains(token)) {
            score += 22;
        }
    }
    if include_size_bonus {
        score += lower.len().min(16) as i32;
    }
    score
}

fn path_preference(rel: &str, req: &PatchRequest<'_>) -> i32 {
    let lower = rel.to_lowercase();
    let mut score = marker_score(&lower, req, false);
    let mut parts: Vec<&str> = lower.split('/').collect();
    parts.pop();
    if parts
        .iter()
        .any(|segment| is_ignored_variant_segment(segment))
    {
        score -= 60;
    }
    score
}

fn has_variant_marker(prefix: &str) -> bool {
    let lower = prefix.to_lowercase();
    contains_any(&lower, OLD_MARKERS)
        || contains_any(&lower, TEST_MARKERS)
        || contains_any(&lower, FORMAL_MARKERS)
        || contains_any(&lower, SNAKE_MARKERS)
        || contains_any(&lower, ORIGINAL_MARKERS)
        || contains_any(&lower, MOBILE_MARKERS)
        || contains_any(&lower, PC_MARKERS)
        || !numeric_tokens(&lower).is_empty()
}

/* ------------------------------ 候选文件 ------------------------------ */

#[derive(Debug, Clone)]
struct Candidate {
    logical: Option<Logical>,
    hint: String,
    source: PathBuf,
    size: u64,
    rel_archive: String,
    anchored: bool,
    kind: FileKind,
    functions: BTreeSet<String>,
}

#[derive(Debug, Default)]
struct GroupInfo {
    files: usize,
    scripts: usize,
    masks: BTreeSet<Logical>,
}

fn normalize_hint(hint: &str) -> Result<String, String> {
    let normalized = crate::engine::paths::normalize_relative(&hint.replace('\\', "/"))
        .map_err(|err| format!("安装包内路径非法：{}", err.message))?;
    if normalized.is_empty() || normalized == "." {
        return Err("安装包内路径为空".to_string());
    }
    Ok(normalized)
}

fn overlap_count(a: &BTreeSet<String>, b: &BTreeSet<String>) -> usize {
    if a.len() > b.len() {
        b.iter().filter(|item| a.contains(*item)).count()
    } else {
        a.iter().filter(|item| b.contains(*item)).count()
    }
}

fn manual(reason: impl Into<String>) -> PatchPlan {
    PatchPlan::Manual {
        reason: reason.into(),
    }
}

/* ------------------------------ 主流程 ------------------------------ */

pub(crate) fn plan_patch_layout(
    files: &[(String, PathBuf)],
    req: &PatchRequest<'_>,
) -> LauncherResult<PatchPlan> {
    let mut entries: Vec<ArchiveFile> = Vec::new();
    for (rel, path) in files {
        if let Some(entry) = analyze_file(rel, path) {
            entries.push(entry);
        }
    }
    if entries.is_empty() {
        return Ok(manual("安装包内没有可用文件"));
    }

    // 先过一遍硬风险：任何可执行/安装脚本、未展开压缩包、存档、根配置都不自动动游戏目录。
    for entry in &entries {
        if entry.kind == FileKind::Exec {
            return Ok(manual(format!(
                "安装包包含可执行文件或安装脚本「{}」，无法安全自动安装",
                entry.rel
            )));
        }
        if entry.kind == FileKind::Archive {
            return Ok(manual(format!(
                "安装包内还有未展开的压缩包「{}」，无法安全自动安装",
                entry.rel
            )));
        }
        if entry.anchor_class == Some(AnchorClass::Save) {
            return Ok(manual(format!(
                "安装包包含存档目录文件「{}」，已停止自动安装",
                entry.rel
            )));
        }
        if is_root_config(&entry.rel) {
            return Ok(manual(format!(
                "补丁需要修改游戏根目录文件「{}」，无法自动覆盖",
                entry.rel
            )));
        }
    }

    let script_count = entries
        .iter()
        .filter(|entry| {
            entry.kind == FileKind::Script && entry.anchor_class != Some(AnchorClass::Ignored)
        })
        .count();
    let csv_count = entries
        .iter()
        .filter(|entry| {
            entry.kind == FileKind::Csv
                && matches!(entry.anchor_class, Some(AnchorClass::Logical(_)))
        })
        .count();
    if script_count >= 100 || (script_count >= 50 && csv_count >= 15) {
        return Ok(manual(
            "安装包看起来是完整游戏或大型整合包，不能自动作为补丁覆盖当前实例",
        ));
    }

    let meaningful = entries.iter().any(|entry| {
        entry.kind != FileKind::Doc && entry.anchor_class != Some(AnchorClass::Ignored)
    });
    if !meaningful {
        return Ok(manual("安装包内只有说明文档，没有可自动安装的内容"));
    }

    // 1. 目录锚点分组（前缀 = 锚点目录之前的路径），用于识别多版本/多组件目录。
    let mut groups: BTreeMap<String, GroupInfo> = BTreeMap::new();
    for entry in &entries {
        if let (Some(index), Some(AnchorClass::Logical(logical))) =
            (entry.anchor_index, entry.anchor_class)
        {
            if entry.kind == FileKind::Doc {
                continue;
            }
            let prefix = entry.dirs[..index].join("/");
            let group = groups.entry(prefix).or_default();
            group.files += 1;
            if entry.kind == FileKind::Script {
                group.scripts += 1;
            }
            group.masks.insert(logical);
        }
    }

    let mut active_prefixes: BTreeSet<String> = BTreeSet::new();
    if !groups.is_empty() {
        let mut scored: Vec<(String, GroupInfo, i32)> = groups
            .into_iter()
            .map(|(prefix, info)| {
                let lower = prefix.to_lowercase();
                let score = marker_score(&lower, req, false)
                    + info.files.min(40) as i32
                    + info.scripts.min(20) as i32
                    + info.masks.len() as i32 * 3
                    - prefix.matches('/').count() as i32 * 2;
                (prefix, info, score)
            })
            .collect();
        scored.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| b.1.files.cmp(&a.1.files))
                .then_with(|| a.0.matches('/').count().cmp(&b.0.matches('/').count()))
                .then_with(|| a.0.cmp(&b.0))
        });

        // 同时存在蛇版/原版候选，而目录元数据没给出适用版本时，宁可不猜。
        let game_type = req.game_type.to_lowercase();
        let neutral = !game_type.contains("snake")
            && !game_type.contains("original")
            && game_type != "both"
            && !game_type.contains("蛇")
            && !game_type.contains("原版");
        if neutral {
            let best_snake = scored
                .iter()
                .filter(|(prefix, _, _)| contains_any(&prefix.to_lowercase(), SNAKE_MARKERS))
                .map(|(_, _, score)| *score)
                .max();
            let best_original = scored
                .iter()
                .filter(|(prefix, _, _)| contains_any(&prefix.to_lowercase(), ORIGINAL_MARKERS))
                .map(|(_, _, score)| *score)
                .max();
            if let (Some(snake), Some(original)) = (best_snake, best_original) {
                if (snake - original).abs() <= 8 {
                    return Ok(manual(
                        "安装包同时包含蛇版与原版补丁，无法判断当前实例适用哪一版",
                    ));
                }
            }
        }

        let (top_prefix, top_info, _) = scored.remove(0);
        let top_variant = has_variant_marker(&top_prefix);
        let mut used_masks = top_info.masks;
        active_prefixes.insert(top_prefix);
        for (prefix, info, _) in scored {
            // 目录名带版本线索（正式/测试/蛇版/原版/手机/版本号等）的是互斥备选，不能叠装；
            // 不带版本线索的目录更像是同一补丁的多个组成部分（如「脚本/」「立绘/」），
            // 一起交给后面的目标/函数去重来决定。
            if has_variant_marker(&prefix) {
                continue;
            }
            if !top_variant || used_masks.is_disjoint(&info.masks) {
                used_masks.extend(info.masks);
                active_prefixes.insert(prefix);
            }
        }
    }

    let inactive_prefixes: Vec<String> = {
        let mut all_prefixes = BTreeSet::new();
        for entry in &entries {
            if let (Some(index), Some(AnchorClass::Logical(_))) =
                (entry.anchor_index, entry.anchor_class)
            {
                all_prefixes.insert(entry.dirs[..index].join("/"));
            }
        }
        all_prefixes
            .into_iter()
            .filter(|prefix| !prefix.is_empty() && !active_prefixes.contains(prefix))
            .collect()
    };

    // 2. 生成候选文件集合；先收集 active 文件以判断插件上下文。
    let mut skipped: usize = 0usize;
    let mut active_archive: Vec<ArchiveFile> = Vec::new();
    for entry in entries {
        match entry.anchor_class {
            Some(AnchorClass::Ignored) | Some(AnchorClass::Save) => {
                skipped += 1;
                continue;
            }
            _ => {}
        }
        if entry.kind == FileKind::Doc {
            skipped += 1;
            continue;
        }
        if let (Some(index), Some(AnchorClass::Logical(_))) =
            (entry.anchor_index, entry.anchor_class)
        {
            let prefix = entry.dirs[..index].join("/");
            if !active_prefixes.contains(&prefix) {
                skipped += 1;
                continue;
            }
        }
        active_archive.push(entry);
    }

    let mut candidates: Vec<Candidate> = Vec::new();
    for entry in &active_archive {
        let (logical, hint, anchored, rel_archive) = match entry.anchor_class {
            Some(AnchorClass::Logical(logical)) => {
                let Some(index) = entry.anchor_index else {
                    continue;
                };
                let inner_segments: Vec<String> = entry.dirs[index + 1..].to_vec();
                if inner_segments
                    .iter()
                    .any(|segment| is_ignored_variant_segment(segment))
                {
                    skipped += 1;
                    continue;
                }
                let mut inner = inner_segments.join("/");
                if !inner.is_empty() {
                    inner.push('/');
                }
                inner.push_str(&entry.name);
                (Some(logical), inner, true, entry.rel.clone())
            }
            _ => {
                // 无锚点散装文件：先看是否属于被淘汰的备选版本目录。
                let mut loose = entry.rel.clone();
                let mut excluded = false;
                let mut prefixes: Vec<&String> = inactive_prefixes.iter().collect();
                prefixes.sort_by_key(|prefix| std::cmp::Reverse(prefix.len()));
                for prefix in prefixes {
                    let needle = format!("{prefix}/");
                    if loose.to_lowercase().starts_with(&needle.to_lowercase()) {
                        excluded = true;
                        break;
                    }
                }
                if excluded {
                    skipped += 1;
                    continue;
                }
                // 去掉 active 顶层包装前缀（例如「补丁包/xxx.png」）。
                let mut active_list: Vec<&String> = active_prefixes.iter().collect();
                active_list.sort_by_key(|prefix| std::cmp::Reverse(prefix.len()));
                for prefix in active_list {
                    if prefix.is_empty() {
                        continue;
                    }
                    let needle = format!("{prefix}/");
                    if loose.to_lowercase().starts_with(&needle.to_lowercase())
                        && loose.len() > prefix.len()
                    {
                        loose = loose[prefix.len() + 1..].to_string();
                        break;
                    }
                }
                if entry.dirs.iter().any(|segment| is_ignored_variant_segment(segment)) {
                    skipped += 1;
                    continue;
                }
                let logical = match entry.kind {
                    FileKind::Script => Some(Logical::Erb),
                    FileKind::Csv => Some(Logical::Csv),
                    FileKind::Image => Some(Logical::Resources),
                    FileKind::Audio => Some(Logical::Sound),
                    FileKind::Font => Some(Logical::Font),
                    FileKind::PluginLib => Some(Logical::Plugins),
                    FileKind::PluginData | FileKind::Other => None,
                    _ => {
                        skipped += 1;
                        continue;
                    }
                };
                (logical, loose, false, entry.rel.clone())
            }
        };
        candidates.push(Candidate {
            logical,
            hint,
            source: entry.path.clone(),
            size: entry.size,
            rel_archive,
            anchored,
            kind: entry.kind,
            functions: entry.functions.clone(),
        });
    }

    if candidates.is_empty() {
        return Ok(manual("安装包里没有可安装到该实例的文件"));
    }
    let has_dll = candidates
        .iter()
        .any(|candidate| candidate.kind == FileKind::PluginLib)
        || active_archive.iter().any(|entry| entry.kind == FileKind::PluginLib);
    let resource_meta = format!("{} {}", req.resource_name, req.resource_summary).to_lowercase();
    let plugin_context =
        has_dll || resource_meta.contains("插件") || resource_meta.contains("plugin") || resource_meta.contains("dll");

    let need_functions = candidates
        .iter()
        .any(|candidate| candidate.kind == FileKind::Script);
    let base = BaseIndex::build(req, need_functions);
    let mut roots_by_logical: BTreeMap<Logical, RootTarget> = BTreeMap::new();
    for logical in LOGICAL_ROOTS {
        if let Some(target) = root_target(req.roots, logical) {
            roots_by_logical.insert(logical, target);
        }
    }

    // 3. 把 PluginData / Other / 插件 CSV 等散装文件归位。
    let mut by_logical: BTreeMap<Logical, Vec<Candidate>> = BTreeMap::new();
    let mut unmatched: Vec<String> = Vec::new();
    for mut candidate in candidates {
        if candidate.logical.is_none() || candidate.kind == FileKind::PluginData {
            if plugin_context && matches!(candidate.kind, FileKind::PluginLib | FileKind::PluginData) {
                candidate.logical = Some(Logical::Plugins);
            } else if let Some((logical, rel)) = base.find_unique_across_roots(&candidate.hint) {
                candidate.logical = Some(logical);
                candidate.hint = rel;
                candidate.anchored = true;
            } else if let Some((logical, rel)) = base.find_exact_in_any(&candidate.hint) {
                candidate.logical = Some(logical);
                candidate.hint = rel;
                candidate.anchored = true;
            } else if plugin_context {
                candidate.logical = Some(Logical::Plugins);
            } else {
                unmatched.push(candidate.hint.clone());
                continue;
            }
        }
        // 散装 CSV 若与 DLL 同包且不是既有 CSV 文件名，按插件数据落 plugins。
        if candidate.kind == FileKind::Csv
            && !candidate.anchored
            && plugin_context
            && candidate.logical == Some(Logical::Csv)
            && base.find_exact(Logical::Csv, &candidate.hint).is_none()
            && base.unique_basename(Logical::Csv, &candidate.hint).is_none()
        {
            candidate.logical = Some(Logical::Plugins);
        }
        let logical = candidate.logical.unwrap_or(Logical::Resources);
        by_logical.entry(logical).or_default().push(candidate);
    }
    if !unmatched.is_empty() {
        unmatched.sort();
        unmatched.dedup();
        let preview = unmatched
            .iter()
            .take(4)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        return Ok(manual(format!(
            "无法判断这些文件应放入哪个游戏目录：{preview}{}",
            if unmatched.len() > 4 { " 等" } else { "" }
        )));
    }

    let mut mapped: Vec<PatchFile> = Vec::new();
    for logical in LOGICAL_ROOTS {
        let Some(cands) = by_logical.remove(&logical) else {
            continue;
        };
        let Some(target) = roots_by_logical.get(&logical) else {
            return Ok(manual(format!(
                "当前实例没有声明可写入的 {} 目录，无法自动安装到该位置",
                logical.key()
            )));
        };
        let result = match logical {
            Logical::Erb => resolve_erb(cands, &base, target, req, &mut skipped),
            _ => resolve_assets(cands, &base, logical, target, req, &mut skipped),
        };
        match result {
            Ok(mut files) => mapped.append(&mut files),
            Err(reason) => return Ok(manual(reason)),
        }
    }

    // 4. 最后一道去重：同根同路径只留一个来源；同时保证不越过内容根的相对路径闸。
    let mut final_map: BTreeMap<String, (PatchFile, i32)> = BTreeMap::new();
    for file in mapped {
        let normalized = match normalize_hint(&file.relative) {
            Ok(path) => path,
            Err(reason) => return Ok(manual(reason)),
        };
        let key = format!(
            "{}/{}",
            file.root_id.to_lowercase(),
            normalized.to_lowercase()
        );
        let pref = path_preference(&file.relative, req);
        let candidate_file = PatchFile {
            relative: normalized,
            ..file
        };
        if let Some(existing_pref) = final_map.get(&key).map(|(_, existing_pref)| *existing_pref) {
            skipped += 1;
            if pref > existing_pref {
                final_map.insert(key, (candidate_file, pref));
            }
        } else {
            final_map.insert(key, (candidate_file, pref));
        }
    }
    let mut files: Vec<PatchFile> = final_map.into_values().map(|(file, _)| file).collect();
    files.sort_by(|a, b| {
        a.root_id
            .to_lowercase()
            .cmp(&b.root_id.to_lowercase())
            .then_with(|| a.relative.to_lowercase().cmp(&b.relative.to_lowercase()))
    });
    if files.is_empty() {
        return Ok(manual("安装包里没有可安装到该实例的文件"));
    }
    Ok(PatchPlan::Ready { files, skipped })
}

impl BaseIndex {
    fn find_exact_in_any(&self, hint: &str) -> Option<(Logical, String)> {
        let key = hint.replace('\\', "/").to_lowercase();
        let mut found: Option<(Logical, String)> = None;
        for logical in LOGICAL_ROOTS {
            if let Some(root) = self.roots.get(&logical) {
                if let Some(idx) = root.by_rel.get(&key) {
                    if found.is_some() {
                        return None;
                    }
                    found = Some((logical, root.files[*idx].rel.clone()));
                }
            }
        }
        found
    }
}

/* ------------------------------ ERB 解析 ------------------------------ */

struct ResolvedScript {
    cand: Candidate,
    target: String,
    pref: i32,
    new_only: bool,
}

fn better_script(new: &ResolvedScript, old: &ResolvedScript) -> bool {
    let new_rank = (
        new.pref + new.cand.functions.len().min(30) as i32,
        new.cand.functions.len(),
        new.cand.size,
    );
    let old_rank = (
        old.pref + old.cand.functions.len().min(30) as i32,
        old.cand.functions.len(),
        old.cand.size,
    );
    new_rank > old_rank
        || (new_rank == old_rank && new.target.to_lowercase() < old.target.to_lowercase())
}

fn resolve_erb(
    cands: Vec<Candidate>,
    base: &BaseIndex,
    target: &RootTarget,
    req: &PatchRequest<'_>,
    skipped: &mut usize,
) -> Result<Vec<PatchFile>, String> {
    let mut scripts = Vec::new();
    let mut assets = Vec::new();
    for cand in cands {
        if cand.kind == FileKind::Script {
            scripts.push(cand);
        } else {
            assets.push(cand);
        }
    }
    let erb_root = base.root(Logical::Erb);
    let mut resolved: Vec<ResolvedScript> = Vec::with_capacity(scripts.len());
    for cand in scripts {
        let hint = normalize_hint(&cand.hint)?;
        let hint_lower = hint.to_lowercase();
        let hint_name = basename_lower(&hint);
        let mut target_rel: Option<String> = None;
        let mut matched_existing = false;
        let mut matched_idx: Option<usize> = None;
        if let Some(root) = erb_root {
            if let Some(idx) = root.by_rel.get(&hint_lower) {
                target_rel = Some(root.files[*idx].rel.clone());
                matched_existing = true;
                matched_idx = Some(*idx);
            } else if let Some(list) = root.by_name.get(&hint_name) {
                if list.len() == 1 {
                    target_rel = Some(root.files[list[0]].rel.clone());
                    matched_existing = true;
                    matched_idx = Some(list[0]);
                }
            }
            if let Some(idx) = matched_idx {
                let base_funcs = &root.files[idx].functions;
                if !base_funcs.is_empty() {
                    let overlap = overlap_count(base_funcs, &cand.functions);
                    if overlap * 2 < base_funcs.len() {
                        return Err(format!(
                            "脚本「{}」只覆盖现有文件「{}」的少量函数，直接覆盖可能破坏游戏",
                            cand.rel_archive, root.files[idx].rel
                        ));
                    }
                }
            }
            if target_rel.is_none() && !cand.functions.is_empty() {
                let mut scores: BTreeMap<usize, usize> = BTreeMap::new();
                for func in &cand.functions {
                    if let Some(list) = base.function_map.get(func) {
                        for idx in list {
                            *scores.entry(*idx).or_default() += 1;
                        }
                    }
                }
                if let Some(max_overlap) = scores.values().copied().max() {
                    let mut best: Vec<(usize, usize)> = scores
                        .into_iter()
                        .filter(|(_, overlap)| *overlap == max_overlap)
                        .collect();
                    if best.len() > 1 {
                        // 同分时优先「脚本覆盖现有文件比例更高」的那个；仍并列则不猜。
                        best.sort_by(|a, b| {
                            let a_funcs = root.files[a.0].functions.len().max(1);
                            let b_funcs = root.files[b.0].functions.len().max(1);
                            (b.1 * a_funcs).cmp(&(a.1 * b_funcs))
                        });
                        let a_funcs = root.files[best[0].0].functions.len().max(1);
                        let b_funcs = root.files[best[1].0].functions.len().max(1);
                        if best[0].1 * b_funcs == best[1].1 * a_funcs {
                            return Err(format!(
                                "脚本「{}」同时匹配到多个现有文件（{} / {}），无法确定覆盖目标",
                                cand.rel_archive, root.files[best[0].0].rel, root.files[best[1].0].rel
                            ));
                        }
                    }
                    let best_idx = best[0].0;
                    let base_rel = root.files[best_idx].rel.clone();
                    let base_funcs = root.files[best_idx].functions.len();
                    if base_funcs > 0 && max_overlap * 2 >= base_funcs {
                        target_rel = Some(base_rel);
                        matched_existing = true;
                    } else {
                        return Err(format!(
                            "脚本「{}」只覆盖现有文件「{}」的少量函数，直接覆盖可能破坏游戏",
                            cand.rel_archive, base_rel
                        ));
                    }
                }
            }
        }
        let target_rel = match target_rel {
            Some(rel) => rel,
            None => normalize_hint(&hint)?,
        };
        let target_norm = normalize_hint(&target_rel)?;
        let pref = path_preference(&cand.rel_archive, req);
        resolved.push(ResolvedScript {
            cand,
            target: target_norm,
            pref,
            new_only: !matched_existing,
        });
    }

    // 同一目标的多个候选（压缩包内多版本副本）只保留评分最高的一份。
    let mut by_target: BTreeMap<String, ResolvedScript> = BTreeMap::new();
    for item in resolved {
        let key = item.target.to_lowercase();
        match by_target.get(&key) {
            Some(existing) if !better_script(&item, existing) => *skipped += 1,
            Some(_) => {
                *skipped += 1;
                by_target.insert(key, item);
            }
            None => {
                by_target.insert(key, item);
            }
        }
    }
    let mut kept: Vec<ResolvedScript> = by_target.into_values().collect();
    kept.sort_by(|a, b| b.pref.cmp(&a.pref).then_with(|| a.target.cmp(&b.target)));

    // 不同目标路径但函数高度重合的新脚本，也是同款补丁的多份副本，只留一份。
    let mut removed = vec![false; kept.len()];
    for i in 0..kept.len() {
        if removed[i] {
            continue;
        }
        for j in (i + 1)..kept.len() {
            if removed[j] {
                continue;
            }
            let a = &kept[i];
            let b = &kept[j];
            let duplicate = if !a.cand.functions.is_empty() && !b.cand.functions.is_empty() {
                let overlap = overlap_count(&a.cand.functions, &b.cand.functions);
                let min = a.cand.functions.len().min(b.cand.functions.len());
                overlap >= 1 && overlap * 2 >= min
            } else {
                a.new_only
                    && b.new_only
                    && basename_lower(&a.target) == basename_lower(&b.target)
            };
            if !duplicate {
                continue;
            }
            if better_script(b, a) {
                removed[i] = true;
                break;
            }
            removed[j] = true;
        }
    }

    let mut out = Vec::with_capacity(kept.len() + assets.len());
    for (index, item) in kept.into_iter().enumerate() {
        if removed[index] {
            *skipped += 1;
            continue;
        }
        out.push(PatchFile {
            root_id: target.id.clone(),
            relative: item.target,
            source_path: item.cand.source,
            size: item.cand.size,
        });
    }
    let mut asset_files = resolve_assets(assets, base, Logical::Erb, target, req, skipped)?;
    out.append(&mut asset_files);
    Ok(out)
}

/* ------------------------------ 其余根 / 素材解析 ------------------------------ */

fn resolve_assets(
    cands: Vec<Candidate>,
    base: &BaseIndex,
    logical: Logical,
    target: &RootTarget,
    req: &PatchRequest<'_>,
    skipped: &mut usize,
) -> Result<Vec<PatchFile>, String> {
    struct ResolvedAsset {
        cand: Candidate,
        target: String,
        pref: i32,
    }
    let mut resolved: Vec<ResolvedAsset> = Vec::new();
    for cand in cands {
        let hint = normalize_hint(&cand.hint)?;
        let name_lower = basename_lower(&hint);
        let exact = base.root(logical).and_then(|root| {
            root.by_rel
                .get(&hint.to_lowercase())
                .map(|idx| root.files[*idx].rel.clone())
        });
        let suffix = base.suffix_match(logical, &hint);
        let unique = base.unique_basename(logical, &hint);
        let path_hint = if let Some(rel) = exact {
            rel
        } else if cand.anchored {
            // 作者已经按标准根目录打包时，尊重其相对路径（新增文件不强行吸附到同名旧文件）。
            hint.clone()
        } else {
            match logical {
                Logical::Csv | Logical::Resources => suffix.or(unique).unwrap_or_else(|| hint.clone()),
                Logical::Sound => {
                    if let Some(rel) = suffix.or(unique) {
                        rel
                    } else {
                        let first = hint.split('/').next().unwrap_or("");
                        if hint.contains('/') && base.has_subdir(logical, first) {
                            hint.clone()
                        } else {
                            name_lower.clone()
                        }
                    }
                }
                Logical::Plugins => suffix.or(unique).unwrap_or_else(|| name_lower.clone()),
                Logical::Font => suffix.or(unique).unwrap_or_else(|| name_lower.clone()),
                Logical::Erb => hint.clone(),
            }
        };
        let normalized = normalize_hint(&path_hint)?;
        let pref = path_preference(&cand.rel_archive, req) + if cand.anchored { 10 } else { 0 };
        resolved.push(ResolvedAsset {
            cand,
            target: normalized,
            pref,
        });
    }

    let mut by_target: BTreeMap<String, ResolvedAsset> = BTreeMap::new();
    for item in resolved {
        let key = item.target.to_lowercase();
        match by_target.get(&key) {
            Some(existing) if item.pref <= existing.pref => *skipped += 1,
            Some(_) => {
                *skipped += 1;
                by_target.insert(key, item);
            }
            None => {
                by_target.insert(key, item);
            }
        }
    }
    Ok(by_target
        .into_values()
        .map(|item| PatchFile {
            root_id: target.id.clone(),
            relative: item.target,
            source_path: item.cand.source,
            size: item.cand.size,
        })
        .collect())
}

/* ------------------------------ 测试 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        dir: PathBuf,
        base: PathBuf,
        unpacked: PathBuf,
        roots: Vec<PatchRoot>,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "baka-patch-layout-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let base = dir.join("base");
            let unpacked = dir.join("unpacked");
            std::fs::create_dir_all(&base).unwrap();
            std::fs::create_dir_all(&unpacked).unwrap();
            let roots = LOGICAL_ROOTS
                .iter()
                .map(|logical| PatchRoot {
                    id: logical.key().to_lowercase(),
                    relative_path: logical.key().to_string(),
                })
                .collect();
            Self {
                dir,
                base,
                unpacked,
                roots,
            }
        }

        fn base_file(&self, rel: &str, bytes: &[u8]) {
            let path = self.base.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }

        fn archive_file(&self, rel: &str, bytes: &[u8]) -> (String, PathBuf) {
            let path = self.unpacked.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            (rel.to_string(), path)
        }

        fn plan(&self, files: &[(String, PathBuf)], game_type: &str, game_version: &str) -> PatchPlan {
            let req = PatchRequest {
                game_root: &self.base,
                roots: &self.roots,
                resource_name: "测试补丁",
                resource_summary: "",
                game_type,
                game_version,
            };
            plan_patch_layout(files, &req).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn keys(plan: &PatchPlan) -> Vec<String> {
        match plan {
            PatchPlan::Ready { files, .. } => files
                .iter()
                .map(|file| format!("{}/{}", file.root_id, file.relative))
                .collect(),
            PatchPlan::Manual { reason } => panic!("期望自动安装，实际需要手动：{reason}"),
        }
    }

    // 风险：标准目录被包在多层包装里时只识别 ERB，素材/插件/字体丢失或错放，玩家装完不生效。
    #[test]
    fn anchored_standard_dirs_map_every_root_and_skip_docs() {
        let fx = Fixture::new("anchored");
        fx.base_file("ERB/Old.ERB", b"@OLD\n");
        let files = vec![
            fx.archive_file("补丁/ERB/new.ERB", b"@NEW\n"),
            fx.archive_file("补丁/CSV/CHARA.csv", b"0,1\n"),
            fx.archive_file("补丁/resources/x.png", b"png"),
            fx.archive_file("补丁/plugins/foo.dll", b"dll"),
            fx.archive_file("补丁/sound/a.mp3", b"mp3"),
            fx.archive_file("补丁/font/f.ttf", b"ttf"),
            fx.archive_file("补丁/README.txt", "说明".as_bytes()),
        ];
        let plan = fx.plan(&files, "", "");
        let keys = keys(&plan);
        for expected in [
            "erb/new.ERB",
            "csv/CHARA.csv",
            "resources/x.png",
            "plugins/foo.dll",
            "sound/a.mp3",
            "font/f.ttf",
        ] {
            assert!(keys.contains(&expected.to_string()), "{keys:?}");
        }
        match plan {
            PatchPlan::Ready { skipped, .. } => assert_eq!(skipped, 1, "README 应被跳过"),
            _ => unreachable!(),
        }
    }

    // 风险：散装补丁按扩展名一律丢进 ERB 根，导致覆盖不到原文件、重复定义或素材错位。
    #[test]
    fn loose_files_resolve_existing_targets_and_new_scripts() {
        let fx = Fixture::new("loose");
        fx.base_file("ERB/日常指令/foo.ERB", b"@FOO\n");
        fx.base_file("ERB/Only.ERB", b"@ONLY\n");
        fx.base_file("CSV/CHARA.csv", b"0,1\n");
        fx.base_file("resources/EagloV/a.png", b"old");
        let files = vec![
            fx.archive_file("foo.ERB", b"@FOO\n@BAR\n"),
            fx.archive_file("new.ERB", b"@NEW_FUNC\n"),
            fx.archive_file("CHARA.csv", b"0,2\n"),
            fx.archive_file("a.png", b"new"),
            fx.archive_file("readme.txt", b"doc"),
        ];
        let plan = fx.plan(&files, "", "");
        let keys = keys(&plan);
        assert!(keys.contains(&"erb/日常指令/foo.ERB".to_string()), "{keys:?}");
        assert!(keys.contains(&"erb/new.ERB".to_string()), "{keys:?}");
        assert!(keys.contains(&"csv/CHARA.csv".to_string()), "{keys:?}");
        assert!(keys.contains(&"resources/EagloV/a.png".to_string()), "{keys:?}");
    }

    // 风险：压缩包同时塞入正式版/测试版或多个游戏版本时全量叠装，游戏直接出现重复定义/版本错配。
    #[test]
    fn multiple_variants_pick_one_compatible_copy() {
        let fx = Fixture::new("variants");
        fx.base_file("ERB/a.ERB", b"@A\n");
        let files = vec![
            fx.archive_file("正式版/ERB/a.ERB", b"@A\n;formal\n"),
            fx.archive_file("测试版/ERB/a.ERB", b"@A\n;test\n"),
        ];
        let plan = fx.plan(&files, "", "");
        match plan {
            PatchPlan::Ready { files, .. } => {
                assert_eq!(files.len(), 1);
                assert!(files[0].source_path.to_string_lossy().contains("正式版"));
                assert_eq!(files[0].relative, "a.ERB");
            }
            PatchPlan::Manual { reason } => panic!("应选出正式版，实际手动：{reason}"),
        }

        let fx = Fixture::new("game-type");
        fx.base_file("ERB/x.ERB", b"@X\n");
        let files = vec![
            fx.archive_file("蛇版/ERB/x.ERB", b"@X\n;snake\n"),
            fx.archive_file("原版/ERB/x.ERB", b"@X\n;orig\n"),
        ];
        let plan = fx.plan(&files, "eratw-snake", "");
        match plan {
            PatchPlan::Ready { files, .. } => {
                assert_eq!(files.len(), 1);
                assert!(files[0].source_path.to_string_lossy().contains("蛇版"));
            }
            PatchPlan::Manual { reason } => panic!("应选出蛇版，实际手动：{reason}"),
        }

        // 元数据没写适用版本时不猜。
        let files = vec![
            fx.archive_file("蛇版2/ERB/y.ERB", b"@Y\n;snake\n"),
            fx.archive_file("原版2/ERB/y.ERB", b"@Y\n;orig\n"),
        ];
        match fx.plan(&files, "", "") {
            PatchPlan::Manual { reason } => assert!(reason.contains("蛇版"), "{reason}"),
            PatchPlan::Ready { .. } => panic!("无版本元数据时不应自动选边"),
        }
    }

    // 风险：可执行安装脚本/完整分支/部分函数脚本被硬装进游戏，轻则无效重则无法启动。
    #[test]
    fn unsafe_or_ambiguous_patches_fall_back_to_manual() {
        let fx = Fixture::new("manual");
        let with_bat = vec![
            fx.archive_file("ERB/x.ERB", b"@X\n"),
            fx.archive_file("安装.bat", b"@echo off"),
        ];
        match fx.plan(&with_bat, "", "") {
            PatchPlan::Manual { reason } => assert!(reason.contains("安装.bat"), "{reason}"),
            _ => panic!("含安装脚本必须手动"),
        }

        let fx = Fixture::new("partial");
        fx.base_file(
            "ERB/Big.ERB",
            b"@A\n@B\n@C\n@D\n@E\n@F\n@G\n@H\n",
        );
        let partial = vec![fx.archive_file("Big.ERB", b"@A\n")];
        match fx.plan(&partial, "", "") {
            PatchPlan::Manual { reason } => assert!(reason.contains("少量函数"), "{reason}"),
            _ => panic!("只覆盖少量函数的脚本不能直接覆盖"),
        }

        let fx = Fixture::new("docs");
        let docs = vec![fx.archive_file("README.txt", b"doc")];
        match fx.plan(&docs, "", "") {
            PatchPlan::Manual { reason } => assert!(reason.contains("说明文档"), "{reason}"),
            _ => panic!("纯文档包不能假装安装成功"),
        }

        let fx = Fixture::new("root-config");
        let cfg = vec![
            fx.archive_file("ERB/x.ERB", b"@X\n"),
            fx.archive_file("macro.txt", b"macro"),
        ];
        match fx.plan(&cfg, "", "") {
            PatchPlan::Manual { reason } => assert!(reason.contains("macro.txt"), "{reason}"),
            _ => panic!("根配置文件不能自动覆盖"),
        }
    }
}