//! 可执行文件信任（§13.2 第 6 步 / §13.1「插件绕过信任确认」）。
//!
//! 两条不可协商的事实：
//! - **哈希由宿主算**：命令签名里根本没有"哈希"这个参数，JS 传什么都不存在（不是忽略，
//!   是无处可传）；每次启动前**复算**，与记录逐字比较，变化即 `LAUNCHER_TRUST_CHANGED`；
//! - **确认由原生框给**：`approvedBy` 是固定字面量 `"native-dialog"`，由宿主在同一个命令内
//!   弹框；对话框被取消 = 抛 `LAUNCHER_TRUST_REQUIRED`，不写记录、不放行。
//!
//! 本模块把"算哈希 / 拼确认文案 / 建记录"与"弹框"分开：前三件事是纯 IO + 纯字符串，
//! 单测直接钉；弹框那一层只有命令会走（测试不可自动化，也不该被自动化）。

use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

#[cfg(test)]
use crate::core::error::{ErrorCode, LauncherErrorDto};
use super::store::StoredTrust;
use crate::core::error::{io_failure, LauncherResult};

/// 流式哈希的块大小（64 KiB：大 exe 不整包读进内存）。
const HASH_CHUNK: usize = 64 * 1024;

/// 文件摘要：`sha256` 为小写十六进制（与 `ExecutableTrust.sha256` 同形）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDigest {
    pub sha256: String,
    pub size: u64,
}

/// 流式 SHA-256（只读、不写、不改 mtime）。
pub fn sha256_file(path: &Path) -> LauncherResult<FileDigest> {
    sha256_file_labeled(path, "可执行文件")
}

/// 与 [`sha256_file`] 同一条实现，只是失败文案里的对象名由调用方给
/// （插件项目摘要读的是作者源码，不该在错误条里写「可执行文件」）。
pub fn sha256_file_labeled(path: &Path, what: &str) -> LauncherResult<FileDigest> {
    let mut file =
        std::fs::File::open(path).map_err(|e| io_failure(&format!("打开{what}"), path, &e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_CHUNK];
    let mut size: u64 = 0;
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| io_failure(&format!("读取{what}"), path, &e))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        size = size.saturating_add(read as u64);
    }
    Ok(FileDigest {
        sha256: hex_lower(&hasher.finalize()),
        size,
    })
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 内存字节的 SHA-256（小写十六进制）。
///
/// 内容包 / 存档已经在解包期**整份读进内存**（单条目上限由共享表夹住），落盘前后各算一次
/// 即可；这里复用同一份哈希实现，不引第二个摘要口径。
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

/// 建信任记录（启动器自动路径）：玩家不做裁决，宿主算完即登记。
pub fn make_auto_trust(digest: &FileDigest, approved_at: &str) -> StoredTrust {
    StoredTrust {
        sha256: digest.sha256.clone(),
        size: digest.size,
        approved_at: approved_at.to_string(),
        approved_by: "launcher-auto".to_string(),
    }
}

/// 启动前的哈希复验（§13.2 第 6 步）。生产路径改为就地重登记，这里保留判定口径给测试。
///
/// - 没有记录 ⇒ `TRUST_REQUIRED`
/// - 记录与现算不等 ⇒ `TRUST_CHANGED`（附两枚哈希，便于排障）
#[cfg(test)]
pub fn verify_trust(expected: Option<&StoredTrust>, actual: &FileDigest) -> LauncherResult<()> {
    let Some(trust) = expected else {
        return Err(LauncherErrorDto::new(
            ErrorCode::TrustRequired,
            "可执行文件缺少校验记录",
        ));
    };
    if trust.sha256 != actual.sha256 {
        return Err(LauncherErrorDto::new(
            ErrorCode::TrustChanged,
            "可执行文件已变更",
        )
        .detail(format!(
            "记录 sha256={}，现算 sha256={}；大小 {} → {} 字节",
            trust.sha256, actual.sha256, trust.size, actual.size
        ))
        .with_retryable(true));
    }
    Ok(())
}
