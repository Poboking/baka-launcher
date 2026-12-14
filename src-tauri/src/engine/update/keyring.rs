//! 自更新验签 keyring：内置公钥列表，任一受信钥验过即通过，为换钥留位。
//!
//! 两种公钥 / 签名编码都吃：
//! - 裸 Ed25519：公钥 32 字节 hex、签名 64 字节 hex（本启动器自建签名约定）；
//! - minisign 文本：`untrusted comment:` 行 + base64 行（与发布清单 `signature` 同形），
//!   运行时解出原始 Ed25519 点与 64 字节签名，不引入新 crate。
//!
//! 铁律：**没有任何一把钥验过就是失败**，不存在「验不过也放行」的旁路；
//! 坏掉的公钥条目跳过（不当成通过），空 keyring 直接拒绝。

use ed25519_dalek::{Signature, VerifyingKey};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

/// 内置受信公钥（minisign 公钥文本，运行时解析）；这是客户端唯一信任根，
/// 私钥只在发布机上，不进仓库。换钥时追加新条目即可，任一通过即放行。
pub(crate) const BUILTIN_PUBLIC_KEYS: &[&str] = &[
    "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDc3MTZFQjRBOTAyN0ExMTMKUldRVG9TZVFTdXNXZDdDRFBkQUZISXErbVp5S0pXUXpDOTZ0aDM5dW5nbDllNm4yTXNlT1NldmMK",
];

const ED25519_PUBLIC_KEY_LEN: usize = 32;
const ED25519_SIGNATURE_LEN: usize = 64;

#[derive(Debug, Clone)]
struct TrustedKey {
    id: String,
    key: VerifyingKey,
}

/// 一组受信公钥。`builtin()` 从常量表解析；测试可注入临时钥。
#[derive(Debug, Clone, Default)]
pub struct UpdateKeyring {
    keys: Vec<TrustedKey>,
}

impl UpdateKeyring {
    pub fn builtin() -> Self {
        let mut keys = Vec::new();
        for raw in BUILTIN_PUBLIC_KEYS {
            if let Some(key) = parse_public_key(raw) {
                keys.push(key);
            }
        }
        Self { keys }
    }

    #[cfg(test)]
    pub(crate) fn from_keys(keys: Vec<(String, VerifyingKey)>) -> Self {
        Self {
            keys: keys
                .into_iter()
                .map(|(id, key)| TrustedKey { id, key })
                .collect(),
        }
    }

    /// 用任一受信钥验 `message`（安装包字节原样）；返回签名者 id。
    ///
    /// 空 keyring / 签名格式坏 / 全部不匹配都返回错误，绝不返回 Ok。
    pub fn verify(&self, message: &[u8], signature_text: &str) -> LauncherResult<String> {
        let signature = decode_signature(signature_text)?;
        if self.keys.is_empty() {
            return Err(LauncherErrorDto::new(
                ErrorCode::TrustRequired,
                "内置更新公钥列表为空，拒绝安装",
            ));
        }
        for trusted in &self.keys {
            if trusted.key.verify_strict(message, &signature).is_ok() {
                return Ok(trusted.id.clone());
            }
        }
        Err(LauncherErrorDto::new(
            ErrorCode::TrustRequired,
            "安装包签名验证失败：不是受信公钥签的",
        )
        .detail("签名与内置公钥列表均不匹配，安装包可能被篡改或发布密钥已更换"))
    }
}

/// 若整段文本是 base64 包裹的 minisign 文件（tauri.conf.json 的 pubkey 形态），解出内层文本。
fn unwrap_base64_text(text: &str) -> Option<String> {
    let bytes =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, text.trim()).ok()?;
    let inner = std::str::from_utf8(&bytes).ok()?;
    if inner.contains("minisign") || inner.contains("untrusted comment") {
        Some(inner.to_string())
    } else {
        None
    }
}

/// 解析公钥：裸 hex 32 字节，或 minisign 公钥文本（base64 解码后 `Ed` + 8 字节 keyid + 32 字节点）。
fn parse_public_key(raw: &str) -> Option<TrustedKey> {
    let text = raw.trim();
    if let Ok(bytes) = hex::decode(text) {
        if bytes.len() == ED25519_PUBLIC_KEY_LEN {
            let array = <[u8; ED25519_PUBLIC_KEY_LEN]>::try_from(bytes.as_slice()).ok()?;
            if let Ok(key) = VerifyingKey::from_bytes(&array) {
                return Some(TrustedKey {
                    id: "builtin-hex".to_string(),
                    key,
                });
            }
        }
    }
    // tauri.conf.json 的 pubkey 是整份 minisign 公钥文件的 base64；先解包再逐行读。
    let wrapped = unwrap_base64_text(text);
    let candidates: [&str; 2] = [text, wrapped.as_deref().unwrap_or(text)];
    for candidate in candidates {
        for line in candidate.lines() {
            let line = line.trim();
            if line.is_empty()
                || line.starts_with("untrusted comment")
                || line.starts_with("trusted comment")
            {
                continue;
            }
            let Ok(bytes) =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, line)
            else {
                continue;
            };
            // minisign 公钥二进制：算法 2 字节（"Ed"）+ keyid 8 字节 + 公钥 32 字节。
            if bytes.len() == 2 + 8 + ED25519_PUBLIC_KEY_LEN && &bytes[0..2] == b"Ed" {
                let array = <[u8; ED25519_PUBLIC_KEY_LEN]>::try_from(&bytes[10..42]).ok()?;
                if let Ok(key) = VerifyingKey::from_bytes(&array) {
                    let key_id = hex::encode(&bytes[2..10]);
                    return Some(TrustedKey {
                        id: format!("builtin-{key_id}"),
                        key,
                    });
                }
            }
        }
    }
    None
}

/// 签名二进制魔数：标准 minisign 为 `Ed`；Tauri 发布签名实测为 `ED`（大写 D），两者都接受。
fn is_signature_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && matches!((bytes[0], bytes[1]), (b'E', b'd') | (b'E', b'D'))
}

/// 解析签名：裸 hex 64 字节，或 minisign 签名文本（base64 行解码后 `Ed`/`ED` + 8 字节 keyid + 64 字节签名）。
fn decode_signature(text: &str) -> LauncherResult<Signature> {
    let trimmed = text.trim();
    if let Ok(bytes) = hex::decode(trimmed) {
        if bytes.len() == ED25519_SIGNATURE_LEN {
            let array =
                <[u8; ED25519_SIGNATURE_LEN]>::try_from(bytes.as_slice()).map_err(|_| {
                    LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "签名长度不是 64 字节")
                })?;
            return Ok(Signature::from_bytes(&array));
        }
    }
    let wrapped = unwrap_base64_text(trimmed);
    let candidates: [&str; 2] = [trimmed, wrapped.as_deref().unwrap_or(trimmed)];
    for candidate in candidates {
        for line in candidate.lines() {
            let line = line.trim();
            if line.is_empty()
                || line.starts_with("untrusted comment")
                || line.starts_with("trusted comment")
            {
                continue;
            }
            let Ok(bytes) =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, line)
            else {
                continue;
            };
            if bytes.len() == 2 + 8 + ED25519_SIGNATURE_LEN && is_signature_magic(&bytes) {
                let array =
                    <[u8; ED25519_SIGNATURE_LEN]>::try_from(&bytes[10..74]).map_err(|_| {
                        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "签名长度不是 64 字节")
                    })?;
                return Ok(Signature::from_bytes(&array));
            }
        }
    }
    Err(
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "签名格式无法识别")
            .detail("期望 64 字节 hex 或 minisign 签名文本"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer;

    /// 风险：内置公钥文本解析失败会让所有更新都验不过（fail-closed 成死路）。
    #[test]
    fn builtin_keyring_has_parseable_key() {
        let keyring = UpdateKeyring::builtin();
        assert!(!keyring.keys.is_empty(), "内置公钥必须能解析出至少一把");
    }

    /// 风险：验签失败被当成通过，坏包 / 换钥后的包会被静默安装。
    #[test]
    fn accepts_valid_signature_and_rejects_tampered_or_wrong_key() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let message = b"installer-bytes";
        let signature = signing_key.sign(message);
        let signature_hex = hex::encode(signature.to_bytes());

        let keyring = UpdateKeyring::from_keys(vec![("test".to_string(), verifying_key)]);
        assert!(keyring.verify(message, &signature_hex).is_ok());

        // 内容被改：必须拒绝。
        assert!(keyring.verify(b"tampered-bytes", &signature_hex).is_err());

        // 另一把钥签的：必须拒绝（不能"有一把钥在列表里就放行"）。
        let other_key = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]).verifying_key();
        let other_ring = UpdateKeyring::from_keys(vec![("other".to_string(), other_key)]);
        assert!(other_ring.verify(message, &signature_hex).is_err());

        // 空 keyring：必须拒绝。
        assert!(UpdateKeyring::default()
            .verify(message, &signature_hex)
            .is_err());
    }

    /// 风险：minisign 文本签名（tauri updater 同款）解不出来，真机发布包会全部验签失败。
    #[test]
    fn verifies_minisign_style_signature_text() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[11u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let message = b"nsis-installer";
        let signature = signing_key.sign(message);
        // 拼一个 minisign 形态：注释行 + base64(Ed + keyid + sig)。
        let mut binary = b"Ed".to_vec();
        binary.extend_from_slice(&[0x11u8; 8]);
        binary.extend_from_slice(&signature.to_bytes());
        let signature_text = format!(
            "untrusted comment: signature from minisign secret key\n{}",
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &binary)
        );
        let keyring = UpdateKeyring::from_keys(vec![("test".to_string(), verifying_key)]);
        assert!(keyring.verify(message, &signature_text).is_ok());
        assert!(keyring.verify(b"other", &signature_text).is_err());
    }

    /// 风险：Tauri 发布签名的魔数实测为大写 `ED`，解析器只认 `Ed` 会让真机更新全部验签失败。
    #[test]
    fn verifies_tauri_uppercase_ed_signature_magic() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[13u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let message = b"tauri-installer";
        let signature = signing_key.sign(message);
        // 真机形态：外层 base64(minisign 文本)，签名行魔数为 `ED`，另有一行 64 字节 trusted 签名。
        let mut binary = b"ED".to_vec();
        binary.extend_from_slice(&[0x22u8; 8]);
        binary.extend_from_slice(&signature.to_bytes());
        let inner = format!(
            "untrusted comment: signature from tauri secret key\n{}\ntrusted comment: timestamp:1\n{}",
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &binary),
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                &signature.to_bytes()
            )
        );
        let wrapped = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, inner.as_bytes());
        let keyring = UpdateKeyring::from_keys(vec![("test".to_string(), verifying_key)]);
        assert!(keyring.verify(message, &wrapped).is_ok());
        assert!(keyring.verify(b"tampered", &wrapped).is_err());
    }
}
