//! .NET 桌面运行时存在性（只读、不联网）。
//!
//! 为什么需要它：era 系自带的 `Emuera_skiaV18.0_x64.exe` 是**框架依赖**型 .NET 程序
//! （二进制里只有 `hostfxr`，没有 coreclr），机器上没装 Windows Desktop Runtime 时
//! 它不会报错给我们 —— apphost 自己弹一个框就退出，启动器看到的是"窗口没了"。
//! 玩家那边就是「点了没反应」。所以起进程之前先问一句：这台机器到底有没有。
//!
//! 判据只看目录：`dotnet/shared/Microsoft.WindowsDesktop.App/<版本>` 至少有一个
//! 版本目录。不看注册表、不跑 `dotnet --list-runtimes`（那是 200ms 级的进程启动）。

use std::path::{Path, PathBuf};

/// 本机能不能跑「框架依赖」的 .NET 桌面程序。
///
/// 非 Windows 一律 `true`：这个判据是 Windows 的事实，别的平台上不该用它去拦启动。
pub fn desktop_present() -> bool {
    #[cfg(windows)]
    {
        windows_desktop_present()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

#[cfg(windows)]
fn windows_desktop_present() -> bool {
    let mut roots: Vec<PathBuf> = Vec::new();
    // 64 位与 32 位安装位置各自独立：era 游戏两个架构的 exe 都有。
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(dir) = std::env::var_os(var) {
            roots.push(PathBuf::from(dir).join("dotnet").join("shared"));
        }
    }
    if let Some(home) = std::env::var_os("LOCALAPPDATA") {
        // 玩家级安装（`dotnet-install.ps1`、部分游戏整合包自带）。
        roots.push(PathBuf::from(home).join("Microsoft").join("dotnet").join("shared"));
    }
    roots
        .iter()
        .any(|shared| any_version(&shared.join("Microsoft.WindowsDesktop.App")))
}

/// 目录里有任意一个版本子目录 = 装过。空目录或只有文件不算。
#[cfg_attr(not(windows), allow(dead_code))]
fn any_version(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：把「有 Microsoft.WindowsDesktop.App 这个目录」当成装了运行时 ——
    // 空目录（安装失败残留）会让预检放行，玩家仍然点不亮。
    #[test]
    fn empty_runtime_folder_is_not_a_runtime() {
        let dir = std::env::temp_dir().join(format!("baka-dotnet-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        assert!(!any_version(&dir), "空目录不算装过");
        std::fs::create_dir_all(dir.join("8.0.27")).expect("建版本目录");
        assert!(any_version(&dir), "有版本目录才算装过");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
