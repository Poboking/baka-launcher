//! 在线安装的本地步骤：解包、剥单层包装、定位游戏根、清理暂存。
//!
//! 下载在 `download`，任务编排在 `tasks`；这里只做可单测的纯文件操作。

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::paths::{self, LauncherLayout};
use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};

const ARCHIVE_NAME: &str = "package.zip";
const EXTRACT_DIR: &str = "source";
/// 游戏发行包比插件包大：eraTW 包内已有 5679 条目。仍设硬上限，避免解压炸弹。
const MAX_GAME_ENTRIES: usize = 100_000;
const MAX_GAME_DEPTH: usize = 64;
const MAX_GAME_UNPACKED_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// 下载/安装共用的 HTTP 客户端（rustls 进程内 provider 只安一次）。
#[allow(deprecated)] // rustls 0.23 的 provider 安装入口尚未有稳定替代；与 catalog 同源。
pub fn client() -> LauncherResult<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent("baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)")
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .map_err(|err| internal("创建 HTTP 客户端失败").detail(err.to_string()))
}

/// 解压到 `staging/source/`，返回解压目录。
///
/// 不复用 `archive_guard`：内容包契约明确拒绝目录条目，而游戏发行包普遍带
/// `dir/` 条目。这里用 `zip::ZipArchive::enclosed_name` 做逃逸闸，再按契约表
/// 收紧条目数、深度与解压字节；符号链接/设备条目一律跳过。
///
/// `cancel` 每 64 个条目查一次：eraTW 有 5679 条目，全量解压是秒级，取消若只在
/// 解压前后各看一眼，玩家按下取消后要盯着"正在取消"等到整棵树落地。
pub fn extract(staging: &Path, cancel: Option<&AtomicBool>) -> LauncherResult<PathBuf> {
    let archive_path = staging.join(ARCHIVE_NAME);
    let target = staging.join(EXTRACT_DIR);
    let result = extract_archive(
        &archive_path,
        &target,
        MAX_GAME_ENTRIES,
        MAX_GAME_DEPTH,
        MAX_GAME_UNPACKED_BYTES,
        cancel,
    );
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&target);
    }
    result.map(|()| target)
}

fn extract_archive(
    archive_path: &Path,
    target: &Path,
    max_entries: usize,
    max_depth: usize,
    max_unpacked_bytes: u64,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    use std::io::Read;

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
            return Err(LauncherErrorDto::new(
                ErrorCode::TaskCancelled,
                "已取消",
            ));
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
        let written = std::io::copy(&mut entry.take(allowed + 1), &mut out)
            .map_err(|err| crate::core::error::io_failure("写入解压文件", &out_path, &err))?;
        if written > allowed {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveLimit,
                "安装包解压后超出大小限制",
            ));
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

/// 在根目录与一层包装里找 `Emuera*.exe`（优先 x64 / LazyLoading）。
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
    candidates
        .into_iter()
        .next()
        .map(|(_, relative)| relative.replace('\\', "/"))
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

        let err = extract(&staging, None).unwrap_err();
        assert_eq!(err.code, "LAUNCHER_ARCHIVE_INVALID");
        assert!(!staging.join(EXTRACT_DIR).exists());
        assert!(!staging.parent().unwrap().join("evil.txt").exists());
        let _ = std::fs::remove_dir_all(&staging);
    }

    /// 真实 wiki 包冒烟：88 MB 下载 → SHA-1 → 解包 → 剥包装 → 找到 exe。
    /// 默认套件零网络；改动下载/解压后手动跑。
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
        let source = extract(&staging, None).expect("真实安装包解压失败");
        let root = strip_single_wrapper(&source).expect("剥包装失败");
        let exe = probe_executable(&root).expect("没有找到 Emuera exe");
        eprintln!("游戏根：{}，程序：{exe}", root.display());
        assert!(root.join(exe.replace('/', "\\")).is_file() || root.join(&exe).is_file());
        let _ = std::fs::remove_dir_all(&staging);
    }
}
