//! **内置引擎兜底**：全机共享一份通用 Emuera（`runtime/emuera-skia-v18/`），
//! 安装时发现包里没有 `emuera*.exe` 就把它硬链接进游戏根。
//!
//! 为什么要有它：一批 era 包带的是作者自编的 .NET 启动器（`eraidle` 里那对
//! `新版启动器（打不开再试旧版）.exe`），本机装着 .NET 8/9/10 也照样弹
//! 「You must install or update .NET」——它们要的是更老的、已 EOL 的运行时。
//! 让玩家自己去凑版本矩阵是死路；实测换回通用 Emuera，`eraidle` / `erar2r`
//! （eraRL@&ex 0.10）/ `era-dac`（eraAS 0.066）都能正常进标题页。
//!
//! 三条不变量：作者自带的壳**原样留着**（只决定启动目标，不删文件）；
//! 缓存只读（注入是硬链接 + 目标先 unlink，永不写穿到缓存）；
//! 版本信息编码在目录名里，换引擎就是换目录，老实例不会半新半旧。

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::LauncherLayout;

/// 注入到游戏根后的文件名。保持 `Emuera.exe` 这一常规名，脚本里的相对路径不受影响。
pub const ENGINE_EXE: &str = "Emuera.exe";

const ENGINE_DIR: &str = "emuera-skia-v18";

struct EngineFile {
    name: &'static str,
    url: &'static str,
    sha1: &'static str,
    bytes: u64,
}

/// 24 MB 两份文件，来自 era 中文宇宙公开仓库的单文件 raw（HEAD 常被 CF 挡，下载走 GET）。
const FILES: &[EngineFile] = &[
    EngineFile {
        name: "Emuera.exe",
        url: "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/raw/main/Emuera_skiaV18.0_x64.exe",
        sha1: "45d090cb690e9ccd94f54106d885efa6471168ae",
        bytes: 23_789_404,
    },
    EngineFile {
        name: "SoundTouch_x64.dll",
        url: "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/raw/main/SoundTouch_x64.dll",
        sha1: "1939ab8896b70aeb388b5744d4c14979d827e091",
        bytes: 250_880,
    },
];

fn fail(message: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::RuntimeMissing, message)
}

pub fn cache_dir(layout: &LauncherLayout) -> PathBuf {
    layout.runtime_dir().join(ENGINE_DIR)
}

fn intact(dir: &Path) -> bool {
    FILES.iter().all(|file| {
        std::fs::metadata(dir.join(file.name))
            .map(|meta| meta.len() == file.bytes)
            .unwrap_or(false)
    })
}

/// 确保缓存里有完整的一份引擎，返回缓存目录。已完整时零网络。
///
/// `progress` 收到的是**整份运行时**的字节进度（已缓存的文件也算进去），
/// 所以界面上的条只前进不回退，两段下载之间不会跳。
pub fn ensure(
    layout: &LauncherLayout,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<PathBuf> {
    let dir = cache_dir(layout);
    if intact(&dir) {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir)
        .map_err(|err| crate::core::error::io_failure("创建运行时目录", &dir, &err))?;
    let client = crate::engine::install::client()?;
    let total: u64 = FILES.iter().map(|file| file.bytes).sum();
    let mut offset = 0u64;
    for file in FILES {
        let dest = dir.join(file.name);
        // 半截文件（上次取消/断电）先清掉：`download` 遇到已存在的目标会直接拒绝。
        if let Ok(meta) = std::fs::metadata(&dest) {
            if meta.len() != file.bytes {
                let _ = std::fs::remove_file(&dest);
            }
        }
        if std::fs::metadata(&dest).is_ok() {
            offset += file.bytes;
            continue;
        }
        let base = offset;
        let this = |done: u64, got_total: u64| {
            // 单个文件的自报总量不可信（重定向/续传），一律按它自己的固定长度折算。
            let scaled = if got_total == 0 {
                0
            } else {
                done.saturating_mul(file.bytes) / got_total
            };
            progress(base + scaled.min(file.bytes), total);
        };
        tauri::async_runtime::block_on(crate::engine::download::download(
            &client,
            file.url,
            &dest,
            Some(file.sha1),
            cancel,
            &this,
        ))
        .map_err(|err| {
            LauncherErrorDto::new(
                ErrorCode::RuntimeMissing,
                "准备游戏程序失败，检查网络后重试",
            )
            .detail(err.message)
        })?;
        offset += file.bytes;
    }
    if !intact(&dir) {
        return Err(fail("内置运行时文件不完整").detail(dir.display().to_string()));
    }
    Ok(dir)
}

/// 把引擎落进游戏根，返回 `executable.relativePath` 该写的名字。
///
/// 目标已存在时**先 unlink**：硬链接就地覆盖会写穿到共享缓存，把全机引擎改坏。
pub fn inject(
    layout: &LauncherLayout,
    root: &Path,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<String> {
    let cache = ensure(layout, cancel, progress)?;
    place(&cache, root)?;
    Ok(ENGINE_EXE.to_string())
}

/// 不需要进度的地方（修复、后台自愈）：仍走同一条下载路径，只是不回报字节。
pub fn inject_silent(layout: &LauncherLayout, root: &Path) -> LauncherResult<String> {
    let cancel = AtomicBool::new(false);
    inject(layout, root, &cancel, &|_: u64, _: u64| {})
}

fn place(cache: &Path, root: &Path) -> LauncherResult<()> {
    for file in FILES {
        let source = cache.join(file.name);
        let dest = root.join(file.name);
        if dest.exists() {
            std::fs::remove_file(&dest)
                .map_err(|err| crate::core::error::io_failure("清理旧的引擎文件", &dest, &err))?;
        }
        // 硬链接省一份 24 MB；跨卷（游戏装在 D 盘、缓存留在 C 盘）退回复制。
        if std::fs::hard_link(&source, &dest).is_err() {
            std::fs::copy(&source, &dest)
                .map_err(|err| crate::core::error::io_failure("写入引擎文件", &dest, &err))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "baka-runtime-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // 风险：注入前没有 unlink 旧的 `Emuera.exe`，硬链接（或覆盖写）会直接改穿到
    // 共享缓存那一份 —— 一次安装把全机所有抽了这一行的实例一起改坏。
    #[test]
    fn inject_unlinks_target_before_linking() {
        let base = temp_dir("inject");
        let cache = base.join("cache");
        let root = base.join("game");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        for file in FILES {
            std::fs::write(cache.join(file.name), b"new").unwrap();
        }
        std::fs::write(root.join(ENGINE_EXE), b"old-launcher").unwrap();

        place(&cache, &root).unwrap();

        let placed = std::fs::read(root.join(ENGINE_EXE)).unwrap();
        assert_eq!(placed, b"new");
        let cached = std::fs::read(cache.join(ENGINE_EXE)).unwrap();
        assert_eq!(cached, b"new", "缓存不能被写成旧壳的内容");
        assert!(root.join("SoundTouch_x64.dll").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }
}
