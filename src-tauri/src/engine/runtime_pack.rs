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

/// 字符画（AA）字体。era 系的口上大量用 AA 排版，缺了它不是"字难看"，
/// 是一屏错位的方块 —— 而 Emuera 不会报错，只会画成别的字形。
///
/// 与引擎同源（蛇版仓的 `font/`），也落在同一份共享缓存里：全机一份 2 MB，
/// 按需下载，装完硬链接进游戏根。**不覆盖**玩家自己换过的字体（见 `place_fonts`）。
struct FontFile {
    name: &'static str,
    url: &'static str,
    sha1: &'static str,
    bytes: u64,
}

const FONT_DIR: &str = "fonts";

const FONTS: &[FontFile] = &[FontFile {
    name: "Saitamaar.ttf",
    url: "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/raw/main/font/Saitamaar.ttf",
    sha1: "80ce04fc72a476d54fc6c7d02afdbdd72f256464",
    bytes: 2_015_340,
}];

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

/// 字符画字体的共享缓存目录（与引擎同一份 `runtime/` 下）。
pub fn font_cache_dir(layout: &LauncherLayout) -> PathBuf {
    cache_dir(layout).join(FONT_DIR)
}

fn fonts_intact(dir: &Path) -> bool {
    FONTS.iter().all(|font| {
        std::fs::metadata(dir.join(font.name))
            .map(|meta| meta.len() == font.bytes)
            .unwrap_or(false)
    })
}

/// 确保缓存里有字符画字体，返回缓存目录。已完整时零网络。
fn ensure_fonts(layout: &LauncherLayout) -> LauncherResult<PathBuf> {
    let dir = font_cache_dir(layout);
    if fonts_intact(&dir) {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir)
        .map_err(|err| crate::core::error::io_failure("创建字体缓存", &dir, &err))?;
    let client = crate::engine::install::client()?;
    let cancel = AtomicBool::new(false);
    for font in FONTS {
        let dest = dir.join(font.name);
        if std::fs::metadata(&dest).map(|meta| meta.len() == font.bytes).unwrap_or(false) {
            continue;
        }
        let _ = std::fs::remove_file(&dest);
        tauri::async_runtime::block_on(crate::engine::download::download(
            &client,
            font.url,
            &dest,
            Some(font.sha1),
            &cancel,
            &|_: u64, _: u64| {},
        ))
        .map_err(|err| {
            LauncherErrorDto::new(ErrorCode::RuntimeMissing, "字符画字体下载失败")
                .detail(err.message)
        })?;
    }
    if !fonts_intact(&dir) {
        return Err(fail("字符画字体不完整").detail(dir.display().to_string()));
    }
    Ok(dir)
}

/// 把缺的字符画字体补进游戏根，返回补了哪几个。
///
/// 只补缺失的：玩家自己换过一个同名但内容不同的字体（自定义 AA 字形很常见），
/// 那是他的选择，不能因为"文件长度不对"就覆盖掉。
pub fn inject_fonts_silent(
    layout: &LauncherLayout,
    root: &Path,
) -> LauncherResult<Vec<&'static str>> {
    let missing = fonts_absent_in(root);
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    let cache = ensure_fonts(layout)?;
    place_fonts(&cache, root, &missing)
}

/// 游戏根 `font/` 下**文件不存在**的那几份。存在即视为玩家已满足（不论内容）。
fn fonts_absent_in(root: &Path) -> Vec<&'static str> {
    FONTS
        .iter()
        .filter(|font| !root.join("font").join(font.name).exists())
        .map(|font| font.name)
        .collect()
}

fn place_fonts(
    cache: &Path,
    root: &Path,
    names: &[&'static str],
) -> LauncherResult<Vec<&'static str>> {
    let dir = root.join("font");
    std::fs::create_dir_all(&dir)
        .map_err(|err| crate::core::error::io_failure("创建字体目录", &dir, &err))?;
    for name in names {
        let source = cache.join(name);
        let dest = dir.join(name);
        if std::fs::hard_link(&source, &dest).is_err() {
            std::fs::copy(&source, &dest)
                .map_err(|err| crate::core::error::io_failure("写入字符画字体", &dest, &err))?;
        }
    }
    Ok(names.to_vec())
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

    // 风险：字符画字体"补齐"时把玩家自己换过的同名文件覆盖掉 —— 那可能是他为了
    // 某个 mod 特意改的字形，一次启动就被静默还原成官方那份。
    #[test]
    fn inject_fonts_keeps_an_existing_file() {
        let base = temp_dir("fonts");
        let root = base.join("game");
        std::fs::create_dir_all(root.join("font")).unwrap();
        let mine = root.join("font").join("Saitamaar.ttf");
        std::fs::write(&mine, b"player-custom-aa").unwrap();

        // 缓存里没有字体时也一文件都不该动：已存在即跳过，连下载都不触发。
        let cache = base.join("cache");
        let missing = fonts_absent_in(&root);
        assert!(missing.is_empty(), "已存在就不补");
        let filled = place_fonts(&cache, &root, &missing).unwrap();
        assert!(filled.is_empty());
        assert_eq!(std::fs::read(&mine).unwrap(), b"player-custom-aa");
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：只判「文件在不在」会漏掉 0 字节的残尸，游戏照样画不出 AA；
    // 而按长度判又会覆盖玩家自定义字形 —— 两种判据的边界写在这里。
    #[test]
    fn only_absent_fonts_are_copied_in() {
        let base = temp_dir("fonts-absent");
        let root = base.join("game");
        let cache = base.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        for font in FONTS {
            std::fs::write(cache.join(font.name), b"official-aa").unwrap();
        }
        let missing = fonts_absent_in(&root);
        assert_eq!(missing.len(), FONTS.len(), "一个都没有时要全部补");
        let filled = place_fonts(&cache, &root, &missing).unwrap();
        assert_eq!(filled, missing);
        for font in FONTS {
            assert_eq!(
                std::fs::read(root.join("font").join(font.name)).unwrap(),
                b"official-aa"
            );
        }
        assert!(fonts_absent_in(&root).is_empty(), "补完就不该再报缺");
        let _ = std::fs::remove_dir_all(&base);
    }
}
