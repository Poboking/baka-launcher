//! 包闸（`DESIGN.md` §10.1）：**这只 ZIP 是不是作者签过的那只**，以及"包里有没有能执行的东西"。
//!
//! 判定顺序故意是"先验签、后看内容"：
//!
//! 1. 读 `baka.package.json` 与 `baka.package.sig`（清单上限 1 MiB，超了就是畸形包）；
//! 2. 拿源公钥验签——签的是清单**字节原样**；
//! 3. 清单自检（schema、id/version 形状、files 非空且哈希齐全）；
//! 4. 逐条目：逃逸路径拒、可执行/脚本扩展名拒、尺寸对不上拒、哈希对不上拒、多余条目拒。
//!
//! 第 4 步在**安装时**做一遍（要读全量载荷），不做成常驻扫描：工坊浏览只读索引，不碰磁盘上的包。

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use super::super::signed::{self, TrustedKey};
use crate::core::error::{io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::content::PackManifestDto;
use crate::engine::paths;

/// 对外包清单（`P5-0` 冻结：对外一律 `baka.package.json`，内部暂存仍写 `pack.json`）。
pub(crate) const PKG_MANIFEST_NAME: &str = "baka.package.json";
pub(crate) const PKG_SIGNATURE_NAME: &str = "baka.package.sig";

/// 清单是元数据：超过 1 MiB 一定是畸形包，不是"很大的包"。
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// 工坊包与 `archive.rs` 共用同一套解压天花板。
const MAX_ENTRIES: usize = 200_000;
const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;

/// 载荷里**永远不许出现**的扩展名。
///
/// 启动器装的是游戏内容（ERB / CSV / 图片 / 音声），不是程序。PE 家族与脚本宿主都拒：
/// 一个 `.bat` 放在游戏目录里，玩家双击一下就能被拿去干别的事，而工坊包里没有任何东西
/// 需要它。运行时（jar / exe）走 `launcher/runtime/*` 的签名包链路，不从工坊进。
const FORBIDDEN_EXT: &[&str] = &[
    "exe", "dll", "sys", "com", "scr", "cpl", "msi", "msp", "mst", "bat", "cmd", "ps1", "psm1",
    "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "lnk", "url", "jar", "msix", "appx",
];

/// 包闸的可调项（测试与将来"大型整合包"放宽时只改这里）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct PackageGate {
    pub max_entries: usize,
    pub max_entry_bytes: u64,
    pub max_unpacked_bytes: u64,
    /// 是否逐个载荷算哈希（安装时开，预览时关）。
    pub hash_payload: bool,
}

impl Default for PackageGate {
    fn default() -> Self {
        Self {
            max_entries: MAX_ENTRIES,
            max_entry_bytes: MAX_ENTRY_BYTES,
            max_unpacked_bytes: MAX_UNPACKED_BYTES,
            hash_payload: true,
        }
    }
}

/// 过闸之后的包：清单已解析，签名者已知，载荷字节数与条目数已记账。
#[derive(Debug)]
pub(crate) struct VerifiedPackage {
    pub manifest: PackManifestDto,
    /// 签名者（源公钥 id）。
    pub signer: String,
    pub entry_count: usize,
    pub payload_bytes: u64,
}

impl VerifiedPackage {
    /// 安装回执上的"谁签的"（`source::id`）：玩家能看见包来自哪把钥匙。
    pub fn signer_id(&self) -> &str {
        &self.signer
    }
}

fn invalid(message: &str) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::ArchiveInvalid, message)
}

/// 扩展名闸：只看最后一段，大小写折叠；没有扩展名（`README`）放行。
fn forbidden_extension(name: &str) -> Option<String> {
    let file = name.rsplit('/').next().unwrap_or(name);
    let (stem, ext) = file.rsplit_once('.')?;
    if stem.is_empty() {
        return None; // `.gitignore` 这种点文件：不是可执行
    }
    let ext = ext.to_ascii_lowercase();
    FORBIDDEN_EXT
        .contains(&ext.as_str())
        .then(|| ext.to_string())
}

fn read_embedded(
    zip: &mut zip::ZipArchive<std::fs::File>,
    entry_name: &str,
    archive: &Path,
) -> LauncherResult<Option<Vec<u8>>> {
    let mut entry = match zip.by_name(entry_name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(err) => return Err(invalid("工坊包条目不可读").detail(format!("{entry_name}：{err}"))),
    };
    if entry.size() > MAX_MANIFEST_BYTES {
        return Err(
            invalid("工坊包清单过大").detail(format!("{entry_name}：{} 字节", entry.size()))
        );
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut bytes)
        .map_err(|err| io_failure("读取工坊包清单", archive, &err))?;
    Ok(Some(bytes))
}

/// 走完整个闸，返回过闸的包；任何一项不合直接拒（不返回"部分可信"）。
pub(crate) fn verify_package(
    archive: &Path,
    keys: &[TrustedKey],
    gate: PackageGate,
) -> LauncherResult<VerifiedPackage> {
    let file =
        std::fs::File::open(archive).map_err(|err| io_failure("打开工坊包", archive, &err))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|err| invalid("工坊包不是有效的 ZIP").detail(err.to_string()))?;
    if zip.len() > gate.max_entries {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveLimit, "工坊包条目过多").detail(format!(
                "{} 条 > 上限 {}",
                zip.len(),
                gate.max_entries
            )),
        );
    }

    let manifest_bytes = read_embedded(&mut zip, PKG_MANIFEST_NAME, archive)?.ok_or_else(|| {
        invalid("工坊包里没有 baka.package.json").detail(archive.display().to_string())
    })?;
    let signature_text =
        read_embedded(&mut zip, PKG_SIGNATURE_NAME, archive)?.ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::TrustRequired, "工坊包没有签名")
                .detail(archive.display().to_string())
        })?;
    let signature_text =
        String::from_utf8(signature_text).map_err(|_| invalid("签名文件不是十六进制文本"))?;
    let signature = signed::decode_signature(&signature_text)?;
    let signer = signed::verify(keys, &manifest_bytes, signature, "工坊包")?;

    let manifest: PackManifestDto = serde_json::from_slice(&manifest_bytes)
        .map_err(|err| invalid("baka.package.json 无法解析").detail(err.to_string()))?;
    if let Some(problem) = manifest_problem(&manifest) {
        return Err(invalid("工坊包清单不可用").detail(problem));
    }

    let mut declared: BTreeMap<String, (u64, String)> = manifest
        .files
        .iter()
        .map(|file| {
            (
                format!("{}/{}", file.root_id, file.path),
                (file.size, file.sha256.to_ascii_lowercase()),
            )
        })
        .collect();
    let declared_paths: Vec<String> = declared.keys().cloned().collect();

    let mut entry_count = 0usize;
    let mut payload_bytes = 0u64;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|err| invalid("工坊包条目不可读").detail(err.to_string()))?;
        let Some(name) = entry.enclosed_name() else {
            return Err(
                LauncherErrorDto::new(ErrorCode::PathEscape, "工坊包里有逃逸条目")
                    .detail(entry.name().to_string()),
            );
        };
        let name = name.to_string_lossy().replace('\\', "/");
        if name == PKG_MANIFEST_NAME || name == PKG_SIGNATURE_NAME || name.ends_with('/') {
            continue;
        }
        if let Some(ext) = forbidden_extension(&name) {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "工坊包里带可执行文件，已拒绝",
            )
            .detail(format!("{name}（.{ext}）")));
        }
        let Some((size, sha)) = declared.remove(name.as_str()) else {
            return Err(invalid("工坊包里有清单没写的文件").detail(name));
        };
        if entry.size() != size {
            return Err(invalid("工坊包文件大小与清单不符")
                .detail(format!("{name}：清单 {size} / 实际 {}", entry.size())));
        }
        if size > gate.max_entry_bytes {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveLimit, "工坊包里有超大文件")
                    .detail(format!("{name}：{size} 字节")),
            );
        }
        payload_bytes += size;
        if payload_bytes > gate.max_unpacked_bytes {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveLimit, "工坊包解压后过大").detail(format!(
                    "bytes={payload_bytes} 上限={}",
                    gate.max_unpacked_bytes
                )),
            );
        }
        entry_count += 1;
        if gate.hash_payload {
            let digest = sha256_of(&mut entry)
                .map_err(|err| invalid("工坊包条目读取失败").detail(format!("{name}：{err}")))?;
            if !digest.eq_ignore_ascii_case(&sha) {
                return Err(invalid("工坊包文件哈希与清单不符")
                    .detail(format!("{name}：清单 {sha} / 实际 {digest}")));
            }
        }
    }

    if let Some((missing, _)) = declared.into_iter().next() {
        return Err(invalid("工坊包缺少清单里的文件").detail(missing));
    }
    if declared_paths.is_empty() {
        return Err(invalid("工坊包清单里没有文件"));
    }

    Ok(VerifiedPackage {
        manifest,
        signer,
        entry_count,
        payload_bytes,
    })
}

fn sha256_of(reader: &mut impl Read) -> std::io::Result<String> {
    let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        sha2::Digest::update(&mut hasher, &buffer[..read]);
    }
    Ok(hex::encode(sha2::Digest::finalize(hasher)))
}

/// 清单自检：形状对得上才谈签名（签一份病态清单也是病态包）。
fn manifest_problem(manifest: &PackManifestDto) -> Option<String> {
    if manifest.schema_version != crate::engine::content::CONTENT_SCHEMA_VERSION {
        return Some(format!(
            "schemaVersion 只认 {}，读到 {}",
            crate::engine::content::CONTENT_SCHEMA_VERSION,
            manifest.schema_version
        ));
    }
    if !paths::valid_component(&manifest.id) {
        return Some(format!("包 id 形状非法：{}", manifest.id));
    }
    if !paths::valid_component(&manifest.version) {
        return Some(format!("包版本形状非法：{}", manifest.version));
    }
    if manifest.files.is_empty() {
        return Some("files 不能为空".to_string());
    }
    let mut seen = std::collections::BTreeSet::new();
    for file in &manifest.files {
        if crate::engine::content::root_id_problem(&file.root_id).is_some() {
            return Some(format!("rootId 形状非法：{}", file.root_id));
        }
        match paths::normalize_relative(&file.path) {
            Ok(path) if !path.is_empty() => {}
            Ok(_) => return Some("files[].path 不能为空".to_string()),
            Err(err) => return Some(format!("files[].path 不可用：{}", err.message)),
        }
        if !crate::engine::content::is_hex_sha256(&file.sha256) {
            return Some(format!("files[].sha256 形状非法：{}", file.path));
        }
        if !seen.insert(format!("{}/{}", file.root_id, file.path)) {
            return Some(format!("files[] 里有重复条目：{}", file.path));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::io::Write;

    fn signing_key() -> SigningKey {
        SigningKey::from_bytes(&[9u8; 32])
    }

    fn keys() -> Vec<TrustedKey> {
        let hex_text = hex::encode(signing_key().verifying_key().to_bytes());
        vec![TrustedKey::from_hex("sources/era-community", &hex_text).expect("公钥")]
    }

    struct Fixture {
        payload: &'static [u8],
        extra: Vec<(&'static str, &'static [u8])>,
        kind: &'static str,
        sign: bool,
        tamper_after_sign: bool,
    }

    impl Default for Fixture {
        fn default() -> Self {
            Self {
                payload: "@SYSTEM_TITLE\nPRINTL 派\n".as_bytes(),
                extra: Vec::new(),
                kind: "mod",
                sign: true,
                tamper_after_sign: false,
            }
        }
    }

    fn build(tag: &str, fixture: Fixture) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let unique = SEQ.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "baka-workshop-{tag}-{}-{unique}.zip",
            std::process::id()
        ));
        let sha = crate::engine::trust::sha256_bytes(fixture.payload);
        let manifest = serde_json::json!({
            "schemaVersion": 1,
            "id": "era-extra-voices",
            "name": "追加口上",
            "version": "1.2.0",
            "kind": fixture.kind,
            "gameId": "eratw",
            "files": [{
                "rootId": "erb",
                "path": "ERB/EXTRA/KOUJOU.ERB",
                "sha256": sha,
                "size": fixture.payload.len(),
            }],
        });
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let signature = signing_key().sign(&bytes);
        let stored = if fixture.tamper_after_sign {
            let mut tampered = bytes.clone();
            tampered.push(b' ');
            tampered
        } else {
            bytes
        };
        let file = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(PKG_MANIFEST_NAME, options).unwrap();
        zip.write_all(&stored).unwrap();
        if fixture.sign {
            zip.start_file(PKG_SIGNATURE_NAME, options).unwrap();
            zip.write_all(hex::encode(signature.to_bytes()).as_bytes())
                .unwrap();
        }
        zip.start_file("erb/ERB/EXTRA/KOUJOU.ERB", options).unwrap();
        zip.write_all(fixture.payload).unwrap();
        for (name, bytes) in fixture.extra {
            zip.start_file(name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    /// 风险：签名失效的包被当成正常包装进实例，等于工坊闸从未存在。
    #[test]
    fn signature_gate_rejects_tamper_missing_and_unknown_key() {
        let gate = PackageGate::default();

        let tampered = build(
            "tamper",
            Fixture {
                tamper_after_sign: true,
                ..Default::default()
            },
        );
        let err = verify_package(&tampered, &keys(), gate).expect_err("改过清单必须拒");
        assert_eq!(
            err.code,
            ErrorCode::TrustRequired.as_str(),
            "{}",
            err.message
        );

        let unsigned = build(
            "unsigned",
            Fixture {
                sign: false,
                ..Default::default()
            },
        );
        let err = verify_package(&unsigned, &keys(), gate).expect_err("没签名必须拒");
        assert_eq!(
            err.code,
            ErrorCode::TrustRequired.as_str(),
            "{}",
            err.message
        );

        let good = build("good", Fixture::default());
        let err = verify_package(&good, &[], gate).expect_err("没有公钥必须拒");
        assert_eq!(
            err.code,
            ErrorCode::TrustRequired.as_str(),
            "{}",
            err.message
        );
        let other = hex::encode(
            SigningKey::from_bytes(&[3u8; 32])
                .verifying_key()
                .to_bytes(),
        );
        let stranger = vec![TrustedKey::from_hex("sources/other", &other).unwrap()];
        let err = verify_package(&good, &stranger, gate).expect_err("别人的公钥不能验");
        assert_eq!(
            err.code,
            ErrorCode::TrustRequired.as_str(),
            "{}",
            err.message
        );

        for path in [tampered, unsigned, good] {
            let _ = std::fs::remove_file(path);
        }
    }

    /// 风险：包里夹一个 `.exe` / `.bat`，玩家装完就在游戏目录里得到可执行文件。
    #[test]
    fn executable_payloads_are_refused() {
        let gate = PackageGate::default();
        for extra_name in [
            "erb/tool.exe",
            "erb/run.BAT",
            "erb/патч.DLL",
            "erb/setup.msi",
        ] {
            let archive = build(
                "exec",
                Fixture {
                    extra: vec![(extra_name, b"MZ")],
                    ..Default::default()
                },
            );
            let err = verify_package(&archive, &keys(), gate).expect_err("可执行载荷必须拒");
            assert!(
                err.message.contains("可执行"),
                "{extra_name}：{}",
                err.message
            );
            let _ = std::fs::remove_file(archive);
        }
    }

    /// 风险：清单没写的条目跟着装进去（后门文件 / 夹带资源），哈希对账就成了摆设。
    #[test]
    fn undeclared_entries_are_refused() {
        let gate = PackageGate::default();
        let archive = build(
            "extra",
            Fixture {
                extra: vec![("erb/ERB/EXTRA/HIDDEN.ERB", b"secret")],
                ..Default::default()
            },
        );
        let err = verify_package(&archive, &keys(), gate).expect_err("多余条目必须拒");
        assert!(err.message.contains("没写"), "{}", err.message);
        let _ = std::fs::remove_file(archive);
    }

    /// 正常包必须过闸，并且回执里带签名者与载荷字节数（UI 展示"谁签的、多重"）。
    #[test]
    fn good_package_passes_and_reports_signer() {
        let gate = PackageGate::default();
        let archive = build("ok", Fixture::default());
        let verified = verify_package(&archive, &keys(), gate).expect("正常包");
        assert_eq!(
            format!("{}@{}", verified.manifest.id, verified.manifest.version),
            "era-extra-voices@1.2.0"
        );
        assert_eq!(verified.signer_id(), "sources/era-community");
        assert_eq!(verified.entry_count, 1);
        assert_eq!(
            verified.payload_bytes,
            Fixture::default().payload.len() as u64
        );
        let _ = std::fs::remove_file(archive);
    }
}
