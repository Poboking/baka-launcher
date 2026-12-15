//! 基座导入：把已批准的源根复制成不可变 `BaseInstall`。
//!
//! P1 只做一次性的目录复制；下载/续传/哈希校验属于 P3。复制只读源根，所有落点都在
//! `launcher/games/<gameId>/<baseId>/` 内。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rayon::prelude::*;
use walkdir::WalkDir;

use super::paths::{self, LauncherLayout};
use super::store::{self, BaseInstall};
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::manifest::Manifest;

/// 新基座 id：`base_<uuid>`，目录名形状与实例 id 同源。
pub fn new_base_id() -> String {
    format!("base_{}", super::new_instance_id())
}

/// 基座导入的源树排除口径：刻意跳过运行时产物，不是漏遍历。
///
/// 基座是不可变、跨实例共享的可复现文件树，只收游戏本体数据。以下条目不进基座：
/// - 任意深度名为 `logs`/`tmp`/`staging`/`backups`/`.git`/`.svn` 的目录段（运行日志、
///   临时/暂存、备份与 VCS 元数据）；
/// - 任意 `.log` 扩展名文件（Emuera 的 `emuera.log` 等运行日志，游戏启动时在可写
///   overlay 里重建，不该冻结进共享基座）。
///
/// 此外 `copy_tree` 只收普通文件：符号链接/设备文件不进基座，保证基座是可复现的
/// 普通文件树。存档根（如 `sav/`）由调用方经 `skip_roots` 排除，再由
/// `overlay::adopt_save_roots` 以**副本**形式带回 overlay，不走这里的扩展名规则。
///
/// 玩家不受影响：被排除的都是可再生产物，首次启动会在 overlay 内重建（如 `emuera.log`）。
/// 边界：若某游戏把**必需数据**放进 `.log` 文件或上述名字的目录，这条形状启发式会误排；
/// 首发 eraTW 全树唯一 `.log` 是运行日志 `emuera.log`（30055 B），无此情况。接入新游戏
/// 若命中，应在 `games/<id>/` 侧显式处理，而不是放宽全局规则。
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

fn copy_tree<F>(
    source: &Path,
    dest: &Path,
    skip_roots: &[PathBuf],
    progress: &F,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()>
where
    F: Fn(u64, u64) + Sync,
{
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut files: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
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
        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        files.push((path.to_path_buf(), target, size));
    }

    std::fs::create_dir_all(dest).map_err(|err| io_failure("创建基座根目录", dest, &err))?;
    for dir in &dirs {
        std::fs::create_dir_all(dir).map_err(|err| io_failure("创建基座目录", dir, &err))?;
    }
    let total: u64 = files.iter().map(|(_, _, size)| *size).sum();
    let done = AtomicU64::new(0);
    progress(0, total);
    crate::core::parallel::io_pool().install(|| {
        files.par_iter().try_for_each(|(from, to, size)| {
            // 每个文件前看一眼取消旗：4751 个文件的基座要几秒，玩家按下取消后
            // 界面不该还看着它一格一格往前爬。
            if cancel
                .map(|flag| flag.load(Ordering::SeqCst))
                .unwrap_or(false)
            {
                return Err(LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消"));
            }
            std::fs::copy(from, to).map_err(|err| io_failure("复制基座文件", to, &err))?;
            let copied = done.fetch_add(*size, Ordering::Relaxed) + *size;
            progress(copied, total);
            Ok(())
        })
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

/// 导入到**指定** baseId（无进度回调；测试与一次性导入使用）。
#[cfg(test)]
pub fn import_into(
    layout: &LauncherLayout,
    game_id: &str,
    base_id: &str,
    source: &Path,
    skip_roots: &[PathBuf],
    now: &str,
) -> LauncherResult<BaseInstall> {
    import_into_with_cancel(
        layout,
        game_id,
        base_id,
        source,
        skip_roots,
        now,
        |_, _| {},
        None,
        None,
    )
}

/// 建基座时写进 `base.json` 的来源标签：在线安装才知道自己装的是哪条渠道、哪颗 commit。
///
/// 外部导入一律 `None`（那就是 `import`），不做猜测 —— 猜错的渠道会让玩家在
/// 「切换版本」里看到一份谎称自己跟着开发分支的稳定包。
#[derive(Debug, Clone, Default)]
pub struct BaseStamp {
    pub url: Option<String>,
    pub channel: String,
    pub sha: Option<String>,
}

/// 带字节进度（0..total）的导入，可带取消旗；回调在复制线程池里调用，必须轻量且可重入。
#[allow(clippy::too_many_arguments)]
pub fn import_into_with_cancel<F>(
    layout: &LauncherLayout,
    game_id: &str,
    base_id: &str,
    source: &Path,
    skip_roots: &[PathBuf],
    now: &str,
    progress: F,
    cancel: Option<&AtomicBool>,
    stamp: Option<&BaseStamp>,
) -> LauncherResult<BaseInstall>
where
    F: Fn(u64, u64) + Sync,
{
    let base_dir = layout.base_dir(game_id, base_id)?;
    let staging = base_dir.join("files.staging");
    let files = layout.base_files_dir(game_id, base_id)?;

    let result = (|| -> LauncherResult<()> {
        if base_dir.exists() {
            return Err(internal("基座目录已存在").detail(base_dir.display().to_string()));
        }
        std::fs::create_dir_all(&base_dir)
            .map_err(|err| io_failure("创建基座目录", &base_dir, &err))?;
        copy_tree(source, &staging, skip_roots, &progress, cancel)?;
        std::fs::rename(&staging, &files)
            .map_err(|err| io_failure("提交基座文件", &files, &err))?;
        Ok(())
    })();

    if let Err(err) = result {
        let _ = std::fs::remove_dir_all(&base_dir);
        return Err(err);
    }

    let (manifest, verify_cache) = match Manifest::build_with_cache(&files) {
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

    // 刚哈希过 603 MB，把 size+mtime 一起落成热缓存：第一次“快速校验”就只剩枚举。
    // 缓存只是加速，写不进去不影响基座本身。
    if let (Ok(cache_file), Ok(bytes)) = (
        layout.base_verify_cache_file(game_id, base_id),
        verify_cache.encode(),
    ) {
        if let Err(err) = store::atomic_write(&cache_file, &bytes) {
            eprintln!(
                "[launcher] 写建基座校验缓存失败：path={} err={} detail={:?}",
                cache_file.display(),
                err.message,
                err.detail
            );
        }
    }

    let root = format!("games/{game_id}/{base_id}/files");
    let mut base =
        BaseInstall::imported(base_id, game_id, root, now).with_identity(manifest.identity());
    if let Some(stamp) = stamp {
        base.source = crate::core::base::BaseSource::catalog(
            stamp.url.clone(),
            &stamp.channel,
            stamp.sha.clone(),
        );
    }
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
    // 缓存不在基座目录内；基座删了就把对应的热缓存一起清掉。
    if let Ok(cache) = layout.base_verify_cache_file(game_id, base_id) {
        let _ = std::fs::remove_file(cache);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::TestDir;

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

    #[test]
    fn catalog_stamp_survives_into_base_json() {
        // 风险：在线安装的渠道/commit 没落进 base.json，「切换版本」里就分不出
        // 哪一份是抢先体验版 —— 玩家会以为自己切回了稳定版。
        let app = TestDir::new("base-stamp");
        let source = TestDir::new("base-stamp-src");
        std::fs::create_dir_all(source.join("ERB")).unwrap();
        std::fs::write(source.join("ERB").join("main.ERB"), b"print 1").unwrap();

        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let base = import_into_with_cancel(
            &layout,
            "eratw",
            "b-dev",
            source.path(),
            &[],
            "2026-01-01T00:00:00Z",
            |_, _| {},
            None,
            Some(&BaseStamp {
                url: None,
                channel: "dev".to_string(),
                sha: Some("a".repeat(40)),
            }),
        )
        .expect("导入基座");

        let saved = store::load_base(&layout, "eratw", &base.id).unwrap();
        assert_eq!(saved.source.channel.as_deref(), Some("dev"));
        assert_eq!(saved.source.sha.as_deref(), Some("a".repeat(40).as_str()));
        // 导入基座没有这道来源，切回稳定版后不会带着一条假的开发版标记。
        assert_eq!(
            crate::core::base::BaseSource::imported().channel,
            None
        );
    }

    #[test]
    fn import_leaves_a_usable_verify_cache() {
        // 风险：缓存 identity 与清单对不上，缓存永远不命中，第一次“快速校验”
        // 又要把整棵基座哈希一遍（603 MB / 45 s），玩家以为界面卡死。
        let app = TestDir::new("base-cache");
        let source = TestDir::new("base-cache-src");
        std::fs::create_dir_all(source.join("ERB")).unwrap();
        std::fs::write(source.join("ERB").join("main.ERB"), b"print 1").unwrap();
        std::fs::write(source.join("profile"), b"slot=0").unwrap();

        let layout = LauncherLayout::new(app.path());
        layout.ensure_root().unwrap();
        let base = import_source(&layout, "eratw", source.path(), &[], "2026-01-01T00:00:00Z")
            .expect("导入基座");

        let cache_file = layout.base_verify_cache_file("eratw", &base.id).unwrap();
        let cache = crate::core::manifest::VerifyCache::decode(
            &std::fs::read(&cache_file).expect("缓存不存在"),
        )
        .expect("缓存不可读");
        assert_eq!(cache.identity, base.identity, "缓存没绑在这份清单上");
        assert_eq!(cache.entries.len(), 2, "每个文件都该有一条 size+mtime");
    }
}
