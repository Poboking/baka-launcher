//! 启动 GC：只清"没人还会用"的暂存，不碰基座、overlay、存档和正在运行的实例。
//!
//! 判据是目录 mtime 超过阈值；启动时传 24h。任务在进程内运行时不会走到这里，
//! 所以不存在把活跃安装误删的窗口。

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::paths::{self, LauncherLayout};
use super::storage::scan_bytes;
use super::store;
use crate::core::error::{io_failure, LauncherResult};

const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// 一次清理里被删掉的一个目录。
///
/// 名字是相对数据根的展示名（`install/<task>`、`instances/<id>/.overlay.staging`），
/// 因为它同时进日志和界面回执——回执只报"删了 3 MB"玩家核对不了任何东西，
/// 而"删了 instances/orphan-1"能让他立刻看出是不是删错了。
#[derive(Debug, Clone)]
pub struct GcEntry {
    pub name: String,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Debug, Default)]
pub struct GcReport {
    pub entries: Vec<GcEntry>,
}

impl GcReport {
    /// 先量后删：删完了就再也量不出来，回执会变成一堆 0 字节。
    fn remove(&mut self, path: &Path, name: String) {
        let (bytes, files) = scan_bytes(path);
        match std::fs::remove_dir_all(path) {
            Ok(()) => self.entries.push(GcEntry { name, bytes, files }),
            Err(err) => eprintln!("[launcher] 暂存清理失败：{}：{err}", path.display()),
        }
    }
}

fn stale(path: &Path, max_age: Duration) -> bool {
    let Ok(modified) = std::fs::metadata(path).and_then(|meta| meta.modified()) else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .map(|age| age > max_age)
        .unwrap_or(false)
}

fn remove_stale_children(dir: &Path, max_age: Duration, label: &str, report: &mut GcReport) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() || !stale(&path, max_age) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        report.remove(&path, format!("{label}/{name}"));
    }
}

fn remove_stale_overlay_staging(layout: &LauncherLayout, max_age: Duration, report: &mut GcReport) {
    let Ok(entries) = std::fs::read_dir(layout.instances_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let root = entry.path();
        let id = entry.file_name().to_string_lossy().to_string();
        let Ok(children) = std::fs::read_dir(&root) else {
            continue;
        };
        for child in children.flatten() {
            let name = child.file_name().to_string_lossy().to_string();
            // `.overlay.staging` = 未提交的重建；`.overlay.old-*` = 提交中途留下的旧根。
            if !(name == ".overlay.staging" || name.starts_with(".overlay.old-")) {
                continue;
            }
            if child.path().is_dir() && stale(&child.path(), max_age) {
                report.remove(&child.path(), format!("instances/{id}/{name}"));
            }
        }
    }
}

/// 无主实例目录：既不在注册表里，也没有 `instance.json`，且已经放够阈值。
///
/// 这是“删实例删到一半 / 安装失败后没人收尾”留下的纯垃圾：清单都没有，
/// 任何界面都进不去，留着只会让 C 盘和目录扫描一起变慢。
fn remove_orphan_instances(layout: &LauncherLayout, max_age: Duration, report: &mut GcReport) {
    let Ok(registry) = store::load_registry(layout) else {
        return;
    };
    let known: HashSet<String> = registry
        .instances
        .iter()
        .map(|entry| entry.id.clone())
        .collect();
    let Ok(entries) = std::fs::read_dir(layout.instances_dir()) else {
        return;
    };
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
        let before = report.entries.len();
        report.remove(&path, format!("instances/{id}"));
        if report.entries.len() > before {
            eprintln!("[launcher] 已清理无主实例目录：{id}");
        }
    }
}

/// 没有 `journal.json` 的事务目录：写台账之前就被打断，恢复逻辑永远不会碰它。
fn remove_junk_transactions(layout: &LauncherLayout, max_age: Duration, report: &mut GcReport) {
    let Ok(entries) = std::fs::read_dir(layout.instances_dir()) else {
        return;
    };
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
            if !stale(&path, max_age) {
                continue;
            }
            let name = txn.file_name().to_string_lossy().to_string();
            report.remove(&path, format!("instances/{id}/transactions/{name}"));
        }
    }
}

/// 清理 `install/{id}/`、基座 `files.staging/`、实例 `.overlay.staging/` 中超过阈值的目录。
///
/// 返回**清掉了什么**（名字 + 字节 + 文件数）；单个目录删不掉只记日志，不阻断启动。
pub fn gc_stale_report(layout: &LauncherLayout, max_age: Duration) -> LauncherResult<GcReport> {
    let mut report = GcReport::default();
    remove_stale_children(&layout.install_root(), max_age, "install", &mut report);
    if let Ok(games) = std::fs::read_dir(layout.games_dir()) {
        for game in games.flatten() {
            if !game.path().is_dir() {
                continue;
            }
            let game_id = game.file_name().to_string_lossy().to_string();
            if let Ok(bases) = std::fs::read_dir(game.path()) {
                for base in bases.flatten() {
                    let staging = base.path().join("files.staging");
                    if staging.is_dir() && stale(&staging, max_age) {
                        let base_id = base.file_name().to_string_lossy().to_string();
                        report.remove(
                            &staging,
                            format!("games/{game_id}/{base_id}/files.staging"),
                        );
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
    remove_stale_overlay_staging(layout, max_age, &mut report);
    // 无主实例目录的门槛单独抬到 24h：调用方传 0（测试或激进清理）也不能
    // 把刚建了一半的目录当垃圾删掉。
    remove_orphan_instances(layout, max_age.max(Duration::from_secs(24 * 60 * 60)), &mut report);
    remove_junk_transactions(layout, max_age, &mut report);
    Ok(report)
}

/// 只要个数（启动 GC 与老调用方用的口径）。
pub fn gc_stale(layout: &LauncherLayout, max_age: Duration) -> LauncherResult<usize> {
    Ok(gc_stale_report(layout, max_age)?.entries.len())
}

/// 启动时调用：24h 阈值，失败只记日志。
pub fn gc_at_startup(layout: &LauncherLayout) -> usize {
    let removed = match gc_stale(layout, STALE_AFTER) {
        Ok(removed) => removed,
        Err(err) => {
            eprintln!(
                "[launcher] 启动 GC 失败：{}",
                err.detail.unwrap_or(err.message)
            );
            0
        }
    };
    // 运行时引擎桶按清单版本分桶：非当前版本的桶在这里回收（只认本包标记/旧内置名，
    // 不碰 runtime/<id>/<version> 签名包）。失败只记日志，不影响启动。
    crate::engine::runtime_pack::gc_old_buckets(layout);
    removed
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

    /// 风险：回执里的名字和真删掉的东西对不上——玩家点完清理，看到的是一串
    /// 无从核对的字节数，真删错了也发现不了。
    #[test]
    fn report_names_match_the_removed_dirs() {
        let layout = temp_layout("report");
        let install = layout.install_root().join("task-1");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join("a.bin"), b"1234").unwrap();

        let instance = layout.instances_dir().join("live-1");
        std::fs::create_dir_all(instance.join(".overlay.staging")).unwrap();
        std::fs::write(instance.join(paths::INSTANCE_MANIFEST), b"{}").unwrap();

        let staging = layout
            .games_dir()
            .join("eratw")
            .join("b1")
            .join("files.staging");
        std::fs::create_dir_all(&staging).unwrap();

        let report = gc_stale_report(&layout, Duration::ZERO).unwrap();
        let mut names: Vec<&str> = report.entries.iter().map(|e| e.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "games/eratw/b1/files.staging",
                "install/task-1",
                "instances/live-1/.overlay.staging",
            ]
        );
        let task = report
            .entries
            .iter()
            .find(|entry| entry.name == "install/task-1")
            .expect("install 暂存要进回执");
        assert_eq!(task.bytes, 4, "回执要带被删内容的真实大小");
        assert_eq!(task.files, 1);
        assert!(instance.exists(), "实例根不能被动");
        let _ = std::fs::remove_dir_all(layout.root());
    }

    #[test]
    fn keeps_fresh_staging() {        let layout = temp_layout("fresh");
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

        let mut report = GcReport::default();
        remove_orphan_instances(&layout, Duration::ZERO, &mut report);
        assert_eq!(report.entries.len(), 1, "只该清掉那个无主目录");
        assert!(!orphan.exists());
        assert!(live.exists(), "有清单的实例不能动");
        assert!(indexed.exists(), "注册表里的实例不能动");
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
