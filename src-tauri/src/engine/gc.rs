//! 启动 GC：只清"没人还会用"的暂存，不碰基座、overlay、存档和正在运行的实例。
//!
//! 判据是目录 mtime 超过阈值；启动时传 24h。任务在进程内运行时不会走到这里，
//! 所以不存在把活跃安装误删的窗口。

use std::path::Path;
use std::time::{Duration, SystemTime};

use super::paths::LauncherLayout;
use crate::core::error::{io_failure, LauncherResult};

const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

fn stale(path: &Path, max_age: Duration) -> bool {
    let Ok(modified) = std::fs::metadata(path).and_then(|meta| meta.modified()) else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .map(|age| age > max_age)
        .unwrap_or(false)
}

fn remove_stale_children(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() || !stale(&path, max_age) {
            continue;
        }
        if std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        } else {
            eprintln!("[launcher] 暂存清理失败：{}", path.display());
        }
    }
    removed
}

fn remove_stale_overlay_staging(layout: &LauncherLayout, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(layout.instances_dir()) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let root = entry.path();
        let Ok(children) = std::fs::read_dir(&root) else {
            continue;
        };
        for child in children.flatten() {
            let name = child.file_name().to_string_lossy().to_string();
            // `.overlay.staging` = 未提交的重建；`.overlay.old-*` = 提交中途留下的旧根。
            if !(name == ".overlay.staging" || name.starts_with(".overlay.old-")) {
                continue;
            }
            if child.path().is_dir()
                && stale(&child.path(), max_age)
                && std::fs::remove_dir_all(child.path()).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

/// 清理 `install/{id}/`、基座 `files.staging/`、实例 `.overlay.staging/` 中超过阈值的目录。
/// 返回清掉的目录数。单个目录删不掉只记日志，不阻断启动。
pub fn gc_stale(layout: &LauncherLayout, max_age: Duration) -> LauncherResult<usize> {
    let mut removed = remove_stale_children(&layout.install_root(), max_age);
    if let Ok(games) = std::fs::read_dir(layout.games_dir()) {
        for game in games.flatten() {
            if !game.path().is_dir() {
                continue;
            }
            if let Ok(bases) = std::fs::read_dir(game.path()) {
                for base in bases.flatten() {
                    let staging = base.path().join("files.staging");
                    if staging.is_dir()
                        && stale(&staging, max_age)
                        && std::fs::remove_dir_all(&staging).is_ok()
                    {
                        removed += 1;
                    }
                }
            }
        }
    } else if layout.games_dir().exists() {
        return Err(io_failure(
            "读取基座目录",
            &layout.games_dir(),
            &std::io::Error::other("read_dir failed"),
        ));
    }
    removed += remove_stale_overlay_staging(layout, max_age);
    Ok(removed)
}

/// 启动时调用：24h 阈值，失败只记日志。
pub fn gc_at_startup(layout: &LauncherLayout) -> usize {
    match gc_stale(layout, STALE_AFTER) {
        Ok(removed) => removed,
        Err(err) => {
            eprintln!(
                "[launcher] 启动 GC 失败：{}",
                err.detail.unwrap_or(err.message)
            );
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_layout(tag: &str) -> LauncherLayout {
        let dir = std::env::temp_dir().join(format!(
            "baka-gc-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();
        layout
    }

    #[test]
    fn removes_stale_install_and_overlay_staging_only() {
        let layout = temp_layout("stale");
        let stale_install = layout.install_root().join("eratw");
        std::fs::create_dir_all(&stale_install).unwrap();
        std::fs::write(stale_install.join("package.part"), b"x").unwrap();

        let instance = layout.instances_dir().join("i1");
        let overlay = instance.join(".overlay.staging");
        std::fs::create_dir_all(&overlay).unwrap();
        let old_overlay = instance.join(".overlay.old-20260101T000000000");
        std::fs::create_dir_all(&old_overlay).unwrap();

        let base = layout.games_dir().join("eratw").join("b1");
        let files_staging = base.join("files.staging");
        std::fs::create_dir_all(&files_staging).unwrap();

        // 阈值 0：所有已存在目录都算过期。
        let removed = gc_stale(&layout, Duration::ZERO).unwrap();
        assert_eq!(removed, 4);
        assert!(!stale_install.exists());
        assert!(!overlay.exists());
        assert!(!old_overlay.exists());
        assert!(!files_staging.exists());
        assert!(instance.exists(), "不能删实例根");
        assert!(base.exists(), "不能删基座根");

        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn keeps_fresh_staging() {
        let layout = temp_layout("fresh");
        let fresh = layout.install_root().join("eratw");
        std::fs::create_dir_all(&fresh).unwrap();
        let removed = gc_stale(&layout, Duration::from_secs(3600)).unwrap();
        assert_eq!(removed, 0);
        assert!(fresh.exists());
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
