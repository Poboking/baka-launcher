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
    /// 当前实例名称/来源目录名，例如 eraTW4.981-261017-EAGLOV3；资源元数据没写版本时用它兜底。
    pub instance_label: &'a str,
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
            Self::Erb => &[
                "scripts",
                "script",
                "脚本",
                "代码",
                "erb脚本",
                "erb补丁",
                "erb文件",
            ],
            Self::Csv => &["csv表格", "csv数据", "csv文件", "csv补丁", "表格", "数据表"],
            Self::Resources => &["resource"],
            Self::Plugins => &["plugin", "插件"],
            Self::Sound => &["sounds", "音频", "音效"],
            Self::Font => &["fonts", "字体"],
        }
    }
}

/// 目录名归一化：去空白和常见装饰括号/标点，用来识别「【ERB】」「ERB补丁」这类变体。
fn normalize_segment(segment: &str) -> String {
    segment
        .trim()
        .trim_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '[' | ']'
                        | '【'
                        | '】'
                        | '('
                        | ')'
                        | '（'
                        | '）'
                        | '<'
                        | '>'
                        | '《'
                        | '》'
                        | '_'
                        | '-'
                        | '.'
                        | '·'
                        | '—'
                )
        })
        .to_lowercase()
}

/// 返回 2 表示精确命中标准根名，1 表示命中别名/带中文说明后缀（如「ERB补丁」）。
fn segment_match_strength(segment: &str, logical: Logical) -> u8 {
    let lower = normalize_segment(segment);
    if lower.is_empty() {
        return 0;
    }
    let key = logical.key().to_lowercase();
    if lower == key {
        return 2;
    }
    if logical.aliases().iter().any(|alias| lower == *alias) {
        return 1;
    }
    for base in std::iter::once(key).chain(logical.aliases().iter().map(|s| s.to_string())) {
        if let Some(rest) = lower.strip_prefix(&base) {
            // 允许「erb补丁」「CSV数据」这种后缀；拒绝「resourcepack」「fontawesome」这种偶然前缀。
            if !rest.is_empty() && !rest.chars().any(|c| c.is_ascii_alphanumeric()) {
                return 1;
            }
        }
    }
    0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnchorClass {
    Logical(Logical),
    Save,
    Ignored,
}

fn logical_anchor(segment: &str) -> Option<(Logical, u8)> {
    LOGICAL_ROOTS
        .iter()
        .filter_map(|logical| {
            let strength = segment_match_strength(segment, *logical);
            (strength > 0).then_some((*logical, strength))
        })
        .max_by_key(|(_, strength)| *strength)
}

fn anchor_of(segment: &str) -> Option<AnchorClass> {
    if let Some((logical, _)) = logical_anchor(segment) {
        return Some(AnchorClass::Logical(logical));
    }
    let lower = normalize_segment(segment);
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

fn is_generic_wrapper_segment(segment: &str) -> bool {
    let lower = normalize_segment(segment);
    if lower.is_empty() {
        return false;
    }
    if matches!(
        lower.as_str(),
        "patch"
            | "patches"
            | "mod"
            | "mods"
            | "update"
            | "updates"
            | "root"
            | "game"
            | "files"
            | "file"
            | "pack"
            | "package"
            | "install"
            | "newfolder"
            | "new folder"
            | "补丁"
            | "补丁包"
            | "补丁文件"
            | "更新"
            | "更新包"
            | "覆盖"
            | "覆盖包"
            | "解压后覆盖"
            | "解压覆盖"
            | "直接覆盖"
            | "放到游戏根目录"
            | "覆盖到游戏根目录"
            | "游戏根目录"
            | "游戏目录"
            | "根目录"
            | "文件"
            | "新建文件夹"
            | "安装"
            | "安装包"
            | "打包"
            | "游戏文件"
    ) {
        return true;
    }
    lower.contains("补丁")
        || lower.contains("patch")
        || lower.contains("解压")
        || lower.contains("覆盖到")
        || lower.contains("放到")
        || lower.contains("根目录")
        || lower.contains("游戏目录")
        || lower.starts_with("覆盖")
}

/// 去掉没有标准锚点时最外层的通用包装目录，例如「补丁包/」「解压后覆盖/」。
fn strip_generic_wrappers(rel: &str) -> String {
    let mut parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    while parts.len() > 1 && is_generic_wrapper_segment(parts[0]) {
        parts.remove(0);
    }
    parts.join("/")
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

pub(crate) fn has_archive_extension(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    if [
        ".zip", ".7z", ".rar", ".tar", ".gz", ".bz2", ".xz", ".zst", ".iso",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
    {
        return true;
    }
    // 分卷压缩包：.zip.001 / .7z.002 / .part1.rar / .z01 / .r00
    let without_digits = lower.trim_end_matches(|c: char| c.is_ascii_digit());
    if without_digits.len() != lower.len() && without_digits.len() < lower.len() {
        let trimmed = without_digits.trim_end_matches(['.', 'z', 'r']);
        if [
            ".zip", ".7z", ".rar", ".tar", ".gz", ".bz2", ".xz", ".zst", ".iso",
        ]
        .iter()
        .any(|ext| trimmed.ends_with(ext))
        {
            return true;
        }
        let ext_sep = without_digits.ends_with(".z") || without_digits.ends_with(".r");
        if ext_sep {
            return true;
        }
    }
    false
}

fn classify_path(path: &str) -> FileKind {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if is_script_path(name) {
        return FileKind::Script;
    }
    if has_archive_extension(name) {
        return FileKind::Archive;
    }
    let ext = name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    match ext {
        "csv" | "tsv" => FileKind::Csv,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico" | "svg" | "avif" | "tga"
        | "tiff" | "tif" => FileKind::Image,
        "wav" | "ogg" | "mp3" | "mid" | "midi" | "flac" | "opus" | "m4a" | "aac" | "wma" => {
            FileKind::Audio
        }
        "ttf" | "otf" | "ttc" | "woff" | "woff2" => FileKind::Font,
        "dll" | "so" | "dylib" => FileKind::PluginLib,
        "xml" | "db" | "sqlite" | "pdb" | "config" | "ini" | "json" | "yaml" | "yml" | "toml"
        | "cfg" | "dat" => FileKind::PluginData,
        "exe" | "msi" | "msix" | "appx" | "apk" | "bat" | "cmd" | "ps1" | "psm1" | "psd1"
        | "vbs" | "wsf" | "scr" | "com" | "sh" | "bash" | "zsh" | "py" | "pyw" | "jar" | "lua"
        | "rb" | "php" | "pl" | "reg" | "inf" | "hta" => FileKind::Exec,
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso" => FileKind::Archive,
        "txt" | "md" | "markdown" | "nfo" | "pdf" | "doc" | "docx" | "rtf" | "html" | "htm"
        | "chm" | "url" | "lnk" | "log" | "xlsx" | "xls" | "psd" | "sai" | "xcf" | "clip"
        | "blend" | "aup3" | "torrent" => FileKind::Doc,
        _ => {
            if looks_like_doc_name(name) {
                FileKind::Doc
            } else {
                FileKind::Other
            }
        }
    }
}

fn looks_like_doc_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.starts_with("readme")
        || lower.starts_with("说明")
        || lower.starts_with("安装说明")
        || lower.starts_with("使用说明")
        || lower.starts_with("使用教程")
        || lower.starts_with("更新日志")
        || lower.starts_with("更新说明")
        || lower.starts_with("版本说明")
        || lower.starts_with("注意事项")
        || lower.starts_with("必看")
        || lower.contains("教程")
        || lower.contains("changelog")
        || lower.contains("license")
}

fn is_ignored_archive_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower == ".ds_store"
        || lower == "thumbs.db"
        || lower == "desktop.ini"
        || lower == ".gitkeep"
        || lower.starts_with("._")
        || lower.ends_with(".bak")
        || lower.ends_with(".old")
        || lower.ends_with(".orig")
        || lower.ends_with(".tmp")
        || lower.ends_with('~')
        || lower.starts_with("~$")
}

fn is_root_config_name(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    lower == "emuera.config"
        || lower == "emuera.ini"
        || lower == "setting.json"
        || lower == "settings.json"
        || lower == "macro.txt"
        || lower == "reraconfig.toml"
        || lower.starts_with("lazyloading.")
        || lower.starts_with("lazyloading_")
}

fn is_ignored_variant_segment(segment: &str) -> bool {
    let lower = normalize_segment(segment);
    matches!(
        lower.as_str(),
        "backup"
            | "backups"
            | "备份"
            | "备用"
            | "旧版"
            | "旧版本"
            | "old"
            | "废弃"
            | "未使用"
            | "disabled"
            | "__macosx"
            | "旧"
            | "老"
            | "old version"
    )
}

/* ------------------------------ 文本解析 ------------------------------ */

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

/// 补丁作者可能把脚本存成 UTF-8 / UTF-16 / Shift-JIS / GBK；函数名识别按候选编码取命中最多的一个。
fn extract_functions_from_bytes(bytes: &[u8]) -> BTreeSet<String> {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (text, _, _) = encoding_rs::UTF_16LE.decode(bytes);
        return extract_functions(&text);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (text, _, _) = encoding_rs::UTF_16BE.decode(bytes);
        return extract_functions(&text);
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) || std::str::from_utf8(bytes).is_ok() {
        let (text, _, _) = encoding_rs::UTF_8.decode(bytes);
        return extract_functions(&text);
    }
    let (sjis, _, _) = encoding_rs::SHIFT_JIS.decode(bytes);
    let mut best = extract_functions(&sjis);
    let (gbk, _, _) = encoding_rs::GB18030.decode(bytes);
    let gbk_functions = extract_functions(&gbk);
    if gbk_functions.len() > best.len() {
        best = gbk_functions;
    }
    best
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
    save_flag: bool,
    group_prefix: Option<String>,
    inner_start: usize,
}

fn is_plugin_text_data(entry: &ArchiveFile) -> bool {
    matches!(
        entry.anchor_class,
        Some(AnchorClass::Logical(Logical::Plugins))
    ) && entry.kind == FileKind::Doc
        && !looks_like_doc_name(&entry.name)
        && !is_root_config_name(&entry.name)
}

fn canonical_logical(kind: FileKind, plugin_context: bool) -> Option<Logical> {
    match kind {
        FileKind::Script => Some(Logical::Erb),
        FileKind::Csv => Some(Logical::Csv),
        FileKind::Image => Some(Logical::Resources),
        FileKind::Audio => Some(Logical::Sound),
        FileKind::Font => Some(Logical::Font),
        FileKind::PluginLib => Some(Logical::Plugins),
        FileKind::PluginData => None,
        FileKind::Other if plugin_context => Some(Logical::Plugins),
        _ => None,
    }
}

fn preferred_logicals_for(kind: FileKind) -> &'static [Logical] {
    match kind {
        FileKind::Script => &[Logical::Erb],
        FileKind::Csv => &[Logical::Csv, Logical::Plugins],
        FileKind::Image => &[Logical::Resources],
        FileKind::Audio => &[Logical::Sound],
        FileKind::Font => &[Logical::Font],
        FileKind::PluginLib | FileKind::PluginData | FileKind::Other => &[Logical::Plugins],
        _ => &[],
    }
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
    if segments.iter().any(|seg| {
        let lower = seg.to_lowercase();
        matches!(
            lower.as_str(),
            "__macosx" | ".git" | ".svn" | ".hg" | ".idea" | ".vscode"
        )
    }) {
        return None;
    }
    let dirs: Vec<String> = segments.iter().map(|seg| (*seg).to_string()).collect();
    let kind = classify_path(&rel);

    let mut logical_anchors: Vec<(usize, Logical, u8)> = Vec::new();
    let mut special_anchors: Vec<(usize, AnchorClass)> = Vec::new();
    let mut save_flag = false;
    for (index, segment) in dirs.iter().enumerate() {
        if let Some((logical, strength)) = logical_anchor(segment) {
            logical_anchors.push((index, logical, strength));
        } else if let Some(class) = anchor_of(segment) {
            if class == AnchorClass::Save {
                save_flag = true;
            }
            special_anchors.push((index, class));
        }
    }

    // 选锚点：先按文件类型找同类标准根（精确根名优先于「ERB补丁」这种别名），
    // 再允许把放错壳子的文件（如 resources/foo.ERB）拉回它本该去的根。
    let preferred = preferred_logicals_for(kind);
    let mut chosen: Option<(usize, AnchorClass)> = None;
    let mut preferred_any = false;
    if !preferred.is_empty() {
        let matches: Vec<&(usize, Logical, u8)> = logical_anchors
            .iter()
            .filter(|(_, logical, _)| preferred.contains(logical))
            .collect();
        if !matches.is_empty() {
            preferred_any = true;
            let picked = matches
                .iter()
                .rev()
                .find(|(_, _, strength)| *strength == 2)
                .or_else(|| matches.last())
                .copied()
                .copied()
                .unwrap();
            chosen = Some((picked.0, AnchorClass::Logical(picked.1)));
            // docs/bad 这类忽略目录包在真正的补丁目录外层时，整棵子树不参与安装。
            if let Some(&(ignored_idx, _)) = special_anchors
                .iter()
                .find(|(idx, class)| *class == AnchorClass::Ignored && *idx < picked.0)
            {
                chosen = Some((ignored_idx, AnchorClass::Ignored));
                preferred_any = false;
            }
        }
    }
    if !preferred_any && chosen.is_none() {
        if !logical_anchors.is_empty() {
            if let Some(canonical) = canonical_logical(kind, false) {
                let last_idx = logical_anchors.last().map(|(idx, _, _)| *idx).unwrap_or(0);
                chosen = Some((last_idx, AnchorClass::Logical(canonical)));
            } else {
                let (idx, logical, _) = *logical_anchors.last().unwrap();
                chosen = Some((idx, AnchorClass::Logical(logical)));
            }
        } else if let Some(&(idx, class)) = special_anchors.last() {
            chosen = Some((idx, class));
        }
    }
    if save_flag {
        chosen = Some((0, AnchorClass::Save));
    }
    let anchor_index = chosen.map(|(idx, _)| idx);
    let anchor_class = chosen.map(|(_, class)| class);
    let group_prefix = match anchor_class {
        Some(AnchorClass::Logical(_)) => {
            let idx = anchor_index.unwrap_or(0);
            Some(dirs[..idx.min(dirs.len())].join("/"))
        }
        _ => None,
    };
    let inner_start = match anchor_class {
        Some(AnchorClass::Logical(_)) => anchor_index.unwrap_or(0) + 1,
        _ => 0,
    };
    let functions = if kind == FileKind::Script {
        std::fs::read(path)
            .ok()
            .map(|bytes| extract_functions_from_bytes(&bytes))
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
        save_flag,
        group_prefix,
        inner_start,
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
                        .map(|bytes| extract_functions_from_bytes(&bytes))
                        .unwrap_or_default()
                } else {
                    BTreeSet::new()
                };
                let idx = base_root.files.len();
                base_root.by_rel.insert(lower_rel.clone(), idx);
                base_root.by_name.entry(lower_name).or_default().push(idx);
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
    "旧文件",
    "旧补丁",
    "老版本",
    "老版",
    "备份",
    "备用",
    "backup",
    "bak",
    "未使用",
    "未完成",
    "disabled",
    "废弃",
    "删除",
    "旧",
];
const TEST_MARKERS: &[&str] = &[
    "测试版",
    "测试",
    "beta",
    "test",
    "体验版",
    "preview",
    "debug",
    "试用",
    "未测试",
];
const FORMAL_MARKERS: &[&str] = &["正式版", "正式", "release", "stable", "final", "发布"];
const NEW_MARKERS: &[&str] = &[
    "新版",
    "最新版",
    "最新",
    "更新版",
    "修复版",
    "修复后",
    "new",
    "latest",
    "updated",
    "fixed",
];
const SNAKE_MARKERS: &[&str] = &["蛇版", "画蛇添足", "画蛇", "snake"];
const ORIGINAL_MARKERS: &[&str] = &["原版", "original", "本家"];
const MOBILE_MARKERS: &[&str] = &[
    "手机",
    "安卓",
    "android",
    "模拟器",
    "mobile",
    "phone",
    "ios",
];
const PC_MARKERS: &[&str] = &["电脑", "pc", "windows", "win", "桌面"];

/// ASCII 线索按「字母边界」匹配，避免 latest 命中 test、epc 命中 pc；中文线索仍按子串。
fn contains_marker(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if !needle.is_ascii() {
        return haystack.contains(needle);
    }
    let bytes = haystack.as_bytes();
    let mut start = 0usize;
    while let Some(offset) = haystack[start..].find(needle) {
        let idx = start + offset;
        let end = idx + needle.len();
        let prev_ok = idx == 0 || !(bytes[idx - 1] as char).is_ascii_alphabetic();
        let next_ok = end >= bytes.len() || !(bytes[end] as char).is_ascii_alphabetic();
        if prev_ok && next_ok {
            return true;
        }
        start = idx + 1;
        if start >= haystack.len() {
            break;
        }
    }
    false
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles
        .iter()
        .any(|needle| contains_marker(haystack, needle))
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
                } else if ch == '.'
                    && !last_was_dot
                    && i + 1 < chars.len()
                    && chars[i + 1].is_ascii_digit()
                {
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

fn game_version_tokens(text: &str) -> BTreeSet<String> {
    numeric_tokens(text)
        .into_iter()
        .filter(|token| {
            if let Ok(value) = token.parse::<f64>() {
                if token.contains('.') {
                    return (4.0..=6.5).contains(&value);
                }
                if (4000..=6500).contains(&(value as i64)) {
                    return true;
                }
            }
            false
        })
        .collect()
}

fn combined_version_tokens(req: &PatchRequest<'_>) -> BTreeSet<String> {
    let mut tokens = numeric_tokens(req.game_version);
    tokens.extend(numeric_tokens(req.instance_label));
    tokens.extend(game_version_tokens(req.game_version));
    tokens.extend(game_version_tokens(req.instance_label));
    tokens
}

fn has_short_version_number(text: &str) -> bool {
    for part in text.split('/') {
        let lower = normalize_segment(part);
        if lower.is_empty() {
            continue;
        }
        let core = lower
            .strip_prefix("version")
            .or_else(|| lower.strip_prefix("ver"))
            .or_else(|| lower.strip_prefix("v"))
            .unwrap_or(&lower);
        if !core.is_empty() && core.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return true;
        }
    }
    false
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
    if contains_any(lower, NEW_MARKERS) {
        score += 12;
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
    let version_tokens = combined_version_tokens(req);
    if !version_tokens.is_empty() {
        let path_tokens = numeric_tokens(lower);
        if path_tokens
            .iter()
            .any(|token| version_tokens.contains(token))
        {
            score += 30;
        }
    }
    if include_size_bonus {
        score += lower.len().min(16) as i32;
    }
    score
}

fn number_values(text: &str) -> Vec<f32> {
    let chars: Vec<char> = text.to_lowercase().chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let mut raw = String::new();
        while i < chars.len()
            && (chars[i].is_ascii_digit()
                || (chars[i] == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()))
        {
            raw.push(chars[i]);
            i += 1;
        }
        if let Ok(value) = raw.trim_matches('.').parse::<f32>() {
            if value.is_finite() && value < 100.0 {
                out.push(value);
            }
        }
    }
    out
}

fn version_number_rank(prefix: &str) -> f64 {
    let mut rank = 0.0f32;
    for part in prefix.split('/') {
        for value in number_values(part) {
            let normalized = if value >= 1000.0 {
                value / 1000.0
            } else {
                value
            };
            if normalized.is_finite() && normalized > rank && normalized < 100.0 {
                rank = normalized;
            }
        }
    }
    rank as f64
}

fn has_game_version_token(prefix: &str) -> bool {
    !game_version_tokens(prefix).is_empty()
}

fn version_matches(prefix: &str, req: &PatchRequest<'_>) -> bool {
    let hints = combined_version_tokens(req);
    if hints.is_empty() {
        return false;
    }
    let path_tokens = numeric_tokens(prefix);
    path_tokens.iter().any(|token| hints.contains(token))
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
        || contains_any(&lower, NEW_MARKERS)
        || contains_any(&lower, SNAKE_MARKERS)
        || contains_any(&lower, ORIGINAL_MARKERS)
        || contains_any(&lower, MOBILE_MARKERS)
        || contains_any(&lower, PC_MARKERS)
        || !numeric_tokens(&lower).is_empty()
        || has_short_version_number(&lower)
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

/// 给目录锚点之后的兄弟版本目录（如 `ERB/正式版` 与 `ERB/测试版`）以及散装版本目录
/// （如 `正式版/foo.png`）补上分组前缀，让后面的版本选择能真正过滤掉落选版本。
fn apply_variant_grouping(entries: &mut [ArchiveFile]) {
    let mut parent_variants: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in entries.iter() {
        if entry.kind == FileKind::Doc
            || entry.save_flag
            || matches!(
                entry.anchor_class,
                Some(AnchorClass::Ignored) | Some(AnchorClass::Save)
            )
        {
            continue;
        }
        for p in 0..entry.dirs.len() {
            if has_variant_marker(&entry.dirs[p]) {
                let parent = entry.dirs[..p].join("/");
                parent_variants
                    .entry(parent)
                    .or_default()
                    .insert(entry.dirs[p].to_lowercase());
            }
        }
    }
    for entry in entries.iter_mut() {
        if entry.kind == FileKind::Doc
            || entry.save_flag
            || matches!(
                entry.anchor_class,
                Some(AnchorClass::Ignored) | Some(AnchorClass::Save)
            )
        {
            continue;
        }
        match entry.anchor_class {
            Some(AnchorClass::Logical(_)) => {
                let start = entry.anchor_index.unwrap_or(0) + 1;
                for p in start..entry.dirs.len() {
                    if !has_variant_marker(&entry.dirs[p]) {
                        continue;
                    }
                    let parent = entry.dirs[..p].join("/");
                    let has_siblings = parent_variants
                        .get(&parent)
                        .map(|set| set.len() >= 2)
                        .unwrap_or(false);
                    if has_siblings {
                        entry.group_prefix = Some(entry.dirs[..=p].join("/"));
                        entry.inner_start = p + 1;
                    }
                    break;
                }
            }
            _ => {
                let mut chosen: Option<usize> = None;
                for p in 0..entry.dirs.len() {
                    if !has_variant_marker(&entry.dirs[p]) {
                        continue;
                    }
                    let parent = entry.dirs[..p].join("/");
                    let has_siblings = parent_variants
                        .get(&parent)
                        .map(|set| set.len() >= 2)
                        .unwrap_or(false);
                    let wrapped = entry.dirs[..p]
                        .iter()
                        .all(|segment| is_generic_wrapper_segment(segment));
                    if p == 0 || has_siblings || wrapped {
                        chosen = Some(p);
                        break;
                    }
                }
                if let Some(p) = chosen {
                    entry.group_prefix = Some(entry.dirs[..=p].join("/"));
                    entry.inner_start = p + 1;
                }
            }
        }
    }
}

fn base_root_snapshot(game_root: &Path) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut files = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir(game_root) {
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if file_type.is_dir() {
                dirs.insert(name);
            } else if file_type.is_file() {
                files.insert(name);
            }
        }
    }
    (files, dirs)
}

/// 没有进入任何标准内容根、却命中了游戏根目录已有文件/目录或根配置的补丁，必须转手动。
fn root_override_reason(
    entry: &ArchiveFile,
    root_files: &BTreeSet<String>,
    root_dirs: &BTreeSet<String>,
) -> Option<String> {
    if matches!(
        entry.anchor_class,
        Some(AnchorClass::Logical(_)) | Some(AnchorClass::Ignored)
    ) {
        return None;
    }
    if is_root_config_name(&entry.name) {
        return Some(format!(
            "补丁需要修改游戏根目录文件「{}」，无法自动覆盖",
            entry.rel
        ));
    }
    if entry.kind == FileKind::Doc {
        return None;
    }
    if root_files.contains(&entry.name.to_lowercase()) {
        return Some(format!(
            "补丁需要替换游戏根目录文件「{}」，无法自动覆盖",
            entry.rel
        ));
    }
    let stripped = strip_generic_wrappers(&entry.rel);
    let mut parts = stripped.split('/');
    if let (Some(first), Some(_)) = (parts.next(), parts.next()) {
        let lower = first.to_lowercase();
        if root_dirs.contains(&lower)
            && logical_anchor(first).is_none()
            && anchor_of(first).is_none()
        {
            return Some(format!(
                "补丁需要修改游戏根目录目录「{}」，无法自动覆盖",
                first
            ));
        }
    }
    None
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
    apply_variant_grouping(&mut entries);
    let (root_files, root_dirs) = base_root_snapshot(req.game_root);

    // 先过一遍硬风险：任何可执行/安装脚本、未展开压缩包、存档、根配置/根文件覆盖都不自动动游戏目录。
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
        if entry.save_flag || entry.anchor_class == Some(AnchorClass::Save) {
            return Ok(manual(format!(
                "安装包包含存档目录文件「{}」，已停止自动安装",
                entry.rel
            )));
        }
        if let Some(reason) = root_override_reason(entry, &root_files, &root_dirs) {
            return Ok(manual(reason));
        }
    }

    let script_count = entries
        .iter()
        .filter(|entry| {
            entry.kind == FileKind::Script
                && !entry.save_flag
                && entry.anchor_class != Some(AnchorClass::Ignored)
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
        (entry.kind != FileKind::Doc || is_plugin_text_data(entry))
            && !entry.save_flag
            && entry.anchor_class != Some(AnchorClass::Ignored)
    });
    if !meaningful {
        return Ok(manual("安装包内只有说明文档，没有可自动安装的内容"));
    }

    // 1. 目录锚点/版本目录分组（前缀 = 锚点或版本目录之前的路径），用于识别多版本/多组件目录。
    let mut groups: BTreeMap<String, GroupInfo> = BTreeMap::new();
    let mut all_group_prefixes: BTreeSet<String> = BTreeSet::new();
    for entry in &entries {
        if (entry.kind == FileKind::Doc && !is_plugin_text_data(entry))
            || entry.save_flag
            || matches!(
                entry.anchor_class,
                Some(AnchorClass::Ignored) | Some(AnchorClass::Save)
            )
        {
            continue;
        }
        let Some(prefix) = entry.group_prefix.as_ref() else {
            continue;
        };
        all_group_prefixes.insert(prefix.clone());
        let group = groups.entry(prefix.clone()).or_default();
        group.files += 1;
        if entry.kind == FileKind::Script {
            group.scripts += 1;
        }
        let mask = match entry.anchor_class {
            Some(AnchorClass::Logical(logical)) => Some(logical),
            _ => match entry.kind {
                FileKind::Script => Some(Logical::Erb),
                FileKind::Csv => Some(Logical::Csv),
                FileKind::Image => Some(Logical::Resources),
                FileKind::Audio => Some(Logical::Sound),
                FileKind::Font => Some(Logical::Font),
                FileKind::PluginLib | FileKind::PluginData => Some(Logical::Plugins),
                _ => None,
            },
        };
        if let Some(logical) = mask {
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
                .then_with(|| {
                    version_number_rank(&b.0)
                        .partial_cmp(&version_number_rank(&a.0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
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

        // 目录里带游戏版本号但和当前实例版本不匹配，或多个未匹配版本并列时，不随便选一个。
        let versioned: Vec<(String, i32)> = scored
            .iter()
            .filter(|(prefix, _, _)| has_game_version_token(prefix))
            .map(|(prefix, _, _)| {
                (
                    prefix.clone(),
                    marker_score(&prefix.to_lowercase(), req, false),
                )
            })
            .collect();
        if !versioned.is_empty() {
            let game_hints: BTreeSet<String> = game_version_tokens(req.game_version)
                .into_iter()
                .chain(game_version_tokens(req.instance_label))
                .collect();
            let some_match = versioned
                .iter()
                .any(|(prefix, _)| version_matches(prefix, req));
            if !game_hints.is_empty() && !some_match && has_game_version_token(&scored[0].0) {
                return Ok(manual(format!(
                    "安装包内的版本目录「{}」与当前实例版本不匹配，无法自动安装",
                    scored[0].0
                )));
            }
            let top_marker = versioned.iter().map(|(_, score)| *score).max().unwrap_or(0);
            let tied: Vec<&String> = versioned
                .iter()
                .filter(|(_, score)| *score == top_marker)
                .map(|(prefix, _)| prefix)
                .collect();
            if tied.len() >= 2 && !some_match && (game_hints.is_empty() || !some_match) {
                return Ok(manual(
                    "安装包包含多个游戏版本目录，无法判断当前实例适用哪一版",
                ));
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

    let inactive_prefixes: Vec<String> = all_group_prefixes
        .into_iter()
        .filter(|prefix| !prefix.is_empty() && !active_prefixes.contains(prefix))
        .collect();

    // 2. 生成候选文件集合；先收集 active 文件以判断插件上下文。
    let mut skipped: usize = 0usize;
    let mut active_archive: Vec<ArchiveFile> = Vec::new();
    for entry in entries {
        if entry.save_flag
            || matches!(
                entry.anchor_class,
                Some(AnchorClass::Ignored) | Some(AnchorClass::Save)
            )
        {
            skipped += 1;
            continue;
        }
        if entry.kind == FileKind::Doc && !is_plugin_text_data(&entry) {
            skipped += 1;
            continue;
        }
        if let Some(prefix) = entry.group_prefix.as_ref() {
            if !active_prefixes.contains(prefix) {
                skipped += 1;
                continue;
            }
        } else {
            let lower_rel = entry.rel.to_lowercase();
            if inactive_prefixes.iter().any(|prefix| {
                let needle = format!("{}/", prefix.to_lowercase());
                lower_rel.starts_with(&needle)
            }) {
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
                let index = entry
                    .anchor_index
                    .unwrap_or(0)
                    .min(entry.dirs.len().saturating_sub(1))
                    .max(0);
                let start = entry.inner_start.max(index + 1).min(entry.dirs.len());
                let inner_segments = &entry.dirs[start..];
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
                if inner.is_empty() {
                    skipped += 1;
                    continue;
                }
                (Some(logical), inner, true, entry.rel.clone())
            }
            _ => {
                // 无锚点散装文件：先看是否属于被淘汰的备选版本目录。
                let mut loose = entry.rel.clone();
                let lower_loose = loose.to_lowercase();
                if inactive_prefixes.iter().any(|prefix| {
                    let needle = format!("{}/", prefix.to_lowercase());
                    lower_loose.starts_with(&needle)
                }) {
                    skipped += 1;
                    continue;
                }
                // 去掉 active 顶层包装/版本前缀（例如「补丁包/xxx.png」「正式版/xxx.png」）。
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
                loose = strip_generic_wrappers(&loose);
                let dir_parts: Vec<&str> = loose.split('/').collect();
                if dir_parts.len() > 1
                    && dir_parts[..dir_parts.len() - 1]
                        .iter()
                        .any(|segment| is_ignored_variant_segment(segment))
                {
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
        || active_archive
            .iter()
            .any(|entry| entry.kind == FileKind::PluginLib);
    let resource_meta = format!("{} {}", req.resource_name, req.resource_summary).to_lowercase();
    let plugin_context = has_dll
        || resource_meta.contains("插件")
        || resource_meta.contains("plugin")
        || resource_meta.contains("dll");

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
            if plugin_context
                && matches!(candidate.kind, FileKind::PluginLib | FileKind::PluginData)
            {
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
            && base
                .unique_basename(Logical::Csv, &candidate.hint)
                .is_none()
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
            } else if let Some(rel) = base.suffix_match(Logical::Erb, &hint) {
                if let Some(idx) = root.by_rel.get(&rel.to_lowercase()) {
                    target_rel = Some(root.files[*idx].rel.clone());
                    matched_existing = true;
                    matched_idx = Some(*idx);
                }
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
                                cand.rel_archive,
                                root.files[best[0].0].rel,
                                root.files[best[1].0].rel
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
                a.new_only && b.new_only && basename_lower(&a.target) == basename_lower(&b.target)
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
        let matched_existing = exact.or_else(|| suffix.or_else(|| unique.clone()));
        let path_hint = if let Some(rel) = matched_existing {
            // 补丁作者常把「替换某张图」直接放在标准根目录下而省掉子目录；
            // 只要游戏内存在唯一同名/唯一后缀文件，就吸附到既有路径，避免新增一个游戏永远读不到的文件。
            rel
        } else if cand.anchored {
            hint.clone()
        } else {
            match logical {
                Logical::Csv | Logical::Resources | Logical::Sound => hint.clone(),
                Logical::Plugins => unique.unwrap_or_else(|| name_lower.clone()),
                Logical::Font => unique.unwrap_or_else(|| name_lower.clone()),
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
            let dir = std::env::temp_dir()
                .join(format!("baka-patch-layout-{name}-{}", std::process::id()));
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

        fn plan(
            &self,
            files: &[(String, PathBuf)],
            game_type: &str,
            game_version: &str,
        ) -> PatchPlan {
            self.plan_label(files, game_type, game_version, "")
        }

        fn plan_label(
            &self,
            files: &[(String, PathBuf)],
            game_type: &str,
            game_version: &str,
            instance_label: &str,
        ) -> PatchPlan {
            let req = PatchRequest {
                game_root: &self.base,
                roots: &self.roots,
                resource_name: "测试补丁",
                resource_summary: "",
                game_type,
                game_version,
                instance_label,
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
        assert!(
            keys.contains(&"erb/日常指令/foo.ERB".to_string()),
            "{keys:?}"
        );
        assert!(keys.contains(&"erb/new.ERB".to_string()), "{keys:?}");
        assert!(keys.contains(&"csv/CHARA.csv".to_string()), "{keys:?}");
        assert!(
            keys.contains(&"resources/EagloV/a.png".to_string()),
            "{keys:?}"
        );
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
        fx.base_file("ERB/Big.ERB", b"@A\n@B\n@C\n@D\n@E\n@F\n@G\n@H\n");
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

    // 风险：嵌套/错壳锚点把文件放进错误根；包装里的根配置或根目录文件被静默忽略或写错位置。
    #[test]
    fn nested_anchors_attach_assets_and_root_overrides_go_manual() {
        let fx = Fixture::new("nested-anchors");
        fx.base_file("resources/EagloV/a.png", b"old");
        fx.base_file("plugins/foo.dll", b"dll");
        let files = vec![
            fx.archive_file("resources/ERB/extra.ERB", b"@EXTRA\n"),
            fx.archive_file("ERB/resources/a.png", b"new"),
            fx.archive_file("ERB/resources/new.png", b"new"),
            fx.archive_file("补丁/foo.dll", b"dll2"),
            fx.archive_file("补丁/README.txt", b"doc"),
        ];
        let plan = fx.plan(&files, "", "");
        let keys = keys(&plan);
        for expected in [
            "erb/extra.ERB",
            "resources/EagloV/a.png",
            "resources/new.png",
            "plugins/foo.dll",
        ] {
            assert!(keys.contains(&expected.to_string()), "{keys:?}");
        }

        let fx = Fixture::new("wrapped-root-config");
        let files = vec![
            fx.archive_file("ERB/x.ERB", b"@X\n"),
            fx.archive_file("补丁/macro.txt", b"macro"),
        ];
        match fx.plan(&files, "", "") {
            PatchPlan::Manual { reason } => assert!(reason.contains("macro.txt"), "{reason}"),
            _ => panic!("包装目录里的根配置也必须转手动"),
        }

        let fx = Fixture::new("root-file");
        fx.base_file("SoundTouch_x64.dll", b"dll");
        let files = vec![
            fx.archive_file("ERB/x.ERB", b"@X\n"),
            fx.archive_file("补丁/SoundTouch_x64.dll", b"dll2"),
        ];
        match fx.plan(&files, "", "") {
            PatchPlan::Manual { reason } => {
                assert!(reason.contains("SoundTouch_x64.dll"), "{reason}")
            }
            _ => panic!("替换游戏根目录已有文件必须转手动"),
        }

        let fx = Fixture::new("root-dir");
        fx.base_file("profile/old.txt", b"old");
        let files = vec![fx.archive_file("补丁/profile/config.json", b"{}")];
        match fx.plan(&files, "", "") {
            PatchPlan::Manual { reason } => assert!(reason.contains("profile"), "{reason}"),
            _ => panic!("修改游戏根目录目录必须转手动"),
        }
    }

    // 风险：散装版本目录不去重/不剥前缀，会把正式版和测试版一起装进游戏；松散音频目录被拍平后引用失效。
    #[test]
    fn loose_variant_dirs_and_audio_paths_are_handled() {
        let fx = Fixture::new("loose-variants");
        fx.base_file("ERB/x.ERB", b"@X\n");
        let files = vec![
            fx.archive_file("正式版/新图.png", b"new"),
            fx.archive_file("测试版/新图.png", b"test"),
            fx.archive_file("正式版/新.ERB", b"@NEW_FORMAL\n"),
            fx.archive_file("测试版/新.ERB", b"@NEW_TEST\n"),
        ];
        let plan = fx.plan(&files, "", "");
        match plan {
            PatchPlan::Ready { files, .. } => {
                let keys: Vec<String> = files
                    .iter()
                    .map(|file| format!("{}/{}", file.root_id, file.relative))
                    .collect();
                assert!(keys.contains(&"erb/新.ERB".to_string()), "{keys:?}");
                assert!(keys.contains(&"resources/新图.png".to_string()), "{keys:?}");
                assert_eq!(files.len(), 2, "{keys:?}");
                assert!(files
                    .iter()
                    .all(|file| file.source_path.to_string_lossy().contains("正式版")));
            }
            PatchPlan::Manual { reason } => panic!("散装正式版应可自动安装：{reason}"),
        }

        let fx = Fixture::new("audio-paths");
        fx.base_file("sound/游戏bgm/b.mp3", b"old");
        let files = vec![
            fx.archive_file("补丁/sound/b.mp3", b"new"),
            fx.archive_file("BGM/new.mp3", b"new"),
        ];
        let keys = keys(&fx.plan(&files, "", ""));
        assert!(
            keys.contains(&"sound/游戏bgm/b.mp3".to_string()),
            "{keys:?}"
        );
        assert!(keys.contains(&"sound/BGM/new.mp3".to_string()), "{keys:?}");
    }

    // 风险：版本目录出现在锚点内部或带游戏版本号时，不去重/乱选会装错版本。
    #[test]
    fn post_anchor_variants_and_instance_version_hint() {
        let fx = Fixture::new("post-anchor");
        fx.base_file("ERB/x.ERB", b"@X\n");
        let files = vec![
            fx.archive_file("ERB/正式版/x.ERB", b"@X\n;formal\n"),
            fx.archive_file("ERB/测试版/x.ERB", b"@X\n;test\n"),
        ];
        match fx.plan(&files, "", "") {
            PatchPlan::Ready { files, .. } => {
                assert_eq!(files.len(), 1);
                assert!(files[0].source_path.to_string_lossy().contains("正式版"));
                assert_eq!(files[0].relative, "x.ERB");
            }
            PatchPlan::Manual { reason } => panic!("锚点内正式版应可自动选择：{reason}"),
        }

        let fx = Fixture::new("version-hint");
        fx.base_file("ERB/x.ERB", b"@X\n");
        let files = vec![
            fx.archive_file("4.980/ERB/x.ERB", b"@X\n;old\n"),
            fx.archive_file("4.981/ERB/x.ERB", b"@X\n;new\n"),
        ];
        match fx.plan_label(&files, "", "", "eraTW4.981-261017-EAGLOV3") {
            PatchPlan::Ready { files, .. } => {
                assert_eq!(files.len(), 1);
                assert!(files[0].source_path.to_string_lossy().contains("4.981"));
            }
            PatchPlan::Manual { reason } => panic!("应按实例版本选择 4.981：{reason}"),
        }
        match fx.plan(&files, "", "") {
            PatchPlan::Manual { reason } => assert!(reason.contains("多个游戏版本"), "{reason}"),
            _ => panic!("没有版本线索时不能猜多版本目录"),
        }

        let fx = Fixture::new("version-mismatch");
        fx.base_file("ERB/x.ERB", b"@X\n");
        let single = vec![fx.archive_file("4.980/ERB/x.ERB", b"@X\n")];
        match fx.plan_label(&single, "", "", "eraTW4.981-261017-EAGLOV3") {
            PatchPlan::Manual { reason } => assert!(reason.contains("不匹配"), "{reason}"),
            _ => panic!("版本不匹配的目录不能自动安装"),
        }
        assert!(!contains_marker("latest", "test"));
        assert!(contains_marker("v2test", "test"));
        assert!(contains_marker("pc版", "pc"));
        assert!(!contains_marker("epc", "pc"));
    }

    // 风险：插件目录里的 txt 配置被当成说明文档丢掉，插件装完缺配置。
    #[test]
    fn plugin_text_data_is_kept_but_readme_is_skipped() {
        let fx = Fixture::new("plugin-text");
        let files = vec![
            fx.archive_file("plugins/CallSharp.dll", b"dll"),
            fx.archive_file("plugins/config.txt", b"port=8080"),
            fx.archive_file("plugins/README.txt", b"doc"),
        ];
        let plan = fx.plan(&files, "", "");
        let keys = keys(&plan);
        assert!(
            keys.contains(&"plugins/CallSharp.dll".to_string()),
            "{keys:?}"
        );
        assert!(keys.contains(&"plugins/config.txt".to_string()), "{keys:?}");
        assert!(
            !keys.iter().any(|key| key.to_lowercase().contains("readme")),
            "{keys:?}"
        );
    }
}
