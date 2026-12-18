//! 并行目录遍历原语：本地文件盘点、导入枚举、存档视图共用同一条快路径。
//!
//! 只在 `bulk_pool` 上按目录并行（NTFS 目录元数据并发上限见 `core::parallel`）；
//! Windows 上 `DirEntry::metadata()` 复用目录枚举拿到的 `WIN32_FIND_DATA`，不逐文件
//! open/stat——`WalkDir` + `fs::metadata` 在 Defender 开启时是数量级的差距。
//!
//! 不跟随符号链接/junction（`DirEntry::file_type()` 不跟随）；只收普通文件与目录。

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use rayon::prelude::*;

use super::parallel;

pub struct WalkFile {
    /// 相对遍历根的路径（保留平台分隔符）。
    pub relative: PathBuf,
    pub absolute: PathBuf,
    pub metadata: Metadata,
}

#[derive(Default)]
pub struct WalkTree {
    pub files: Vec<WalkFile>,
    /// 相对遍历根的子目录（不含根自身）；不保证父目录排在子目录之前。
    pub dirs: Vec<PathBuf>,
    /// 宽松模式下读不动而跳过的目录/条目数。
    pub skipped: usize,
}

type WalkError = (PathBuf, String);

struct Shared<'a> {
    prune: Box<dyn Fn(&Path, &Path) -> bool + Sync + 'a>,
    strict: bool,
    queue: Mutex<Vec<(PathBuf, PathBuf)>>,
    active: AtomicUsize,
    cond: Condvar,
    error: Mutex<Option<WalkError>>,
    skipped: AtomicUsize,
}

impl<'a> Shared<'a> {
    fn fail(&self, path: PathBuf, message: String) {
        if self.strict {
            let mut slot = self.error.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some((path, message));
            }
            self.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.active.store(0, Ordering::SeqCst);
            self.cond.notify_all();
        } else {
            self.skipped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn has_error(&self) -> bool {
        self.error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }
}

fn walk_inner<'a>(
    root: &Path,
    prune: Box<dyn Fn(&Path, &Path) -> bool + Sync + 'a>,
    strict: bool,
) -> (WalkTree, Option<WalkError>) {
    let shared = Shared {
        prune,
        strict,
        queue: Mutex::new(vec![(root.to_path_buf(), PathBuf::new())]),
        active: AtomicUsize::new(1),
        cond: Condvar::new(),
        error: Mutex::new(None),
        skipped: AtomicUsize::new(0),
    };
    let width = parallel::bulk_pool().current_num_threads().max(1);
    let batches: Vec<(Vec<WalkFile>, Vec<PathBuf>)> = parallel::bulk_pool().install(|| {
        (0..width)
            .into_par_iter()
            .map(|_| {
                let mut files: Vec<WalkFile> = Vec::new();
                let mut dirs: Vec<PathBuf> = Vec::new();
                loop {
                    let (dir, rel_dir) = {
                        let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if shared.has_error() {
                                return (files, dirs);
                            }
                            if let Some(item) = queue.pop() {
                                break item;
                            }
                            if shared.active.load(Ordering::SeqCst) == 0 {
                                return (files, dirs);
                            }
                            queue = shared
                                .cond
                                .wait(queue)
                                .unwrap_or_else(|e| e.into_inner());
                        }
                    };

                    let entries = match std::fs::read_dir(&dir) {
                        Ok(entries) => entries,
                        Err(err) => {
                            shared.fail(dir.clone(), err.to_string());
                            if shared.strict {
                                return (files, dirs);
                            }
                            shared.active.fetch_sub(1, Ordering::SeqCst);
                            shared.cond.notify_all();
                            continue;
                        }
                    };

                    let mut pushed = 0usize;
                    for entry in entries {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(err) => {
                                shared.fail(dir.clone(), err.to_string());
                                if shared.strict {
                                    return (files, dirs);
                                }
                                continue;
                            }
                        };
                        let file_type = match entry.file_type() {
                            Ok(file_type) => file_type,
                            Err(err) => {
                                shared.fail(entry.path(), err.to_string());
                                if shared.strict {
                                    return (files, dirs);
                                }
                                continue;
                            }
                        };
                        if file_type.is_dir() {
                            let name = entry.file_name();
                            let child_rel = if rel_dir.as_os_str().is_empty() {
                                PathBuf::from(&name)
                            } else {
                                rel_dir.join(&name)
                            };
                            let child_abs = entry.path();
                            if (shared.prune)(&child_abs, &child_rel) {
                                continue;
                            }
                            dirs.push(child_rel.clone());
                            shared
                                .queue
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push((child_abs, child_rel));
                            pushed += 1;
                            continue;
                        }
                        if !file_type.is_file() {
                            // 符号链接 / 设备文件不进结果。
                            continue;
                        }
                        let metadata = match entry.metadata() {
                            Ok(metadata) => metadata,
                            Err(err) => {
                                shared.fail(entry.path(), err.to_string());
                                if shared.strict {
                                    return (files, dirs);
                                }
                                continue;
                            }
                        };
                        let name = entry.file_name();
                        let relative = if rel_dir.as_os_str().is_empty() {
                            PathBuf::from(&name)
                        } else {
                            rel_dir.join(&name)
                        };
                        files.push(WalkFile {
                            relative,
                            absolute: entry.path(),
                            metadata,
                        });
                    }
                    if pushed > 0 {
                        shared.active.fetch_add(pushed, Ordering::SeqCst);
                    }
                    shared.active.fetch_sub(1, Ordering::SeqCst);
                    shared.cond.notify_all();
                }
            })
            .collect()
    });

    let error = shared.error.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut tree = WalkTree {
        skipped: shared.skipped.load(Ordering::Relaxed),
        ..WalkTree::default()
    };
    for (mut files, mut dirs) in batches {
        tree.files.append(&mut files);
        tree.dirs.append(&mut dirs);
    }
    (tree, error)
}

/// 严格遍历：读目录/取元数据失败立即返回第一处错误；`prune(abs, rel)` 为真时跳过该目录。
pub fn walk_tree_strict<'a>(
    root: &Path,
    prune: &(dyn Fn(&Path, &Path) -> bool + Sync + 'a),
) -> Result<WalkTree, WalkError> {
    let (tree, error) = walk_inner(root, Box::new(prune), true);
    match error {
        Some(err) => Err(err),
        None => Ok(tree),
    }
}

/// 宽松遍历：读不动的目录/条目计入 `skipped`，不中断。
pub fn walk_tree_lenient(root: &Path) -> WalkTree {
    walk_inner(root, Box::new(|_, _| false), false).0
}

/// 带剪枝的宽松遍历：`prune(abs, rel)` 为真时整棵子树不进入。
pub fn walk_tree_lenient_pruned<'a>(
    root: &Path,
    prune: &(dyn Fn(&Path, &Path) -> bool + Sync + 'a),
) -> WalkTree {
    walk_inner(root, Box::new(prune), false).0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "baka-walk-{tag}-{nanos}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // 风险：并行目录遍历漏子目录/漏文件，或 prune 没剪掉整棵子树。
    #[test]
    fn parallel_walk_finds_every_file_and_honors_prune() {
        let root = temp_dir("all");
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::create_dir_all(root.join("skip").join("deep")).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::write(root.join("top.txt"), b"1").unwrap();
        std::fs::write(root.join("a").join("x.txt"), b"22").unwrap();
        std::fs::write(root.join("a").join("b").join("y.txt"), b"333").unwrap();
        std::fs::write(root.join("skip").join("z.txt"), b"zz").unwrap();
        std::fs::write(root.join("skip").join("deep").join("w.txt"), b"ww").unwrap();

        let all = walk_tree_lenient(&root);
        let mut names: Vec<String> = all
            .files
            .iter()
            .map(|file| file.relative.to_string_lossy().replace('\\', "/"))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "a/b/y.txt",
                "a/x.txt",
                "skip/deep/w.txt",
                "skip/z.txt",
                "top.txt"
            ]
        );
        assert_eq!(all.skipped, 0);

        let pruned =
            walk_tree_strict(&root, &|_, rel| rel == Path::new("skip")).expect("严格遍历");
        let mut names: Vec<String> = pruned
            .files
            .iter()
            .map(|file| file.relative.to_string_lossy().replace('\\', "/"))
            .collect();
        names.sort();
        assert_eq!(names, ["a/b/y.txt", "a/x.txt", "top.txt"]);
        let mut dirs: Vec<String> = pruned
            .dirs
            .iter()
            .map(|dir| dir.to_string_lossy().replace('\\', "/"))
            .collect();
        dirs.sort();
        assert_eq!(dirs, ["a", "a/b", "empty"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：遍历不存在的根在严格模式下返回空成功，导入会"成功"生成空基座。
    #[test]
    fn strict_walk_reports_missing_root() {
        let root = temp_dir("missing").join("nope");
        assert!(walk_tree_strict(&root, &|_, _| false).is_err());
        assert_eq!(walk_tree_lenient(&root).skipped, 1);
    }
}