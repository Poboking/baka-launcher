//! .NET 运行时存在性（只读、不联网）。
//!
//! 为什么需要它：era 系引擎有两个互不相干的运行时世代，判错哪一边都是「点了没反应」：
//!
//! - **.NET Framework 4.x**（本家 Emuera 1824 系、`Emuera1824+v24`）：WinForms 程序集，
//!   由系统组件提供，装 Win10/11 就有；判据是注册表 `NDP\v4\Full\Release`。
//! - **.NET 6+**（框架依赖的单文件 apphost，如某些 skia 魔改分支）：二进制里只有
//!   `hostfxr`，缺运行时 apphost 自己弹框就退出，启动器只看到"窗口没了"。
//!
//! 判据都只看本机状态：Framework 读一个注册表值，Core 看 `dotnet/shared/` 的两个框架目录。
//! 宁可漏判，也不要在玩家的机器上把能跑的游戏拦下来。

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

/// 本机有没有 .NET Framework 4.x（本家 Emuera 的运行时）。
///
/// 只读 `NDP\v4\Full\Release`：`Release >= 393295` 即 4.6+，Win10 1507 之后的系统都满足；
/// 不跑 `dotnet --list-runtimes`（那是 200ms 级的进程启动，且与 Framework 无关）。
pub fn framework_present() -> bool {
    #[cfg(windows)]
    {
        framework_release().map(|release| release >= 393_295).unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        true
    }
}

#[cfg(windows)]
fn framework_release() -> Option<u32> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_DWORD,
    };

    const SUBKEY: &str = "SOFTWARE\\Microsoft\\NET Framework Setup\\NDP\\v4\\Full";
    let subkey: Vec<u16> = SUBKEY.encode_utf16().chain(std::iter::once(0)).collect();
    let value: Vec<u16> = "Release".encode_utf16().chain(std::iter::once(0)).collect();

    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: 两个字符串都以 NUL 结尾且在整个调用期间存活；`key` 只在成功时被写入。
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            0,
            KEY_READ,
            &mut key,
        )
    };
    if opened != ERROR_SUCCESS {
        return None;
    }
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `data`/`size` 指向本函数的栈上变量，类型与 `RRF_RT_REG_DWORD` 一致。
    let read = unsafe {
        RegGetValueW(
            key,
            std::ptr::null(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    // SAFETY: `key` 由上面成功的 `RegOpenKeyExW` 打开，只关一次。
    unsafe { RegCloseKey(key) };
    if read == ERROR_SUCCESS && size == 4 { Some(data) } else { None }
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
