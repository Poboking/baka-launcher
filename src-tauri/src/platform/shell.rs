//! 唤起外部程序前的本地路径闸门。
//!
//! 真正的「在资源管理器中显示」由 Tauri 官方 `tauri-plugin-opener` 负责；
//! 本模块只保留启动器自己的安全判据：**拒绝 UNC / 设备命名空间路径**。
//!
//! `\\attacker\share` 会让 `Path::exists()` 或资源管理器触发 SMB 认证、泄漏 NTLM
//! 凭据并阻塞调用线程；`\\?\` 设备前缀同样能裹住 UNC/怪路径。本地路径从不需要它们，
//! 在交给系统外壳之前一律早退。

/// UNC / 设备命名空间路径判定（纯函数）。
pub(crate) fn unc_path_problem(path: &str) -> Option<String> {
    if path.starts_with(r"\\") {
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
        assert!(unc_path_problem(r"\\?\C:\game").is_some());
        assert!(unc_path_problem(r"C:\game").is_none());
    }
}
