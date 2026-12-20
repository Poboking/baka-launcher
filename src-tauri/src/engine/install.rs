//! 在线安装的本地步骤：解包、剥单层包装、定位游戏根、清理暂存。
//!
//! 下载在 `download`，任务编排在 `tasks`；这里只做可单测的纯文件操作。

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::paths::{self, LauncherLayout};
use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};

#[cfg(test)]
const ARCHIVE_NAME: &str = "package.zip";

/// rustls 进程内 provider 只安一次。所有自己建 TLS 使用方（下载器、git 传输）先调它。
#[allow(deprecated)] // rustls 0.23 的 provider 安装入口尚未有稳定替代；与 catalog 同源。
pub(crate) fn ensure_tls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// 下载/安装共用的 HTTP 客户端。
pub fn client() -> LauncherResult<reqwest::Client> {
    ensure_tls_provider();
    let builder = reqwest::Client::builder()
        .user_agent("baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)")
        // 死连接别挂着等：连不上 15 秒、数据流停摆 120 秒才失败。不能用总超时——
        // 400 MB 的包在慢网下本来就可能下超过十分钟，续传机会不该被总时限掐死。
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(120));
    // 环境代理 → 系统手动代理 → PAC/WPAD → 直连，与伴随进程同一口径。
    super::http::with_system_proxy(builder)
        .build()
        .map_err(|err| internal("创建 HTTP 客户端失败").detail(err.to_string()))
}

/// 解压游戏发行包（ZIP / 7z / RAR / tar / gz / bz2 / xz / zst，含嵌套包装与分卷）。
///
/// 具体格式嗅探与安全限额在 [`super::game_archive`]；这里保持安装层的旧入口。
#[cfg(test)]
pub fn extract_into(
    archive_path: &Path,
    target: &Path,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    extract_into_with_password(archive_path, target, None, cancel)
}

/// 同 [`extract_into`]，但允许给加密包提供解压密码（官方 EraUma 游戏包用公开密码 `era`）。
pub fn extract_into_with_password(
    archive_path: &Path,
    target: &Path,
    password: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    let passwords: Vec<String> = password
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| vec![value.to_string()])
        .unwrap_or_default();
    super::game_archive::extract_into(archive_path, target, &passwords, cancel)
}

/// 多候选密码入口：目录给出的解压密码 + 各网盘来源提取码，逐个尝试，失败后清目标目录。
pub fn extract_into_with_passwords(
    archive_path: &Path,
    target: &Path,
    passwords: &[String],
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    super::game_archive::extract_into(archive_path, target, passwords, cancel)
}

#[cfg(test)]
const MAX_GAME_DEPTH: usize = 64;

/// 条目相对路径闸（测试与旧调用方保留的薄封装）。
#[cfg(test)]
fn sevenz_relative(raw: &str, is_dir: bool, max_depth: usize) -> Result<PathBuf, LauncherErrorDto> {
    if raw.contains('\0') || raw.contains('\\') {
        return Err(LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包路径非法").detail(raw));
    }
    let trimmed = if is_dir {
        raw.trim_end_matches('/')
    } else {
        raw
    };
    if !is_dir && raw.ends_with('/') {
        return Err(LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包路径非法").detail(raw));
    }
    let normalized = paths::normalize_relative(trimmed).map_err(|_| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包路径非法").detail(raw)
    })?;
    if normalized.split('/').count() > max_depth {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveLimit,
            "安装包目录层级超出限制",
        ));
    }
    let mut relative = PathBuf::new();
    for segment in normalized.split('/') {
        relative.push(segment);
    }
    Ok(relative)
}
/// 把 `from` 整棵树并进 `to`，返回落盘文件数。
///
/// 多部件安装只在这里合并：代码包先铺出游戏根，素材包再并进 `resources/`。
/// 同名文件以 `from` 为准（素材库是权威），目录递归合并。
///
/// `from` 不存在或一个文件都没有 = 上游包结构变了，直接报错 —— 静默放过会装出一个
/// 没有立绘的游戏，而玩家要到进游戏才发现。
pub fn merge_tree(from: &Path, to: &Path) -> LauncherResult<usize> {
    if !from.is_dir() {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "素材包解出来是空的")
                .detail(from.display().to_string()),
        );
    }
    let created = !to.exists();
    let mut moved = 0;
    let result = merge_into(from, to, &mut moved);
    if result.is_ok() && moved == 0 {
        if created {
            let _ = std::fs::remove_dir_all(to);
        }
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "素材包里没有文件")
                .detail(from.display().to_string()),
        );
    }
    result?;
    Ok(moved)
}

fn merge_into(from: &Path, to: &Path, moved: &mut usize) -> LauncherResult<()> {
    std::fs::create_dir_all(to)
        .map_err(|err| crate::core::error::io_failure("创建素材目录", to, &err))?;
    let entries = std::fs::read_dir(from)
        .map_err(|err| crate::core::error::io_failure("读取素材目录", from, &err))?;
    for entry in entries {
        let entry =
            entry.map_err(|err| crate::core::error::io_failure("读取素材目录", from, &err))?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        let kind = entry
            .file_type()
            .map_err(|err| crate::core::error::io_failure("读取素材目录", &source, &err))?;
        if kind.is_dir() {
            merge_into(&source, &target, moved)?;
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        if target.exists() {
            let _ = std::fs::remove_file(&target);
        }
        if std::fs::rename(&source, &target).is_err() {
            // 跨卷（暂存和游戏目录不在同一个盘）时 rename 会失败，退回复制。
            std::fs::copy(&source, &target)
                .map_err(|err| crate::core::error::io_failure("写入素材文件", &target, &err))?;
            let _ = std::fs::remove_file(&source);
        }
        *moved += 1;
    }
    Ok(())
}

/// 剥掉单层包装目录（zip 常见的 `eraTW/...`），返回真正的游戏根。
#[cfg(test)]
pub fn strip_single_wrapper(source: &Path) -> LauncherResult<PathBuf> {
    let mut dirs = Vec::new();
    let mut files = 0usize;
    let entries = std::fs::read_dir(source)
        .map_err(|err| crate::core::error::io_failure("读取解压目录", source, &err))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "__MACOSX" || name == ".DS_Store" {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => dirs.push(entry.path()),
            Ok(kind) if kind.is_file() => files += 1,
            _ => {}
        }
    }
    if files == 0 && dirs.len() == 1 {
        return Ok(dirs.remove(0));
    }
    Ok(source.to_path_buf())
}

fn is_junk_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "__macosx" | ".ds_store" | "thumbs.db" | "desktop.ini" | ".git" | ".svn" | ".hg"
    ) || lower.starts_with("._")
}

fn is_metadata_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("readme")
        || lower.starts_with("说明")
        || lower.starts_with("必看")
        || lower.starts_with("解压")
    {
        return true;
    }
    const SUFFIXES: [&str; 18] = [
        ".txt", ".md", ".url", ".lnk", ".htm", ".html", ".nfo", ".jpg", ".jpeg", ".png", ".gif",
        ".webp", ".bmp", ".pdf", ".doc", ".docx", ".rtf", ".chm",
    ];
    SUFFIXES.iter().any(|suffix| lower.ends_with(suffix))
}

fn dir_children(dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (dirs, files);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if is_junk_entry(&name) {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => dirs.push(entry.path()),
            Ok(kind) if kind.is_file() => files.push(entry.path()),
            _ => {}
        }
    }
    (dirs, files)
}

fn is_era_content_dir(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
            && matches!(name.as_str(), "erb" | "ere" | "csv")
        {
            return true;
        }
    }
    false
}

/// 目录本身像游戏根的程度（越大越像）。ERB / EraUma 前缀的权重高于单独一个 exe：
/// 网盘包里常把「模拟器」和「游戏目录」并排放在一起，不能因为模拟器文件夹有 exe 就选错根。
fn dir_game_score(dir: &Path) -> i64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut score = 0i64;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_ascii_lowercase();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            match lower.as_str() {
                "erb" => score += 1000,
                "game" => {
                    if is_era_content_dir(&entry.path()) {
                        score += 1200;
                    } else {
                        score += 150;
                    }
                }
                "ere" => score += 700,
                "csv" => score += 250,
                _ => {}
            }
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        if lower.ends_with(".exe")
            && !lower.starts_with("unins")
            && !lower.starts_with("setup")
            && !lower.starts_with("install")
            && !lower.starts_with("vcredist")
            && !lower.starts_with("dxsetup")
        {
            if lower.starts_with("emuera") {
                score += 500;
            } else {
                score += 300;
            }
        } else if lower.ends_with(".erb") {
            score += 350;
        } else if lower.ends_with(".pfs") || lower == "data.win" {
            score += 200;
        }
    }
    score
}

fn version_tokens(text: &str) -> Option<Vec<u64>> {
    let mut out = Vec::new();
    let mut current = 0u64;
    let mut in_number = false;
    for ch in text.chars() {
        if let Some(digit) = ch.to_digit(10) {
            current = current.saturating_mul(10).saturating_add(u64::from(digit));
            in_number = true;
        } else if in_number {
            out.push(current);
            current = 0;
            in_number = false;
            if out.len() >= 4 {
                break;
            }
        }
    }
    if in_number && out.len() < 4 {
        out.push(current);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn normalize_hint(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

fn hint_matches(dir: &Path, hint: Option<&str>) -> bool {
    let Some(hint) = hint.map(normalize_hint).filter(|text| text.len() >= 2) else {
        return false;
    };
    let Some(name) = dir.file_name() else {
        return false;
    };
    let name = normalize_hint(&name.to_string_lossy());
    if name.len() < 2 {
        return false;
    }
    if name.contains(&hint) || hint.contains(&name) {
        return true;
    }
    // 条目名往往带空格/符号分隔：「eraTW 蛇版 4.981」与目录名 `eratw-v4.981` 只需关键词命中。
    let mut token = String::new();
    let mut tokens: Vec<String> = Vec::new();
    for ch in hint.chars() {
        if ch.is_ascii_alphanumeric() || !ch.is_ascii() {
            token.push(ch);
        } else if !token.is_empty() {
            tokens.push(std::mem::take(&mut token));
        }
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    tokens
        .iter()
        .filter(|part| part.chars().count() >= 3)
        .any(|part| name.contains(part.as_str()))
}

fn keyword_bias(dir: &Path) -> i64 {
    let lower = dir
        .file_name()
        .map(|value| value.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut bias = 0i64;
    for keyword in [
        "最新", "newest", "latest", "final", "最终", "修复", "fix", "汉化", "完整", "蛇版",
    ] {
        if lower.contains(keyword) {
            bias += 1;
        }
    }
    for keyword in [
        "备份", "backup", "旧", "old", "弃坑", "demo", "test", "beta", "debug", "损坏",
    ] {
        if lower.contains(keyword) {
            bias -= 1;
        }
    }
    bias
}

/// 找到素材包/资源包的内容根：只剥掉归档自带的单层包装目录（`repo-<sha>/`）。
///
/// 资源包要整棵合并进 `into` 指定的子目录，绝不能跑 [`resolve_extracted_root`] 的
/// “找游戏根”启发式：素材树里只要有一个 `.erb`（如 `As06MARK-IV/TEST.ERB`），
/// 整包就会被当成游戏根，只合并那一个子目录，其余素材全丢。
pub fn resolve_payload_root(source: &Path) -> LauncherResult<PathBuf> {
    if !source.is_dir() {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "解压目录不存在")
                .detail(source.display().to_string()),
        );
    }
    let mut current = source.to_path_buf();
    loop {
        let (dirs, files) = dir_children(&current);
        if dirs.len() == 1 && files.is_empty() {
            current = dirs.into_iter().next().unwrap_or(current);
            continue;
        }
        break;
    }
    Ok(current)
}

/// 找到解包树里的游戏根：
/// 1. 连续剥掉「只有一层子目录 + 说明文档」的包装；
/// 2. 在剩余树里找带游戏特征的目录（ERB / game/ere / 可执行文件等）；
/// 3. 同一层出现多个版本时，按条目名匹配、可玩性、版本号与关键词选最优的一个。
///
/// 包里如果并排放着多个版本，只安装选中的那个版本；其余目录留在暂存区随清理删除。
pub fn resolve_extracted_root(source: &Path, hint: Option<&str>) -> LauncherResult<PathBuf> {
    if !source.is_dir() {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "解压目录不存在")
                .detail(source.display().to_string()),
        );
    }
    let mut current = source.to_path_buf();
    loop {
        if dir_game_score(&current) > 0 {
            break;
        }
        let (dirs, files) = dir_children(&current);
        let files_are_metadata = files.iter().all(|file| {
            file.file_name()
                .map(|name| is_metadata_file(&name.to_string_lossy()))
                .unwrap_or(false)
        });
        if dirs.len() == 1 && files_are_metadata {
            current = dirs.into_iter().next().unwrap_or(current);
            continue;
        }
        break;
    }

    struct Candidate {
        path: PathBuf,
        depth: usize,
        score: i64,
        hint: bool,
        bias: i64,
        version: Option<Vec<u64>>,
    }
    fn collect(dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<(PathBuf, usize, i64)>) {
        if depth > max_depth {
            return;
        }
        let score = dir_game_score(dir);
        if score > 0 {
            out.push((dir.to_path_buf(), depth, score));
            return;
        }
        let (dirs, _) = dir_children(dir);
        for child in dirs {
            collect(&child, depth + 1, max_depth, out);
        }
    }
    let mut found = Vec::new();
    collect(&current, 0, 6, &mut found);
    let mut candidates: Vec<Candidate> = found
        .into_iter()
        .filter(|(path, _, _)| {
            // 已经有祖先目录像游戏根，就不把里面的子目录（例如 game/ 前缀）重复当候选。
            !path
                .ancestors()
                .skip(1)
                .any(|ancestor| ancestor.starts_with(&current) && dir_game_score(ancestor) > 0)
        })
        .map(|(path, depth, score)| Candidate {
            hint: hint_matches(&path, hint),
            bias: keyword_bias(&path),
            version: version_tokens(
                &path
                    .file_name()
                    .map(|value| value.to_string_lossy().to_string())
                    .unwrap_or_default(),
            ),
            depth,
            score,
            path,
        })
        .collect();

    if candidates.is_empty() {
        return Ok(current);
    }
    candidates.sort_by(|left, right| {
        right
            .hint
            .cmp(&left.hint)
            .then_with(|| right.score.cmp(&left.score))
            .then_with(|| right.version.cmp(&left.version))
            .then_with(|| right.bias.cmp(&left.bias))
            .then_with(|| left.depth.cmp(&right.depth))
            .then_with(|| left.path.cmp(&right.path))
    });
    Ok(candidates
        .into_iter()
        .next()
        .map(|candidate| candidate.path)
        .unwrap_or(current))
}

/// 按游戏定义的 `install.basePrefix` 把解包树收进前缀目录（如 EraUma 的 `game/`）。
///
/// 两种来源形态都要得到同一个结果：archive 里本来就带 `game/`（直接返回），
/// 或 archive 只有 `game/` 一层被 `strip_single_wrapper` 剥掉了 / 根是散文件（包进前缀）。
pub fn ensure_prefix_root(root: PathBuf, staging: &Path, prefix: &str) -> LauncherResult<PathBuf> {
    let normalized = paths::normalize_relative(prefix)?;
    if root.join(&normalized).is_dir() {
        return Ok(root);
    }
    let wrapped = staging.join("prefixed-root");
    if wrapped.exists() {
        std::fs::remove_dir_all(&wrapped)
            .map_err(|err| crate::core::error::io_failure("清理封套目录", &wrapped, &err))?;
    }
    std::fs::create_dir_all(&wrapped)
        .map_err(|err| crate::core::error::io_failure("创建封套目录", &wrapped, &err))?;
    let dest = paths::resolve_relative(&wrapped, &normalized)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| crate::core::error::io_failure("创建封套前缀目录", parent, &err))?;
    }
    if std::fs::rename(&root, &dest).is_err() {
        copy_tree(&root, &dest)?;
        let _ = std::fs::remove_dir_all(&root);
    }
    Ok(wrapped)
}

fn copy_tree(from: &Path, to: &Path) -> LauncherResult<()> {
    std::fs::create_dir_all(to)
        .map_err(|err| crate::core::error::io_failure("创建目标目录", to, &err))?;
    let entries = std::fs::read_dir(from)
        .map_err(|err| crate::core::error::io_failure("读取源目录", from, &err))?;
    for entry in entries {
        let entry =
            entry.map_err(|err| crate::core::error::io_failure("读取源目录", from, &err))?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        let kind = entry
            .file_type()
            .map_err(|err| crate::core::error::io_failure("读取源文件信息", &source, &err))?;
        if kind.is_dir() {
            copy_tree(&source, &target)?;
        } else if kind.is_file() {
            std::fs::copy(&source, &target)
                .map_err(|err| crate::core::error::io_failure("复制封套文件", &target, &err))?;
        }
    }
    Ok(())
}

/// 在根目录与一层包装里找该当启动目标的 exe。
///
/// 命名惯例（`Emuera*` / `emuera*`）优先，判不出来再问游戏侧登记的取证探测器
/// （`eraQueenA+.exe`、`EraSQN.exe` 这类改名引擎靠它）。判定是游戏知识，
/// 这里只做装配，见 [`crate::engine::execprobe`]。
pub fn probe_executable(root: &Path) -> Option<String> {
    let mut candidates: Vec<(PathBuf, String, usize)> = Vec::new();
    collect_executables(root, root, 0, &mut candidates);
    candidates.sort_by_key(|(_, name, depth)| {
        let lower = name.to_ascii_lowercase();
        let arch = if lower.contains("x64") {
            0
        } else if lower.contains("x86") {
            2
        } else {
            1
        };
        let lazy = if lower.contains("lazyloading") { 0 } else { 1 };
        (arch, lazy, *depth, name.clone())
    });
    if let Some((_, relative, _)) = candidates.into_iter().next() {
        return Some(relative.replace('\\', "/"));
    }
    crate::engine::execprobe::probe(root)
}

/// 游戏根可能还有几层包装；最多往里探 4 层，优先浅层。
fn collect_executables(
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<(PathBuf, String, usize)>,
) {
    const MAX_PROBE_DEPTH: usize = 4;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if is_junk_entry(&name) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if depth < MAX_PROBE_DEPTH {
                collect_executables(root, &path, depth + 1, out);
            }
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("emuera") && lower.ends_with(".exe") {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push((path.clone(), rel.to_string_lossy().to_string(), depth));
            }
        }
    }
}

/// 只删除 `launcher/install/` 下的暂存；任何越界路径一律拒绝。
pub fn cleanup_staging(layout: &LauncherLayout, path: &Path) -> LauncherResult<()> {
    let root = layout.install_root();
    if !paths::path_has_prefix(&root, path) || path == root {
        return Err(internal("拒绝清理越界安装目录").detail(path.display().to_string()));
    }
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(crate::core::error::io_failure("清理安装暂存", path, &err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "baka-install-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn strips_single_wrapper_but_not_flat_tree() {
        let root = temp_dir("wrapper");
        let wrapper = root.join("eraTW");
        std::fs::create_dir_all(&wrapper).unwrap();
        std::fs::write(wrapper.join("Emuera_x64.exe"), b"x").unwrap();
        assert_eq!(strip_single_wrapper(&root).unwrap(), wrapper);

        std::fs::write(root.join("readme.txt"), b"x").unwrap();
        assert_eq!(strip_single_wrapper(&root).unwrap(), root);
        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：网盘包多层包装 + 同目录并排多个版本，选错根会把旧版/空壳/模拟器目录当游戏装出去。
    #[test]
    fn resolves_wrapped_multi_version_root_best_candidate() {
        let base = temp_dir("resolve-root");
        let wrapper = base.join("下载资源");
        let era = wrapper.join("eratw-4.980-旧版");
        std::fs::create_dir_all(era.join("ERB")).unwrap();
        std::fs::write(era.join("Emuera_x64.exe"), b"x").unwrap();
        std::fs::write(era.join("ERB").join("a.erb"), b"x").unwrap();
        let newer = wrapper.join("eratw v4.981 汉化");
        std::fs::create_dir_all(newer.join("ERB")).unwrap();
        std::fs::write(newer.join("Emuera_x64.exe"), b"x").unwrap();
        std::fs::write(newer.join("ERB").join("a.erb"), b"x").unwrap();
        let emu = wrapper.join("Emuera模拟器");
        std::fs::create_dir_all(&emu).unwrap();
        std::fs::write(emu.join("Emuera_x64.exe"), b"x").unwrap();
        std::fs::write(wrapper.join("readme.txt"), b"x").unwrap();
        let picked = resolve_extracted_root(&base, Some("eraTW 蛇版 4.981")).unwrap();
        assert_eq!(picked, newer);

        let nested = base.join("only");
        let deep = nested.join("a").join("b").join("era_game");
        std::fs::create_dir_all(deep.join("game").join("csv")).unwrap();
        std::fs::create_dir_all(deep.join("game").join("ere")).unwrap();
        std::fs::write(deep.join("game").join("csv").join("a.csv"), b"x").unwrap();
        let picked = resolve_extracted_root(&nested, None).unwrap();
        assert_eq!(picked, deep);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn probes_x64_lazyloading_first() {
        let root = temp_dir("probe");
        std::fs::write(root.join("Emuera_x86.exe"), b"x").unwrap();
        std::fs::write(root.join("Emuera_LazyLoadingV3.0_x64.exe"), b"x").unwrap();
        std::fs::write(root.join("other.exe"), b"x").unwrap();
        assert_eq!(
            probe_executable(&root).as_deref(),
            Some("Emuera_LazyLoadingV3.0_x64.exe")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：EraUma 解包后没有 game/ 前缀（或把 game/ 当包装剥掉），启动器找不到 game/ 只能报路径错误。
    #[test]
    fn prefix_root_wraps_flat_and_stripped_game_trees() {
        let base = temp_dir("prefix");
        let flat = base.join("flat");
        std::fs::create_dir_all(flat.join("csv")).unwrap();
        std::fs::write(flat.join("csv").join("a.csv"), b"x").unwrap();
        let staged = base.join("staging");
        std::fs::create_dir_all(&staged).unwrap();
        let wrapped = ensure_prefix_root(flat, &staged, "game").unwrap();
        assert!(wrapped.join("game").join("csv").join("a.csv").is_file());

        let already = base.join("already");
        std::fs::create_dir_all(already.join("game").join("ere")).unwrap();
        let keep = ensure_prefix_root(already.clone(), &base.join("staging2"), "game").unwrap();
        assert_eq!(keep, already);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rejects_path_escape_and_leaves_no_target() {
        use std::io::Write;
        let staging = temp_dir("slip");
        let archive = staging.join(ARCHIVE_NAME);
        let file = std::fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("../evil.txt", options).unwrap();
        zip.write_all(b"x").unwrap();
        zip.finish().unwrap();

        let target = staging.join("source");
        let err = extract_into(&archive, &target, None).unwrap_err();
        assert_eq!(err.code, "LAUNCHER_ARCHIVE_INVALID");
        assert!(!target.exists());
        assert!(!staging.parent().unwrap().join("evil.txt").exists());
        let _ = std::fs::remove_dir_all(&staging);
    }

    // 风险：素材包并进了错误的层级（多套一层 `resources/resources`），装出来的游戏
    // 能启动、但没有一张立绘，而且全程不报错 —— 玩家进了游戏才发现。
    #[test]
    fn merges_asset_tree_flat_into_subdir() {
        let base = temp_dir("merge");
        let game = base.join("game");
        let assets = base.join("assets");
        std::fs::create_dir_all(game.join("ERB")).unwrap();
        std::fs::create_dir_all(assets.join("universal")).unwrap();
        std::fs::write(assets.join("BGI.csv"), b"a").unwrap();
        std::fs::write(assets.join("universal").join("bg.webp"), b"b").unwrap();

        let moved = merge_tree(&assets, &game.join("resources")).unwrap();

        assert_eq!(moved, 2);
        assert!(game.join("resources").join("BGI.csv").is_file());
        assert!(game
            .join("resources")
            .join("universal")
            .join("bg.webp")
            .is_file());
        assert!(!game.join("resources").join("assets").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：轻量立绘并进 `resources/BGI` 时把 `resources/` 下已有的东西一起清掉 ——
    // 蛇版两个变体共用同一套落位代码，写错一层就只剩一堆没有背景的立绘。
    #[test]
    fn nested_asset_slot_keeps_resources_siblings() {
        let base = temp_dir("merge-nested");
        let game = base.join("game");
        let assets = base.join("assets");
        std::fs::create_dir_all(game.join("resources").join("BGM")).unwrap();
        std::fs::create_dir_all(assets.join("00")).unwrap();
        std::fs::write(game.join("resources").join("BGM").join("bgm.ogg"), b"bgm").unwrap();
        std::fs::write(assets.join("BGI.csv"), b"bgi").unwrap();
        std::fs::write(assets.join("00").join("face.webp"), b"face").unwrap();

        let moved = merge_tree(&assets, &game.join("resources").join("BGI")).unwrap();

        assert_eq!(moved, 2);
        assert!(game.join("resources").join("BGI").join("BGI.csv").is_file());
        assert!(game
            .join("resources")
            .join("BGI")
            .join("00")
            .join("face.webp")
            .is_file());
        assert!(game.join("resources").join("BGM").join("bgm.ogg").is_file());
        assert!(!game.join("BGI.csv").exists(), "素材不能漏到游戏根");
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：素材包解出空树（上游改了包结构），静默合并会装出一个空 resources/。
    #[test]
    fn rejects_empty_asset_tree() {
        let base = temp_dir("merge-empty");
        let game = base.join("game");
        let assets = base.join("assets");
        std::fs::create_dir_all(game.join("ERB")).unwrap();
        std::fs::create_dir_all(&assets).unwrap();

        let err = merge_tree(&assets, &game.join("resources")).unwrap_err();

        assert_eq!(err.code, "LAUNCHER_ARCHIVE_INVALID");
        assert!(!game.join("resources").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：7z 条目名没走同一套相对路径闸，`..` / 盘符 / 反斜杠能把文件写出解压目录。
    #[test]
    fn sevenz_entry_paths_are_guarded() {
        for bad in [
            "../evil.txt",
            "a/../../evil",
            "C:/Windows/x",
            "a\\b.txt",
            "/abs",
        ] {
            assert!(
                sevenz_relative(bad, false, MAX_GAME_DEPTH).is_err(),
                "应拒绝 {bad:?}"
            );
        }
        let ok = sevenz_relative("erauma-3.304/csv/a.csv", false, MAX_GAME_DEPTH).unwrap();
        assert_eq!(ok, PathBuf::from("erauma-3.304").join("csv").join("a.csv"));
        assert!(sevenz_relative("a/b/c", false, 2).is_err());
        assert_eq!(
            sevenz_relative("game/sav", true, MAX_GAME_DEPTH).unwrap(),
            PathBuf::from("game").join("sav")
        );
    }

    /// 真实 EraUma 7z 包冒烟：加密 7z + 公开密码 → 解包 → 剥单层包装。
    /// 默认套件零网络；需要真实包时用 `BAKA_SMOKE_ERA_ARCHIVE` 指定路径手动跑。
    #[test]
    #[ignore = "需要真实 EraUma 7z：BAKA_SMOKE_ERA_ARCHIVE"]
    fn smoke_real_erauma_7z_archive() {
        let archive = std::env::var("BAKA_SMOKE_ERA_ARCHIVE")
            .expect("缺少 BAKA_SMOKE_ERA_ARCHIVE（真实 erauma-3.304.7z 路径）");
        let staging = temp_dir("erauma-real");
        let source = staging.join("source");
        extract_into_with_password(Path::new(&archive), &source, Some("era"), None)
            .expect("真实 EraUma 7z 解压失败");
        let root = strip_single_wrapper(&source).expect("剥包装失败");
        assert!(root.join("ere").is_dir() || root.join("csv").is_dir());
        eprintln!("EraUma 游戏根：{}", root.display());
        let _ = std::fs::remove_dir_all(&staging);
    }

    /// 真实 wiki 包冒烟：88 MB 下载 → SHA-1 → 解包 → 剥包装 → 找到 exe。    /// 默认套件零网络；改动下载/解压后手动跑。
    #[test]
    #[ignore]
    fn smoke_real_eratw_archive() {
        let staging = temp_dir("real");
        let client = client().unwrap();
        let archive = staging.join(ARCHIVE_NAME);
        let report = tauri::async_runtime::block_on(crate::engine::download::download(
            &client,
            "https://cdn.erag.eu.org/eraTheWorld.zip",
            &archive,
            Some("c575bdbb2a9b9997f03e08f6e9b3072b52840bd5"),
            &std::sync::atomic::AtomicBool::new(false),
            &|_, _| {},
        ))
        .expect("真实安装包下载失败");
        eprintln!("下载：{} 字节", report.bytes);
        let source = staging.join("source");
        extract_into(&archive, &source, None).expect("真实安装包解压失败");
        let root = strip_single_wrapper(&source).expect("剥包装失败");
        let exe = probe_executable(&root).expect("没有找到 Emuera exe");
        eprintln!("游戏根：{}，程序：{exe}", root.display());
        assert!(root.join(exe.replace('/', "\\")).is_file() || root.join(&exe).is_file());
        let _ = std::fs::remove_dir_all(&staging);
    }
}
