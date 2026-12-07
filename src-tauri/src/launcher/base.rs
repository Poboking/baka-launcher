//! 基座导入：把已批准的源根复制成不可变 `BaseInstall`。
//!
//! P1 只做一次性的目录复制；下载/续传/哈希校验属于 P3。复制只读源根，所有落点都在
//! `launcher/games/<gameId>/<baseId>/` 内。

use std::path::{Path, PathBuf};

use rayon::prelude::*;
use walkdir::WalkDir;

use super::error::{internal, io_failure, LauncherResult};
use super::paths::{self, LauncherLayout};
use super::store::{self, BaseInstall};
use crate::core::manifest::Manifest;

/// 新基座 id：`base_<uuid>`，目录名形状与实例 id 同源。
pub fn new_base_id() -> String {
    format!("base_{}", super::commands::new_instance_id())
}

fn skipped_relative(rel: &Path) -> bool {
    for component in rel.components() {
        let name = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "logs" | "tmp" | "staging" | "backups" | ".git" | ".svn"
        ) {
            return true;
        }
    }
    rel.extension()
        .map(|ext| ext.to_string_lossy().eq_ignore_ascii_case("log"))
        .unwrap_or(false)
}

fn should_skip(path: &Path, source: &Path, skip_roots: &[PathBuf]) -> bool {
    if skip_roots
        .iter()
        .any(|root| paths::path_has_prefix(root, path))
    {
        return true;
    }
    path.strip_prefix(source)
        .map(skipped_relative)
        .unwrap_or(true)
}

fn copy_tree(source: &Path, dest: &Path, skip_roots: &[PathBuf]) -> LauncherResult<()> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut files: Vec<(PathBuf, PathBuf)> = Vec::new();
    for entry in WalkDir::new(source).follow_links(false) {
        let entry = entry.map_err(|err| {
            internal("遍历源目录失败").detail(format!("{}：{err}", source.display()))
        })?;
        let path = entry.path();
        if path == source {
            continue;
        }
        if should_skip(path, source, skip_roots) {
            continue;
        }
        let rel = path
            .strip_prefix(source)
            .map_err(|_| internal("源路径无法相对化").detail(path.display().to_string()))?;
        let target = dest.join(rel);
        if entry.file_type().is_dir() {
            dirs.push(target);
            continue;
        }
        if !entry.file_type().is_file() {
            // 符号链接 / 设备文件不进入基座：基座必须是可复现的普通文件树。
            continue;
        }
        files.push((path.to_path_buf(), target));
    }

    for dir in &dirs {
        std::fs::create_dir_all(dir).map_err(|err| io_failure("创建基座目录", dir, &err))?;
    }
    files.par_iter().try_for_each(|(from, to)| {
        std::fs::copy(from, to).map_err(|err| io_failure("复制基座文件", to, &err))?;
        Ok(())
    })
}

/// 从源根导入一份基座。调用方负责保证 `source` 已获批准。
#[cfg(test)]
pub fn import_source(
    layout: &LauncherLayout,
    game_id: &str,
    source: &Path,
    skip_roots: &[PathBuf],
    now: &str,
) -> LauncherResult<BaseInstall> {
    let base_id = new_base_id();
    import_into(layout, game_id, &base_id, source, skip_roots, now)
}

/// 导入到**指定** baseId：后台任务先登记实例，再按已知 id 建基座。
pub fn import_into(
    layout: &LauncherLayout,
    game_id: &str,
    base_id: &str,
    source: &Path,
    skip_roots: &[PathBuf],
    now: &str,
) -> LauncherResult<BaseInstall> {
    let base_dir = layout.base_dir(game_id, base_id)?;
    let staging = base_dir.join("files.staging");
    let files = layout.base_files_dir(game_id, base_id)?;

    let result = (|| -> LauncherResult<()> {
        if base_dir.exists() {
            return Err(internal("基座目录已存在").detail(base_dir.display().to_string()));
        }
        std::fs::create_dir_all(&base_dir)
            .map_err(|err| io_failure("创建基座目录", &base_dir, &err))?;
        copy_tree(source, &staging, skip_roots)?;
        std::fs::rename(&staging, &files)
            .map_err(|err| io_failure("提交基座文件", &files, &err))?;
        Ok(())
    })();

    if let Err(err) = result {
        let _ = std::fs::remove_dir_all(&base_dir);
        return Err(err);
    }

    let manifest = match Manifest::build(&files) {
        Ok(manifest) => manifest,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&base_dir);
            return Err(internal("生成基座清单失败").detail(err.to_string()));
        }
    };
    let encoded = match manifest.encode() {
        Ok(bytes) => bytes,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&base_dir);
            return Err(internal("编码基座清单失败").detail(err.to_string()));
        }
    };
    let manifest_file = layout.base_manifest_file(game_id, base_id)?;
    if let Err(err) = store::atomic_write(&manifest_file, &encoded) {
        let _ = std::fs::remove_dir_all(&base_dir);
        return Err(err);
    }

    let root = format!("games/{game_id}/{base_id}/files");
    let base =
        BaseInstall::imported(base_id, game_id, root, now).with_identity(manifest.identity());
    if let Err(err) = store::save_base(layout, &base) {
        let _ = std::fs::remove_dir_all(&base_dir);
        return Err(err);
    }
    Ok(base)
}

/// 按 id 删除基座目录，落点复核在 `games/` 内。失败静默：清理不能盖住原始错误。
pub fn remove_dir(layout: &LauncherLayout, game_id: &str, base_id: &str) {
    if let Ok(dir) = layout.base_dir(game_id, base_id) {
        if paths::path_has_prefix(&layout.games_dir(), &dir) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::tests::TestDir;

    #[test]
    fn import_copies_tree_and_skips_saves_and_logs() {
        // 风险：把用户存档/日志抄进基座，或复制时写回源根。
        let app = TestDir::new("base-import");
        let source = TestDir::new("base-source");
        std::fs::create_dir_all(source.join("ERB")).unwrap();
        std::fs::create_dir_all(source.join("sav")).unwrap();
        std::fs::write(source.join("ERB").join("main.ERB"), b"print 1").unwrap();
        std::fs::write(source.join("sav").join("save.dat"), b"save").unwrap();
        std::fs::write(source.join("debug.log"), b"log").unwrap();

        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let skip = vec![source.join("sav")];
        let base = import_source(
            &layout,
            "eratw",
            source.path(),
            &skip,
            "2026-01-01T00:00:00Z",
        )
        .expect("导入基座");

        let files = layout.base_files_dir("eratw", &base.id).unwrap();
        assert!(files.join("ERB").join("main.ERB").is_file());
        assert!(!files.join("sav").exists());
        assert!(!files.join("debug.log").exists());
        assert!(layout
            .base_manifest_file("eratw", &base.id)
            .unwrap()
            .is_file());
        assert!(base.identity.starts_with("blake3:"));
        assert_eq!(
            std::fs::read(source.join("ERB").join("main.ERB")).unwrap(),
            b"print 1"
        );
        assert_eq!(store::load_base(&layout, "eratw", &base.id).unwrap(), base);
    }
}
