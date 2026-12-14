//! .NET 运行时存在性（只读、不联网）。
//!
//! 为什么需要它：era 系自带的 `Emuera_skiaV18.0_x64.exe` 是**框架依赖**型 .NET 程序
//! （二进制里只有 `hostfxr`，没有 coreclr），机器上连 .NET 都没装时它不会报错给我们 ——
//! apphost 自己弹一个框就退出，启动器看到的是"窗口没了"。玩家那边就是「点了没反应」。
//!
//! 判据只看 `dotnet/shared/` 下的两个框架目录：`Microsoft.WindowsDesktop.App`
//! （带 WinForms/WPF 的桌面运行时）或 `Microsoft.NETCore.App`（基础运行时）。
//! 两个都没有 = 一定跑不起来；有一个 = 放行，让程序自己报它缺什么 —— 宁可漏判，
//! 也不要在玩家的机器上把能跑的游戏拦下来。不读注册表、不跑 `dotnet --list-runtimes`
//! （那是 200ms 级的进程启动）。

use std::path::{Path, PathBuf};

/// 本机能不能跑「框架依赖」的 .NET 程序。
///
/// 非 Windows 一律 `true`：这个判据是 Windows 的事实，别的平台上不该用它去拦启动。
pub fn present() -> bool {
    #[cfg(windows)]
    {
        windows_runtime_present()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

#[cfg(windows)]
fn windows_runtime_present() -> bool {
    shared_roots().iter().any(|root| shared_runtime_present(root))
}

/// `dotnet/shared` 的候选落点：64 位、32 位、玩家级安装（`dotnet-install.ps1`
/// 与部分整合包都装在这一档）。
#[cfg(windows)]
fn shared_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(dir) = std::env::var_os(var) {
            roots.push(PathBuf::from(dir).join("dotnet").join("shared"));
        }
    }
    if let Some(home) = std::env::var_os("LOCALAPPDATA") {
        roots.push(
            PathBuf::from(home)
                .join("Microsoft")
                .join("dotnet")
                .join("shared"),
        );
    }
    roots
}

/// 一个 `shared` 目录里有没有可用的框架版本。
fn shared_runtime_present(shared: &Path) -> bool {
    ["Microsoft.WindowsDesktop.App", "Microsoft.NETCore.App"]
        .iter()
        .any(|framework| any_version(&shared.join(framework)))
}

/// 目录里有任意一个版本子目录 = 装过。空目录或只有文件不算。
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
        let root = std::env::temp_dir().join(format!("baka-dotnet-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let desktop = root.join("Microsoft.WindowsDesktop.App");
        std::fs::create_dir_all(&desktop).expect("建临时目录");
        assert!(!shared_runtime_present(&root), "空目录不算装过");
        std::fs::create_dir_all(desktop.join("8.0.27")).expect("建版本目录");
        assert!(shared_runtime_present(&root), "有版本目录才算装过");
        let _ = std::fs::remove_dir_all(&root);
    }
}
