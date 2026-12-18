//! 签名原语：凡是"签一份 JSON 清单"的包（运行时包、工坊包）都共用这一份验签实现。
//!
//! 只做三件事：把公钥从十六进制还原、把签名从十六进制还原、拿一串公钥去验一份字节。
//! 签名覆盖的永远是**清单字节原样**（不做 JSON 规范化：跨语言 canonicalization 是 bug 温床，
//! 包内 `files[].sha256` 已经把每个载荷字节锁死，再规范化属于重复保险）。
//!
//! 公钥坏掉（长度不对、曲线点非法）一律当"这个 key 不存在"跳过，不静默当成验证通过。

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

pub(crate) const ED25519_SIGNATURE_LEN: usize = 64;
pub(crate) const ED25519_PUBLIC_KEY_LEN: usize = 32;

/// 一只可参与验签的公钥。`id` 只用于回执"是哪个发布者签的"。
pub(crate) struct TrustedKey {
    id: String,
    key: ed25519_dalek::VerifyingKey,
}

impl TrustedKey {
    /// 十六进制公钥 → 可用公钥；形状不对返回 `None`（调用方跳过，不打断整串）。
    pub(crate) fn from_hex(id: &str, hex_text: &str) -> Option<Self> {
        let bytes = hex::decode(hex_text.trim()).ok()?;
        let array = <[u8; ED25519_PUBLIC_KEY_LEN]>::try_from(bytes.as_slice()).ok()?;
        let key = ed25519_dalek::VerifyingKey::from_bytes(&array).ok()?;
        Some(Self {
            id: id.to_string(),
            key,
        })
    }
}

/// 十六进制签名 → 64 字节签名。长度不对是**包坏了**，不是"没信任"。
pub(crate) fn decode_signature(text: &str) -> LauncherResult<ed25519_dalek::Signature> {
    let bytes = hex::decode(text.trim())
        .map_err(|_| LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "签名不是十六进制串"))?;
    signature_from_bytes(&bytes)
}

/// 原始签名字节 → 签名（运行时包在内存里已经是 `Vec<u8>`，不必绕一趟十六进制）。
pub(crate) fn signature_from_bytes(bytes: &[u8]) -> LauncherResult<ed25519_dalek::Signature> {
    let array = <[u8; ED25519_SIGNATURE_LEN]>::try_from(bytes).map_err(|_| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "签名长度不是 64 字节")
            .detail(format!("读到 {} 字节", bytes.len()))
    })?;
    Ok(ed25519_dalek::Signature::from_bytes(&array))
}

/// 用一串公钥验一份字节；返回签名者 id。
///
/// 空公钥表 ⇒ `LAUNCHER_TRUST_REQUIRED`（"没信任"与"验不过"是两件事，玩家动作也不同）；
/// 有一把公钥验过即通过；全验不过 ⇒ `LAUNCHER_TRUST_REQUIRED`。
pub(crate) fn verify(
    keys: &[TrustedKey],
    message: &[u8],
    signature: ed25519_dalek::Signature,
    subject: &str,
) -> LauncherResult<String> {
    if keys.is_empty() {
        return Err(
            LauncherErrorDto::new(ErrorCode::TrustRequired, "本机还没有登记任何公钥").detail(
                format!("{subject} 需要发布者公钥（添加一次，之后的包自动校验）"),
            ),
        );
    }
    for key in keys {
        if key.key.verify_strict(message, &signature).is_ok() {
            return Ok(key.id.clone());
        }
    }
    Err(
        LauncherErrorDto::new(ErrorCode::TrustRequired, "签名验证失败：不是已登记公钥签的")
            .detail(format!("{subject} 的清单字节被改动过，或者发布者换了密钥")),
    )
}
