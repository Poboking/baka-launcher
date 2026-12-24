//! overlay 物化：从只读基座生成实例运行根。
//!
//! 文件优先 `hard_link`（同卷零拷贝）；失败回退 `copy`（跨卷）。任何覆盖写必须先
//! `remove_file` 断开硬链接，再写新文件——这是"原游戏目录零写入"的底线。
//!
//! 有一类文件例外：**顶层的小文件**（`emuera.config`、`setting.json`，还有 Emuera
//! 那种没扩展名的 `profile`）。游戏运行时会原地写它们，链接过去会把基座改坏（校验
//! 当场报差异，所有实例一起串味）。这类文件直接复制一份，让游戏改自己那份。判据只
//! 用形状（顶层 + 体积），不认任何具体游戏名，也不认扩展名——`profile` 就是被扩展名
//! 白名单漏掉、写穿基座的那一个。

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rayon::prelude::*;

use super::paths::{self, LauncherLayout};
use super::store;
use crate::core::error::{internal, io_failure, LauncherResult};

/// 只保护小文件：超过这个体积的多半是数据，不是配置。
const DETACHED_MAX_BYTES: u64 = 512 * 1024;
/// 老实例嵌套配置拆链的一次性标记；新实例在 `commit_staging` 直接落下。
const CONFIG_DETACHED_MARKER: &str = ".overlay-configs-detached";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaterializeReport {
    pub linked: u64,
    /// 复制出来的总数（含 `detached`，跨卷回退 + 主动拆链）。
    pub copied: u64,
    /// 其中主动拆链的那部分：它们不是"这个卷不支持硬链接"，不该改写 `overlayMode`。
    pub detached: u64,
}

/// 把 `base_files` 物化到 `overlay`。只用于新建实例的空目录。
pub fn materialize(
    layout: &LauncherLayout,
    instance_id: &str,
    base_files: &Path,
) -> LauncherResult<MaterializeReport> {
    materialize_with_progress(layout, instance_id, base_files, None)
}

/// 带文件计数的物化。`progress(done, total)` 会在链接过程中被多线程并发调用。
pub fn materialize_with_progress(
    layout: &LauncherLayout,
    instance_id: &str,
    base_files: &Path,
    progress: Option<&(dyn Fn(u64, u64) + Sync)>,
) -> LauncherResult<MaterializeReport> {
    let overlay = layout.overlay_dir(instance_id)?;
    if overlay.exists() {
        return Err(internal("实例 overlay 已存在").detail(overlay.display().to_string()));
    }
    let report = build_staging(layout, instance_id, base_files, progress)?;
    commit_staging(layout, instance_id)?;
    Ok(report)
}

/// 只建 `.overlay.staging/`，不提交。基座切换要在提交前把内容包重放进去。
pub(crate) fn build_staging(
    layout: &LauncherLayout,
    instance_id: &str,
    base_files: &Path,
    progress: Option<&(dyn Fn(u64, u64) + Sync)>,
) -> LauncherResult<MaterializeReport> {
    let staging = layout.overlay_staging_dir(instance_id)?;
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|err| io_failure("清理 overlay 暂存", &staging, &err))?;
    }
    std::fs::create_dir_all(&staging)
        .map_err(|err| io_failure("创建 overlay 暂存", &staging, &err))?;

    let mut report = MaterializeReport::default();
    let linked = AtomicU64::new(0);
    let copied = AtomicU64::new(0);
    let detached = AtomicU64::new(0);
    let result = (|| -> LauncherResult<()> {
        // 并行目录枚举 + 复用 DirEntry 元数据；目录创建与链接都走 bulk_pool。
        let tree = crate::core::walk::walk_tree_strict(base_files, &|_, _| false).map_err(
            |(path, err)| internal("遍历基座失败").detail(format!("{}：{err}", path.display())),
        )?;
        crate::core::parallel::bulk_pool().install(|| {
            tree.dirs.par_iter().try_for_each(|rel| {
                let target = staging.join(rel);
                std::fs::create_dir_all(&target)
                    .map_err(|err| io_failure("创建 overlay 目录", &target, &err))
            })
        })?;
        let files: Vec<(std::path::PathBuf, std::path::PathBuf, bool)> = tree
            .files
            .into_iter()
            .map(|file| {
                let detach = detach_reason(&file.relative, file.metadata.len());
                (file.absolute, staging.join(file.relative), detach)
            })
            .collect();

        // WalkDir 先产出目录再产出其子项；目录已建，这里只做并行链接。
        let total = files.len() as u64;
        let done = AtomicU64::new(0);
        if let Some(progress) = progress {
            progress(0, total);
        }
        crate::core::parallel::bulk_pool().install(|| {
            files.par_iter().try_for_each(|(source, target, detach)| {
                if *detach {
                    std::fs::copy(source, target)
                        .map_err(|err| io_failure("复制 overlay 顶层文件", target, &err))?;
                    // 基座文件可能带只读位（光盘 / 只读导入）；拆链副本是游戏要写的，
                    // 必须去掉只读，否则首次改配置就失败。
                    let _ = crate::platform::fs::clear_readonly(target);
                    detached.fetch_add(1, Ordering::Relaxed);
                    copied.fetch_add(1, Ordering::Relaxed);
                    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if let Some(progress) = progress {
                        if finished % 64 == 0 || finished == total {
                            progress(finished, total);
                        }
                    }
                    return Ok(());
                }
                match std::fs::hard_link(source, target) {
                    Ok(()) => {
                        linked.fetch_add(1, Ordering::Relaxed);
                        Ok(())
                    }
                    Err(_) => {
                        std::fs::copy(source, target)
                            .map_err(|err| io_failure("复制 overlay 文件", target, &err))?;
                        copied.fetch_add(1, Ordering::Relaxed);
                        Ok(())
                    }
                }?;
                let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                if let Some(progress) = progress {
                    if finished % 64 == 0 || finished == total {
                        progress(finished, total);
                    }
                }
                Ok(())
            })
        })
    })();

    if let Err(err) = result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }
    report.linked = linked.load(Ordering::Relaxed);
    report.copied = copied.load(Ordering::Relaxed);
    report.detached = detached.load(Ordering::Relaxed);
    Ok(report)
}

/// 这个文件要不要拆链复制：顶层（`rel` 只有一段）+ 小体积。
///
/// 不看扩展名：Emuera 的 `profile` 没有扩展名，照样每次退出都写。
fn detach_reason(rel: &Path, bytes: u64) -> bool {
    if bytes > DETACHED_MAX_BYTES {
        return false;
    }
    if rel.components().count() == 1 {
        return true;
    }
    // 嵌套的 `*.config.json`（如引擎放在 game/ 下的运行时配置）也会被原地重写：
    // 按形状认，不写具体游戏文件名。
    rel.file_name()
        .map(|name| {
            name.to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(".config.json")
        })
        .unwrap_or(false)
}

/// 老实例嵌套 `*.config.json` 的一次性自愈：按基座清单找候选，不扫整棵 overlay。
///
/// 新实例物化时已按 `detach_reason` 复制；这条只兜住规则加入前建好的老实例。
/// 首次成功后落标记，之后启动只做常数时间检查。
fn detach_nested_configs_once(
    layout: &LauncherLayout,
    instance: &store::StoredInstance,
    base_id: &str,
    overlay: &Path,
) -> LauncherResult<u64> {
    let marker = layout
        .instance_root(&instance.id)?
        .join(CONFIG_DETACHED_MARKER);
    if marker.is_file() {
        return Ok(0);
    }
    let manifest_path = layout.base_manifest_file(&instance.game_id, base_id)?;
    let bytes = std::fs::read(&manifest_path)
        .map_err(|err| io_failure("读取基座清单", &manifest_path, &err))?;
    let manifest = crate::core::manifest::Manifest::decode(&bytes)
        .map_err(|err| internal("基座清单无法解析").detail(err.to_string()))?;
    let mut detached = 0u64;
    for file in &manifest.files {
        let rel_path = Path::new(&file.path);
        if rel_path.components().count() <= 1 || !detach_reason(rel_path, file.size) {
            continue;
        }
        let Ok(relative) = paths::normalize_relative(&file.path) else {
            continue;
        };
        let Ok(path) = paths::resolve_relative(overlay, &relative) else {
            continue;
        };
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || crate::platform::fs::link_count_of(&path, &meta).unwrap_or(0) <= 1 {
            continue;
        }
        let content =
            std::fs::read(&path).map_err(|err| io_failure("读取 overlay 配置文件", &path, &err))?;
        // 原子替换目录项即断开硬链接，基座那份不受影响；失败时原链接仍在。
        store::atomic_write(&path, &content)?;
        detached += 1;
    }
    store::atomic_write(&marker, b"1")?;
    Ok(detached)
}

/// 启动前自愈：老实例的文件是在这条规则之前链接的，就地拆成独立副本。
///
/// 顶层只扫几个文件；嵌套配置按基座清单一次性补拆；只动「链接数 > 1」的那些。
pub fn detach_top_level_files(
    layout: &LauncherLayout,
    instance: &store::StoredInstance,
) -> LauncherResult<u64> {
    let Some(base_id) = instance.base_id.as_deref() else {
        return Ok(0);
    };
    let overlay = layout.overlay_dir(&instance.id)?;
    if !overlay.is_dir() {
        return Ok(0);
    }
    let base_files = layout.base_files_dir(&instance.game_id, base_id)?;
    let mut detached = 0u64;
    if let Ok(entries) = std::fs::read_dir(&overlay) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() || !detach_reason(Path::new(&entry.file_name()), meta.len()) {
                continue;
            }
            if crate::platform::fs::link_count(&path).unwrap_or(0) <= 1 {
                continue;
            }
            let Some(name) = path.file_name() else {
                continue;
            };
            let origin = base_files.join(name);
            if !origin.is_file() {
                continue;
            }
            // 先在旁边备好独立副本再原子替换：绝不在链接上原地写，也不留无文件窗口。
            if let Err(err) = copy_and_replace_file(&origin, &path) {
                return Err(err);
            }
            let _ = crate::platform::fs::clear_readonly(&path);
            detached += 1;
        }
    }
    detached += detach_nested_configs_once(layout, instance, base_id, &overlay)?;
    Ok(detached)
}

/// 启动前自愈：把存档目录里还挂在基座上的文件拆成独立副本。
///
/// `sav/` 是 Emuera 唯一会**原地覆盖写**的目录：它打开目标文件直接 truncate，
/// 不会 unlink。链接还留着的时候存档一次，就等于同时改掉基座和源游戏目录的存档——
/// 这是 §1.4 唯一还没有人守的缺口（顶层文件由 `detach_top_level_files` 守）。
///
/// 拆法是"读→断链→写回"，不去基座找原件：这样基座被用户删掉也不会把存档一起丢掉。
pub fn detach_save_roots(
    layout: &LauncherLayout,
    instance: &store::StoredInstance,
) -> LauncherResult<u64> {
    if instance.base_id.is_none() {
        return Ok(0);
    }
    let rels: Vec<String> = instance
        .save_roots
        .iter()
        .filter_map(|root| root.get("relativePath").and_then(|rel| rel.as_str()))
        .map(str::to_string)
        .collect();
    detach_linked_files(layout, &instance.id, &rels)
}

/// 把 `overlay/<rel>` 里链接数 > 1 的文件换成独立副本；返回拆开几个。
pub fn detach_linked_files(
    layout: &LauncherLayout,
    instance_id: &str,
    rels: &[String],
) -> LauncherResult<u64> {
    let overlay = layout.overlay_dir(instance_id)?;
    if !overlay.is_dir() {
        return Ok(0);
    }
    let mut detached = 0u64;
    for rel in rels {
        let Ok(rel) = super::paths::normalize_relative(rel) else {
            continue;
        };
        let dir = overlay.join(&rel);
        if !dir.is_dir() {
            continue;
        }
        let walked = crate::core::walk::walk_tree_lenient(&dir);
        let count = AtomicU64::new(0);
        crate::core::parallel::bulk_pool().install(|| -> LauncherResult<()> {
            walked
                .files
                .par_iter()
                .try_for_each(|file| -> LauncherResult<()> {
                    if crate::platform::fs::link_count_of(&file.absolute, &file.metadata)
                        .unwrap_or(0)
                        <= 1
                    {
                        return Ok(());
                    }
                    let path = &file.absolute;
                    // 先把内容落进同目录的新文件，再断链、改名顶上：
                    // 中途失败时原链接还在，存档不会凭空消失。
                    // persist 走裸 Win32，长 overlay 路径下需 verbatim 前缀，否则 os error 3。
                    let dir_v = crate::platform::fs::verbatim(&dir);
                    let tmp = tempfile::NamedTempFile::new_in(&dir_v)
                        .map_err(|err| io_failure("创建拆链临时文件", &dir, &err))?;
                    std::fs::copy(path, tmp.path())
                        .map_err(|err| io_failure("复制 overlay 存档文件", path, &err))?;
                    crate::platform::fs::clear_readonly(tmp.path())
                        .map_err(|err| io_failure("清除拆链存档只读属性", path, &err))?;
                    persist_replace(tmp, path)?;
                    count.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                })
        })?;
        detached += count.load(Ordering::Relaxed);
    }
    Ok(detached)
}

fn persist_replace(tmp: tempfile::NamedTempFile, target: &Path) -> LauncherResult<()> {
    let target_v = crate::platform::fs::verbatim(target);
    match tmp.persist(&target_v) {
        Ok(_) => Ok(()),
        Err(err) => {
            // persist 原子覆盖失败（如只读目标）时原文件仍在：此时才 unlink 再替换。
            crate::platform::fs::remove_path_force(&target_v)
                .map_err(|io_err| io_failure("拆开链接文件", target, &io_err))?;
            err.file
                .persist(&target_v)
                .map_err(|e| io_failure("替换链接文件", target, &e.error))?;
            Ok(())
        }
    }
}

fn copy_and_replace_file(source: &Path, target: &Path) -> LauncherResult<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let dir_v = crate::platform::fs::verbatim(parent);
    let tmp = tempfile::NamedTempFile::new_in(&dir_v)
        .map_err(|err| io_failure("创建独立副本临时文件", parent, &err))?;
    std::fs::copy(source, tmp.path())
        .map_err(|err| io_failure("复制独立副本文件", target, &err))?;
    crate::platform::fs::clear_readonly(tmp.path())
        .map_err(|err| io_failure("清除独立副本只读属性", target, &err))?;
    persist_replace(tmp, target)
}

/// 把源游戏目录里的存档根抄进 overlay（对应 `includeSaves`）。
///
/// 抄的是**副本**，绝不链接：`sav/` 是 Emuera 唯一原地覆盖写的目录，链接过去存档一次
/// 就会同时改掉源游戏目录（§1.4）。目标已存在就跳过，重复调用幂等。
///
/// 基座里永远没有存档（`base::import` 按 `skip_roots` 跳过），所以玩家从本地目录
/// 导入一个玩过的游戏时，进度只能靠这一步带过来。
pub fn adopt_save_roots(
    layout: &LauncherLayout,
    instance_id: &str,
    source: &Path,
    roots: &[std::path::PathBuf],
) -> LauncherResult<u64> {
    let overlay = layout.overlay_dir(instance_id)?;
    if !overlay.is_dir() {
        return Ok(0);
    }
    let mut copied = 0u64;
    for root in roots {
        let Ok(rel) = root.strip_prefix(source) else {
            continue;
        };
        let Ok(rel) = paths::normalize_relative(&rel.to_string_lossy()) else {
            continue;
        };
        let from = source.join(&rel);
        let to = overlay.join(&rel);
        if from.is_dir() {
            // 源存档目录可能是空的；overlay 里也得有这一层，游戏首次写存档才有地方落。
            std::fs::create_dir_all(&to)
                .map_err(|err| io_failure("创建 overlay 存档目录", &to, &err))?;
            let tree = crate::core::walk::walk_tree_strict(&from, &|_, _| false).map_err(
                |(path, err)| {
                    internal("遍历源存档目录失败").detail(format!("{}：{err}", path.display()))
                },
            )?;
            let dirs: Vec<std::path::PathBuf> = tree.dirs.iter().map(|rel| to.join(rel)).collect();
            crate::core::parallel::bulk_pool().install(|| {
                dirs.par_iter().try_for_each(|dir| {
                    std::fs::create_dir_all(dir)
                        .map_err(|err| io_failure("创建 overlay 存档目录", dir, &err))
                })
            })?;
            let files: Vec<(std::path::PathBuf, std::path::PathBuf)> = tree
                .files
                .into_iter()
                .map(|file| {
                    let target = to.join(&file.relative);
                    (file.absolute, target)
                })
                .filter(|(_, target)| !target.exists())
                .collect();
            let count = AtomicU64::new(0);
            crate::core::parallel::bulk_pool().install(|| -> LauncherResult<()> {
                files.par_iter().try_for_each(|(source, target)| {
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|err| io_failure("创建 overlay 存档目录", parent, &err))?;
                    }
                    std::fs::copy(source, target)
                        .map_err(|err| io_failure("复制 overlay 存档文件", target, &err))?;
                    let _ = crate::platform::fs::clear_readonly(target);
                    count.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                })
            })?;
            copied += count.load(Ordering::Relaxed);
        } else if from.is_file() {
            if !to.exists() {
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|err| io_failure("创建 overlay 存档目录", parent, &err))?;
                }
                std::fs::copy(&from, &to)
                    .map_err(|err| io_failure("复制 overlay 存档文件", &to, &err))?;
                let _ = crate::platform::fs::clear_readonly(&to);
                copied += 1;
            }
        } else {
            // 源目录没有存档根（整合包精简掉了 sav）：同样补一个空目录给实例。
            std::fs::create_dir_all(&to)
                .map_err(|err| io_failure("创建 overlay 存档目录", &to, &err))?;
        }
    }
    Ok(copied)
}

/// 把 `.overlay.staging/` 原子换到 `overlay/`；旧 overlay 先挪到 `.overlay.old-*`。
pub(crate) fn commit_staging(layout: &LauncherLayout, instance_id: &str) -> LauncherResult<()> {
    let staging = layout.overlay_staging_dir(instance_id)?;
    let overlay = layout.overlay_dir(instance_id)?;
    let old = layout
        .instance_root(instance_id)?
        .join(format!(".overlay.old-{}", super::session_stamp()));
    let had_overlay = overlay.exists();
    if had_overlay {
        std::fs::rename(&overlay, &old)
            .map_err(|err| io_failure("暂存旧 overlay", &overlay, &err))?;
    }
    if let Err(err) = std::fs::rename(&staging, &overlay) {
        if had_overlay {
            let _ = std::fs::rename(&old, &overlay);
        }
        return Err(io_failure("提交 overlay", &overlay, &err));
    }
    if had_overlay {
        let _ = std::fs::remove_dir_all(&old);
    }
    if let Ok(root) = layout.instance_root(instance_id) {
        let _ = store::atomic_write(&root.join(CONFIG_DETACHED_MARKER), b"1");
    }
    Ok(())
}

pub(crate) fn discard_staging(layout: &LauncherLayout, instance_id: &str) {
    if let Ok(staging) = layout.overlay_staging_dir(instance_id) {
        let _ = std::fs::remove_dir_all(staging);
    }
}

/// 覆盖 overlay 内一个文件：先 unlink（断开基座硬链接），再原子写。
///
/// P1 先提供这条唯一写入口；内容包/Mod 安装必须复用它，不得直接 `fs::write`。
#[allow(dead_code)] // P2/P3 内容安装接入；现在由本模块测试钉住行为。
pub fn replace_file(
    layout: &LauncherLayout,
    instance_id: &str,
    relative: &str,
    bytes: &[u8],
) -> LauncherResult<()> {
    let overlay = layout.overlay_dir(instance_id)?;
    if !paths::path_has_prefix(&layout.instance_root(instance_id)?, &overlay) {
        return Err(internal("overlay 落点越界").detail(overlay.display().to_string()));
    }
    let target = paths::resolve_relative(&overlay, relative)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| io_failure("创建 overlay 目录", parent, &err))?;
    }
    if target.exists() || target.is_symlink() {
        crate::platform::fs::remove_path_force(&target)
            .map_err(|err| io_failure("断开 overlay 硬链接", &target, &err))?;
    }
    store::atomic_write(&target, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::TestDir;

    #[test]
    fn materialize_links_base_and_replace_never_writes_base() {
        // 风险：在基座硬链接上原地写，改坏原游戏目录。
        let app = TestDir::new("overlay-app");
        let base = TestDir::new("overlay-base");
        std::fs::create_dir_all(base.join("ERB")).unwrap();
        std::fs::write(base.join("ERB").join("main.ERB"), b"base").unwrap();

        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        layout.ensure_instance_dirs("id-1").unwrap();

        let report = materialize(&layout, "id-1", base.path()).unwrap();
        assert_eq!(report.linked + report.copied, 1);
        let overlay = layout.overlay_dir("id-1").unwrap();
        assert_eq!(
            std::fs::read(overlay.join("ERB").join("main.ERB")).unwrap(),
            b"base"
        );

        replace_file(&layout, "id-1", "ERB/main.ERB", b"mod").unwrap();
        assert_eq!(
            std::fs::read(overlay.join("ERB").join("main.ERB")).unwrap(),
            b"mod"
        );
        assert_eq!(
            std::fs::read(base.join("ERB").join("main.ERB")).unwrap(),
            b"base",
            "基座被覆盖写"
        );
    }

    // 风险：嵌套的运行时配置（如 game/ere.config.json）仍链在基座上，退出时写配置直接改坏基座。
    #[test]
    fn nested_config_json_is_copied_not_linked() {
        let app = TestDir::new("cfg-app");
        let base = TestDir::new("cfg-base");
        std::fs::create_dir_all(base.join("game")).unwrap();
        std::fs::write(base.join("game").join("ere.config.json"), b"{}").unwrap();
        std::fs::write(base.join("game").join("era.bundle.js"), b"js").unwrap();

        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        layout.ensure_instance_dirs("id-cfg").unwrap();
        materialize(&layout, "id-cfg", base.path()).unwrap();

        let overlay = layout.overlay_dir("id-cfg").unwrap();
        let config = overlay.join("game").join("ere.config.json");
        let bundle = overlay.join("game").join("era.bundle.js");
        assert_eq!(
            crate::platform::fs::link_count(&config).unwrap_or(0),
            1,
            "配置必须独立副本"
        );
        assert!(
            crate::platform::fs::link_count(&bundle).unwrap_or(0) > 1,
            "普通文件仍走硬链接"
        );
        std::fs::write(&config, b"changed").unwrap();
        assert_eq!(
            std::fs::read(base.join("game").join("ere.config.json")).unwrap(),
            b"{}",
            "基座配置被写穿"
        );
        let _ = std::fs::remove_dir_all(&overlay);
    }

    /// 风险：`sav/` 里的存档还是基座硬链接时，Emuera 原地存档会写穿到基座与源游戏目录。
    #[test]
    fn detach_save_roots_unlinks_before_the_game_writes() {
        let app = TestDir::new("sav-app");
        let base = TestDir::new("sav-base");
        std::fs::create_dir_all(base.join("sav")).unwrap();
        std::fs::write(base.join("sav").join("save00.sav"), b"original").unwrap();

        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        layout.ensure_instance_dirs("id-sav").unwrap();
        materialize(&layout, "id-sav", base.path()).unwrap();

        let overlay = layout.overlay_dir("id-sav").unwrap();
        let save = overlay.join("sav").join("save00.sav");
        assert!(
            crate::platform::fs::link_count(&save).unwrap_or(0) > 1,
            "前提：物化后存档是硬链接"
        );

        let rels = vec!["sav".to_string()];
        assert_eq!(detach_linked_files(&layout, "id-sav", &rels).unwrap(), 1);
        assert_eq!(
            crate::platform::fs::link_count(&save).unwrap_or(0),
            1,
            "拆开之后必须只剩自己这一条链接"
        );
        assert_eq!(std::fs::read(&save).unwrap(), b"original", "内容不能丢");

        std::fs::write(&save, b"player save").unwrap();
        assert_eq!(
            std::fs::read(base.join("sav").join("save00.sav")).unwrap(),
            b"original",
            "源游戏的存档被写坏"
        );
    }

    /// 风险：本地导入的整合包没有 `sav/`（或它为空）时 overlay 里也缺存档根目录，
    /// 游戏首次存档可能失败。
    #[test]
    fn adopt_save_roots_creates_empty_save_dir_when_source_has_none() {
        let app = TestDir::new("adopt-empty-app");
        let src = TestDir::new("adopt-empty-src");
        let base = TestDir::new("adopt-empty-base");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        layout.ensure_instance_dirs("id-empty").unwrap();
        materialize(&layout, "id-empty", base.path()).unwrap();

        let roots = vec![src.path().join("sav")];
        assert_eq!(
            adopt_save_roots(&layout, "id-empty", src.path(), &roots).unwrap(),
            0
        );
        let overlay = layout.overlay_dir("id-empty").unwrap();
        assert!(overlay.join("sav").is_dir(), "缺存档根目录");

        adopt_save_roots(&layout, "id-empty", src.path(), &roots).unwrap();
    }

    /// 风险：规则加入前物化的老实例里嵌套配置仍链在基座上，启动自愈只扫顶层，
    /// 游戏退出时写配置直接改坏基座。
    #[test]
    fn legacy_overlay_nested_config_is_detached_once() {
        let app = TestDir::new("legacy-cfg-app");
        let source = TestDir::new("legacy-cfg-src");
        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let mut instance = crate::engine::content::install_test_instance(
            &layout,
            "legacy-cfg",
            source.path(),
            "overlay",
            Vec::new(),
        )
        .unwrap();
        let base_files = layout.base_files_dir("test-game", "legacy-base").unwrap();
        std::fs::create_dir_all(base_files.join("game")).unwrap();
        let base_config = base_files.join("game").join("ere.config.json");
        std::fs::write(&base_config, b"base-config").unwrap();
        let manifest = crate::core::manifest::Manifest::build(&base_files).unwrap();
        let manifest_path = layout
            .base_manifest_file("test-game", "legacy-base")
            .unwrap();
        if let Some(parent) = manifest_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&manifest_path, manifest.encode().unwrap()).unwrap();

        instance.base_id = Some("legacy-base".to_string());
        store::save_instance(&layout, &instance).unwrap();
        let overlay = layout.overlay_dir("legacy-cfg").unwrap();
        std::fs::create_dir_all(overlay.join("game")).unwrap();
        let config = overlay.join("game").join("ere.config.json");
        std::fs::hard_link(&base_config, &config).unwrap();
        assert!(crate::platform::fs::link_count(&config).unwrap_or(0) > 1);

        assert_eq!(detach_top_level_files(&layout, &instance).unwrap(), 1);
        assert_eq!(
            crate::platform::fs::link_count(&config).unwrap_or(0),
            1,
            "老实例嵌套配置必须拆成独立副本"
        );
        assert_eq!(std::fs::read(&config).unwrap(), b"base-config");
        std::fs::write(&config, b"player-config").unwrap();
        assert_eq!(
            std::fs::read(&base_config).unwrap(),
            b"base-config",
            "基座配置被写穿"
        );
        assert_eq!(
            detach_top_level_files(&layout, &instance).unwrap(),
            0,
            "一次自愈后靠标记跳过，不再扫"
        );
    }
}
