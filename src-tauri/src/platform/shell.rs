//! 唤起外部程序前的本地路径闸门与目录唤起。
//!
//! 路径判据留在本模块：**拒绝 UNC / 设备命名空间路径**。
//!
//! `\\attacker\share` 会让 `Path::exists()` 或资源管理器触发 SMB 认证、泄漏 NTLM
//! 凭据并阻塞调用线程。本地路径从不需要网络形态，在交给系统外壳之前一律早退。
//!
//! 但 `\\?\C:\game` 不是网络路径，它只是长路径前缀：`canonicalize` 与本机数据根都可能
//! 给出这个形态。先剥前缀再判，否则「在文件夹中显示」会被自己的闸挡掉。

use std::path::Path;

/// 在系统文件管理器里**进入**目录本身。
///
/// 为什么不用 `tauri-plugin-opener`：它（以及底层 `open` crate）在 Windows 上对目录
/// 统一走 `SHOpenFolderAndSelectItems`，只会打开**父目录**并把目标目录选中。实例页
/// 拿 `overlay/` 调用时停在 `instances/<id>/`，看起来就像"点了没进去"。
/// 把目录直接交给 explorer 当浏览位置，语义才是"打开所在目录"。
#[cfg(windows)]
pub(crate) fn open_directory(dir: &Path) -> std::io::Result<()> {
    std::process::Command::new("explorer.exe")
        .arg(dir)
        .spawn()
        .map(|_| ())
}

/// 非 Windows：平台层没有 shell 实现，能力位 `reveal_in_folder` 也是 false；
/// 命令层不会走到这里。返回明确错误，不做 shell 兜底、不假装成功。
#[cfg(not(windows))]
pub(crate) fn open_directory(_dir: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "当前平台不支持打开目录",
    ))
}

/// UNC / 设备命名空间路径判定（纯函数）。
pub(crate) fn unc_path_problem(path: &str) -> Option<String> {
    let normalized = crate::platform::fs::normalize_root(std::path::Path::new(path));
    let shown = normalized.to_string_lossy();
    // 归一后仍以 `\\` 开头 = 真 UNC（`\\?\UNC\srv\share` 会落到这里）或
    // 没被拆的设备命名空间（`\\?\GLOBALROOT\…`、`\\.\PhysicalDrive0`）。
    if shown.starts_with(r"\\") || shown.starts_with("//") {
        Some(format!("拒绝网络/设备命名空间路径（UNC）：{path}"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::unc_path_problem;

    #[test]
    fn rejects_unc_and_device_paths() {
        assert!(unc_path_problem(r"\\server\share\game").is_some());
        assert!(unc_path_problem(r"\\?\GLOBALROOT\Device\HarddiskVolume1").is_some());
        assert!(unc_path_problem(r"\\?\UNC\server\share\game").is_some());
        assert!(unc_path_problem(r"C:\game").is_none());
        // 风险：`\\?\C:\game` 是本机 C 盘的长路径形态，被当设备路径拒掉 ⇒
        // 「在文件夹中显示」对 canonical 形态的路径永远失败。
        assert!(unc_path_problem(r"\\?\C:\game").is_none());
    }
}
