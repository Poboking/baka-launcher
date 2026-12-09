//! 启动 GC：只清"没人还会用"的暂存，不碰基座、overlay、存档和正在运行的实例。
//!
//! 判据是目录 mtime 超过阈值；启动时传 24h。任务在进程内运行时不会走到这里，
//! 所以不存在把活跃安装误删的窗口。

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::paths::{self, LauncherLayout};
use super::store;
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

/// 无主实例目录：既不在注册表里，也没有 `instance.json`，且已经放够阈值。
///
/// 这是“删实例删到一半 / 安装失败后没人收尾”留下的纯垃圾：清单都没有，
/// 任何界面都进不去，留着只会让 C 盘和目录扫描一起变慢。
fn remove_orphan_instances(layout: &LauncherLayout, max_age: Duration) -> usize {
    let Ok(registry) = store::load_registry(layout) else {
        return 0;
    };
    let known: HashSet<String> = registry
        .instances
        .iter()
        .map(|entry| entry.id.clone())
        .collect();
    let Ok(entries) = std::fs::read_dir(layout.instances_dir()) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().to_string();
        if !paths::valid_instance_id(&id) || known.contains(&id) {
            continue;
        }
        if layout
            .manifest_file(&id)
            .map(|manifest| manifest.exists())
            .unwrap_or(true)
        {
            continue;
        }
        if !stale(&path, max_age) {
            continue;
        }
        if std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
            eprintln!("[launcher] 已清理无主实例目录：{id}");
        }
    }
    removed
}

/// 没有 `journal.json` 的事务目录：写台账之前就被打断，恢复逻辑永远不会碰它。
fn remove_junk_transactions(layout: &LauncherLayout, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(layout.instances_dir()) else {
        return 0;
    };
    let mut removed = 0;
    for instance in entries.flatten() {
        let id = instance.file_name().to_string_lossy().to_string();
        let Ok(txns) = layout.transactions_dir(&id) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&txns) else {
            continue;
        };
        for txn in entries.flatten() {
            let path = txn.path();
            if !path.is_dir() || path.join(paths::TRANSACTION_JOURNAL_FILE).exists() {
                continue;
            }
            if stale(&path, max_age) && std::fs::remove_dir_all(&path).is_ok() {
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
    // 无主实例目录的门槛单独抬到 24h：调用方传 0（测试或激进清理）也不能
    // 把刚建了一半的目录当垃圾删掉。
    removed += remove_orphan_instances(layout, max_age.max(Duration::from_secs(24 * 60 * 60)));
    removed += remove_junk_transactions(layout, max_age);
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

    /// 风险：把"已登记但清单坏了"的实例当无主目录删掉；或反过来，无主目录永远不回收。
    #[test]
    fn removes_only_unindexed_manifestless_instances() {
        let layout = temp_layout("orphan");
        let orphan = layout.instances_dir().join("orphan-1");
        std::fs::create_dir_all(orphan.join("transactions")).unwrap();
        std::fs::write(orphan.join("transactions/junk.bin"), b"x").unwrap();

        let live = layout.instances_dir().join("live-1");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::write(live.join(paths::INSTANCE_MANIFEST), b"{}").unwrap();

        let indexed = layout.instances_dir().join("indexed-1");
        std::fs::create_dir_all(&indexed).unwrap();
        let mut registry = store::Registry::default();
        registry.instances.push(store::RegistryEntry {
            id: "indexed-1".to_string(),
            name: "indexed".to_string(),
            adapter_id: "eratw".to_string(),
            game_id: "eratw".to_string(),
            isolation: "overlay".to_string(),
            state: "ready".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
        });
        store::save_registry(&layout, &mut registry).unwrap();

        let removed = remove_orphan_instances(&layout, Duration::ZERO);
        assert_eq!(removed, 1, "只该清掉那个无主目录");
        assert!(!orphan.exists());
        assert!(live.exists(), "有清单的实例不能动");
        assert!(indexed.exists(), "注册表里的实例不能动");
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
