//! 文件系统读数：只在这里碰 Win32，engine 不直接调 API。
//!
//! 存在的理由只有一个：判断某个文件是不是还挂在别的名字上（硬链接）。
//! 「链接数 > 1」= 它还和基座共用同一份数据，原地写会改到别人。

use std::path::Path;

/// Windows 长路径安全前缀（`\\?\`）：给走裸 Win32 API 的调用补 verbatim 前缀。
///
/// 为什么需要：`std::fs` 在 Windows 上内部自行处理长路径，但 [`link_count`] 直接调
/// `CreateFileW`，吃不到这层；数据根/overlay 总路径超过 MAX_PATH 时裸调用失败，
/// 调用方会把 `None` 误当成「不是硬链接」，静默跳过拆链自愈与占用统计。
///
/// 规则：已带 `\\?\` 前缀原样返回；`\\.\` 设备路径原样返回；UNC `\\server\share`
/// 转 `\\?\UNC\server\share`；绝对 DOS 路径 `C:\...` 加 `\\?\`；相对路径原样返回
/// （裸 API 的相对路径本就相对 cwd，加前缀反而非法）。调用方须传入已规范化、
/// 不含 `.`/`..` 段的绝对路径——`\\?\` 不做段归一化。
///
/// 前缀会关闭 Win32 对 `/` 的斜杠归一化，所以先把 `/` 统一成 `\`；否则 zip 条目
/// 风格的混合分隔符（`dir/file`）加前缀后会被裸 API 判为 os error 123。
#[cfg(windows)]
pub fn verbatim(path: &Path) -> std::path::PathBuf {
    let text = path.as_os_str().to_string_lossy();
    let normalized = text.replace('/', r"\");
    if normalized.starts_with(r"\\?\") || normalized.starts_with(r"\\.\") {
        return std::path::PathBuf::from(normalized);
    }
    if let Some(rest) = normalized.strip_prefix(r"\\") {
        return std::path::PathBuf::from(format!(r"\\?\UNC\{rest}"));
    }
    if path.is_absolute() {
        return std::path::PathBuf::from(format!(r"\\?\{normalized}"));
    }
    path.to_path_buf()
}

#[cfg(not(windows))]
pub fn verbatim(path: &Path) -> std::path::PathBuf {
    path.to_path_buf()
}

#[cfg(windows)]
pub fn link_count(path: &Path) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    let mut wide: Vec<u16> = verbatim(path).as_os_str().encode_wide().collect();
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
    std::fs::metadata(path).ok().map(|meta| meta.nlink() as u32)
}

/// 读硬链接数：Unix 直接取 `Metadata::nlink()`；Windows 的 `MetadataExt::number_of_links`
/// 仍不稳定，只能走 `CreateFileW + GetFileInformationByHandle`（传入路径与已取元数据，
/// 让调用方明确知道 Windows 上每个文件仍有一次句柄开销、需要放进并行池）。
#[cfg(windows)]
pub fn link_count_of(path: &Path, _meta: &std::fs::Metadata) -> Option<u32> {
    link_count(path)
}

#[cfg(not(windows))]
pub fn link_count_of(_path: &Path, meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.nlink() as u32)
}

/// 一次目录句柄枚举目录下所有普通文件的 `(文件名, FileId, 字节数)`。
///
/// 为什么需要：硬链接判断在 Windows 上本来要逐文件 `CreateFileW`（Defender 环境下
/// 每个文件数毫秒，18k 文件的 overlay 盘点要数秒）；`FileIdBothDirectoryInfo` 把
/// 整个目录的 FileId 一次带回来——硬链接共享同一 FileId，与基座目录的 FileId 集合
/// 比对即可，无需逐文件开句柄。跳过目录与 reparse point（符号链接/junction）。
#[cfg(windows)]
pub fn dir_file_entries(dir: &Path) -> std::io::Result<Vec<(std::ffi::OsString, u64, u64)>> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileIdBothDirectoryInfo, GetFileInformationByHandleEx,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const ERROR_NO_MORE_FILES: u32 = 18;

    let mut wide: Vec<u16> = verbatim(dir).as_os_str().encode_wide().collect();
    wide.push(0);
    unsafe {
        let handle = CreateFileW(
            wide.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        // 64 KiB 缓冲，按 u64 分配保证 FILE_ID_BOTH_DIR_INFO 的 8 字节对齐。
        let mut buffer: Vec<u64> = vec![0; 8192];
        let mut out = Vec::new();
        loop {
            let ok = GetFileInformationByHandleEx(
                handle,
                FileIdBothDirectoryInfo,
                buffer.as_mut_ptr() as *mut core::ffi::c_void,
                (buffer.len() * std::mem::size_of::<u64>()) as u32,
            );
            if ok == 0 {
                let code = GetLastError();
                if code == ERROR_NO_MORE_FILES {
                    break;
                }
                CloseHandle(handle);
                return Err(std::io::Error::from_raw_os_error(code as i32));
            }
            let base = buffer.as_ptr() as *const u8;
            let mut offset = 0usize;
            loop {
                let info = &*(base.add(offset) as *const FILE_ID_BOTH_DIR_INFO);
                let next = info.NextEntryOffset as usize;
                let attrs = info.FileAttributes;
                let name_units = info.FileNameLength as usize / 2;
                let name_ptr = std::ptr::addr_of!(info.FileName) as *const u16;
                let name = std::slice::from_raw_parts(name_ptr, name_units);
                let is_dot = (name_units == 1 && name[0] == b'.' as u16)
                    || (name_units == 2 && name[0] == b'.' as u16 && name[1] == b'.' as u16);
                if attrs & FILE_ATTRIBUTE_DIRECTORY == 0
                    && attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0
                    && !is_dot
                {
                    out.push((
                        std::ffi::OsString::from_wide(name),
                        info.FileId as u64,
                        u64::try_from(info.EndOfFile).unwrap_or(0),
                    ));
                }
                if next == 0 {
                    break;
                }
                offset += next;
            }
        }
        CloseHandle(handle);
        Ok(out)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs;

    // 风险：link_count 走裸 CreateFileW，吃不到 std 内部 verbatim 处理；
    // 数据根/overlay 总路径超过 MAX_PATH 时裸 API 失败返回 None，调用方
    // unwrap_or(0/1) 会把硬链接误判成「非硬链接」，静默跳过拆链自愈与占用统计。
    #[test]
    fn link_count_reports_long_path_hardlink() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base =
            std::env::temp_dir().join(format!("baka-w69-longpath-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        let mut dir = base.clone();
        let seg = "seg0123456789abcdef";
        while dir.to_string_lossy().len() + 1 + seg.len() + 8 < 280 {
            dir = dir.join(seg);
        }
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("long-file.txt");
        fs::write(&file, b"w69").unwrap();
        let link = dir.join("long-link.txt");
        fs::hard_link(&file, &link).unwrap();

        assert!(
            file.to_string_lossy().len() > 260,
            "夹具路径必须真实越界，实际 {} 字符",
            file.to_string_lossy().len()
        );
        assert_eq!(link_count(&file), Some(2));

        let _ = fs::remove_dir_all(&base);
    }

    // 风险：玩家把目标文件设成只读、或误建成目录后，补引擎 / 恢复文件静默删不掉旧目标。
    #[test]
    fn replace_file_from_replaces_readonly_file_and_directory() {
        let base = std::env::temp_dir().join(format!("baka-fs-replace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let source = base.join("source.bin");
        fs::write(&source, b"fresh").unwrap();
        let target = base.join("target.bin");
        fs::write(&target, b"old").unwrap();
        let mut perms = fs::metadata(&target).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&target, perms).unwrap();
        replace_file_from(&source, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"fresh");

        fs::remove_file(&target).unwrap();
        fs::create_dir_all(target.join("nested")).unwrap();
        fs::write(target.join("nested").join("x"), b"x").unwrap();
        replace_file_from(&source, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"fresh");
        let _ = fs::remove_dir_all(&base);
    }

    // 风险：替换时先删目标再备料，源缺失或复制失败会把原文件一起抹掉。
    #[test]
    fn replace_file_from_keeps_old_target_when_source_missing() {
        let base = std::env::temp_dir().join(format!(
            "baka-replace-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&base).unwrap();
        let target = base.join("target.txt");
        fs::write(&target, b"original").unwrap();
        assert!(replace_file_from(&base.join("missing-source.txt"), &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        let source = base.join("source.txt");
        fs::write(&source, b"new-content").unwrap();
        replace_file_from(&source, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-content");
        let _ = fs::remove_dir_all(&base);
    }

    // 风险：包 id / 版本号带尾点或设备名时在 Windows 上建目录失败或指到同一路径。
    #[test]
    fn valid_component_rejects_reserved_and_trailing_dot() {
        for bad in ["CON", "con", "NUL", "COM1", "lpt9", "abc.", "prn.txt"] {
            assert!(
                !crate::engine::paths::valid_component(bad),
                "{bad} 应被拒绝"
            );
        }
        for good in ["pack-1", "1.2.3", "content_x", "a"] {
            assert!(
                crate::engine::paths::valid_component(good),
                "{good} 应被允许"
            );
        }
    }

    // 风险：前缀加错（重复前缀 / UNC 变形 / 设备路径被改 / 相对路径误加）会让裸 API 直接失败。
    #[test]
    fn verbatim_prefix_rules() {
        assert_eq!(
            verbatim(Path::new(r"C:\a\b")).to_string_lossy(),
            r"\\?\C:\a\b"
        );
        assert_eq!(
            verbatim(Path::new(r"\\server\share\a")).to_string_lossy(),
            r"\\?\UNC\server\share\a"
        );
        assert_eq!(
            verbatim(Path::new(r"\\?\C:\a")).to_string_lossy(),
            r"\\?\C:\a"
        );
        assert_eq!(
            verbatim(Path::new(r"\\?\UNC\s\a")).to_string_lossy(),
            r"\\?\UNC\s\a"
        );
        assert_eq!(verbatim(Path::new(r"\\.\D:")).to_string_lossy(), r"\\.\D:");
        assert_eq!(verbatim(Path::new(r"rel\a")).to_string_lossy(), r"rel\a");
        // 风险：`\\?\` 关闭斜杠归一化，混合分隔符不加转换会让裸 API 报 os error 123。
        assert_eq!(
            verbatim(Path::new(r"C:\a/b")).to_string_lossy(),
            r"\\?\C:\a\b"
        );
        assert_eq!(
            verbatim(Path::new(r"//server/share/a")).to_string_lossy(),
            r"\\?\UNC\server\share\a"
        );
    }
}

/// 首次选址时固态盘的最低余量：era 实例典型 2–6 GB（eratw 一份 overlay 1.8 万文件），
/// 加上备份与更新包，20 GiB 够放三个实例且不至于把一块小盘塞满。装不下就宁可慢一点。
#[cfg(windows)]
const SSD_MIN_AVAILABLE: u64 = 20 * 1024 * 1024 * 1024;

/// 卷是否**不需要寻道**（固态/NVMe）。
///
/// 判据就是 Windows 分区整理策略用的那一项，不靠盘符或型号猜：
/// `StorageDeviceSeekPenaltyProperty` + `IncursSeekPenalty == false`。
/// `None` = 问不出来（虚拟盘、存储池、权限不足），按"未知"处理，不参与优先。
#[cfg(windows)]
fn no_seek_penalty(root: &str) -> Option<bool> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR,
        IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    // 卷设备必须写成 `\\.\D:`，`D:\` 打不开。
    let device: Vec<u16> = std::ffi::OsStr::new(&format!("\\\\.\\{}", root.trim_end_matches('\\')))
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateFileW(
            device.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut query = STORAGE_PROPERTY_QUERY::default();
        query.PropertyId = StorageDeviceSeekPenaltyProperty;
        query.QueryType = PropertyStandardQuery;
        let mut descriptor = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const _ as *const c_void,
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            &mut descriptor as *mut _ as *mut c_void,
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        );
        CloseHandle(handle);
        (ok != 0).then_some(!descriptor.IncursSeekPenalty)
    }
}

/// 数据根默认落点：**系统盘之外、装得下的固态盘**优先，其次剩余空间最大的固定盘。
///
/// 为什么先看介质：同一台机器上"剩余空间最大"经常正好是那块大容量机械盘，而启动器
/// 会把整份游戏写进数据根、游戏之后就从那块盘读——从 SSD 搬到 HDD 换来的是空间，
/// 代价是每次启动都要等一圈寻道。所以"固态 + 至少 20 GiB 可用"置顶；小固态再快也不选。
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

    // 排序键：先"固态且装得下"，再比可用空间（大者优先）。
    let mut best: Option<((u8, std::cmp::Reverse<u64>), std::path::PathBuf)> = None;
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
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
        if ok == 0 {
            continue;
        }
        // 同一台机器上"剩余空间最大"经常正好是那块大机械盘；把整份游戏搬过去，
        // 换来的只有空间，代价是每次启动都等一圈寻道。
        let solid = no_seek_penalty(&root).unwrap_or(false);
        let rank = if solid && available >= SSD_MIN_AVAILABLE {
            0
        } else {
            1
        };
        let key = (rank, std::cmp::Reverse(available));
        if best.as_ref().map_or(true, |(best_key, _)| key < *best_key) {
            best = Some((key, std::path::PathBuf::from(root)));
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

/// 路径是否"链接样"：Windows 看 reparse 属性（符号链接 / junction 都算），
/// Unix 看 `symlink_metadata` 的文件类型。逃逸面判定只认这一个函数。
#[cfg(windows)]
pub fn is_link_like(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub fn is_link_like(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// 只读判定（预检用，不写测试文件）。
///
/// Windows 的 `readonly` 位只覆盖 FILE_ATTRIBUTE_READONLY；Unix 用它判断 ACL/只读挂载
/// 会漏，但也不会误报成"可写"——预检宁可少报一条提示，也不能谎报可以存档。
#[cfg(windows)]
pub fn is_readonly(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.permissions().readonly())
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn is_readonly(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o222 == 0)
        .unwrap_or(false)
}

/// 去掉单个文件（非链接）的只读位；不存在视为成功。
///
/// 玩家从只读介质拷来的游戏、手动改过属性、或旧版本留下的只读配置文件都会让
/// 删除 / 原子替换失败。只对实例自有的可写目标调用，不碰只读基座与源游戏目录。
// Windows 下清 DOS 只读属性必须用 set_readonly(false)，保留 ACL 与其他权限位。
#[allow(clippy::permissions_set_readonly_false)]
pub fn clear_readonly(path: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if is_link_like(&meta) || meta.is_dir() || !meta.permissions().readonly() {
        return Ok(());
    }
    let mut permissions = meta.permissions();
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions)
}

#[allow(clippy::permissions_set_readonly_false)]
fn clear_readonly_tree(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if is_link_like(&meta) {
        return;
    }
    if meta.is_dir() {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                clear_readonly_tree(&entry.path());
            }
        }
        if meta.permissions().readonly() {
            let mut permissions = meta.permissions();
            permissions.set_readonly(false);
            let _ = std::fs::set_permissions(path, permissions);
        }
        return;
    }
    if meta.permissions().readonly() {
        let mut permissions = meta.permissions();
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

fn remove_file_retry(path: &Path) -> std::io::Result<()> {
    let mut last = None;
    for attempt in 0..3 {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                if attempt == 0 {
                    let _ = clear_readonly(path);
                }
                last = Some(err);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("删除文件失败")))
}

/// 强行移除一个文件 / 目录 / 链接：清只读位、对杀软短暂占用做有限重试。
///
/// 只用于实例写域、缓存桶与锁文件等启动器自有路径；不跟随符号链接 / junction。
pub fn remove_path_force(path: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if is_link_like(&meta) {
        if meta.is_dir() {
            return std::fs::remove_dir(path);
        }
        return remove_file_retry(path);
    }
    if meta.is_dir() {
        let mut last = None;
        for attempt in 0..2 {
            match std::fs::remove_dir_all(path) {
                Ok(()) => return Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(err) => {
                    if attempt == 0 {
                        clear_readonly_tree(path);
                    }
                    last = Some(err);
                }
            }
        }
        return Err(last.unwrap_or_else(|| std::io::Error::other("删除目录失败")));
    }
    remove_file_retry(path)
}

/// 用 `source` 替换 `target`：先在目标同目录备好硬链接/副本，再改名替换旧目录项。
/// 源不存在或备料失败时原 `target` 原样保留，绝不留半截或缺失的目标文件。
pub fn replace_file_from(source: &Path, target: &Path) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    // 硬链接临时目录项：目标就位前不碰原目录项；改名替换原子完成且断掉原目标链接。
    for attempt in 0..64 {
        let tmp = parent.join(format!(".baka-link-{}-{attempt}.tmp", std::process::id()));
        match std::fs::hard_link(source, &tmp) {
            Ok(()) => {
                if std::fs::rename(&tmp, target).is_ok() {
                    return Ok(());
                }
                // 只读目标会让 MoveFileEx 拒绝覆盖：清掉只读目标后重试一次。
                remove_path_force(target)?;
                if let Err(err) = std::fs::rename(&tmp, target) {
                    let _ = remove_path_force(&tmp);
                    return Err(err);
                }
                return Ok(());
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => break,
        }
    }
    let tmp = tempfile::NamedTempFile::new_in(parent)?;
    std::fs::copy(source, tmp.path())?;
    match tmp.persist(target) {
        Ok(_) => Ok(()),
        Err(err) => {
            remove_path_force(target)?;
            err.file.persist(target).map(|_| ()).map_err(|e| e.error)
        }
    }
}

/// 去掉 Windows verbatim 前缀：原生目录对话框与 `canonicalize` 都可能给出 `\\?\D:\…`，
/// 这种路径不能直接写进指针（下次启动会被当成网络路径拒绝），落盘前统一成 DOS 形态。
///
/// 非 Windows 原样返回：`//server/share` 在这里是真正的网络路径，不能剥。
#[cfg(windows)]
pub fn normalize_root(path: &Path) -> std::path::PathBuf {
    let text = path.as_os_str().to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return std::path::PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        // 只剥「带盘符」的形态。`\\?\Volume{…}`、`\\?\GLOBALROOT\…` 剥完会变成相对路径：
        // 既不可比较也不可再打开。它们不是长路径前缀，是设备命名空间。
        let bytes = rest.as_bytes();
        if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return std::path::PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

#[cfg(not(windows))]
pub fn normalize_root(path: &Path) -> std::path::PathBuf {
    path.to_path_buf()
}

/// 数据根是否压在系统盘上（只对 Windows 的多盘语义有意义）。
#[cfg(windows)]
pub fn is_on_system_drive(path: &Path) -> bool {
    use std::path::Component;
    // `Prefix` 两种形态不同：`\\?\C:` 与 `C:`。不归一 ⇒ 系统盘上的数据根被判成"不在",
    // 该给的警告永远不出现。
    let path = normalize_root(path);
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let drive = prefix.as_os_str().to_string_lossy();
    std::env::var("SystemDrive")
        .map(|system| drive.eq_ignore_ascii_case(&system))
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn is_on_system_drive(_path: &Path) -> bool {
    false
}

/// 路径组件比较：Windows 大小写不敏感，Unix 敏感。
///
/// 这不是"顺手"的差异：`C:\Game` 与 `c:\game` 是同一目录，`/Game` 与 `/game` 不是。
/// 写域判定如果按 Windows 口径做到 Unix 上，会把两个不同目录判成同一个。
#[cfg(windows)]
pub fn path_component_eq(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    a.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
}

#[cfg(not(windows))]
pub fn path_component_eq(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    a.as_os_str() == b.as_os_str()
}

/// 两个路径是否在同一卷上。Windows 只看盘符前缀；Unix 交给 `rename` 自己给 EXDEV。
///
/// 先归一再取前缀：`\\?\D:\…`（canonical 形态）与 `D:\…` 是同一卷，混着比会判成跨卷，
/// 把本可以 rename 的搬盘变成整树复制。
#[cfg(windows)]
pub fn same_volume(left: &Path, right: &Path) -> bool {
    use std::path::Component;
    let left = normalize_root(left);
    let right = normalize_root(right);
    match (left.components().next(), right.components().next()) {
        (Some(Component::Prefix(a)), Some(Component::Prefix(b))) => {
            a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
        }
        _ => false,
    }
}

#[cfg(not(windows))]
pub fn same_volume(_left: &Path, _right: &Path) -> bool {
    true
}

/// `rename` 的跨卷错误：Windows `ERROR_NOT_SAME_DEVICE`(17)，Unix `EXDEV`(18)。
#[cfg(windows)]
pub fn is_cross_device(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(17)
}

#[cfg(not(windows))]
pub fn is_cross_device(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(18)
}
