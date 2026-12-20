//! 口上资源目录归一：把网盘里散装、多层嵌套、多版本的口上文件识别到
//! `口上・メッセージ関連/個人口上/<角色目录>/<口上目录>/...` 标准结构。
//!
//! 为什么必须在宿主侧做：Emuera 会递归加载 `ERB/` 下所有脚本，文件放错目录
//! 虽然能被加载，但会和本体自带口上重复定义同名函数；网盘包常见的
//! 「整个作者目录打包」「版本目录套娃」「同包多角色」必须在这里收敛。

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use encoding_rs::SHIFT_JIS;

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

pub(crate) const PERSON_DIR_REL: &str = "口上・メッセージ関連/個人口上";

#[derive(Debug, Clone)]
pub(crate) struct LayoutRequest<'a> {
    pub resource_name: &'a str,
    pub resource_author: &'a str,
    pub characters: &'a [String],
    pub existing_erb_root: &'a Path,
}

#[derive(Debug, Clone)]
pub(crate) struct PlannedKoujouFile {
    /// 归档后的载荷源文件（可能是为了屏蔽旧文件生成的临时占位文件）。
    pub source_path: PathBuf,
    /// 相对 ERB 内容根的目标路径。
    pub target_rel: String,
}

#[derive(Debug, Default)]
pub(crate) struct LayoutPlan {
    pub files: Vec<PlannedKoujouFile>,
    /// 已被本轮归一消化的原始归档相对路径；调用方不得再按旧逻辑映射它们。
    pub consumed: BTreeSet<String>,
    pub skipped: usize,
}

/* ------------------------------ 通用小工具 ------------------------------ */

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

/// 仅保留字母数字（含中日韩字符）并转小写：用于目录名/角色名比较。
fn norm_raw(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || is_cjk(ch) {
            out.push(ch);
        }
    }
    out
}

fn starts_with_ascii_word(chars: &[char], i: usize, word: &str) -> bool {
    let needle: Vec<char> = word.chars().collect();
    if i + needle.len() > chars.len() {
        return false;
    }
    for (offset, expected) in needle.iter().enumerate() {
        if chars[i + offset].to_ascii_lowercase() != *expected {
            return false;
        }
    }
    true
}

fn consume_digits(chars: &[char], mut i: usize, out: &mut Vec<u32>) -> usize {
    while i < chars.len() && chars[i].is_ascii_digit() {
        out.push((chars[i] as u8 - b'0') as u32);
        i += 1;
    }
    i
}

/// 去掉路径名里的版本号/日期/通用发布词，保留原字符大小写。
fn strip_versions_and_noise(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        // YYYY-MM-DD / YYYY.MM.DD / YYYY_MM_DD / YYYYMMDD
        if c.is_ascii_digit() && i + 4 <= chars.len() {
            let year: String = chars[i..i + 4].iter().collect();
            let year_num: u32 = year.parse().unwrap_or(0);
            if (1900..=2100).contains(&year_num) {
                let mut j = i + 4;
                if j + 2 <= chars.len()
                    && matches!(chars[j], '-' | '.' | '_')
                    && chars[j + 1].is_ascii_digit()
                {
                    let sep = chars[j];
                    j += 1;
                    let mut d = 0;
                    while j < chars.len() && chars[j].is_ascii_digit() && d < 2 {
                        j += 1;
                        d += 1;
                    }
                    if d == 2
                        && j + 2 < chars.len()
                        && chars[j] == sep
                        && chars[j + 1].is_ascii_digit()
                        && chars[j + 2].is_ascii_digit()
                    {
                        j += 3;
                        i = j;
                        continue;
                    }
                } else if j + 4 <= chars.len() && chars[j..j + 4].iter().all(|c| c.is_ascii_digit())
                {
                    i = j + 4;
                    continue;
                }
            }
        }
        // v1.2 / ver0.05 / version1.0
        if c.is_ascii_alphabetic() && starts_with_ascii_word(&chars, i, "v") {
            let mut token_end = i + 1;
            for word in ["version", "ver"] {
                if starts_with_ascii_word(&chars, i, word) {
                    token_end = i + word.len();
                    break;
                }
            }
            if token_end < chars.len() && chars[token_end].is_ascii_digit() {
                let mut j = consume_digits(&chars, token_end, &mut Vec::new());
                while j + 1 < chars.len() && chars[j] == '.' && chars[j + 1].is_ascii_digit() {
                    j = consume_digits(&chars, j + 1, &mut Vec::new());
                }
                i = j;
                continue;
            }
        }
        // 0.05 / 1.2.3 这类小数/版本号
        if c.is_ascii_digit()
            && i + 2 < chars.len()
            && chars[i + 1] == '.'
            && chars[i + 2].is_ascii_digit()
        {
            let prev_is_digit = i > 0 && chars[i - 1].is_ascii_digit();
            if !prev_is_digit {
                let mut j = consume_digits(&chars, i, &mut Vec::new());
                while j + 1 < chars.len() && chars[j] == '.' && chars[j + 1].is_ascii_digit() {
                    j = consume_digits(&chars, j + 1, &mut Vec::new());
                }
                i = j;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    // 通用发布词逐字删除（大小写不敏感，只处理 ASCII 与中文固定词）。
    let mut cleaned = String::new();
    let chars: Vec<char> = out.chars().collect();
    let words = [
        "口上更新",
        "口上发布",
        "口上资源",
        "口上",
        "更新",
        "最新",
        "最终",
        "完整",
        "修复",
        "发布",
        "资源",
        "version",
        "final",
        "newest",
        "update",
        "fixed",
        "fix",
    ];
    let mut i = 0usize;
    while i < chars.len() {
        let mut matched_len = None;
        for word in words {
            let needle: Vec<char> = word.chars().collect();
            if i + needle.len() <= chars.len()
                && needle.iter().enumerate().all(|(off, exp)| {
                    chars[i + off]
                        .to_lowercase()
                        .next()
                        .map(|c| c == exp.to_lowercase().next().unwrap_or(*exp))
                        .unwrap_or(false)
                })
            {
                matched_len = Some(needle.len());
                break;
            }
        }
        if let Some(len) = matched_len {
            i += len;
        } else {
            cleaned.push(chars[i]);
            i += 1;
        }
    }
    cleaned
}

fn match_key(s: &str) -> String {
    norm_raw(&strip_versions_and_noise(s))
}

/// 从路径目录段抽取版本号/日期，用来在多个版本目录之间挑最新。
fn extract_version_info(dirs: &[String]) -> (Vec<u32>, u32) {
    let mut best_version: Vec<u32> = Vec::new();
    let mut best_date: u32 = 0;
    for seg in dirs {
        let chars: Vec<char> = seg.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            let c = chars[i];
            // 日期
            if c.is_ascii_digit() && i + 4 <= chars.len() {
                let year: String = chars[i..i + 4].iter().collect();
                let year_num: u32 = year.parse().unwrap_or(0);
                if (1900..=2100).contains(&year_num) {
                    let j = i + 4;
                    let mut month = 0u32;
                    let mut day = 0u32;
                    let mut date_end = None;
                    if j + 4 <= chars.len() && chars[j..j + 4].iter().all(|c| c.is_ascii_digit()) {
                        let m: String = chars[j..j + 2].iter().collect();
                        let d: String = chars[j + 2..j + 4].iter().collect();
                        month = m.parse().unwrap_or(0);
                        day = d.parse().unwrap_or(0);
                        date_end = Some(j + 4);
                    } else if j + 5 <= chars.len()
                        && matches!(chars[j], '-' | '.' | '_')
                        && chars[j + 1].is_ascii_digit()
                        && chars[j + 2].is_ascii_digit()
                        && chars[j + 3] == chars[j]
                        && chars[j + 4].is_ascii_digit()
                        && j + 5 < chars.len()
                        && chars[j + 5].is_ascii_digit()
                    {
                        let m: String = chars[j + 1..j + 3].iter().collect();
                        let d: String = chars[j + 4..j + 6].iter().collect();
                        month = m.parse().unwrap_or(0);
                        day = d.parse().unwrap_or(0);
                        date_end = Some(j + 6);
                    }
                    if let Some(end) = date_end {
                        if (1..=12).contains(&month) && (1..=31).contains(&day) {
                            let date = year_num * 10_000 + month * 100 + day;
                            best_date = best_date.max(date);
                            i = end;
                            continue;
                        }
                    }
                }
            }
            // v/ver/version 前缀版本
            if c.is_ascii_alphabetic() {
                let mut token_end = None;
                for word in ["version", "ver", "v"] {
                    if starts_with_ascii_word(&chars, i, word) {
                        let end = i + word.len();
                        if end < chars.len() && chars[end].is_ascii_digit() {
                            token_end = Some(end);
                        }
                        break;
                    }
                }
                if let Some(end) = token_end {
                    let mut parts = Vec::new();
                    let mut j = end;
                    while j < chars.len() {
                        let start = j;
                        while j < chars.len() && chars[j].is_ascii_digit() && j - start < 4 {
                            j += 1;
                        }
                        if j == start {
                            break;
                        }
                        let part: String = chars[start..j].iter().collect();
                        parts.push(part.parse::<u32>().unwrap_or(0));
                        if j < chars.len()
                            && chars[j] == '.'
                            && j + 1 < chars.len()
                            && chars[j + 1].is_ascii_digit()
                        {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    if !parts.is_empty() {
                        parts.truncate(4);
                        if version_cmp(&parts, &best_version) == Ordering::Greater {
                            best_version = parts;
                        }
                        i = j;
                        continue;
                    }
                }
            }
            // 独立小数版本 0.05 / 1.2.3
            if c.is_ascii_digit()
                && i + 2 < chars.len()
                && chars[i + 1] == '.'
                && chars[i + 2].is_ascii_digit()
                && (i == 0 || !chars[i - 1].is_ascii_digit())
            {
                let mut parts = Vec::new();
                let mut j = i;
                while j < chars.len() {
                    let start = j;
                    while j < chars.len() && chars[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j == start {
                        break;
                    }
                    let part: String = chars[start..j].iter().collect();
                    parts.push(part.parse::<u32>().unwrap_or(0));
                    if j < chars.len()
                        && chars[j] == '.'
                        && j + 1 < chars.len()
                        && chars[j + 1].is_ascii_digit()
                    {
                        j += 1;
                    } else {
                        break;
                    }
                }
                if parts.len() >= 2 {
                    parts.truncate(4);
                    if version_cmp(&parts, &best_version) == Ordering::Greater {
                        best_version = parts;
                    }
                    i = j;
                    continue;
                }
            }
            i += 1;
        }
    }
    (best_version, best_date)
}

fn version_cmp(a: &[u32], b: &[u32]) -> Ordering {
    let len = a.len().max(b.len());
    for i in 0..len {
        let av = a.get(i).copied().unwrap_or(0);
        let bv = b.get(i).copied().unwrap_or(0);
        match av.cmp(&bv) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    Ordering::Equal
}

fn marker_score(dirs: &[String], negative_only: bool) -> i32 {
    let joined = dirs.join("/").to_lowercase();
    let positives = [
        "最新", "新版", "更新", "最终", "完整", "修复", "补完", "补丁", "newest", "new", "final",
        "fixed", "fix", "update",
    ];
    let negatives = [
        "旧版",
        "旧",
        "老版",
        "备份",
        "backup",
        "bak",
        "历史",
        "废弃",
        "未完成",
        "废案",
        "测试",
        "test",
        "demo",
        "副本",
        "复制",
        "copy",
        "old",
        "(1)",
        "（1）",
    ];
    let mut score = 0i32;
    if !negative_only {
        for word in positives {
            if joined.contains(word) {
                score += 1;
            }
        }
    }
    for word in negatives {
        if joined.contains(word) {
            score -= 1;
        }
    }
    score
}

fn has_negative_marker(segments: &[String]) -> bool {
    for seg in segments {
        let lower = seg.to_lowercase();
        if [
            "旧版",
            "备份",
            "backup",
            "bak",
            "副本",
            "复制",
            "copy",
            "old",
            "废弃",
            "未完成",
            "废案",
            "(1)",
            "（1）",
        ]
        .iter()
        .any(|word| lower.contains(word))
        {
            return true;
        }
        // 「旧」单独成词或作前缀时排除，避免误伤「依旧」之类正常词。
        if lower == "旧"
            || lower.starts_with("旧-")
            || lower.starts_with("旧_")
            || lower.starts_with("旧 ")
        {
            return true;
        }
    }
    false
}

fn is_version_like_segment(seg: &str) -> bool {
    let t = seg.trim().to_lowercase();
    if t.is_empty() {
        return true;
    }
    if t.chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '_' | ' '))
    {
        return true;
    }
    if (t.starts_with('v') || t.starts_with("ver") || t.starts_with("版本"))
        && t.chars().any(|c| c.is_ascii_digit())
        && !t.chars().any(|c| is_cjk(c))
    {
        return true;
    }
    let stripped = strip_versions_and_noise(seg);
    norm_raw(&stripped).is_empty()
}

fn is_generic_dir(seg: &str) -> bool {
    let norm = norm_raw(seg);
    if norm.is_empty()
        || norm.starts_with("baka")
        || norm.starts_with("nested")
        || norm.starts_with("macosx")
    {
        return true;
    }
    let lower = seg.trim().to_lowercase();
    if lower.starts_with(".baka") || lower.starts_with("__nested") || lower.starts_with("__baka") {
        return true;
    }
    if is_version_like_segment(seg) {
        return true;
    }
    let exact = [
        "erb",
        "csv",
        "口上メッセージ関連",
        "個人口上",
        "个人口上",
        "口上",
        "口上资源",
        "口上包",
        "口上发布",
        "eratw",
        "era",
        "tw",
        "game",
        "games",
        "游戏",
        "资源",
        "下载",
        "download",
        "downloads",
        "百度网盘",
        "baidupan",
        "baidudisk",
        "网盘",
        "解压",
        "解压密码",
        "新建文件夹",
        "资料",
        "文档",
        "doc",
        "docs",
        "说明",
        "readme",
        "附件",
        "附图",
        "图片",
        "立绘",
        "素材",
        "asset",
        "assets",
        "resource",
        "resources",
        "子目录",
        "其他",
        "其它",
        "extra",
        "misc",
        "未分类",
        "旧版",
        "旧",
        "新版",
        "老版",
        "最新",
        "final",
        "new",
        "old",
        "backup",
        "bak",
        "备份",
        "副本",
        "复制",
        "copy",
        "历史",
        "废弃",
        "未完成",
        "废案",
        "测试",
        "测试版",
        "test",
        "demo",
        "patch",
        "补丁",
        "分卷",
        "合集",
    ];
    if exact.iter().any(|word| norm == norm_raw(word)) {
        return true;
    }
    // 带「口上/发布/合集/整理」的通常是网盘包外包装名，不是作者变体目录。
    for word in ["口上", "发布", "合集", "整理", "整合", "转载"] {
        if norm.contains(&norm_raw(word)) {
            return true;
        }
    }
    false
}

fn sanitize_segment(raw: &str) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for ch in raw.chars() {
        let ch = if ch.is_control()
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        {
            '_'
        } else {
            ch
        };
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    let trimmed = out.trim().trim_matches(|c| c == '.' || c == '_').trim();
    let mut result: String = trimmed.chars().take(80).collect();
    while result.ends_with('.') || result.ends_with(' ') {
        result.pop();
    }
    result
}

fn clean_folder_name(raw: &str) -> String {
    sanitize_segment(&strip_versions_and_noise(raw))
}

fn parse_k_ids(s: &str) -> Vec<u32> {
    let chars: Vec<char> = s.chars().collect();
    let mut ids = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if (c == 'k' || c == 'K') && i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
            let prev_alpha = i > 0 && chars[i - 1].is_ascii_alphabetic();
            if !prev_alpha {
                let mut j = i + 1;
                let start = j;
                while j < chars.len() && chars[j].is_ascii_digit() && j - start < 4 {
                    j += 1;
                }
                if j > start {
                    let digits: String = chars[start..j].iter().collect();
                    if digits.len() <= 3 {
                        if let Ok(id) = digits.parse::<u32>() {
                            ids.push(id);
                        }
                    }
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
    ids
}

fn parse_leading_id(seg: &str) -> Option<u32> {
    let trimmed = seg.trim_start();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0usize;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i > 3 {
        return None;
    }
    let rest = &trimmed[trimmed
        .char_indices()
        .nth(i)
        .map(|(idx, _)| idx)
        .unwrap_or(trimmed.len())..];
    if rest.starts_with('.') {
        return None;
    }
    if !rest.is_empty() {
        let first = rest.chars().next().unwrap_or(' ');
        let ok = first.is_whitespace()
            || matches!(first, '_' | '-' | '[' | '【' | '（' | '(')
            || is_cjk(first)
            || (first.is_ascii_alphabetic() && i == 3);
        if !ok {
            return None;
        }
    }
    let digits: String = chars[..i].iter().collect();
    digits.parse::<u32>().ok().filter(|id| *id <= 999)
}

fn parse_leading_id_allow_pure(seg: &str) -> Option<u32> {
    let id = parse_leading_id(seg)?;
    let trimmed = seg.trim_start();
    let digit_count = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_count == trimmed.chars().count() {
        // 纯数字目录可能是编号包装/日期；只有 2~3 位且不是 19xx/20xx 年份才当角色编号候选。
        if digit_count < 2 || digit_count == 4 {
            return None;
        }
        if digit_count == 4 && (1900..=2100).contains(&id) {
            return None;
        }
    }
    Some(id)
}

/* ------------------------------ 角色目录索引 ------------------------------ */

#[derive(Debug, Clone)]
struct CharDir {
    name: String,
    id: Option<u32>,
    aliases: Vec<String>, // norm_raw 形式
}

#[derive(Debug)]
struct CharacterIndex {
    dirs: Vec<CharDir>,
    by_id: HashMap<u32, usize>,
    by_alias: HashMap<String, Vec<usize>>,
    csv_names: HashMap<u32, Vec<String>>,
}

impl CharacterIndex {
    fn build(existing_erb_root: &Path, catalog: &[String]) -> Self {
        let person_dir = existing_erb_root.join(PERSON_DIR_REL);
        let mut csv_names: HashMap<u32, Vec<String>> = HashMap::new();
        let csv_path = existing_erb_root
            .parent()
            .map(|p| p.join("CSV").join("_Rename.csv"));
        if let Some(path) = csv_path {
            if let Ok(bytes) = std::fs::read(&path) {
                let text = decode_text(&bytes);
                for line in text.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with(';') {
                        continue;
                    }
                    let mut parts = trimmed.splitn(2, ',');
                    let Some(id_part) = parts.next() else {
                        continue;
                    };
                    let Some(name_part) = parts.next() else {
                        continue;
                    };
                    let Ok(id) = id_part.trim().parse::<u32>() else {
                        continue;
                    };
                    let name = name_part.trim().to_string();
                    if name.is_empty() {
                        continue;
                    }
                    let entry = csv_names.entry(id).or_default();
                    if !entry.iter().any(|n| n == &name) {
                        entry.push(name);
                    }
                }
            }
        }
        let mut index = Self {
            dirs: Vec::new(),
            by_id: HashMap::new(),
            by_alias: HashMap::new(),
            csv_names,
        };
        if let Ok(entries) = std::fs::read_dir(&person_dir) {
            let mut names: Vec<String> = entries
                .flatten()
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            names.sort();
            for name in names {
                index.add_dir(name);
            }
        }
        for name in catalog {
            index.resolve_catalog_name(name);
        }
        index
    }

    fn add_dir(&mut self, name: String) -> usize {
        let id = parse_leading_id(&name).filter(|id| *id <= 999);
        let mut aliases = Vec::new();
        let push_alias = |raw: &str, aliases: &mut Vec<String>| {
            let n = norm_raw(raw);
            if !n.is_empty() && !aliases.contains(&n) {
                aliases.push(n);
            }
        };
        push_alias(&name, &mut aliases);
        // 去掉编号后的主体、方括号里的中文名、罗马字单词。
        let stripped = {
            let mut s = name.trim();
            let mut count = 0;
            for ch in s.chars() {
                if ch.is_ascii_digit() && count < 4 {
                    count += 1;
                } else {
                    break;
                }
            }
            let byte = s
                .char_indices()
                .nth(count)
                .map(|(idx, _)| idx)
                .unwrap_or(s.len());
            s = &s[byte..];
            s.trim().to_string()
        };
        push_alias(&stripped, &mut aliases);
        if let Some(open) = stripped.find(['[', '【', '（', '(']) {
            if let Some(close_rel) = stripped[open + 1..].find([']', '】', '）', ')']) {
                let inside = &stripped[open + 1..open + 1 + close_rel];
                push_alias(inside, &mut aliases);
            }
            let outside = format!(
                "{} {}",
                &stripped[..open],
                stripped.split([']', '】', '）', ')']).next().unwrap_or("")
            );
            for token in outside.split_whitespace() {
                push_alias(token, &mut aliases);
            }
        } else {
            for token in stripped.split_whitespace() {
                push_alias(token, &mut aliases);
            }
        }
        if let Some(id) = id {
            for csv in self.csv_names.get(&id).cloned().unwrap_or_default() {
                push_alias(&csv, &mut aliases);
            }
            push_alias(&format!("{id:03}"), &mut aliases);
            push_alias(&id.to_string(), &mut aliases);
        }
        let idx = self.dirs.len();
        self.dirs.push(CharDir { name, id, aliases });
        if let Some(id) = id {
            self.by_id.entry(id).or_insert(idx);
        }
        let alias_list: Vec<String> = self.dirs[idx].aliases.clone();
        for alias in alias_list {
            let list = self.by_alias.entry(alias).or_default();
            if !list.contains(&idx) {
                list.push(idx);
            }
        }
        idx
    }

    fn ensure_by_id(&mut self, id: u32) -> usize {
        if let Some(idx) = self.by_id.get(&id) {
            return *idx;
        }
        let csv_name = self
            .csv_names
            .get(&id)
            .and_then(|names| names.first())
            .cloned();
        let label = csv_name.unwrap_or_else(|| format!("角色{id}"));
        let name = format!("{id:03} {label}");
        let idx = self.add_dir(name);
        self.by_id.insert(id, idx);
        idx
    }

    fn resolve_catalog_name(&mut self, catalog_name: &str) -> Option<usize> {
        let catalog_norm = match_key(catalog_name);
        let raw_catalog_norm = norm_raw(catalog_name);
        if raw_catalog_norm.is_empty() && catalog_norm.is_empty() {
            return None;
        }
        let mut best: Option<(i32, usize)> = None;
        for (idx, dir) in self.dirs.iter().enumerate() {
            let mut score = 0i32;
            for alias in &dir.aliases {
                if alias.is_empty() {
                    continue;
                }
                if alias == &raw_catalog_norm || alias == &catalog_norm {
                    score = score.max(1000 + alias.chars().count() as i32 * 10);
                } else if alias.chars().count() >= 2
                    && (raw_catalog_norm.contains(alias) || catalog_norm.contains(alias))
                {
                    score = score.max(500 + alias.chars().count() as i32 * 10);
                } else if raw_catalog_norm.chars().count() >= 2 && alias.contains(&raw_catalog_norm)
                {
                    score = score.max(400 + raw_catalog_norm.chars().count() as i32 * 10);
                } else if alias.chars().count() == 1
                    && alias.chars().next().map(is_cjk).unwrap_or(false)
                    && raw_catalog_norm.contains(alias)
                {
                    score = score.max(100 + alias.chars().count() as i32);
                }
            }
            if score > 0 {
                match best {
                    Some((s, i)) if s > score || (s == score && i <= idx) => {}
                    _ => best = Some((score, idx)),
                }
            }
        }
        if let Some((_, idx)) = best {
            return Some(idx);
        }
        // 现有角色目录没匹配上：尝试用 CSV 的中文名反查编号，创建合成目录。
        let mut best_existing: Option<(usize, u32)> = None;
        for (id, names) in &self.csv_names {
            for name in names {
                let n = norm_raw(name);
                if n.is_empty() {
                    continue;
                }
                let hit = n == raw_catalog_norm
                    || (n.chars().count() >= 2 && raw_catalog_norm.contains(&n))
                    || (n.chars().count() == 1
                        && is_cjk(n.chars().next().unwrap())
                        && raw_catalog_norm.contains(&n));
                if hit {
                    let len = n.chars().count();
                    if best_existing.map(|(l, _)| len > l).unwrap_or(true) {
                        best_existing = Some((len, *id));
                    }
                }
            }
        }
        if let Some((_, id)) = best_existing {
            return Some(self.ensure_by_id(id));
        }
        let name = sanitize_segment(catalog_name);
        if name.is_empty() {
            return None;
        }
        Some(self.add_dir(name))
    }

    fn exact_alias(&self, seg: &str) -> Option<usize> {
        let key = norm_raw(seg);
        let list = self.by_alias.get(&key)?;
        if list.len() == 1 {
            Some(list[0])
        } else {
            // 重名别名优先选编号最小的已有目录，保持确定性。
            list.iter()
                .copied()
                .min_by_key(|idx| self.dirs[*idx].id.unwrap_or(u32::MAX))
        }
    }
}

/* ------------------------------ 现有口上索引 ------------------------------ */

#[derive(Debug, Clone)]
struct ExistingFile {
    rel: String,
    is_script: bool,
    functions: BTreeSet<String>,
}

#[derive(Debug, Default)]
struct ExistingVariant {
    dir_name: String, // 角色目录直属文件用 ""
    files: Vec<ExistingFile>,
    functions: BTreeSet<String>,
}

#[derive(Debug, Default)]
struct ExistingCharIndex {
    variants: Vec<ExistingVariant>,
}

impl ExistingCharIndex {
    fn load(char_dir: &Path) -> Self {
        let mut variants: Vec<ExistingVariant> = Vec::new();
        let mut direct_files: Vec<ExistingFile> = Vec::new();
        let Ok(entries) = std::fs::read_dir(char_dir) else {
            return Self::default();
        };
        let mut dirs: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if is_junk_name(&name) {
                continue;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                dirs.push((name, path));
            } else if ft.is_file() {
                if let Some(file) = scan_existing_file(&path, &name) {
                    direct_files.push(file);
                }
            }
        }
        dirs.sort_by(|a, b| a.0.cmp(&b.0));
        if !direct_files.is_empty() {
            let mut variant = ExistingVariant {
                dir_name: String::new(),
                files: Vec::new(),
                functions: BTreeSet::new(),
            };
            for file in direct_files {
                for f in &file.functions {
                    variant.functions.insert(f.clone());
                }
                variant.files.push(file);
            }
            variants.push(variant);
        }
        for (dir_name, dir_path) in dirs {
            let mut variant = ExistingVariant {
                dir_name,
                files: Vec::new(),
                functions: BTreeSet::new(),
            };
            let mut files: Vec<(String, PathBuf)> = Vec::new();
            collect_relative_files(&dir_path, "", &mut files);
            files.sort_by(|a, b| a.0.cmp(&b.0));
            for (rel, path) in files {
                if let Some(file) = scan_existing_file(&path, &rel) {
                    for f in &file.functions {
                        variant.functions.insert(f.clone());
                    }
                    variant.files.push(file);
                }
            }
            if !variant.files.is_empty() {
                variants.push(variant);
            }
        }
        Self { variants }
    }
}

fn is_junk_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    matches!(lower.as_str(), ".ds_store" | "thumbs.db" | "desktop.ini")
        || lower.starts_with("._")
        || lower.starts_with("__macosx")
}

fn collect_relative_files(dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if is_junk_name(&name) {
            continue;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            collect_relative_files(&path, &rel, out);
        } else if ft.is_file() {
            out.push((rel, path));
        }
    }
}

fn scan_existing_file(path: &Path, rel: &str) -> Option<ExistingFile> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let is_script = is_script_path(rel);
    let functions = if is_script {
        std::fs::read(path)
            .ok()
            .map(|bytes| extract_functions(&decode_text(&bytes)))
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    Some(ExistingFile {
        rel: rel.to_string(),
        is_script,
        functions,
    })
}

/* ------------------------------ 归档文件解析 ------------------------------ */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Script,
    Asset,
    Other,
}

fn is_script_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".erb")
        || lower.ends_with(".erh")
        || lower.ends_with(".emu")
        || lower.ends_with(".er")
}

fn is_asset_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".csv", ".tsv", ".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp", ".ico", ".svg", ".wav",
        ".ogg", ".mp3", ".mid", ".midi", ".flac",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let (text, _, _) = encoding_rs::UTF_8.decode(bytes);
        return text.into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    let (text, _, _) = SHIFT_JIS.decode(bytes);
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

#[derive(Debug, Clone)]
struct ArchiveFile {
    rel: String,
    path: PathBuf,
    dirs: Vec<String>,
    name: String,
    size: u64,
    kind: FileKind,
    functions: BTreeSet<String>,
    char_idx: Option<usize>,
    assigned_unit: Option<usize>,
}

fn analyze_archive_file(rel: &str, path: &Path) -> Option<ArchiveFile> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let (dirs, name) = split_rel(rel);
    let kind = if is_script_path(rel) {
        FileKind::Script
    } else if is_asset_path(rel) {
        FileKind::Asset
    } else {
        FileKind::Other
    };
    let functions = if kind == FileKind::Script {
        std::fs::read(path)
            .ok()
            .map(|bytes| extract_functions(&decode_text(&bytes)))
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    Some(ArchiveFile {
        rel: rel.to_string(),
        path: path.to_path_buf(),
        dirs,
        name: name.to_string(),
        size: meta.len(),
        kind,
        functions,
        char_idx: None,
        assigned_unit: None,
    })
}

fn split_rel(rel: &str) -> (Vec<String>, &str) {
    let mut parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    let name = parts.pop().unwrap_or("");
    (parts.into_iter().map(str::to_string).collect(), name)
}

/* ------------------------------ 单元预处理结果 ------------------------------ */

#[derive(Debug, Clone, PartialEq, Eq)]
struct UnitPreference {
    version: Vec<u32>,
    date: u32,
    markers: i32,
}

impl UnitPreference {
    fn from_dirs(dirs: &[String]) -> Self {
        let (version, date) = extract_version_info(dirs);
        Self {
            version,
            date,
            markers: marker_score(dirs, false),
        }
    }

    fn selection_key_cmp(&self, other: &Self) -> Ordering {
        match version_cmp(&self.version, &other.version) {
            Ordering::Equal => {}
            ord => return ord,
        }
        match self.date.cmp(&other.date) {
            Ordering::Equal => {}
            ord => return ord,
        }
        self.markers.cmp(&other.markers)
    }
}

#[derive(Debug)]
struct Unit {
    char_idx: usize,
    /// 该单元全部脚本的完整父目录（用于分组和版本比较）。
    parent_dirs: Vec<String>,
    strip_dirs: usize,
    prefix_dirs: Vec<String>,
    variant_name: String,
    matched_existing: Option<(usize, usize)>, // (existing variant idx, overlap count)
    functions: BTreeSet<String>,
    total_bytes: u64,
    preference: UnitPreference,
}

impl Unit {
    fn priority_cmp(&self, other: &Self) -> Ordering {
        match self.preference.selection_key_cmp(&other.preference) {
            Ordering::Equal => {}
            ord => return ord,
        }
        match self.functions.len().cmp(&other.functions.len()) {
            Ordering::Equal => {}
            ord => return ord,
        }
        match self.total_bytes.cmp(&other.total_bytes) {
            Ordering::Equal => {}
            ord => return ord,
        }
        // 目录更浅的通常是主副本，优先于深层的「复制/备份」。
        let depth_cmp = other.parent_dirs.len().cmp(&self.parent_dirs.len());
        if depth_cmp != Ordering::Equal {
            return depth_cmp;
        }
        other.parent_dirs.join("/").cmp(&self.parent_dirs.join("/"))
    }
}

fn overlap_count(a: &BTreeSet<String>, b: &BTreeSet<String>) -> usize {
    if a.len() > b.len() {
        return b.iter().filter(|item| a.contains(*item)).count();
    }
    a.iter().filter(|item| b.contains(*item)).count()
}

/// 两个文件/目录是否达到「同一份文件/同一版本」的重合度。
///
/// 基础口上里存在多文件共用模板函数（如 `..._XX` 兜底函数）的情况，少量重合是
/// 合法的；只有完全包含较小集合，或重合数足够大且占较小方一半以上，才判为重复。
fn significant_overlap(a_len: usize, b_len: usize, overlap: usize) -> bool {
    if overlap == 0 || a_len == 0 || b_len == 0 {
        return false;
    }
    if a_len == 1 && b_len == 1 {
        return overlap == 1;
    }
    let min = a_len.min(b_len);
    overlap >= 2 && (overlap == min || (overlap >= 3 && overlap * 2 >= min))
}

/* ------------------------------ 主流程 ------------------------------ */

pub(crate) fn plan_layout(
    files: &[(String, PathBuf)],
    req: &LayoutRequest<'_>,
    unpacked_root: &Path,
) -> LauncherResult<Option<LayoutPlan>> {
    let mut entries: Vec<ArchiveFile> = Vec::new();
    for (rel, path) in files {
        if let Some(entry) = analyze_archive_file(rel, path) {
            entries.push(entry);
        }
    }
    let script_indices: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, f)| f.kind == FileKind::Script)
        .map(|(i, _)| i)
        .collect();
    if script_indices.is_empty() {
        return Ok(None);
    }

    let catalog_chars: Vec<String> = req
        .characters
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let mut chars = CharacterIndex::build(req.existing_erb_root, &catalog_chars);
    let person_dir = req.existing_erb_root.join(PERSON_DIR_REL);

    // 1. 逐文件解析角色：文件名 K 编号 > 函数定义里的 K 编号 > 路径编号/角色名 > 同目录继承。
    let mut k_counts: Vec<BTreeMap<u32, usize>> = vec![BTreeMap::new(); entries.len()];
    for idx in script_indices.clone() {
        let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
        for func in &entries[idx].functions {
            for id in parse_k_ids(func) {
                *counts.entry(id).or_insert(0) += 1;
            }
        }
        k_counts[idx] = counts;
    }

    let mut char_resolved_by_dir: BTreeMap<String, HashMap<usize, usize>> = BTreeMap::new();
    for idx in script_indices.clone() {
        let (fn_ids, path_ids, path_alias) = {
            let entry = &entries[idx];
            let fn_ids = parse_k_ids(&entry.name);
            let mut path_ids = Vec::new();
            let mut path_alias = None;
            for seg in entry.dirs.iter().rev() {
                if let Some(id) = parse_leading_id(seg) {
                    if chars.by_id.contains_key(&id) {
                        path_ids.push(id);
                        break;
                    }
                }
                if path_alias.is_none() {
                    if let Some(alias_idx) = chars.exact_alias(seg) {
                        path_alias = Some(alias_idx);
                    }
                }
            }
            (fn_ids, path_ids, path_alias)
        };
        let chosen = if let Some(id) = fn_ids.first().copied() {
            Some(chars.ensure_by_id(id))
        } else if let Some((id, _)) = k_counts[idx]
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
            .map(|(id, count)| (*id, *count))
        {
            Some(chars.ensure_by_id(id))
        } else if let Some(id) = path_ids.first().copied() {
            Some(chars.ensure_by_id(id))
        } else {
            path_alias
        };
        entries[idx].char_idx = chosen;
        if let Some(ci) = chosen {
            let dir_key = entries[idx].dirs.join("/").to_lowercase();
            *char_resolved_by_dir
                .entry(dir_key)
                .or_default()
                .entry(ci)
                .or_insert(0) += 1;
        }
    }

    // 同目录/祖先目录继承（例如没有 K 编号的 FONT_AA、附件图片）。
    for idx in script_indices.clone() {
        if entries[idx].char_idx.is_some() {
            continue;
        }
        let dirs = entries[idx].dirs.clone();
        for depth in (0..=dirs.len()).rev() {
            let key = dirs[..depth].join("/").to_lowercase();
            if let Some(counts) = char_resolved_by_dir.get(&key) {
                if let Some((ci, _)) = counts.iter().max_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)))
                {
                    entries[idx].char_idx = Some(*ci);
                    break;
                }
            }
        }
    }

    // 仍未解析的脚本：用函数名与现有游戏口上碰撞反查角色；再退到资源目录声明的角色。
    let unresolved: Vec<usize> = script_indices
        .iter()
        .copied()
        .filter(|idx| entries[*idx].char_idx.is_none())
        .collect();
    if !unresolved.is_empty() {
        let mut global_fn_chars: Option<HashMap<String, usize>> = None;
        for idx in unresolved {
            if entries[idx].functions.is_empty() {
                continue;
            }
            if global_fn_chars.is_none() {
                global_fn_chars = Some(scan_global_function_chars(&person_dir, &chars));
            }
            if let Some(map) = global_fn_chars.as_ref() {
                let mut votes: HashMap<usize, usize> = HashMap::new();
                for func in &entries[idx].functions {
                    if let Some(ci) = map.get(func) {
                        *votes.entry(*ci).or_insert(0) += 1;
                    }
                }
                if let Some((ci, _)) = votes.iter().max_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0))) {
                    entries[idx].char_idx = Some(*ci);
                }
            }
        }
    }
    // 资源目录声明的角色兜底；多角色包则尝试用路径/文件名匹配，再退到第一个。
    let remaining: Vec<usize> = script_indices
        .iter()
        .copied()
        .filter(|idx| entries[*idx].char_idx.is_none())
        .collect();
    if !remaining.is_empty() {
        let catalog_indices: Vec<usize> = catalog_chars
            .iter()
            .map(|name| chars.resolve_catalog_name(name))
            .collect::<Vec<_>>()
            .into_iter()
            .flatten()
            .collect();
        for idx in remaining {
            let haystack = format!("{} {}", entries[idx].rel, entries[idx].name).to_lowercase();
            let mut chosen = None;
            if catalog_indices.len() > 1 {
                let mut best: Option<(usize, usize)> = None;
                for (order, ci) in catalog_indices.iter().copied().enumerate() {
                    for alias in &chars.dirs[ci].aliases {
                        if alias.chars().count() < 2 {
                            continue;
                        }
                        if haystack.contains(alias) {
                            let len = alias.chars().count();
                            if best.map(|(l, _)| len > l).unwrap_or(true) {
                                best = Some((len, order));
                            }
                        }
                    }
                }
                if let Some((_, order)) = best {
                    chosen = Some(catalog_indices[order]);
                }
            }
            if chosen.is_none() {
                chosen = catalog_indices.first().copied();
            }
            entries[idx].char_idx = chosen;
        }
    }
    if script_indices
        .iter()
        .all(|idx| entries[*idx].char_idx.is_none())
    {
        return Ok(None);
    }

    // 2. 为每个角色懒加载现有口上目录索引。
    let mut existing_by_char: HashMap<usize, ExistingCharIndex> = HashMap::new();
    for idx in &script_indices {
        if let Some(ci) = entries[*idx].char_idx {
            existing_by_char
                .entry(ci)
                .or_insert_with(|| ExistingCharIndex::load(&person_dir.join(&chars.dirs[ci].name)));
        }
    }

    // 3. 先按「脚本所在父目录」建立候选单元，再按角色+标准路径/函数匹配解析变体。
    #[derive(Debug, Default)]
    struct RawUnit {
        char_idx: usize,
        parent_dirs: Vec<String>,
        scripts: Vec<usize>,
    }
    let mut raw_units: Vec<RawUnit> = Vec::new();
    let mut raw_unit_by_key: BTreeMap<(usize, String), usize> = BTreeMap::new();
    for idx in &script_indices {
        let Some(ci) = entries[*idx].char_idx else {
            continue;
        };
        let key = (ci, entries[*idx].dirs.join("/").to_lowercase());
        let unit_idx = if let Some(existing) = raw_unit_by_key.get(&key) {
            *existing
        } else {
            let new_idx = raw_units.len();
            raw_units.push(RawUnit {
                char_idx: ci,
                parent_dirs: entries[*idx].dirs.clone(),
                scripts: Vec::new(),
            });
            raw_unit_by_key.insert(key, new_idx);
            new_idx
        };
        raw_units[unit_idx].scripts.push(*idx);
    }

    let mut units: Vec<Unit> = Vec::new();
    for raw in raw_units {
        let ci = raw.char_idx;
        let dirs = raw.parent_dirs.clone();
        let char_dir = &chars.dirs[ci];
        // 找到路径中的角色目录锚点（标准包会有），锚点之后的目录才参与变体判断。
        let marker_idx = dirs.iter().rposition(|seg| is_char_marker(seg, char_dir));
        let after_marker = marker_idx.map(|i| i + 1).unwrap_or(0);
        let existing = existing_by_char.get(&ci);

        // 变体提示：跳过版本/包装/资源/角色目录，优先匹配现有变体名或资源标题，再取最浅的。
        let mut hint_index: Option<usize> = None;
        let mut best_score: i32 = i32::MIN;
        let resource_name_key = match_key(req.resource_name);
        let author_key = match_key(req.resource_author);
        for (abs_idx, seg) in dirs.iter().enumerate().skip(after_marker) {
            let seg_norm = norm_raw(seg);
            if seg_norm.is_empty() || is_generic_dir(seg) || is_char_marker(seg, char_dir) {
                continue;
            }
            let seg_key = match_key(seg);
            if seg_key.is_empty() {
                continue;
            }
            let mut score = 100i32 - (abs_idx as i32 - after_marker as i32).min(50);
            if let Some(existing) = existing {
                for variant in &existing.variants {
                    if variant.dir_name.is_empty() {
                        continue;
                    }
                    let vkey = match_key(&variant.dir_name);
                    if vkey.is_empty() {
                        continue;
                    }
                    if seg_key == vkey {
                        score = score.max(2000);
                    } else if vkey.chars().count() >= 2 && seg_key.contains(&vkey) {
                        score = score.max(1500 + vkey.chars().count() as i32 * 10);
                    } else if seg_key.chars().count() >= 2 && vkey.contains(&seg_key) {
                        score = score.max(1200 + seg_key.chars().count() as i32 * 10);
                    }
                }
            }
            if seg_key.chars().count() >= 2
                && ((!resource_name_key.is_empty() && resource_name_key.contains(&seg_key))
                    || (!author_key.is_empty() && author_key.contains(&seg_key)))
            {
                score = score.max(900 + seg_key.chars().count() as i32 * 10);
            }
            if score > best_score {
                best_score = score;
                hint_index = Some(abs_idx);
            }
        }

        let mut strip_dirs = hint_index.map(|i| i + 1).unwrap_or(dirs.len());
        // 版本子目录紧跟在变体后时一起剥掉（例如 摩卡橙/v0.05/file.ERB）。
        while strip_dirs < dirs.len() && is_version_like_segment(&dirs[strip_dirs]) {
            strip_dirs += 1;
        }

        let functions = raw
            .scripts
            .iter()
            .flat_map(|idx| entries[*idx].functions.iter().cloned())
            .collect::<BTreeSet<_>>();
        let total_bytes = raw
            .scripts
            .iter()
            .map(|idx| entries[*idx].size)
            .sum::<u64>();
        let hint = hint_index.map(|i| dirs[i].clone());
        let preference = UnitPreference::from_dirs(&dirs);

        // 与现有变体比对：函数高重合优先，其次名字匹配，最后资源名反向匹配。
        let mut matched_existing: Option<(usize, usize)> = None;
        if let Some(existing) = existing {
            let mut best_fn: Option<(usize, usize)> = None; // (overlap, variant_idx)
            for (vi, variant) in existing.variants.iter().enumerate() {
                let ov = overlap_count(&functions, &variant.functions);
                if significant_overlap(functions.len(), variant.functions.len(), ov)
                    && best_fn.map(|(o, _)| ov > o).unwrap_or(true)
                {
                    best_fn = Some((ov, vi));
                }
            }
            if let Some((ov, vi)) = best_fn {
                let name_hit = variant_name_matches_hint(
                    &existing.variants[vi].dir_name,
                    hint.as_deref(),
                    &[dirs.join("/")],
                );
                matched_existing = Some((vi, ov + usize::from(name_hit)));
            } else {
                let mut best_name: Option<(i32, usize)> = None;
                for (vi, variant) in existing.variants.iter().enumerate() {
                    if variant.dir_name.is_empty() {
                        continue;
                    }
                    let mut score = 0i32;
                    if let Some(h) = hint.as_deref() {
                        score = score.max(name_match_score(h, &variant.dir_name));
                    }
                    for seg in dirs.iter().skip(after_marker) {
                        score = score.max(name_match_score(seg, &variant.dir_name));
                    }
                    let vkey = match_key(&variant.dir_name);
                    if vkey.chars().count() >= 2 && resource_name_key.contains(&vkey) {
                        score = score.max(700 + vkey.chars().count() as i32);
                    }
                    if score > 0 && best_name.map(|(s, _)| score > s).unwrap_or(true) {
                        best_name = Some((score, vi));
                    }
                }
                if let Some((_, vi)) = best_name {
                    matched_existing = Some((vi, 0));
                }
            }
        }

        let variant_name = if let Some((vi, _)) = matched_existing {
            let dir_name = existing
                .and_then(|e| e.variants.get(vi))
                .map(|v| v.dir_name.clone())
                .unwrap_or_default();
            // 现有变体名出现在路径里时，以它为边界，保留其下的子目录。
            if !dir_name.is_empty() {
                if let Some(pos) = dirs
                    .iter()
                    .rposition(|seg| name_match_score(seg, &dir_name) > 0)
                {
                    if pos >= after_marker && pos + 1 > strip_dirs {
                        strip_dirs = pos + 1;
                        while strip_dirs < dirs.len() && is_version_like_segment(&dirs[strip_dirs])
                        {
                            strip_dirs += 1;
                        }
                    }
                }
            }
            dir_name
        } else {
            pick_new_variant_name(hint.as_deref(), req, char_dir)
        };
        let variant_name = sanitize_segment(&variant_name);
        let variant_name = if variant_name.is_empty() {
            "口上".to_string()
        } else {
            variant_name
        };

        let unit_idx = units.len();
        for script_idx in &raw.scripts {
            entries[*script_idx].assigned_unit = Some(unit_idx);
        }
        units.push(Unit {
            char_idx: ci,
            parent_dirs: dirs.clone(),
            strip_dirs: strip_dirs.min(dirs.len()),
            prefix_dirs: dirs[..strip_dirs.min(dirs.len())].to_vec(),
            variant_name,
            matched_existing,
            functions,
            total_bytes,
            preference,
        });
    }

    // 4. 同角色同目标变体去重：版本/日期/新旧标记有差异或函数/路径大重合时只留最优单元。
    let mut grouped: BTreeMap<(usize, String), Vec<usize>> = BTreeMap::new();
    for (ui, unit) in units.iter().enumerate() {
        grouped
            .entry((unit.char_idx, unit.variant_name.to_lowercase()))
            .or_default()
            .push(ui);
    }
    let mut kept_unit = vec![true; units.len()];
    for list in grouped.values() {
        if list.len() <= 1 {
            continue;
        }
        let mut sorted = list.clone();
        sorted.sort_by(|a, b| units[*b].priority_cmp(&units[*a]));
        let best = sorted[0];
        for ui in sorted.into_iter().skip(1) {
            let other = &units[ui];
            let top = &units[best];
            let preference_diff =
                other.preference.selection_key_cmp(&top.preference) != Ordering::Equal;
            let func_ov = overlap_count(&other.functions, &top.functions);
            let func_conflict =
                significant_overlap(other.functions.len(), top.functions.len(), func_ov);
            let rel_overlap = {
                let other_names: HashSet<String> = script_rel_paths(&entries, other, ui)
                    .into_iter()
                    .map(|p| p.to_lowercase())
                    .collect();
                script_rel_paths(&entries, top, best)
                    .iter()
                    .any(|p| other_names.contains(&p.to_lowercase()))
            };
            if preference_diff || func_conflict || rel_overlap {
                // 被替代单元里的脚本保留 consumed，不进入 planned；最终统一计入 skipped。
                kept_unit[ui] = false;
            }
        }
    }

    // 修正 assigned_unit：上面循环创建时写的是 units 下标，与 ui 一致；这里重新按 units 下标过滤。
    let surviving_units: Vec<usize> = (0..units.len()).filter(|ui| kept_unit[*ui]).collect();

    // 5. 跨单元函数冲突：高重合时保留优先级更高者（多变体合集、重复复制包）。
    let mut accepted_units: Vec<usize> = Vec::new();
    let mut ordered_units = surviving_units.clone();
    ordered_units.sort_by(|a, b| {
        let a_existing = units[*a].matched_existing.is_some();
        let b_existing = units[*b].matched_existing.is_some();
        b_existing
            .cmp(&a_existing)
            .then_with(|| units[*b].priority_cmp(&units[*a]))
    });
    for ui in ordered_units {
        let conflicts = accepted_units.iter().any(|&kept| {
            let ov = overlap_count(&units[ui].functions, &units[kept].functions);
            significant_overlap(units[ui].functions.len(), units[kept].functions.len(), ov)
        });
        if conflicts {
            kept_unit[ui] = false;
        } else {
            accepted_units.push(ui);
        }
    }

    // 6. 组装脚本目标路径，处理负数标记副本、与现有文件的改名映射/旧文件失效。
    let mut consumed: BTreeSet<String> = BTreeSet::new();
    let mut skipped = 0usize;
    for idx in &script_indices {
        consumed.insert(entries[*idx].rel.clone());
    }
    for entry in entries.iter().filter(|e| e.kind == FileKind::Asset) {
        // 顶层 CSV/ 是游戏表补丁，不归口上目录。
        if entry
            .dirs
            .first()
            .map(|s| s.eq_ignore_ascii_case("csv"))
            .unwrap_or(false)
        {
            continue;
        }
    }

    let mut scratch_counter = 0usize;
    let scratch_dir = unpacked_root.join(".baka_koujou_cleanup");
    let mut planned: Vec<PlannedKoujouFile> = Vec::new();
    let mut planned_keys: HashSet<String> = HashSet::new(); // 小写 target_rel
    let mut asset_unit_marks: Vec<(usize, usize)> = Vec::new();
    let mut output_units: Vec<usize> = Vec::new();

    for &ui in &accepted_units {
        let unit = &units[ui];
        let char_name = &chars.dirs[unit.char_idx].name;
        let base_prefix = format!(
            "{PERSON_DIR_REL}/{}{}",
            char_name,
            if unit.variant_name.is_empty() {
                String::new()
            } else {
                format!("/{}", unit.variant_name)
            }
        );
        let base_prefix = base_prefix.trim_end_matches('/').to_string();
        let mut produced = false;

        let mut unit_scripts: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind == FileKind::Script && e.assigned_unit == Some(ui))
            .map(|(i, _)| i)
            .collect();
        if unit_scripts.is_empty() {
            continue;
        }

        // 单元路径里同时出现旧版/备份和正常文件时，先丢掉带旧标记的文件。
        let any_clean_script = unit_scripts.iter().any(|idx| {
            !has_negative_marker(
                &entries[*idx].dirs[unit.strip_dirs.min(entries[*idx].dirs.len())..],
            )
        });
        if any_clean_script {
            unit_scripts.retain(|idx| {
                !has_negative_marker(
                    &entries[*idx].dirs[unit.strip_dirs.min(entries[*idx].dirs.len())..],
                )
            });
        }

        // 先按原相对路径去重（同路径大小写冲突/复制嵌套）。
        unit_scripts.sort_by(|a, b| script_file_cmp(&entries[*a], &entries[*b]));
        let mut accepted_for_unit: Vec<usize> = Vec::new();
        for idx in unit_scripts.clone() {
            let rel_after = script_rel_after(&entries[idx], unit.strip_dirs);
            let duplicate_rel = accepted_for_unit.iter().any(|&kept| {
                script_rel_after(&entries[kept], unit.strip_dirs).eq_ignore_ascii_case(&rel_after)
            });
            let duplicate_func = accepted_for_unit.iter().any(|&kept| {
                let ov = overlap_count(&entries[idx].functions, &entries[kept].functions);
                significant_overlap(
                    entries[idx].functions.len(),
                    entries[kept].functions.len(),
                    ov,
                ) && (script_rel_after(&entries[idx], unit.strip_dirs)
                    .eq_ignore_ascii_case(&script_rel_after(&entries[kept], unit.strip_dirs))
                    || entries[idx].functions == entries[kept].functions)
            });
            if duplicate_rel || duplicate_func {
                // 未进入 planned 的脚本在收尾时统一计入 skipped。
            } else {
                accepted_for_unit.push(idx);
            }
        }
        unit_scripts = accepted_for_unit;
        if unit_scripts.is_empty() {
            continue;
        }

        let existing_index = existing_by_char.get(&unit.char_idx);
        let matched_variant_idx = unit
            .matched_existing
            .and_then(|(vi, _)| existing_index.and_then(|e| e.variants.get(vi).map(|_| vi)));

        // 新版本文件可能改名：按高重合函数映射到现有变体里的旧文件名，避免两个文件同时被加载。
        let mut target_paths: Vec<(usize, String)> = Vec::new(); // (entry idx, relative to variant dir or char dir)
        let mut claimed_existing: HashSet<String> = HashSet::new(); // 小写 rel
        let mut new_functions_union: BTreeSet<String> = BTreeSet::new();
        for &idx in &unit_scripts {
            for f in &entries[idx].functions {
                new_functions_union.insert(f.clone());
            }
        }
        for &idx in &unit_scripts {
            let entry = &entries[idx];
            let initial_rel = script_rel_after(entry, unit.strip_dirs);
            let mut target_rel = initial_rel.clone();
            if let Some(vi) = matched_variant_idx {
                let variant = &existing_index.unwrap().variants[vi];
                // 1) 精确同名（不区分大小写）→ 沿用现有大小写，覆盖旧文件。
                if let Some(existing_file) = variant
                    .files
                    .iter()
                    .find(|f| f.rel.eq_ignore_ascii_case(&initial_rel))
                {
                    target_rel = existing_file.rel.clone();
                } else if !entry.functions.is_empty() {
                    // 2) 改名文件：找函数重合度最高、尚未被其他新文件认领的旧文件。
                    let mut best: Option<(usize, &ExistingFile)> = None;
                    for old in variant.files.iter().filter(|f| f.is_script) {
                        if claimed_existing.contains(&old.rel.to_lowercase()) {
                            continue;
                        }
                        let ov = overlap_count(&entry.functions, &old.functions);
                        if !significant_overlap(entry.functions.len(), old.functions.len(), ov) {
                            continue;
                        }
                        if best.map(|(o, _)| ov > o).unwrap_or(true) {
                            best = Some((ov, old));
                        }
                    }
                    if let Some((_, old)) = best {
                        target_rel = old.rel.clone();
                    }
                }
            }
            let key = target_rel.to_lowercase();
            if claimed_existing.contains(&key) {
                continue;
            }
            claimed_existing.insert(key);
            target_paths.push((idx, target_rel));
        }

        // 与现有变体函数冲突但没被映射覆盖的旧文件：高重合时写入无害占位，防止 Emuera 重复定义。
        if let Some(vi) = matched_variant_idx {
            let variant = &existing_index.unwrap().variants[vi];
            for old in variant.files.iter().filter(|f| f.is_script) {
                if claimed_existing.contains(&old.rel.to_lowercase()) {
                    continue;
                }
                let ov = overlap_count(&old.functions, &new_functions_union);
                if significant_overlap(old.functions.len(), new_functions_union.len(), ov) {
                    let target_rel = format!("{base_prefix}/{}", old.rel);
                    let stub = ensure_stub_file(&scratch_dir, &mut scratch_counter, &target_rel)?;
                    if planned_keys.insert(target_rel.to_lowercase()) {
                        planned.push(PlannedKoujouFile {
                            source_path: stub,
                            target_rel,
                        });
                        produced = true;
                    }
                }
            }
        }

        // 写入脚本目标。
        for (idx, relative) in target_paths {
            let target_rel = format!("{base_prefix}/{}", sanitize_rel(&relative));
            if planned_keys.insert(target_rel.to_lowercase()) {
                planned.push(PlannedKoujouFile {
                    source_path: entries[idx].path.clone(),
                    target_rel,
                });
                produced = true;
            }
        }
        if produced {
            output_units.push(ui);
        }
    }

    // 7. 附件（图片/音频/CSV）按「最长目录前缀 + 角色线索」归属到已选脚本单元；
    //    顶层 CSV/ 是游戏表补丁，不归口上目录。
    for asset_idx in 0..entries.len() {
        let asset = &entries[asset_idx];
        if asset.kind != FileKind::Asset || asset.assigned_unit.is_some() {
            continue;
        }
        if asset
            .dirs
            .first()
            .map(|s| s.eq_ignore_ascii_case("csv"))
            .unwrap_or(false)
        {
            continue;
        }
        let mut best: Option<(i32, usize)> = None;
        for &ui in &output_units {
            let unit = &units[ui];
            let unit_prefix = &unit.prefix_dirs;
            let prefix_ok = if unit_prefix.is_empty() {
                asset.dirs.is_empty()
                    || asset
                        .dirs
                        .iter()
                        .all(|seg| is_generic_dir(seg) && !seg.eq_ignore_ascii_case("csv"))
            } else {
                asset.dirs.len() >= unit_prefix.len()
                    && asset
                        .dirs
                        .iter()
                        .zip(unit_prefix.iter())
                        .all(|(a, b)| a.eq_ignore_ascii_case(b))
            };
            if !prefix_ok {
                continue;
            }
            let clue = asset_char_clue(asset, unit.char_idx, &chars);
            let score = unit_prefix.len() as i32 * 10 + clue * 100;
            if best.map(|(s, _)| score > s).unwrap_or(true) {
                best = Some((score, ui));
            }
        }
        let Some((_, ui)) = best else {
            continue;
        };
        let unit = &units[ui];
        asset_unit_marks.push((asset_idx, ui));
        let rel_after = if asset.dirs.len() > unit.strip_dirs {
            format!(
                "{}/{}",
                sanitize_rel(&asset.dirs[unit.strip_dirs..].join("/")),
                sanitize_segment(&asset.name)
            )
        } else {
            sanitize_segment(&asset.name)
        };
        consumed.insert(asset.rel.clone());
        if has_negative_marker(&asset.dirs[unit.strip_dirs.min(asset.dirs.len())..])
            || rel_after.is_empty()
        {
            skipped += 1;
            continue;
        }
        let char_name = &chars.dirs[unit.char_idx].name;
        let base_prefix = format!(
            "{PERSON_DIR_REL}/{}{}",
            char_name,
            if unit.variant_name.is_empty() {
                String::new()
            } else {
                format!("/{}", unit.variant_name)
            }
        );
        let target_rel = format!("{}/{}", base_prefix.trim_end_matches('/'), rel_after);
        if planned_keys.insert(target_rel.to_lowercase()) {
            planned.push(PlannedKoujouFile {
                source_path: asset.path.clone(),
                target_rel,
            });
        } else {
            skipped += 1;
        }
    }
    for (asset_idx, ui) in asset_unit_marks {
        if let Some(entry) = entries.get_mut(asset_idx) {
            entry.assigned_unit = Some(ui);
        }
    }

    // 8. 所有与已选脚本相关但未被采用的附件也标记为 consumed，防止旧逻辑把它们当 CSV 表装到根目录。
    for (idx, entry) in entries.iter_mut().enumerate() {
        let _ = idx;
        if entry.kind == FileKind::Asset && entry.assigned_unit.is_none() {
            let matched_any_unit = units.iter().any(|unit| {
                if entry
                    .dirs
                    .first()
                    .map(|s| s.eq_ignore_ascii_case("csv"))
                    .unwrap_or(false)
                {
                    return false;
                }
                unit.prefix_dirs.is_empty()
                    || (entry.dirs.len() >= unit.prefix_dirs.len()
                        && entry
                            .dirs
                            .iter()
                            .zip(unit.prefix_dirs.iter())
                            .all(|(a, b)| a.eq_ignore_ascii_case(b)))
            });
            if matched_any_unit {
                // 归属于被淘汰的版本/重复单元，直接跳过，不再交给旧映射。
                entry.assigned_unit = Some(usize::MAX);
                consumed.insert(entry.rel.clone());
                skipped += 1;
            }
        }
    }

    // 9. 被淘汰单元里的脚本计入 skipped（它们已 consumed，但不会出现在 planned）。
    let planned_source_rels: HashSet<String> = planned
        .iter()
        .filter_map(|p| {
            entries
                .iter()
                .find(|e| e.path == p.source_path)
                .map(|e| e.rel.clone())
        })
        .collect();
    for idx in &script_indices {
        if !planned_source_rels.contains(&entries[*idx].rel) {
            skipped += 1;
        }
    }

    if planned.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "安装包里没有可安装的口上文件",
        )
        .detail(format!("unpacked={}", unpacked_root.display())));
    }
    // 清理脚本的 consumed 集合保持完整；多余文档/未知压缩包留给调用方旧逻辑统计 skipping。
    Ok(Some(LayoutPlan {
        files: planned,
        consumed,
        skipped,
    }))
}

fn asset_char_clue(asset: &ArchiveFile, ci: usize, chars: &CharacterIndex) -> i32 {
    let dir = &chars.dirs[ci];
    if let Some(id) = dir.id {
        if parse_k_ids(&asset.name).iter().any(|found| *found == id) {
            return 2;
        }
        if asset
            .dirs
            .iter()
            .any(|seg| parse_leading_id_allow_pure(seg) == Some(id))
        {
            return 2;
        }
    }
    for seg in &asset.dirs {
        let norm = norm_raw(seg);
        if !norm.is_empty() && dir.aliases.iter().any(|alias| alias == &norm) {
            return 1;
        }
    }
    0
}

fn is_char_marker(seg: &str, char_dir: &CharDir) -> bool {
    let norm = norm_raw(seg);
    if norm.is_empty() {
        return false;
    }
    if norm == norm_raw(&char_dir.name) {
        return true;
    }
    if let Some(id) = char_dir.id {
        if let Some(seg_id) = parse_leading_id_allow_pure(seg) {
            if seg_id == id {
                return true;
            }
        }
    }
    char_dir.aliases.iter().any(|alias| alias == &norm)
}

fn variant_name_matches_hint(variant: &str, hint: Option<&str>, texts: &[String]) -> bool {
    if variant.is_empty() {
        return false;
    }
    if let Some(hint) = hint {
        if name_match_score(hint, variant) > 0 {
            return true;
        }
    }
    texts.iter().any(|text| name_match_score(text, variant) > 0)
}

fn name_match_score(candidate: &str, variant: &str) -> i32 {
    let ck = match_key(candidate);
    let vk = match_key(variant);
    if ck.is_empty() || vk.is_empty() {
        return 0;
    }
    if ck == vk {
        return 1000 + vk.chars().count() as i32 * 10;
    }
    if vk.chars().count() >= 2 && ck.contains(&vk) {
        return 500 + vk.chars().count() as i32 * 10;
    }
    if ck.chars().count() >= 2 && vk.contains(&ck) {
        return 400 + ck.chars().count() as i32 * 10;
    }
    0
}

fn pick_new_variant_name(
    hint: Option<&str>,
    req: &LayoutRequest<'_>,
    char_dir: &CharDir,
) -> String {
    let is_char_only = |name: &str| {
        let key = match_key(name);
        if key.is_empty() {
            return true;
        }
        char_dir.aliases.iter().any(|alias| alias == &key) || norm_raw(&char_dir.name) == key
    };
    if let Some(hint) = hint {
        let cleaned = clean_folder_name(hint);
        if !cleaned.is_empty() && !is_char_only(&cleaned) {
            return cleaned;
        }
    }
    let from_resource = clean_folder_name(req.resource_name);
    if !from_resource.is_empty()
        && !is_char_only(&from_resource)
        && norm_raw(&from_resource).chars().count() >= 2
    {
        return from_resource;
    }
    let from_author = clean_folder_name(req.resource_author);
    if !from_author.is_empty() && !is_char_only(&from_author) {
        return from_author;
    }
    "口上".to_string()
}

fn script_rel_after(entry: &ArchiveFile, strip_dirs: usize) -> String {
    let strip = strip_dirs.min(entry.dirs.len());
    if entry.dirs.len() > strip {
        format!("{}/{}", entry.dirs[strip..].join("/"), entry.name)
    } else {
        entry.name.clone()
    }
}

fn script_rel_paths(entries: &[ArchiveFile], unit: &Unit, unit_idx: usize) -> Vec<String> {
    entries
        .iter()
        .filter(|e| e.kind == FileKind::Script && e.assigned_unit == Some(unit_idx))
        .map(|e| script_rel_after(e, unit.strip_dirs))
        .collect()
}

fn sanitize_rel(rel: &str) -> String {
    rel.split('/')
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .map(sanitize_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn script_file_cmp(a: &ArchiveFile, b: &ArchiveFile) -> Ordering {
    b.functions
        .len()
        .cmp(&a.functions.len())
        .then_with(|| b.size.cmp(&a.size))
        .then_with(|| a.rel.to_lowercase().cmp(&b.rel.to_lowercase()))
}

fn ensure_stub_file(
    scratch_dir: &Path,
    counter: &mut usize,
    target_rel: &str,
) -> LauncherResult<PathBuf> {
    let _ = target_rel;
    std::fs::create_dir_all(scratch_dir)
        .map_err(|err| crate::core::error::io_failure("创建口上清理临时目录", scratch_dir, &err))?;
    *counter += 1;
    let path = scratch_dir.join(format!("stub-{}.ERB", *counter));
    std::fs::write(&path, b"; superseded by Baka Launcher\n")
        .map_err(|err| crate::core::error::io_failure("写入口上清理占位文件", &path, &err))?;
    Ok(path)
}

fn scan_global_function_chars(person_dir: &Path, chars: &CharacterIndex) -> HashMap<String, usize> {
    let mut map: HashMap<String, usize> = HashMap::new();
    for (ci, dir) in chars.dirs.iter().enumerate() {
        let path = person_dir.join(&dir.name);
        let mut files = Vec::new();
        collect_relative_files(&path, "", &mut files);
        for (rel, file_path) in files {
            if !is_script_path(&rel) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&file_path) else {
                continue;
            };
            let funcs = extract_functions(&decode_text(&bytes));
            for func in funcs {
                map.entry(func).or_insert(ci);
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("baka-koujou-layout-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn collect(root: &Path) -> Vec<(String, PathBuf)> {
        let mut files = Vec::new();
        collect_relative_files(root, "", &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files
    }

    fn find<'a>(plan: &'a LayoutPlan, target: &str) -> Option<&'a PlannedKoujouFile> {
        plan.files.iter().find(|file| file.target_rel == target)
    }

    // 风险：散装口上被放到 ERB 根，和本体自带角色口上同时加载，Emuera 刷同函数重复定义。
    #[test]
    fn loose_koujou_maps_under_existing_character_and_variant() {
        let root = temp_root("map");
        let overlay = root.join("overlay");
        let erb = overlay.join("ERB");
        write(
            &erb.join(
                "口上・メッセージ関連/個人口上/024 Chen [橙]/摩卡橙/M_KOJO_K24_2_COUNTER系.ERB",
            ),
            b"@M_KOJO_MOKA_MESSAGE_COUNTER_K24_122_1\nRETURN\n",
        );
        write(&overlay.join("CSV/_Rename.csv"), "24 , 橙\n".as_bytes());
        let unpacked = root.join("unpacked");
        write(
            &unpacked.join("口上更新 摩卡橙ver0.05/摩卡橙/M_KOJO_K24_2_COUNTER系.ERB"),
            b"@M_KOJO_MOKA_MESSAGE_COUNTER_K24_122_1\n@NEW_K24_FUNC\nRETURN\n",
        );
        write(
            &unpacked.join("口上更新 摩卡橙ver0.05/说明.txt"),
            "readme".as_bytes(),
        );
        let files = collect(&unpacked);
        let request = LayoutRequest {
            resource_name: "口上更新 摩卡橙ver0.05",
            resource_author: "摩卡魔卡么么卡",
            characters: &["橙".to_string()],
            existing_erb_root: &erb,
        };
        let plan = plan_layout(&files, &request, &unpacked).unwrap().unwrap();
        assert!(
            find(
                &plan,
                "口上・メッセージ関連/個人口上/024 Chen [橙]/摩卡橙/M_KOJO_K24_2_COUNTER系.ERB"
            )
            .is_some(),
            "{:?}",
            plan.files
        );
        assert!(plan.files.iter().all(|file| file
            .target_rel
            .starts_with("口上・メッセージ関連/個人口上/")));
        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：多个版本/重复副本/多层包装被一起装进同一角色目录，旧版和新版函数互相覆盖。
    #[test]
    fn nested_versions_keep_only_newest_and_strip_wrappers() {
        let root = temp_root("versions");
        let overlay = root.join("overlay");
        let erb = overlay.join("ERB");
        std::fs::create_dir_all(erb.join("口上・メッセージ関連/個人口上/024 Chen [橙]")).unwrap();
        write(&overlay.join("CSV/_Rename.csv"), "24 , 橙\n".as_bytes());
        let unpacked = root.join("unpacked");
        write(
            &unpacked.join("下载/橙口上/0.04/M_KOJO_K24_2_OLD.ERB"),
            b"@OLD_ONLY_K24\n",
        );
        write(
            &unpacked.join("下载/橙口上/0.05/M_KOJO_K24_2_NEW.ERB"),
            b"@NEW_ONLY_K24\n",
        );
        let files = collect(&unpacked);
        let request = LayoutRequest {
            resource_name: "口上更新 摩卡橙ver0.05",
            resource_author: "摩卡魔卡么么卡",
            characters: &["橙".to_string()],
            existing_erb_root: &erb,
        };
        let plan = plan_layout(&files, &request, &unpacked).unwrap().unwrap();
        assert_eq!(plan.files.len(), 1, "{:?}", plan.files);
        assert_eq!(
            plan.files[0].target_rel,
            "口上・メッセージ関連/個人口上/024 Chen [橙]/摩卡橙/M_KOJO_K24_2_NEW.ERB"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：新版口上改了文件名但函数没变，旧文件残留会在 Emuera 里重复定义；改动较小的文件不能被误删。
    #[test]
    fn renamed_file_overwrites_old_path_and_stale_function_file_gets_stub() {
        let root = temp_root("rename");
        let overlay = root.join("overlay");
        let erb = overlay.join("ERB");
        let variant = erb.join("口上・メッセージ関連/個人口上/024 Chen [橙]/摩卡橙");
        write(
            &variant.join("M_KOJO_K24_2_COUNTER.ERB"),
            b"@A_K24\n@B_K24\n@C_K24\n",
        );
        write(
            &variant.join("M_KOJO_K24_2_EVENT.ERB"),
            b"@C_K24\n@D_K24\n@E_K24\n",
        );
        // 共用模板函数，不应因为和旧版有 1 个重名就被判成旧文件。
        write(
            &variant.join("M_KOJO_K24_2_TEMPLATE.ERB"),
            b"@TPL_K24\n@X_K24\n",
        );
        write(&overlay.join("CSV/_Rename.csv"), "24 , 橙\n".as_bytes());
        let unpacked = root.join("unpacked");
        write(
            &unpacked.join("摩卡橙/M_KOJO_K24_2_COUNTER系.ERB"),
            b"@A_K24\n@B_K24\n@C_K24\n@D_K24\n@E_K24\n",
        );
        write(
            &unpacked.join("摩卡橙/M_KOJO_K24_2_TEMPLATE.ERB"),
            b"@TPL_K24\n",
        );
        let files = collect(&unpacked);
        let request = LayoutRequest {
            resource_name: "口上更新 摩卡橙ver0.05",
            resource_author: "摩卡魔卡么么卡",
            characters: &["橙".to_string()],
            existing_erb_root: &erb,
        };
        let plan = plan_layout(&files, &request, &unpacked).unwrap().unwrap();
        let prefix = "口上・メッセージ関連/個人口上/024 Chen [橙]/摩卡橙";
        let renamed = plan
            .files
            .iter()
            .find(|f| f.source_path.ends_with("M_KOJO_K24_2_COUNTER系.ERB"))
            .unwrap();
        assert_eq!(
            renamed.target_rel,
            format!("{prefix}/M_KOJO_K24_2_COUNTER.ERB")
        );
        let stub = find(&plan, &format!("{prefix}/M_KOJO_K24_2_EVENT.ERB")).unwrap();
        let stub_text = std::fs::read_to_string(&stub.source_path).unwrap();
        assert!(stub_text.contains("superseded"), "{stub_text}");
        // TEMPLATE 与新版同名但函数被新版完整覆盖（重名），应走 exact 覆盖；旧路径仍是原路径。
        assert!(find(&plan, &format!("{prefix}/M_KOJO_K24_2_TEMPLATE.ERB")).is_some());
        let _ = std::fs::remove_dir_all(&root);
    }
}
