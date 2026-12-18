//! 在线安装的本地步骤：解包、剥单层包装、定位游戏根、清理暂存。
//!
//! 下载在 `download`，任务编排在 `tasks`；这里只做可单测的纯文件操作。

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::paths::{self, LauncherLayout};
use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};

#[cfg(test)]
const ARCHIVE_NAME: &str = "package.zip";
/// 游戏发行包比插件包大：eraTW 包内已有 5679 条目。仍设硬上限，避免解压炸弹。
const MAX_GAME_ENTRIES: usize = 100_000;
const MAX_GAME_DEPTH: usize = 64;
const MAX_GAME_UNPACKED_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// 下载/安装共用的 HTTP 客户端（rustls 进程内 provider 只安一次）。
#[allow(deprecated)] // rustls 0.23 的 provider 安装入口尚未有稳定替代；与 catalog 同源。
pub fn client() -> LauncherResult<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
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

/// 把任意一个 zip 解到指定目录。多部件安装（代码 + 素材）每个部件各解一处。
///
/// 不复用 `archive_guard`：内容包契约明确拒绝目录条目，而游戏发行包普遍带
/// `dir/` 条目。这里用 `zip::ZipArchive::enclosed_name` 做逃逸闸，再按契约表
/// 收紧条目数、深度与解压字节；符号链接/设备条目一律跳过。
///
/// `cancel` 每 64 个条目查一次：eraTW 有 5679 条目，全量解压是秒级，取消若只在
/// 解压前后各看一眼，玩家按下取消后要盯着"正在取消"等到整棵树落地。
#[cfg(test)]
pub fn extract_into(
    archive_path: &Path,
    target: &Path,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    extract_into_with_password(archive_path, target, None, cancel)
}

/// 同 [`extract_into`]，但允许给加密的 7z 提供解压密码（官方 EraUma 游戏包用公开密码 `era`）。
///
/// 格式按文件头识别（不信任扩展名：暂存文件一律叫 `part-N.zip`）。ZIP 与 7z 共用同一套
/// 条目数、层级与解压字节上限；任何失败都清掉目标目录，不留下半棵树。
pub fn extract_into_with_password(
    archive_path: &Path,
    target: &Path,
    password: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    let result = match archive_kind(archive_path)? {
        ArchiveKind::Zip => extract_archive(
            archive_path,
            target,
            MAX_GAME_ENTRIES,
            MAX_GAME_DEPTH,
            MAX_GAME_UNPACKED_BYTES,
            cancel,
        ),
        ArchiveKind::SevenZ => extract_sevenz(
            archive_path,
            target,
            password,
            MAX_GAME_ENTRIES,
            MAX_GAME_DEPTH,
            MAX_GAME_UNPACKED_BYTES,
            cancel,
        ),
    };
    if result.is_err() {
        let _ = std::fs::remove_dir_all(target);
    }
    result
}

enum ArchiveKind {
    Zip,
    SevenZ,
}

/// 7z 签名 `7z¼¯'\x1c`；其余按 ZIP 交给 zip 解析器报错（不猜）。
fn archive_kind(archive_path: &Path) -> LauncherResult<ArchiveKind> {
    use std::io::Read;
    let mut head = [0u8; 6];
    let mut file = std::fs::File::open(archive_path)
        .map_err(|err| crate::core::error::io_failure("打开安装包", archive_path, &err))?;
    let mut filled = 0;
    while filled < head.len() {
        let read = file
            .read(&mut head[filled..])
            .map_err(|err| crate::core::error::io_failure("读取安装包", archive_path, &err))?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    if filled == head.len() && head == [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C] {
        return Ok(ArchiveKind::SevenZ);
    }
    Ok(ArchiveKind::Zip)
}

fn cancelled_error() -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消")
}

fn sevenz_failure(code: ErrorCode, message: &str, detail: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(code, message.to_string()).detail(detail.into())
}

fn map_sevenz_error(err: sevenz_rust::Error) -> LauncherErrorDto {
    match err {
        sevenz_rust::Error::PasswordRequired => {
            sevenz_failure(ErrorCode::ArchiveInvalid, "安装包需要解压密码", "缺少密码")
        }
        sevenz_rust::Error::ChecksumVerificationFailed
        | sevenz_rust::Error::MaybeBadPassword(_) => sevenz_failure(
            ErrorCode::ArchiveInvalid,
            "安装包无法解压",
            format!("{err:?}（密码错误或数据损坏）"),
        ),
        sevenz_rust::Error::UnsupportedCompressionMethod(method) => sevenz_failure(
            ErrorCode::ArchiveInvalid,
            "安装包无法解压",
            format!("不支持的压缩方式：{method}"),
        ),
        other => sevenz_failure(
            ErrorCode::ArchiveInvalid,
            "安装包无法解压",
            format!("{other:?}"),
        ),
    }
}

/// 7z 条目名先过同一套相对路径闸（禁 `..`、盘符、反斜杠、控制字符），再限层级。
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

fn extract_sevenz(
    archive_path: &Path,
    target: &Path,
    password: Option<&str>,
    max_entries: usize,
    max_depth: usize,
    max_unpacked_bytes: u64,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    use std::io::{Read, Write};
    use std::sync::atomic::Ordering;

    let file = std::fs::File::open(archive_path)
        .map_err(|err| crate::core::error::io_failure("打开安装包", archive_path, &err))?;
    let len = file
        .metadata()
        .map_err(|err| crate::core::error::io_failure("读取安装包信息", archive_path, &err))?
        .len();
    let password = sevenz_rust::Password::from(password.unwrap_or(""));
    let mut reader =
        sevenz_rust::SevenZReader::new(file, len, password).map_err(map_sevenz_error)?;
    std::fs::create_dir_all(target)
        .map_err(|err| crate::core::error::io_failure("创建解压目录", target, &err))?;

    let mut failure: Option<LauncherErrorDto> = None;
    let mut entries = 0usize;
    let mut total = 0u64;
    let outcome =
        reader.for_each_entries(&mut |entry: &sevenz_rust::SevenZArchiveEntry,
                                      input: &mut dyn Read| {
            let is_cancelled = cancel
                .map(|flag| flag.load(Ordering::SeqCst))
                .unwrap_or(false);
            if is_cancelled {
                failure = Some(cancelled_error());
                return Err(sevenz_rust::Error::other("cancelled"));
            }
            entries += 1;
            if entries > max_entries {
                failure = Some(
                    LauncherErrorDto::new(ErrorCode::ArchiveLimit, "安装包文件数量超出限制")
                        .detail(format!("more than {max_entries} entries")),
                );
                return Err(sevenz_rust::Error::other("too many entries"));
            }
            let raw = entry.name();
            let relative = match sevenz_relative(raw, entry.is_directory(), max_depth) {
                Ok(relative) => relative,
                Err(err) => {
                    failure = Some(err);
                    return Err(sevenz_rust::Error::other("bad entry path"));
                }
            };
            let out_path = target.join(&relative);
            if entry.is_directory() {
                if let Err(err) = std::fs::create_dir_all(&out_path) {
                    failure = Some(crate::core::error::io_failure(
                        "创建解压目录",
                        &out_path,
                        &err,
                    ));
                    return Err(sevenz_rust::Error::other("mkdir failed"));
                }
                return Ok(true);
            }
            if total.saturating_add(entry.size()) > max_unpacked_bytes {
                failure = Some(LauncherErrorDto::new(
                    ErrorCode::ArchiveLimit,
                    "安装包解压后超出大小限制",
                ));
                return Err(sevenz_rust::Error::other("unpacked limit"));
            }
            if let Some(parent) = out_path.parent() {
                if let Err(err) = std::fs::create_dir_all(parent) {
                    failure = Some(crate::core::error::io_failure("创建解压目录", parent, &err));
                    return Err(sevenz_rust::Error::other("mkdir failed"));
                }
            }
            let mut output = match std::fs::File::create(&out_path) {
                Ok(file) => file,
                Err(err) => {
                    failure = Some(crate::core::error::io_failure(
                        "创建解压文件",
                        &out_path,
                        &err,
                    ));
                    return Err(sevenz_rust::Error::other("create failed"));
                }
            };
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                if cancel
                    .map(|flag| flag.load(Ordering::SeqCst))
                    .unwrap_or(false)
                {
                    failure = Some(cancelled_error());
                    return Err(sevenz_rust::Error::other("cancelled"));
                }
                let read = match input.read(&mut buffer) {
                    Ok(read) => read,
                    Err(err) => {
                        failure = Some(sevenz_failure(
                            ErrorCode::ArchiveInvalid,
                            "安装包无法解压",
                            err.to_string(),
                        ));
                        return Err(sevenz_rust::Error::other("read failed"));
                    }
                };
                if read == 0 {
                    break;
                }
                if total.saturating_add(read as u64) > max_unpacked_bytes {
                    failure = Some(LauncherErrorDto::new(
                        ErrorCode::ArchiveLimit,
                        "安装包解压后超出大小限制",
                    ));
                    return Err(sevenz_rust::Error::other("unpacked limit"));
                }
                if let Err(err) = output.write_all(&buffer[..read]) {
                    failure = Some(crate::core::error::io_failure(
                        "写入解压文件",
                        &out_path,
                        &err,
                    ));
                    return Err(sevenz_rust::Error::other("write failed"));
                }
                total = total.saturating_add(read as u64);
            }
            Ok(true)
        });
    if let Some(err) = failure {
        return Err(err);
    }
    outcome.map_err(map_sevenz_error)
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

fn extract_archive(
    archive_path: &Path,
    target: &Path,
    max_entries: usize,
    max_depth: usize,
    max_unpacked_bytes: u64,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    use std::io::{Read, Write};

    let file = std::fs::File::open(archive_path)
        .map_err(|err| crate::core::error::io_failure("打开安装包", archive_path, &err))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包无法解压").detail(err.to_string())
    })?;
    if archive.len() > max_entries {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveLimit, "安装包文件数量超出限制")
                .detail(format!("{} > {max_entries}", archive.len())),
        );
    }
    std::fs::create_dir_all(target)
        .map_err(|err| crate::core::error::io_failure("创建解压目录", target, &err))?;

    let mut total = 0u64;
    for index in 0..archive.len() {
        if index % 64 == 0
            && cancel
                .map(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
                .unwrap_or(false)
        {
            return Err(LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消"));
        }
        let entry = archive.by_index(index).map_err(|err| {
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包无法解压")
                .detail(err.to_string())
        })?;
        let raw_name = entry.name().to_string();
        if raw_name.contains('\\') || raw_name.contains('\0') {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包路径非法").detail(raw_name),
            );
        }
        let Some(relative) = entry.enclosed_name() else {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包路径非法").detail(raw_name),
            );
        };
        if relative.components().count() > max_depth {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveLimit,
                "安装包目录层级超出限制",
            ));
        }
        let is_dir = entry.is_dir();
        if is_dir {
            std::fs::create_dir_all(target.join(&relative))
                .map_err(|err| crate::core::error::io_failure("创建解压目录", target, &err))?;
            continue;
        }
        if let Some(mode) = entry.unix_mode() {
            if mode & 0o170000 != 0o100000 {
                // symlink / 设备 / FIFO 一律不落盘。
                continue;
            }
        }
        let size = entry.size();
        if total.saturating_add(size) > max_unpacked_bytes {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveLimit,
                "安装包解压后超出大小限制",
            ));
        }
        let out_path = target.join(&relative);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| crate::core::error::io_failure("创建解压目录", parent, &err))?;
        }
        let mut out = std::fs::File::create(&out_path)
            .map_err(|err| crate::core::error::io_failure("创建解压文件", &out_path, &err))?;
        let allowed = max_unpacked_bytes - total;
        // 分块解压并逐块看取消：单个大文件用 io::copy 时，7z 分支能取消、zip 分支却
        // 要等整文件写完，玩家点了取消像卡死。
        let mut input = entry.take(allowed + 1);
        let mut buffer = [0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            if cancel
                .map(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
                .unwrap_or(false)
            {
                return Err(cancelled_error());
            }
            let read = input
                .read(&mut buffer)
                .map_err(|err| crate::core::error::io_failure("解压安装包", &out_path, &err))?;
            if read == 0 {
                break;
            }
            written = written.saturating_add(read as u64);
            if written > allowed {
                return Err(LauncherErrorDto::new(
                    ErrorCode::ArchiveLimit,
                    "安装包解压后超出大小限制",
                ));
            }
            out.write_all(&buffer[..read])
                .map_err(|err| crate::core::error::io_failure("写入解压文件", &out_path, &err))?;
        }
        total = total.saturating_add(written);
    }
    Ok(())
}

/// 剥掉单层包装目录（zip 常见的 `eraTW/...`），返回真正的游戏根。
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
    let mut candidates: Vec<(PathBuf, String)> = Vec::new();
    collect_executables(root, root, 0, &mut candidates);
    candidates.sort_by_key(|(_, name)| {
        let lower = name.to_ascii_lowercase();
        let arch = if lower.contains("x64") {
            0
        } else if lower.contains("x86") {
            2
        } else {
            1
        };
        let lazy = if lower.contains("lazyloading") { 0 } else { 1 };
        (arch, lazy, name.clone())
    });
    if let Some((_, relative)) = candidates.into_iter().next() {
        return Some(relative.replace('\\', "/"));
    }
    crate::engine::execprobe::probe(root)
}

fn collect_executables(root: &Path, dir: &Path, depth: usize, out: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if depth == 0 {
                collect_executables(root, &path, depth + 1, out);
            }
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("emuera") && lower.ends_with(".exe") {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push((path.clone(), rel.to_string_lossy().to_string()));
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

        // 已经是 game/ 封套的包不重复套一层。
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
