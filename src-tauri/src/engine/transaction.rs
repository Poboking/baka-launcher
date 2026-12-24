//! 实例级事务快照（P4）。
//!
//! 目的只有一个：**一次会改游戏根的操作，要么完整生效，要么回到操作前的状态**。
//! 这里不复制 600 MB 游戏文件，而是用硬链接做写时复制（copy-on-write）快照：
//! - 快照里的文件与当前文件共享同一份数据块；
//! - 后续写入走 `atomic_write` / 先 unlink 再写，旧数据块留在快照里；
//! - 回滚 = 把快照目录换回原位，不重新下载、不重新解包。
//!
//! 事务目录布局（`instances/{id}/transactions/{txnId}/`）：
//! ```text
//! journal.json          ← 状态机 + 快照根清单；恢复只认它
//! instance.json         ← 操作前的实例清单（baseId / content lock 都在这）
//! snapshot/
//!   overlay/            ← overlay 实例的游戏根快照
//!   content/            ← 已装内容包快照（payload 也硬链接）
//!   game/               ← copy 实例的游戏根快照
//! ```
//!
//! 边界：
//! 1. 只快照实例目录内的根；`shared` 实例的写落点在外部，**不做事务快照**，沿用内容包
//!    自身的逐文件回滚。
//! 2. 存档根在 overlay 内时从快照里排除：存档有独立的 `backups/saves/` 快照，不能把
//!    玩家正在写的 `sav/` 硬链进事务。
//! 3. 恢复前必须停游戏；调用方负责，本模块只做文件交换。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::paths::{self, LauncherLayout};
use super::store::{self, StoredInstance};
use super::{iso_now, LauncherHost};
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};

pub const TRANSACTION_SCHEMA_VERSION: u32 = 1;
const KEEP_TRANSACTIONS: usize = 10;

/// 整根快照（老格式与切基座）只留最近两代：恢复是「一步一步往回走」的，
/// 只有一个点就没法再退一格；再多也只是把 16k 个硬链接留着占目录条目。
const KEEP_FULL_SNAPSHOTS: usize = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotRoot {
    /// `overlay` / `content` / `game`，只由本模块写，不接受外部输入。
    name: String,
    /// 操作前该根是否存在；`false` 表示恢复时要删掉这次新建的根。
    existed: bool,
    files: u64,
    linked: u64,
    copied: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Journal {
    schema_version: u32,
    id: String,
    instance_id: String,
    kind: String,
    label: String,
    /// `active` | `committed` | `restoring` | `rolled-back` | `restored`
    state: String,
    created_at: String,
    updated_at: String,
    base_before: Option<String>,
    base_after: Option<String>,
    /// 存档根所在的快照根（`overlay` / `game`）；恢复时先把当前存档挪开，避免回滚内容时
    /// 把玩家刚写的存档一起换掉。
    #[serde(default)]
    save_root: String,
    #[serde(default)]
    save_paths: Vec<String>,
    roots: Vec<SnapshotRoot>,
    /// 定点事务：只记“这次要动的那几个文件”，空的表示整根快照（老事务都是这种）。
    ///
    /// 整根快照要按文件数创建硬链接，16k 文件的实例实测 155 s（本机建链接 ~15 ms/个），
    /// 装一个 1 KB 的内容包要两分半——所以内容包这种“写哪些文件事先就知道”的操作
    /// 只快照那几个文件，回滚也按文件还原。
    #[serde(default)]
    touches: Vec<TouchSet>,
}

/// 一个根下这次会被写到的文件。`existed=false` 表示操作前不存在，回滚要删掉。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TouchSet {
    /// `overlay` / `content` / `game`
    name: String,
    touches: Vec<TouchEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TouchEntry {
    path: String,
    existed: bool,
}

pub struct Transaction {
    dir: PathBuf,
    journal: Journal,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestorePointDto {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub created_at: String,
    pub state: String,
}

fn new_txn_id(host: &LauncherHost) -> String {
    format!(
        "txn-{}-{:04}",
        super::session_stamp(),
        host.next_seq() % 10_000
    )
}

fn write_journal(dir: &Path, journal: &Journal) -> LauncherResult<()> {
    store::write_json(&dir.join(paths::TRANSACTION_JOURNAL_FILE), journal)
}

fn read_journal(dir: &Path) -> LauncherResult<Option<Journal>> {
    store::read_json::<Journal>(&dir.join(paths::TRANSACTION_JOURNAL_FILE), "事务台账")
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    crate::platform::fs::remove_path_force(path)
}

fn save_root_paths(instance: &StoredInstance, live_root: &Path) -> Vec<PathBuf> {
    instance
        .save_roots
        .iter()
        .filter_map(store::root_spec_relative_path)
        .filter_map(|relative| paths::resolve_relative(live_root, relative).ok())
        .collect()
}

fn should_skip(relative: &Path, save_roots: &[PathBuf], live_root: &Path) -> bool {
    let target = live_root.join(relative);
    if save_roots
        .iter()
        .any(|root| paths::path_has_prefix(root, &target))
    {
        return true;
    }
    relative.components().any(|component| {
        let name = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        matches!(name.as_str(), "logs" | "tmp" | "backups" | ".git")
    })
}

fn snapshot_root(
    live_root: &Path,
    snapshot_root: &Path,
    save_roots: &[PathBuf],
) -> LauncherResult<SnapshotRoot> {
    std::fs::create_dir_all(snapshot_root)
        .map_err(|err| io_failure("创建事务快照目录", snapshot_root, &err))?;
    let pruned = |rel: &Path| should_skip(rel, save_roots, live_root);
    let tree = crate::core::walk::walk_tree_strict(live_root, &|_, rel| pruned(rel)).map_err(
        |(path, err)| internal("遍历事务快照源失败").detail(format!("{}：{err}", path.display())),
    )?;
    let dirs: Vec<PathBuf> = tree
        .dirs
        .iter()
        .map(|rel| snapshot_root.join(rel))
        .collect();
    crate::core::parallel::bulk_pool().install(|| {
        dirs.par_iter().try_for_each(|dir| {
            std::fs::create_dir_all(dir).map_err(|err| io_failure("创建事务快照子目录", dir, &err))
        })
    })?;
    let files: Vec<(PathBuf, PathBuf)> = tree
        .files
        .into_iter()
        .filter(|file| !should_skip(&file.relative, save_roots, live_root))
        .map(|file| {
            let target = snapshot_root.join(&file.relative);
            (file.absolute, target)
        })
        .collect();

    let linked = AtomicU64::new(0);
    let copied = AtomicU64::new(0);
    crate::core::parallel::bulk_pool().install(|| {
        files.par_iter().try_for_each(
            |(source, target)| match std::fs::hard_link(source, target) {
                Ok(()) => {
                    linked.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                }
                Err(_) => {
                    std::fs::copy(source, target)
                        .map_err(|err| io_failure("复制事务快照文件", target, &err))?;
                    copied.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                }
            },
        )
    })?;

    Ok(SnapshotRoot {
        name: String::new(),
        existed: true,
        files: linked.load(Ordering::Relaxed) + copied.load(Ordering::Relaxed),
        linked: linked.load(Ordering::Relaxed),
        copied: copied.load(Ordering::Relaxed),
    })
}

impl Transaction {
    /// 开事务并拍下操作前状态。`shared` 实例返回 `None`（写落点在实例外，不能安全快照）。
    pub fn begin(
        host: &Arc<LauncherHost>,
        instance: &StoredInstance,
        kind: &str,
        label: &str,
    ) -> LauncherResult<Option<Self>> {
        if instance.isolation == "shared" {
            return Ok(None);
        }
        let layout = &host.layout;
        let id = new_txn_id(host);
        let dir = layout.transaction_dir(&instance.id, &id)?;
        if dir.exists() {
            return Err(internal("事务目录已存在").detail(dir.display().to_string()));
        }
        std::fs::create_dir_all(&dir).map_err(|err| io_failure("创建事务目录", &dir, &err))?;

        let live_roots: Vec<(&str, PathBuf)> = if instance.isolation == "overlay" {
            vec![
                ("overlay", layout.overlay_dir(&instance.id)?),
                ("content", layout.content_dir(&instance.id)?),
            ]
        } else {
            vec![
                ("game", layout.game_dir(&instance.id)?),
                ("content", layout.content_dir(&instance.id)?),
            ]
        };

        let mut roots: Vec<SnapshotRoot> = Vec::new();
        let result = (|| -> LauncherResult<()> {
            for (name, live) in &live_roots {
                if !live.is_dir() {
                    roots.push(SnapshotRoot {
                        name: name.to_string(),
                        existed: false,
                        files: 0,
                        linked: 0,
                        copied: 0,
                    });
                    continue;
                }
                let save_roots = if *name == "content" {
                    Vec::new()
                } else {
                    save_root_paths(instance, live)
                };
                let snapshot = dir.join(paths::TRANSACTION_SNAPSHOT_SUBDIR).join(name);
                let mut root = snapshot_root(live, &snapshot, &save_roots)?;
                root.name = name.to_string();
                roots.push(root);
            }
            let manifest_path = layout.manifest_file(&instance.id)?;
            let manifest = std::fs::read(&manifest_path)
                .map_err(|err| io_failure("读取实例清单", &manifest_path, &err))?;
            store::atomic_write(&dir.join(paths::TRANSACTION_INSTANCE_FILE), &manifest)?;
            Ok(())
        })();

        if let Err(err) = result {
            let _ = remove_path(&dir);
            return Err(err);
        }

        let now = iso_now();
        let save_root = if instance.isolation == "overlay" {
            "overlay".to_string()
        } else {
            "game".to_string()
        };
        let save_paths = instance
            .save_roots
            .iter()
            .filter_map(store::root_spec_relative_path)
            .filter_map(|relative| paths::normalize_relative(relative).ok())
            .filter(|relative| !relative.is_empty() && relative != ".")
            .collect();
        let journal = Journal {
            schema_version: TRANSACTION_SCHEMA_VERSION,
            id,
            instance_id: instance.id.clone(),
            kind: kind.to_string(),
            label: label.to_string(),
            state: "active".to_string(),
            created_at: now.clone(),
            updated_at: now,
            base_before: instance.base_id.clone(),
            base_after: None,
            save_root,
            save_paths,
            roots,
            touches: Vec::new(),
        };
        if let Err(err) = write_journal(&dir, &journal) {
            let _ = remove_path(&dir);
            return Err(err);
        }
        Ok(Some(Self { dir, journal }))
    }

    /// 定点事务：只快照 `paths`（相对实例根下的 `root_name`），回滚也只还原这些文件。
    ///
    /// 给“写哪些文件事先就知道”的操作用（内容包安装/卸载）。`paths` 里的文件不存在时
    /// 记 `existed=false`，回滚删掉它们；存在的做硬链接（每个 ~15 ms，与整根快照的
    /// 16k 个链接相比是数量级差）。
    pub fn begin_scoped(
        host: &Arc<LauncherHost>,
        instance: &StoredInstance,
        kind: &str,
        label: &str,
        root_name: &str,
        paths: &[String],
    ) -> LauncherResult<Option<Self>> {
        Self::begin_scoped_sets(
            host,
            instance,
            kind,
            label,
            &[(root_name.to_string(), paths.to_vec())],
        )
    }

    /// 定点事务（多根）：每个 `(相对实例根的目录, 该目录下要动的文件)` 一组。
    ///
    /// 卸载内容包时，ownership 里的文件按声明的每个内容根散落（`overlay`、
    /// `overlay/sub`……），所以根不能写死一个名字。
    pub fn begin_scoped_sets(
        host: &Arc<LauncherHost>,
        instance: &StoredInstance,
        kind: &str,
        label: &str,
        sets: &[(String, Vec<String>)],
    ) -> LauncherResult<Option<Self>> {
        if instance.isolation == "shared" {
            return Ok(None);
        }
        let layout = &host.layout;
        let id = new_txn_id(host);
        let dir = layout.transaction_dir(&instance.id, &id)?;
        if dir.exists() {
            return Err(internal("事务目录已存在").detail(dir.display().to_string()));
        }
        std::fs::create_dir_all(&dir).map_err(|err| io_failure("创建事务目录", &dir, &err))?;
        let instance_root = layout.instance_root(&instance.id)?;
        let snapshot_dir = dir.join(paths::TRANSACTION_SNAPSHOT_SUBDIR);
        let mut touch_sets: Vec<TouchSet> = Vec::with_capacity(sets.len());

        let result = (|| -> LauncherResult<()> {
            for (name, paths) in sets {
                let live_root = paths::resolve_relative(&instance_root, name)?;
                let snapshot_root = paths::resolve_relative(&snapshot_dir, name)?;
                let mut touches = Vec::with_capacity(paths.len());
                for relative in paths {
                    let live = paths::resolve_relative(&live_root, relative)?;
                    if !live.is_file() {
                        touches.push(TouchEntry {
                            path: relative.clone(),
                            existed: false,
                        });
                        continue;
                    }
                    let snapshot = paths::resolve_relative(&snapshot_root, relative)?;
                    if let Some(parent) = snapshot.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|err| io_failure("创建事务快照目录", parent, &err))?;
                    }
                    if std::fs::hard_link(&live, &snapshot).is_err() {
                        std::fs::copy(&live, &snapshot)
                            .map_err(|err| io_failure("复制事务快照文件", &snapshot, &err))?;
                    }
                    touches.push(TouchEntry {
                        path: relative.clone(),
                        existed: true,
                    });
                }
                touch_sets.push(TouchSet {
                    name: name.clone(),
                    touches,
                });
            }
            let manifest_path = layout.manifest_file(&instance.id)?;
            let manifest = std::fs::read(&manifest_path)
                .map_err(|err| io_failure("读取实例清单", &manifest_path, &err))?;
            store::atomic_write(&dir.join(paths::TRANSACTION_INSTANCE_FILE), &manifest)?;
            Ok(())
        })();

        if let Err(err) = result {
            let _ = remove_path(&dir);
            return Err(err);
        }

        let now = iso_now();
        let save_root = if instance.isolation == "overlay" {
            "overlay".to_string()
        } else {
            "game".to_string()
        };
        let journal = Journal {
            schema_version: TRANSACTION_SCHEMA_VERSION,
            id,
            instance_id: instance.id.clone(),
            kind: kind.to_string(),
            label: label.to_string(),
            state: "active".to_string(),
            created_at: now.clone(),
            updated_at: now,
            base_before: instance.base_id.clone(),
            base_after: None,
            save_root,
            save_paths: Vec::new(),
            roots: Vec::new(),
            touches: touch_sets,
        };
        if let Err(err) = write_journal(&dir, &journal) {
            let _ = remove_path(&dir);
            return Err(err);
        }
        Ok(Some(Self { dir, journal }))
    }

    /// 提交：只改 journal 状态，快照保留给“恢复上次正常状态”用。
    pub fn commit(&mut self, layout: &LauncherLayout) -> LauncherResult<()> {
        self.journal.state = "committed".to_string();
        self.journal.updated_at = iso_now();
        write_journal(&self.dir, &self.journal)?;
        prune_transactions(layout, &self.journal.instance_id, KEEP_TRANSACTIONS)?;
        Ok(())
    }

    /// 失败/取消：把操作前快照换回去。返回未恢复干净的问题行（空 = 全收干净）。
    pub fn rollback(&mut self, layout: &LauncherLayout) -> Vec<String> {
        let mut problems = Vec::new();
        self.journal.state = "restoring".to_string();
        self.journal.updated_at = iso_now();
        if let Err(err) = write_journal(&self.dir, &self.journal) {
            problems.push(format!("写事务状态失败：{}", err.message));
        }
        if let Err(err) = restore_roots(layout, &self.dir, &self.journal) {
            problems.push(err.message);
            if let Some(detail) = err.detail {
                problems.push(detail);
            }
            // 保留 `restoring`：下次启动继续收口；不能把没恢复干净的事务标成完成。
            let _ = write_journal(&self.dir, &self.journal);
            return problems;
        }
        self.journal.state = "rolled-back".to_string();
        self.journal.updated_at = iso_now();
        let _ = write_journal(&self.dir, &self.journal);
        problems
    }
}

fn restore_roots(layout: &LauncherLayout, dir: &Path, journal: &Journal) -> LauncherResult<()> {
    if !journal.touches.is_empty() {
        return restore_touches(layout, dir, journal);
    }
    let instance_root = layout.instance_root(&journal.instance_id)?;
    let old_root = dir.join("old");
    let keep_root = dir.join("save-keep");
    let _ = remove_path(&old_root);
    std::fs::create_dir_all(&old_root)
        .map_err(|err| io_failure("创建事务旧根目录", &old_root, &err))?;
    std::fs::create_dir_all(&keep_root)
        .map_err(|err| io_failure("创建事务存档暂存目录", &keep_root, &err))?;

    // 先把“当前存档”挪出交换范围。快照里本来就不含存档，回滚不能把玩家刚写的存档换掉。
    let mut kept_saves: Vec<(usize, PathBuf)> = Vec::new();
    if matches!(journal.save_root.as_str(), "overlay" | "game") {
        let root = instance_root.join(&journal.save_root);
        for (idx, relative) in journal.save_paths.iter().enumerate() {
            let source = match paths::resolve_relative(&root, relative) {
                Ok(path) => path,
                Err(_) => continue,
            };
            let hold = keep_root.join(idx.to_string());
            if hold.exists() {
                // 上次恢复在换根后中断，存档已经在暂存区；别把它丢掉。
                if source.exists() {
                    // 玩家在中断后又写了存档：当前存档优先。
                    let _ = remove_path(&hold);
                    std::fs::rename(&source, &hold)
                        .map_err(|err| io_failure("暂存当前存档", &source, &err))?;
                }
                kept_saves.push((idx, hold));
                continue;
            }
            if !source.exists() {
                continue;
            }
            std::fs::rename(&source, &hold)
                .map_err(|err| io_failure("暂存当前存档", &source, &err))?;
            kept_saves.push((idx, hold));
        }
    }

    for root in &journal.roots {
        let name = root.name.as_str();
        if !matches!(name, "overlay" | "content" | "game") {
            return Err(internal("事务快照根名非法").detail(name.to_string()));
        }
        let live = instance_root.join(name);
        let snapshot = dir.join(paths::TRANSACTION_SNAPSHOT_SUBDIR).join(name);
        if !root.existed {
            remove_path(&live).map_err(|err| io_failure("删除事务新建根", &live, &err))?;
            continue;
        }
        if !snapshot.exists() {
            // 已经恢复过（快照被换回 live）：幂等跳过。
            if live.exists() {
                continue;
            }
            return Err(internal("事务快照缺失，无法恢复").detail(snapshot.display().to_string()));
        }
        if live.exists() {
            let old = old_root.join(name);
            let _ = remove_path(&old);
            std::fs::rename(&live, &old)
                .map_err(|err| io_failure("暂存当前游戏根", &live, &err))?;
        }
        if let Err(err) = std::fs::rename(&snapshot, &live) {
            // 把旧根换回原位，绝不把 live 根留在不存在的状态。
            let old = old_root.join(name);
            if !live.exists() && old.exists() {
                let _ = std::fs::rename(&old, &live);
            }
            return Err(io_failure("换回事务快照", &snapshot, &err));
        }
    }

    // 把存档放回原位；它不属于事务内容，恢复前后必须保持当前玩家状态。
    for (idx, hold) in kept_saves {
        let relative = match journal.save_paths.get(idx) {
            Some(relative) => relative,
            None => continue,
        };
        let target = paths::resolve_relative(&instance_root.join(&journal.save_root), relative)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| io_failure("创建存档回位目录", parent, &err))?;
        }
        remove_path(&target).map_err(|err| io_failure("清理存档原位目标", &target, &err))?;
        std::fs::rename(&hold, &target).map_err(|err| io_failure("存档回位", &target, &err))?;
    }

    let manifest_backup = dir.join(paths::TRANSACTION_INSTANCE_FILE);
    let bytes = std::fs::read(&manifest_backup)
        .map_err(|err| io_failure("读取事务实例清单", &manifest_backup, &err))?;
    store::atomic_write(&layout.manifest_file(&journal.instance_id)?, &bytes)?;
    let _ = remove_path(&old_root);
    let _ = remove_path(&keep_root);
    Ok(())
}

/// 定点回滚：只动 `touches` 里那几个文件——操作前存在的换回去，操作前不存在的删掉。
///
/// 存档压根不在 touches 里（内容包只写内容根），所以不需要整根的存档挪移。
fn restore_touches(layout: &LauncherLayout, dir: &Path, journal: &Journal) -> LauncherResult<()> {
    let instance_root = layout.instance_root(&journal.instance_id)?;
    for set in &journal.touches {
        // 名字是相对实例根的目录（`overlay`、`overlay/sub`…），校验交给 resolve_relative。
        let live_root = paths::resolve_relative(&instance_root, &set.name)?;
        let snapshot_root =
            paths::resolve_relative(&dir.join(paths::TRANSACTION_SNAPSHOT_SUBDIR), &set.name)?;
        for entry in &set.touches {
            let live = paths::resolve_relative(&live_root, &entry.path)?;
            if !entry.existed {
                // 这次操作新建的文件：回滚就是把它们删掉（删不掉必须报错，不能假成功）。
                remove_path(&live)
                    .map_err(|err| io_failure("删除事务新建文件", &live, &err))?;
                continue;
            }
            let snapshot = paths::resolve_relative(&snapshot_root, &entry.path)?;
            if !snapshot.exists() {
                // 兼容老版本把快照 rename 走后的残留：live 在则视为已恢复。
                if live.exists() {
                    continue;
                }
                return Err(
                    internal("事务快照缺失，无法恢复").detail(snapshot.display().to_string())
                );
            }
            if let Some(parent) = live.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| io_failure("创建回滚目标目录", parent, &err))?;
            }
            copy_snapshot_over(&snapshot, &live)?;
        }
    }

    let manifest_backup = dir.join(paths::TRANSACTION_INSTANCE_FILE);
    let bytes = std::fs::read(&manifest_backup)
        .map_err(|err| io_failure("读取事务实例清单", &manifest_backup, &err))?;
    store::atomic_write(&layout.manifest_file(&journal.instance_id)?, &bytes)?;
    Ok(())
}

/// 从快照复制一份替换 `live`（原子覆盖并自然断开硬链接），快照本身保留在原处：
/// 恢复中途失败可安全重入，重复执行结果一致。
fn copy_snapshot_over(snapshot: &Path, live: &Path) -> LauncherResult<()> {
    let parent = live.parent().unwrap_or_else(|| Path::new("."));
    let tmp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|err| io_failure("创建回滚临时文件", parent, &err))?;
    std::fs::copy(snapshot, tmp.path())
        .map_err(|err| io_failure("复制事务快照文件", snapshot, &err))?;
    crate::platform::fs::clear_readonly(tmp.path())
        .map_err(|err| io_failure("清除回滚临时文件只读属性", live, &err))?;
    let live_v = crate::platform::fs::verbatim(live);
    match tmp.persist(&live_v) {
        Ok(_) => Ok(()),
        Err(err) => {
            remove_path(&live_v).map_err(|io_err| io_failure("清理回滚目标文件", live, &io_err))?;
            err.file
                .persist(&live_v)
                .map_err(|e| io_failure("换回事务快照文件", live, &e.error))?;
            Ok(())
        }
    }
}

/// 启动时收口所有未提交事务：宁可回到操作前，也不留半套游戏根。
pub fn recover_all(layout: &LauncherLayout) -> usize {
    let mut recovered = 0usize;
    let Ok(instances) = std::fs::read_dir(layout.instances_dir()) else {
        return 0;
    };
    for instance in instances.flatten() {
        if !instance.path().is_dir() {
            continue;
        }
        let id = instance.file_name().to_string_lossy().to_string();
        let Ok(txns) = layout.transactions_dir(&id) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&txns) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let Ok(Some(mut journal)) = read_journal(&entry.path()) else {
                continue;
            };
            if !matches!(journal.state.as_str(), "active" | "restoring") {
                continue;
            }
            journal.state = "restoring".to_string();
            journal.updated_at = iso_now();
            let _ = write_journal(&entry.path(), &journal);
            match restore_roots(layout, &entry.path(), &journal) {
                Ok(()) => {
                    journal.state = "rolled-back".to_string();
                    journal.updated_at = iso_now();
                    let _ = write_journal(&entry.path(), &journal);
                    recovered += 1;
                    eprintln!(
                        "[launcher] 已恢复未提交事务：instance={} txn={}",
                        journal.instance_id, journal.id
                    );
                }
                Err(err) => {
                    eprintln!(
                        "[launcher] 恢复事务失败：instance={} txn={} err={} detail={:?}",
                        journal.instance_id, journal.id, err.message, err.detail
                    );
                }
            }
        }
        let _ = prune_transactions(layout, &id, KEEP_TRANSACTIONS);
    }
    recovered
}

fn list_journals(layout: &LauncherLayout, instance_id: &str) -> LauncherResult<Vec<Journal>> {
    let dir = layout.transactions_dir(instance_id)?;
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(out);
    };
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        if let Ok(Some(journal)) = read_journal(&entry.path()) {
            out.push(journal);
        }
    }
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(out)
}

pub fn restore_points(
    layout: &LauncherLayout,
    instance_id: &str,
) -> LauncherResult<Vec<RestorePointDto>> {
    let mut out = Vec::new();
    for journal in list_journals(layout, instance_id)? {
        if journal.state != "committed" {
            continue;
        }
        out.push(RestorePointDto {
            id: journal.id,
            kind: journal.kind,
            label: journal.label,
            created_at: journal.created_at,
            state: journal.state,
        });
    }
    Ok(out)
}

/// 用户主动“恢复上次正常状态”前的整根快照完整性预检。
///
/// `restore_roots` 里“快照缺失但 live 存在则跳过”是给中断恢复/失败回滚做幂等重试的；
/// 用户主动恢复一个已提交恢复点时若也走这条跳过，会只回写操作前清单、不换回游戏根，
/// 却返回成功，造成实例清单的 baseId 与 overlay 实际基座分裂。故公开恢复路径先拦一道。
/// `existed=false` 的根在恢复时直接删除 live，本就没有快照，不参与校验。
fn ensure_full_snapshots_present(dir: &Path, journal: &Journal) -> LauncherResult<()> {
    for root in &journal.roots {
        if !root.existed {
            continue;
        }
        let snapshot = dir
            .join(paths::TRANSACTION_SNAPSHOT_SUBDIR)
            .join(&root.name);
        if !snapshot.is_dir() {
            return Err(LauncherErrorDto::new(
                ErrorCode::Internal,
                "这个恢复点的快照已缺失，无法恢复",
            )
            .detail(format!(
                "txn={} root={} snapshot={}",
                journal.id,
                root.name,
                snapshot.display()
            )));
        }
    }
    Ok(())
}

/// 恢复最近一次已提交事务的操作前状态。恢复后把该事务标成 `restored`，下次再点会退到
/// 更早一个恢复点——这是一条可重复回退的栈，不是“只能点一次”的按钮。
pub fn restore_last(layout: &LauncherLayout, instance_id: &str) -> LauncherResult<StoredInstance> {
    let Some(mut journal) = list_journals(layout, instance_id)?
        .into_iter()
        .find(|journal| journal.state == "committed")
    else {
        return Err(
            LauncherErrorDto::new(ErrorCode::Internal, "没有可恢复的最近状态")
                .detail(format!("instance={instance_id}")),
        );
    };
    let dir = layout.transaction_dir(instance_id, &journal.id)?;
    ensure_full_snapshots_present(&dir, &journal)?;
    journal.state = "restoring".to_string();
    journal.updated_at = iso_now();
    write_journal(&dir, &journal)?;
    let result = restore_roots(layout, &dir, &journal);
    match result {
        Ok(()) => {
            journal.state = "restored".to_string();
            journal.updated_at = iso_now();
            write_journal(&dir, &journal)?;
            store::load_instance(layout, instance_id)
        }
        Err(err) => {
            // 与 rollback() 一致：可能已有部分根换回去了，保留 restoring 交由 recover_all 继续收口，
            // 不能退回 committed 让玩家重试时卡在"前半段快照已缺失"。
            journal.state = "restoring".to_string();
            journal.updated_at = iso_now();
            let _ = write_journal(&dir, &journal);
            Err(err.detail(format!("instance={instance_id} txn={}", journal.id)))
        }
    }
}

pub(crate) fn prune_instance(layout: &LauncherLayout, instance_id: &str) -> LauncherResult<()> {
    prune_transactions(layout, instance_id, KEEP_TRANSACTIONS)
}

fn prune_transactions(
    layout: &LauncherLayout,
    instance_id: &str,
    keep: usize,
) -> LauncherResult<()> {
    let journals = list_journals(layout, instance_id)?;
    let mut removable: Vec<Journal> = journals
        .into_iter()
        .filter(|journal| {
            matches!(
                journal.state.as_str(),
                "committed" | "rolled-back" | "restored"
            )
        })
        .collect();
    removable.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    // 整根快照（老格式）一个就装 16k 个硬链接：恢复上次正常状态只要最近一个，
    // 更早的没有任何入口能用到，留着只会让目录扫描、体积统计和资源管理器一起变慢。
    let mut full_kept = 0usize;
    let mut scoped_kept = 0usize;
    for journal in removable.into_iter().rev() {
        let full = journal.roots.iter().any(|root| root.files > 0);
        let beyond = if full {
            full_kept += 1;
            full_kept > KEEP_FULL_SNAPSHOTS
        } else {
            scoped_kept += 1;
            scoped_kept > keep
        };
        if beyond {
            if let Ok(dir) = layout.transaction_dir(instance_id, &journal.id) {
                let _ = remove_path(&dir);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::TestDir;
    use serde_json::json;

    fn instance(layout: &LauncherLayout, id: &str) -> StoredInstance {
        let mut instance: StoredInstance = serde_json::from_value(json!({
            "schemaVersion": 2,
            "id": id,
            "name": "before",
            "adapterId": "eratw",
            "gameId": "eratw",
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "isolation": "overlay",
            "state": "ready",
            "baseId": "base-1",
            "overlayMode": "hardlink",
            "savePolicy": "overlay",
            "executable": {"relativePath": "game.exe"},
            "saveRoots": [{"id": "saves", "relativePath": "sav"}],
            "contentRoots": []
        }))
        .unwrap();
        layout.ensure_instance_dirs(id).unwrap();
        std::fs::create_dir_all(layout.base_files_dir("eratw", "base-1").unwrap()).unwrap();
        std::fs::write(
            layout
                .base_files_dir("eratw", "base-1")
                .unwrap()
                .join("a.txt"),
            b"base",
        )
        .unwrap();
        let base_files = layout.base_files_dir("eratw", "base-1").unwrap();
        crate::engine::overlay::materialize(layout, id, &base_files).unwrap();
        instance.state = "ready".to_string();
        store::save_instance(layout, &instance).unwrap();
        instance
    }

    fn host(app: &TestDir) -> Arc<LauncherHost> {
        let emit: crate::engine::EmitFn = Arc::new(|_, _| {});
        LauncherHost::new(
            app.path(),
            emit,
            crate::games::registry(),
            crate::platform::job::containment(),
        )
    }

    #[test]
    fn rollback_restores_hardlinked_overlay_and_instance_manifest() {
        // 风险：在基座硬链接上原地写，快照/回滚时改坏原游戏目录。
        let app = TestDir::new("p4-txn-rollback");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let mut instance = instance(&layout, "inst-1");
        let host = host(&app);
        let mut txn = Transaction::begin(&host, &instance, "content-install", "test")
            .unwrap()
            .unwrap();

        let overlay = layout.overlay_dir("inst-1").unwrap();
        std::fs::create_dir_all(overlay.join("sav")).unwrap();
        std::fs::write(overlay.join("sav").join("slot.bin"), b"keep-me").unwrap();
        store::atomic_write(&overlay.join("a.txt"), b"changed").unwrap();
        std::fs::write(overlay.join("new.txt"), b"new").unwrap();
        instance.name = "after".to_string();
        store::save_instance(&layout, &instance).unwrap();

        let problems = txn.rollback(&layout);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(std::fs::read(overlay.join("a.txt")).unwrap(), b"base");
        assert!(!overlay.join("new.txt").exists());
        assert_eq!(
            std::fs::read(overlay.join("sav").join("slot.bin")).unwrap(),
            b"keep-me",
            "事务回滚不能覆盖玩家存档"
        );
        assert_eq!(
            std::fs::read(
                layout
                    .base_files_dir("eratw", "base-1")
                    .unwrap()
                    .join("a.txt")
            )
            .unwrap(),
            b"base",
            "基座只读，快照不能改坏原文件"
        );
        assert_eq!(
            store::load_instance(&layout, "inst-1").unwrap().name,
            "before"
        );
    }

    #[test]
    fn scoped_rollback_restores_only_touched_files() {
        // 风险：定点事务漏记“这次新建的文件”，回滚后残留半套内容包；
        // 或者反过来把没碰过的文件一起删掉。
        let app = TestDir::new("p4-txn-scoped");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let instance = instance(&layout, "inst-1");
        let host = host(&app);
        let overlay = layout.overlay_dir("inst-1").unwrap();
        std::fs::write(overlay.join("untouched.txt"), b"stay").unwrap();

        let mut txn = Transaction::begin_scoped(
            &host,
            &instance,
            "content-install",
            "test",
            "overlay",
            &["a.txt".to_string(), "new.txt".to_string()],
        )
        .unwrap()
        .unwrap();
        store::atomic_write(&overlay.join("a.txt"), b"pack").unwrap();
        std::fs::write(overlay.join("new.txt"), b"pack").unwrap();

        let problems = txn.rollback(&layout);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(std::fs::read(overlay.join("a.txt")).unwrap(), b"base");
        assert!(!overlay.join("new.txt").exists(), "新建的文件要收掉");
        assert_eq!(
            std::fs::read(overlay.join("untouched.txt")).unwrap(),
            b"stay",
            "没列进事务的文件不许动"
        );
        assert_eq!(
            std::fs::read(
                layout
                    .base_files_dir("eratw", "base-1")
                    .unwrap()
                    .join("a.txt")
            )
            .unwrap(),
            b"base",
            "基座只读"
        );
    }

    #[test]
    fn scoped_sets_roll_back_files_spread_across_content_roots() {
        // 风险：包的文件散在多个内容根（各自 relativePath 不同）时，只为第一个根
        // 建了快照，回滚后别的根里留下半套文件。
        let app = TestDir::new("p4-txn-scoped-sets");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let instance = instance(&layout, "inst-1");
        let host = host(&app);
        let overlay = layout.overlay_dir("inst-1").unwrap();
        std::fs::create_dir_all(overlay.join("sub")).unwrap();
        std::fs::write(overlay.join("sub").join("keep.txt"), b"orig").unwrap();

        let mut txn = Transaction::begin_scoped_sets(
            &host,
            &instance,
            "content-uninstall",
            "test",
            &[
                ("overlay".to_string(), vec!["a.txt".to_string()]),
                (
                    "overlay/sub".to_string(),
                    vec!["keep.txt".to_string(), "fresh.txt".to_string()],
                ),
            ],
        )
        .unwrap()
        .unwrap();
        // 模拟卸载：撤下 a.txt、改坏 sub/keep.txt、留下 sub/fresh.txt。
        // 改动走 atomic_write：原地写会穿透到同 inode 的快照上，那不是我们的写路径。
        std::fs::remove_file(overlay.join("a.txt")).unwrap();
        store::atomic_write(&overlay.join("sub").join("keep.txt"), b"broken").unwrap();
        std::fs::write(overlay.join("sub").join("fresh.txt"), b"new").unwrap();

        let problems = txn.rollback(&layout);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(std::fs::read(overlay.join("a.txt")).unwrap(), b"base");
        assert_eq!(
            std::fs::read(overlay.join("sub").join("keep.txt")).unwrap(),
            b"orig"
        );
        assert!(!overlay.join("sub").join("fresh.txt").exists());
    }

    #[test]
    fn prune_keeps_two_newest_full_snapshots() {
        // 风险：整根快照按数量保留，几个老事务就攒下十几万目录条目，目录扫描、
        // 体积统计、资源管理器全被拖慢；而只留一个又会断掉「一步一步往回走」。
        let app = TestDir::new("p4-txn-prune-full");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let instance = instance(&layout, "inst-1");
        let host = host(&app);

        let mut ids = Vec::new();
        for _ in 0..3 {
            let mut txn = Transaction::begin(&host, &instance, "content-install", "test")
                .unwrap()
                .unwrap();
            ids.push(txn.journal.id.clone());
            txn.commit(&layout).unwrap();
            // 创建时间精确到秒，同一秒内排序退回 id；睡一下让顺序确定。
            std::thread::sleep(std::time::Duration::from_millis(1100));
        }

        let mut left: Vec<String> = list_journals(&layout, "inst-1")
            .unwrap()
            .into_iter()
            .map(|journal| journal.id)
            .collect();
        left.sort();
        assert_eq!(left.len(), 2, "整根快照只留两代");
        let mut expected = vec![ids[1].clone(), ids[2].clone()];
        expected.sort();
        assert_eq!(left, expected, "留下的必须是最新两代");
    }

    #[test]
    fn startup_recovery_rolls_back_active_transaction() {
        // 风险：进程在写游戏根时退出，重启留下半套 overlay。
        let app = TestDir::new("p4-txn-recover");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let instance = instance(&layout, "inst-1");
        let host = host(&app);
        let _txn = Transaction::begin(&host, &instance, "content-install", "test")
            .unwrap()
            .unwrap();
        let overlay = layout.overlay_dir("inst-1").unwrap();
        store::atomic_write(&overlay.join("a.txt"), b"half-written").unwrap();

        assert_eq!(recover_all(&layout), 1);
        assert_eq!(std::fs::read(overlay.join("a.txt")).unwrap(), b"base");
    }

    #[test]
    fn retry_after_interrupted_restore_keeps_staged_saves() {
        // 风险：恢复在换根后、存档回位前中断，重试时把暂存存档当垃圾清掉。
        let app = TestDir::new("p4-txn-retry-saves");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let instance = instance(&layout, "inst-1");
        let host = host(&app);
        let txn = Transaction::begin(&host, &instance, "content-install", "test")
            .unwrap()
            .unwrap();

        let overlay = layout.overlay_dir("inst-1").unwrap();
        std::fs::create_dir_all(overlay.join("sav")).unwrap();
        std::fs::write(overlay.join("sav").join("slot.bin"), b"player").unwrap();

        std::fs::remove_dir_all(
            txn.dir
                .join(paths::TRANSACTION_SNAPSHOT_SUBDIR)
                .join("overlay"),
        )
        .unwrap();
        let keep = txn.dir.join("save-keep");
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::rename(overlay.join("sav"), keep.join("0")).unwrap();

        restore_roots(&layout, &txn.dir, &txn.journal).unwrap();
        assert_eq!(
            std::fs::read(overlay.join("sav").join("slot.bin")).unwrap(),
            b"player"
        );
    }

    #[test]
    fn restore_last_walks_back_one_committed_point_at_a_time() {
        let app = TestDir::new("p4-txn-restore");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let instance = instance(&layout, "inst-1");
        let host = host(&app);
        let overlay = layout.overlay_dir("inst-1").unwrap();

        for value in [b"one".as_slice(), b"two".as_slice()] {
            let mut txn = Transaction::begin(&host, &instance, "content-install", "test")
                .unwrap()
                .unwrap();
            store::atomic_write(&overlay.join("a.txt"), value).unwrap();
            txn.commit(&layout).unwrap();
        }
        assert_eq!(std::fs::read(overlay.join("a.txt")).unwrap(), b"two");
        restore_last(&layout, "inst-1").unwrap();
        assert_eq!(std::fs::read(overlay.join("a.txt")).unwrap(), b"one");
        restore_last(&layout, "inst-1").unwrap();
        assert_eq!(std::fs::read(overlay.join("a.txt")).unwrap(), b"base");
    }

    #[test]
    fn restore_last_rejects_committed_point_with_missing_snapshot() {
        // 风险：已提交恢复点的快照被外部清理/损坏时，restore_roots 的幂等跳过会只回写
        // 操作前清单、不换回游戏根，restore_last 仍报成功，导致 baseId 与 overlay 分裂。
        let app = TestDir::new("p4-txn-restore-missing-snapshot");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let instance = instance(&layout, "inst-1");
        let host = host(&app);
        let mut txn = Transaction::begin(&host, &instance, "base-switch", "test")
            .unwrap()
            .unwrap();
        let overlay = layout.overlay_dir("inst-1").unwrap();
        store::atomic_write(&overlay.join("a.txt"), b"switched").unwrap();
        txn.commit(&layout).unwrap();
        let txn_id = txn.journal.id.clone();

        std::fs::remove_dir_all(
            txn.dir
                .join(paths::TRANSACTION_SNAPSHOT_SUBDIR)
                .join("overlay"),
        )
        .unwrap();

        let err = restore_last(&layout, "inst-1").expect_err("快照缺失必须报错，不能静默成功");
        assert!(
            err.message.contains("快照"),
            "玩家面错误应说明快照缺失：{}",
            err.message
        );

        let journal = read_journal(&layout.transaction_dir("inst-1", &txn_id).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(journal.state, "committed");
        assert_eq!(std::fs::read(overlay.join("a.txt")).unwrap(), b"switched");
        assert_eq!(
            store::load_instance(&layout, "inst-1")
                .unwrap()
                .base_id
                .as_deref(),
            Some("base-1")
        );
    }

    // 风险：定点恢复把快照 rename 消费掉，第一次恢复半途失败后第二次找不到快照，留下半换状态。
    #[test]
    fn scoped_restore_keeps_snapshot_and_is_repeatable() {
        let app = TestDir::new("p4-txn-scoped-repeat");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let instance = instance(&layout, "inst-1");
        let host = host(&app);
        let txn = Transaction::begin_scoped(
            &host,
            &instance,
            "content",
            "test",
            "overlay",
            &["a.txt".to_string(), "new.txt".to_string()],
        )
        .unwrap()
        .unwrap();
        let overlay = layout.overlay_dir("inst-1").unwrap();
        store::atomic_write(&overlay.join("a.txt"), b"changed").unwrap();
        store::atomic_write(&overlay.join("new.txt"), b"new").unwrap();

        restore_touches(&layout, &txn.dir, &txn.journal).unwrap();
        assert_eq!(std::fs::read(overlay.join("a.txt")).unwrap(), b"base");
        assert!(!overlay.join("new.txt").exists());
        assert!(txn
            .dir
            .join(paths::TRANSACTION_SNAPSHOT_SUBDIR)
            .join("overlay")
            .join("a.txt")
            .is_file());
        restore_touches(&layout, &txn.dir, &txn.journal).unwrap();
        assert_eq!(std::fs::read(overlay.join("a.txt")).unwrap(), b"base");
    }

    // 风险：快照/实例文件带只读属性时清理直接失败，残留旧文件导致回滚假成功。
    #[test]
    fn remove_path_clears_readonly_files() {
        let app = TestDir::new("txn-remove-readonly");
        let file = app.join("ro.txt");
        std::fs::write(&file, b"ro").unwrap();
        let mut perms = std::fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&file, perms).unwrap();
        remove_path(&file).unwrap();
        assert!(!file.exists());
    }
}
