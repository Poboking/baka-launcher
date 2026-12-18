//! git 源（`DESIGN.md` §10.2）：只负责把索引仓库搬到本地，索引本身照旧走签名校验。
//!
//! 不引 libgit2：为了一个"隔几天同步一次索引"的功能，在安装包里背 libgit2 + TLS 栈、
//! 再加一条交叉编译链，代价远超收益。这里要求本机有 `git`，缺了就明确报不可用
//! ——和"缺 JDK 只报 unavailable"同一条口径：不代装、不伪造成功、不静默降级。
//!
//! 落点 `launcher/workshop/cache/<source>/git/`：浅克隆的 worktree。`index.json` /
//! `index.sig` 从这里读；包若是仓库内的相对路径也从这里取。缓存可删，删了下次同步重建。
//!
//! **信任边界不变**：git 只是运输方式。索引字节仍要 `index.accept` 验签、签名者仍须等于
//! 源 id；换了传输层不放宽任何一条。

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::LauncherLayout;

use super::index::MAX_INDEX_BYTES;
use super::source::{WorkshopSourceDto, INDEX_FILE, INDEX_SIGNATURE_FILE};

/// worktree 目录名（与索引缓存 index.json/index.sig 同层）。
pub(crate) const WORK_DIR: &str = "git";
/// 单条 git 命令的上限：慢网 + 大仓库也该在这个窗口里出结果。
const GIT_TIMEOUT: Duration = Duration::from_secs(180);
/// 收 stderr 的上限：够看清 "repository not found"，又不会被进度条灌爆。
const STDERR_KEEP: usize = 8192;

pub(crate) fn workdir(layout: &LauncherLayout, source_id: &str) -> LauncherResult<PathBuf> {
    Ok(layout.workshop_cache_dir(source_id)?.join(WORK_DIR))
}

/// 源地址只认 `https://` 的仓库地址。
///
/// 不收 `ssh://` / `git@host:`：那需要本机密钥与交互确认，而同步发生在后台命令里，
/// 卡在密码提示上比直接拒绝更糟。也不收任何以 `-` 开头的串（会被 git 当成选项）。
pub(crate) fn checkout_url(location: &str) -> LauncherResult<&str> {
    let location = location.trim();
    if location.is_empty() || location.starts_with('-') {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "git 源地址不合法")
                .detail(location.to_string()),
        );
    }
    if location.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "git 源地址不合法")
                .detail("地址含空白或控制字符".to_string()),
        );
    }
    if !location.starts_with("https://") {
        return Err(LauncherErrorDto::new(
            ErrorCode::SourceNotApproved,
            "git 源只接受 https:// 仓库地址",
        )
        .detail(location.to_string()));
    }
    Ok(location)
}

/// 拉一次索引：增量 fetch + reset，首次浅克隆。
///
/// 删掉整个 worktree 再克隆最省事，但每次同步都要重传一遍历史；reset 到 `FETCH_HEAD`
/// 只搬差异，代价是一条 `--depth 1` 的 fetch。
pub(crate) fn sync(
    layout: &LauncherLayout,
    source: &WorkshopSourceDto,
) -> LauncherResult<(Vec<u8>, String)> {
    let url = checkout_url(&source.location)?.to_string();
    let dir = workdir(layout, &source.id)?;
    if dir.join(".git").is_dir() {
        // 来源配置可能被用户改过地址；沿用旧 origin 会让同步永远拉旧仓库。
        run_git(&[
            OsStr::new("-C"),
            dir.as_os_str(),
            OsStr::new("remote"),
            OsStr::new("set-url"),
            OsStr::new("origin"),
            OsStr::new(&url),
        ])?;
        run_git(&[
            OsStr::new("-C"),
            dir.as_os_str(),
            OsStr::new("fetch"),
            OsStr::new("--depth"),
            OsStr::new("1"),
            OsStr::new("--no-tags"),
            OsStr::new("--quiet"),
            OsStr::new("origin"),
        ])?;
        run_git(&[
            OsStr::new("-C"),
            dir.as_os_str(),
            OsStr::new("reset"),
            OsStr::new("--hard"),
            OsStr::new("--quiet"),
            OsStr::new("FETCH_HEAD"),
        ])?;
    } else {
        // 上一次克隆死在半路：没有 `.git` 的目录不能复用，也不值得留。
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|err| io_failure("清理 git 缓存", &dir, &err))?;
        }
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| io_failure("创建 git 缓存目录", parent, &err))?;
        }
        run_git(&[
            OsStr::new("clone"),
            OsStr::new("--depth"),
            OsStr::new("1"),
            OsStr::new("--no-tags"),
            OsStr::new("--single-branch"),
            OsStr::new("--quiet"),
            OsStr::new(&url),
            dir.as_os_str(),
        ])?;
    }
    read_index(&dir)
}

fn read_index(dir: &Path) -> LauncherResult<(Vec<u8>, String)> {
    let index_path = dir.join(INDEX_FILE);
    let sig_path = dir.join(INDEX_SIGNATURE_FILE);
    // 只认真文件：仓库里一个指向仓库外的符号链接不该被当成索引读进内存。
    for path in [&index_path, &sig_path] {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => {
                return Err(
                    LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "git 仓库里没有索引")
                        .detail(format!("缺少 {}（或它不是普通文件）", path.display())),
                )
            }
        }
    }
    if let Ok(meta) = std::fs::metadata(&index_path) {
        if meta.len() as usize > MAX_INDEX_BYTES {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveLimit, "工坊索引过大")
                    .detail(format!("{} 字节", meta.len())),
            );
        }
    }
    let bytes = std::fs::read(&index_path).map_err(|err| io_failure("读取索引", &index_path, &err))?;
    if bytes.len() > MAX_INDEX_BYTES {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveLimit, "工坊索引过大")
                .detail(format!("{} 字节", bytes.len())),
        );
    }
    let signature = std::fs::read_to_string(&sig_path)
        .map_err(|err| io_failure("读取索引签名", &sig_path, &err))?;
    Ok((bytes, signature))
}

/// 跑一条 git 命令：无交互、有超时、stderr 边读边收。
///
/// `std::process::Command::output()` 没有超时，卡住的 clone 会一直占着宿主的工作线程；
/// 这里自己轮询 + kill。stderr 必须边读边收——管道写满 64 KB 时 git 会阻塞在 write 上，
/// 主线程却在等它退出，就是死锁。
fn run_git(args: &[&OsStr]) -> LauncherResult<()> {
    let shown = args
        .iter()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let mut child = Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            let code = if err.kind() == std::io::ErrorKind::NotFound {
                ErrorCode::SourceNotApproved
            } else {
                ErrorCode::Internal
            };
            LauncherErrorDto::new(code, "本机没有可用的 Git，无法同步 git 源")
                .detail(format!("git {shown}：{err}"))
        })?;

    let log = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&log);
    let reader = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let mut kept = 0usize;
            while let Ok(count) = pipe.read(&mut buf) {
                if count == 0 {
                    break;
                }
                if kept >= STDERR_KEEP {
                    continue;
                }
                if let Ok(mut guard) = sink.lock() {
                    guard.push_str(&String::from_utf8_lossy(&buf[..count]));
                    kept = guard.len();
                }
            }
        })
    });

    let deadline = Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(internal("git 同步超时").detail(format!(
                        "git {shown}：超过 {} 秒",
                        GIT_TIMEOUT.as_secs()
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => return Err(internal("等待 git 结束失败").detail(err.to_string())),
        }
    };
    if let Some(handle) = reader {
        let _ = handle.join();
    }
    if status.success() {
        return Ok(());
    }
    let text = log
        .lock()
        .map(|guard| guard.trim().to_string())
        .unwrap_or_default();
    Err(internal("git 同步失败").detail(format!("git {shown}：{text}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 风险：把 `git@host:` 或 `-c protocol.ext=...` 之类的串当地址塞给 git，
    /// 轻则卡在密码提示上，重则让 git 执行别的协议。
    #[test]
    fn only_https_repo_urls_are_accepted() {
        assert!(checkout_url("https://github.com/owner/repo.git").is_ok());
        for bad in [
            "git@github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo.git",
            "--upload-pack=calc",
            "http://example.com/repo.git",
            "https://example.com/a b",
            "",
        ] {
            assert!(checkout_url(bad).is_err(), "必须拒：{bad}");
        }
    }

    /// 风险：git 运输层没真跑通过——只在单测里校验地址，真机上一条 clone 都没执行。
    ///
    /// 默认不跑（真实网络）。`BAKA_LIVE_GIT_REPO` 指一个公开的 `https://…git`：
    /// 断言 clone 落地、`.git` 存在，且"仓库里没有 index.json"这条读路径真的被走到。
    #[test]
    #[ignore]
    fn live_git_transport_clones_the_repo() {
        let Some(url) = std::env::var("BAKA_LIVE_GIT_REPO").ok() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("baka-git-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();
        let source = WorkshopSourceDto {
            id: "live".to_string(),
            name: "live".to_string(),
            kind: "git".to_string(),
            location: url,
            public_key: "00".repeat(32),
            added_at: "2026-12-11T00:00:00Z".to_string(),
            last_sync_at: None,
            package_count: None,
        };
        let outcome = sync(&layout, &source);
        let worktree = workdir(&layout, "live").unwrap();
        assert!(worktree.join(".git").is_dir(), "clone 必须真的落地");
        match outcome {
            Ok(_) => {}
            Err(err) => assert!(
                err.message.contains("索引"),
                "只该因为缺索引失败，实际：{} / {:?}",
                err.message,
                err.detail
            ),
        }
        // 第二次走 fetch + reset 分支，不能因为目录已存在就跳过同步。
        let _ = sync(&layout, &source);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
