//! 自更新验签 keyring：内置公钥列表，任一受信钥验过即通过，为换钥留位。
//!
//! 两条签名编码都吃：
//! - minisign 文本（与发布清单 `signature` 同形，外层可能是整份文本的 base64）：
//!   走 `minisign-verify`，`Ed`（legacy 裸 Ed25519）与 `ED`（prehashed Ed25519ph/BLAKE2b-512）
//!   都接受；Tauri 发布签名实测为大写 `ED`，必须按 prehashed 语义验，不能对原始字节手搓 Ed25519。
//! - 裸 Ed25519：公钥 32 字节 hex、签名 64 字节 hex（本启动器自建签名约定，更新包/资源包可能仍在用）。
//!
//! 铁律：**没有任何一把钥验过就是失败**，不存在「验不过也放行」的旁路；
//! 坏掉的公钥条目跳过（不当成通过），空 keyring 直接拒绝。

use ed25519_dalek::{Signature as DalekSignature, VerifyingKey};
use minisign_verify::{PublicKey as MinisignPublicKey, Signature as MinisignSignature};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

/// 内置受信公钥（minisign 公钥文本的 base64，运行时解包解析）；这是客户端唯一信任根，
/// 私钥只在发布机上，不进仓库。换钥时追加新条目即可，任一通过即放行。
pub(crate) const BUILTIN_PUBLIC_KEYS: &[&str] = &[
    "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDc3MTZFQjRBOTAyN0ExMTMKUldRVG9TZVFTdXNXZDdDRFBkQUZISXErbVp5S0pXUXpDOTZ0aDM5dW5nbDllNm4yTXNlT1NldmMK",
];

const ED25519_PUBLIC_KEY_LEN: usize = 32;
const ED25519_SIGNATURE_LEN: usize = 64;

#[derive(Debug, Clone)]
enum TrustedKey {
    /// minisign 公钥（Tauri 发布签名主路径）。
    Minisign { id: String, key: MinisignPublicKey },
    /// 裸 Ed25519 hex 公钥（自建签名兼容分支）。
    Hex { id: String, key: VerifyingKey },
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
                .map(|(id, key)| TrustedKey::Hex { id, key })
                .collect(),
        }
    }

    /// 用任一受信钥验 `message`（安装包字节原样）；返回签名者标识。
    ///
    /// 空 keyring / 签名格式坏 / 全部不匹配都返回错误，绝不返回 Ok。
    pub fn verify(&self, message: &[u8], signature_text: &str) -> LauncherResult<String> {
        if self.keys.is_empty() {
            return Err(LauncherErrorDto::new(
                ErrorCode::TrustRequired,
                "内置更新公钥列表为空，拒绝安装",
            ));
        }

        // 兼容分支：裸 hex 64 字节签名 + hex 32 字节公钥（自建签名约定）。
        if let Some(hex_signature) = decode_hex_signature(signature_text) {
            for trusted in &self.keys {
                if let TrustedKey::Hex { id, key } = trusted {
                    if key.verify_strict(message, &hex_signature).is_ok() {
                        return Ok(id.clone());
                    }
                }
            }
            return Err(LauncherErrorDto::new(
                ErrorCode::TrustRequired,
                "安装包签名验证失败：不是受信公钥签的",
            )
            .detail("hex 签名与内置公钥均不匹配，安装包可能被篡改或发布密钥已更换"));
        }

        // 主路径：minisign 文本（清单里的 signature 是整份 minisign 文本的 base64）。
        let signature = decode_minisign_signature(signature_text)?;
        let mut last_error = None;
        for trusted in &self.keys {
            if let TrustedKey::Minisign { id, key } = trusted {
                // allow_legacy=true：同时接受 `Ed`（旧裸签名）与 `ED`（prehashed）。
                match key.verify(message, &signature, true) {
                    Ok(()) => return Ok(id.clone()),
                    Err(error) => last_error = Some(error),
                }
            }
        }

        let detail = match last_error {
            Some(error) => format!("签名与内置公钥均不匹配：{error}"),
            None => "签名为 minisign 格式，但内置公钥均为 hex 形态，无法校验".to_string(),
        };
        Err(LauncherErrorDto::new(
            ErrorCode::TrustRequired,
            "安装包签名验证失败：不是受信公钥签的",
        )
        .detail(detail))
    }
}

/// 若整段文本是 base64 包裹的 minisign 文件（tauri.conf.json 的 pubkey / 清单 signature 形态），解出内层文本。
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

/// 解析公钥：裸 hex 32 字节，或 minisign 公钥文本（外层 base64 解包后 `PublicKey::decode`）。
fn parse_public_key(raw: &str) -> Option<TrustedKey> {
    let text = raw.trim();

    // 兼容裸 hex 32 字节公钥。
    if let Ok(bytes) = hex::decode(text) {
        if bytes.len() == ED25519_PUBLIC_KEY_LEN {
            let array = <[u8; ED25519_PUBLIC_KEY_LEN]>::try_from(bytes.as_slice()).ok()?;
            if let Ok(key) = VerifyingKey::from_bytes(&array) {
                return Some(TrustedKey::Hex {
                    id: "builtin-hex".to_string(),
                    key,
                });
            }
        }
    }

    // minisign 公钥：内置常量是整份 minisign.pub 文本的 base64；先解包再交给 crate。
    let unwrapped = unwrap_base64_text(text);
    let candidate = unwrapped.as_deref().unwrap_or(text);
    match MinisignPublicKey::decode(candidate) {
        Ok(key) => {
            let id = key
                .untrusted_comment()
                .map(str::trim)
                .filter(|comment| !comment.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| "builtin-minisign".to_string());
            Some(TrustedKey::Minisign { id, key })
        }
        Err(_) => None,
    }
}

/// 解析裸 hex 64 字节签名；不是该形态时返回 None，交给 minisign 路径。
fn decode_hex_signature(text: &str) -> Option<DalekSignature> {
    let bytes = hex::decode(text.trim()).ok()?;
    if bytes.len() != ED25519_SIGNATURE_LEN {
        return None;
    }
    let array = <[u8; ED25519_SIGNATURE_LEN]>::try_from(bytes.as_slice()).ok()?;
    Some(DalekSignature::from_bytes(&array))
}

/// 解析 minisign 签名文本：外层可能是整份文本的 base64，解包失败则按原文交给 crate。
fn decode_minisign_signature(text: &str) -> LauncherResult<MinisignSignature> {
    let trimmed = text.trim();
    let unwrapped = unwrap_base64_text(trimmed);
    let candidate = unwrapped.as_deref().unwrap_or(trimmed);
    MinisignSignature::decode(candidate).map_err(|error| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "签名格式无法识别")
            .detail(format!("minisign 签名解码失败：{error}"))
    })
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

    /// 风险：minisign `ED` 是 prehashed 语义，手搓裸 Ed25519 或只放宽魔数都会让真机发布包验签失败。
    /// 用 minisign-verify 自带的 ED(prehashed) 测试向量锁住「走 crate 主路径 + allow_legacy」的接线。
    #[test]
    fn verifies_minisign_prehashed_ed_signature_through_keyring() {
        let public_key_b64 = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
        let signature_text = "untrusted comment: signature from minisign secret key\n\
             RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\n\
             trusted comment: timestamp:1556193335\tfile:test\n\
             y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==";
        let minisign_key =
            MinisignPublicKey::from_base64(public_key_b64).expect("测试向量公钥可解码");
        let keyring = UpdateKeyring {
            keys: vec![TrustedKey::Minisign {
                id: "vector".to_string(),
                key: minisign_key,
            }],
        };

        assert!(keyring.verify(b"test", signature_text).is_ok());
        assert!(keyring.verify(b"Test", signature_text).is_err());
    }

    /// 风险：真实 v0.1.1 发布包用 ED(prehashed) 签名，单测自造向量证明不了真机通过。
    /// 手动跑（默认套件零网络、零真实语料）：
    /// ```powershell
    /// $env:BAKA_REAL_UPDATE_ASSET='D:\DSH\_baka-wt\real-release\Baka.Launcher_0.1.1_x64-setup.exe'
    /// $env:BAKA_REAL_LATEST_JSON="$env:TEMP\baka-latest.json"
    /// cargo test --manifest-path src-tauri\Cargo.toml --lib verify_real_release -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore]
    fn verify_real_release() {
        let asset_path = std::env::var("BAKA_REAL_UPDATE_ASSET")
            .expect("设置 BAKA_REAL_UPDATE_ASSET 指向真实 0.1.1 NSIS 安装包");
        let manifest_path = std::env::var("BAKA_REAL_LATEST_JSON").unwrap_or_else(|_| {
            std::env::temp_dir()
                .join("baka-latest.json")
                .to_string_lossy()
                .into_owned()
        });

        let data = std::fs::read(&asset_path).expect("读取真实安装包");
        let manifest_text = std::fs::read_to_string(&manifest_path).expect("读取真实 latest.json");
        let manifest: serde_json::Value =
            serde_json::from_str(&manifest_text).expect("解析 latest.json");
        let signature = manifest["platforms"]["windows-x86_64"]["signature"]
            .as_str()
            .expect("清单缺少 platforms.windows-x86_64.signature");

        let keyring = UpdateKeyring::builtin();
        assert!(!keyring.keys.is_empty(), "内置公钥必须能解析");

        // 真实包 + 真实签名必须通过。
        let signer = keyring
            .verify(&data, signature)
            .expect("真实发布包验签必须通过");
        println!(
            "真实包验签通过：signer={signer}，asset_bytes={}，signature_len={}",
            data.len(),
            signature.len()
        );

        // 篡改末尾 1 字节必须失败（fail-closed，不能放行）。
        let mut tampered = data.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        let error = keyring
            .verify(&tampered, signature)
            .expect_err("篡改 1 字节后必须验签失败");
        println!("篡改包按预期被拒：{error:?}");
    }
}
