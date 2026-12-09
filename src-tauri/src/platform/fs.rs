//! 文件系统读数：只在这里碰 Win32，engine 不直接调 API。
//!
//! 存在的理由只有一个：判断某个文件是不是还挂在别的名字上（硬链接）。
//! 「链接数 > 1」= 它还和基座共用同一份数据，原地写会改到别人。

use std::path::Path;

#[cfg(windows)]
pub fn link_count(path: &Path) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    unsafe {
        let handle = CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        let ok = GetFileInformationByHandle(handle, &mut info);
        CloseHandle(handle);
        (ok != 0).then_some(info.nNumberOfLinks)
    }
}

#[cfg(not(windows))]
pub fn link_count(path: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .map(|meta| meta.nlink() as u32)
}

/// 数据根默认落点：**系统盘之外**剩余空间最大的固定盘下的 `BakaLauncher`。
///
/// 启动器会把整份游戏与基座写进数据根，AppData（尤其 Roaming）不是它的地方：
/// Roaming 会被漫游配置同步，几 GB 的实例足以拖垮登录；系统盘也不该被一个
/// 启动器按实例数吃掉。没有第二块固定盘时才退回 `%LOCALAPPDATA%`——语义至少是
/// "本机数据"，不再跟着域账号漫游。
pub fn suggested_data_root() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        best_non_system_drive()
            .map(|root| root.join("BakaLauncher"))
            .unwrap_or_else(local_app_data_root)
    }
    #[cfg(not(windows))]
    {
        local_app_data_root()
    }
}

#[cfg(windows)]
fn best_non_system_drive() -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
    };

    // DRIVE_FIXED 在 windows-sys 里挂在 WindowsProgramming 命名空间；为一个常量不值得
    // 再开一个 feature，直接写字面量（Win32 文档：DRIVE_FIXED = 3）。
    const DRIVE_FIXED: u32 = 3;

    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return None;
    }
    let system = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".to_string())
        .to_ascii_uppercase();

    let mut best: Option<(u64, std::path::PathBuf)> = None;
    for index in 0..26u32 {
        if mask & (1 << index) == 0 {
            continue;
        }
        let letter = (b'A' + index as u8) as char;
        let root = format!("{letter}:\\");
        if root.trim_end_matches('\\').eq_ignore_ascii_case(&system) {
            continue;
        }
        let wide: Vec<u16> = std::ffi::OsStr::new(&root)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // 只认固定盘：U 盘/光驱/网络盘随时会消失，数据根不能建在上面。
        if unsafe { GetDriveTypeW(wide.as_ptr()) } != DRIVE_FIXED {
            continue;
        }
        let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut available,
                &mut total,
                &mut free,
            )
        };
        if ok == 0 {
            continue;
        }
        if best
            .as_ref()
            .map_or(true, |(bytes, _)| available > *bytes)
        {
            best = Some((available, std::path::PathBuf::from(root)));
        }
    }
    best.map(|(_, root)| root)
}

fn local_app_data_root() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    base.join("BakaLauncher")
}
