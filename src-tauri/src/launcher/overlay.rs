//! overlay 物化：从只读基座生成实例运行根。
//!
//! 文件优先 `hard_link`（同卷零拷贝）；失败回退 `copy`（跨卷）。任何覆盖写必须先
//! `remove_file` 断开硬链接，再写新文件——这是"原游戏目录零写入"的底线。

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rayon::prelude::*;
use walkdir::WalkDir;

use super::error::{internal, io_failure, LauncherResult};
use super::paths::{self, LauncherLayout};
use super::store;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaterializeReport {
    pub linked: u64,
    pub copied: u64,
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
    let result = (|| -> LauncherResult<()> {
        let mut files: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
        for entry in WalkDir::new(base_files).follow_links(false) {
            let entry = entry.map_err(|err| {
                internal("遍历基座失败").detail(format!("{}：{err}", base_files.display()))
            })?;
            if entry.path() == base_files {
                continue;
            }
            let rel = entry.path().strip_prefix(base_files).map_err(|_| {
                internal("基座路径无法相对化").detail(entry.path().display().to_string())
            })?;
            let target = staging.join(rel);
            if entry.file_type().is_dir() {
                std::fs::create_dir_all(&target)
                    .map_err(|err| io_failure("创建 overlay 目录", &target, &err))?;
                continue;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            files.push((entry.path().to_path_buf(), target));
        }

        // WalkDir 先产出目录再产出其子项；目录已建，这里只做并行链接。
        let total = files.len() as u64;
        let done = AtomicU64::new(0);
        if let Some(progress) = progress {
            progress(0, total);
        }
        crate::core::parallel::bulk_pool().install(|| {
            files.par_iter().try_for_each(|(source, target)| {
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
    Ok(report)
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
    if target.exists() {
        std::fs::remove_file(&target)
            .map_err(|err| io_failure("断开 overlay 硬链接", &target, &err))?;
    }
    store::atomic_write(&target, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::tests::TestDir;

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
}
