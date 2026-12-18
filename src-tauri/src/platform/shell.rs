//! 唤起外部程序前的本地路径闸门。
//!
//! 真正的「在资源管理器中显示」由 Tauri 官方 `tauri-plugin-opener` 负责；
//! 本模块只保留启动器自己的安全判据：**拒绝 UNC / 设备命名空间路径**。
//!
//! `\\attacker\share` 会让 `Path::exists()` 或资源管理器触发 SMB 认证、泄漏 NTLM
//! 凭据并阻塞调用线程。本地路径从不需要网络形态，在交给系统外壳之前一律早退。
//!
//! 但 `\\?\C:\game` 不是网络路径，它只是长路径前缀：`canonicalize` 与本机数据根都可能
//! 给出这个形态。先剥前缀再判，否则「在文件夹中显示」会被自己的闸挡掉。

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
        // 设备命名空间（无盘符）归一后仍是 `\\?\`，仍要拒。
        assert!(unc_path_problem(r"\\?\GLOBALROOT\Device\HarddiskVolume1").is_some());
        assert!(unc_path_problem(r"\\?\UNC\server\share\game").is_some());
        assert!(unc_path_problem(r"C:\game").is_none());
        // 风险：`\\?\C:\game` 是本机 C 盘的长路径形态，被当设备路径拒掉 ⇒
        // 「在文件夹中显示」对 canonical 形态的路径永远失败。
        assert!(unc_path_problem(r"\\?\C:\game").is_none());
    }
}
