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

struct QueueState {
    queue: Vec<(PathBuf, PathBuf)>,
    /// 未完成的目录数 = 队列里待取出的目录 + 正在被处理的目录。
    /// 子目录入队与计数增加在同一把锁内完成，杜绝子目录被别的线程先跑完导致计数下溢。
    pending: usize,
    error: Option<WalkError>,
}

struct Shared<'a> {
    prune: Box<dyn Fn(&Path, &Path) -> bool + Sync + 'a>,
    strict: bool,
    state: Mutex<QueueState>,
    cond: Condvar,
    skipped: AtomicUsize,
}

impl<'a> Shared<'a> {
    fn fail(&self, path: PathBuf, message: String) {
        if self.strict {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.error.is_none() {
                state.error = Some((path, message));
            }
            state.queue.clear();
            state.pending = 0;
            self.cond.notify_all();
        } else {
            self.skipped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 当前目录处理完毕：扣除在途计数并唤醒等待线程。返回是否已发生严格模式错误。
    fn finish_one(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.pending = state.pending.saturating_sub(1);
        let failed = state.error.is_some();
        drop(state);
        self.cond.notify_all();
        failed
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
        state: Mutex::new(QueueState {
            queue: vec![(root.to_path_buf(), PathBuf::new())],
            pending: 1,
            error: None,
        }),
        cond: Condvar::new(),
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
                        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if state.error.is_some() {
                                return (files, dirs);
                            }
                            if let Some(item) = state.queue.pop() {
                                break item;
                            }
                            if state.pending == 0 {
                                return (files, dirs);
                            }
                            state = shared
                                .cond
                                .wait(state)
                                .unwrap_or_else(|e| e.into_inner());
                        }
                    };

                    let entries = match std::fs::read_dir(&dir) {
                        Ok(entries) => entries,
                        Err(err) => {
                            shared.fail(dir.clone(), err.to_string());
                            if shared.finish_one() {
                                return (files, dirs);
                            }
                            continue;
                        }
                    };

                    let mut children: Vec<(PathBuf, PathBuf)> = Vec::new();
                    for entry in entries {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(err) => {
                                shared.fail(dir.clone(), err.to_string());
                                if strict {
                                    return (files, dirs);
                                }
                                continue;
                            }
                        };
                        let file_type = match entry.file_type() {
                            Ok(file_type) => file_type,
                            Err(err) => {
                                shared.fail(entry.path(), err.to_string());
                                if strict {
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
                            children.push((child_abs, child_rel));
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
                                if strict {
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
                    {
                        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                        if state.error.is_some() {
                            return (files, dirs);
                        }
                        state.pending = state.pending.saturating_add(children.len());
                        state.queue.extend(children);
                        state.pending = state.pending.saturating_sub(1);
                    }
                    shared.cond.notify_all();
                }
            })
            .collect()
    });

    let error = shared
        .state
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .error;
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
        let dir =
            std::env::temp_dir().join(format!("baka-walk-{tag}-{nanos}-{}", std::process::id()));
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

        let pruned = walk_tree_strict(&root, &|_, rel| rel == Path::new("skip")).expect("严格遍历");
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

    // 风险：子目录入队与子目录完成计数不在同一临界区，宽扇出下计数下溢导致遍历永久挂死。
    #[test]
    fn wide_fanout_walk_does_not_underflow_pending_counter() {
        let root = temp_dir("wide-fanout");
        for d in 0..48 {
            let sub = root.join(format!("d{d}")).join("inner").join("leaf");
            std::fs::create_dir_all(&sub).unwrap();
            for f in 0..4 {
                std::fs::write(sub.join(format!("f{f}.txt")), b"x").unwrap();
            }
        }
        let handle = std::thread::spawn({
            let root = root.clone();
            move || walk_tree_lenient(&root).files.len()
        });
        let started = std::time::Instant::now();
        while started.elapsed().as_secs() < 20 {
            if handle.is_finished() {
                assert_eq!(handle.join().unwrap(), 48 * 4);
                let _ = std::fs::remove_dir_all(&root);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("宽扇出遍历在 20s 内未完成（疑似 pending 计数死锁）");
    }
}
