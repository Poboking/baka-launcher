//! 运行时包：验签 → 校验 → 安装（`DESIGN.md` §9.3）。
//!
//! 口径：
//! - 签名覆盖 `runtime.json` 的**字节原样**；`files[].sha256` 覆盖其余一切。
//! - 官方运行时包用**内置信任锚**验签（`DESIGN.md` §14），玩家不需要先加公钥；
//!   第三方包未登记公钥一律 `LAUNCHER_TRUST_REQUIRED`，公钥添加一次后长期有效。
//! - 入口文件必须落在运行时目录内；清单里的相对路径先过 `paths::normalize_relative`。
//! - 装不上就什么都不留：先写 `runtime/.staging-*`，成功后整目录改名。
//!
//! 不做的：不在这里跑 `java -version`（会 spawn 进程、会拖慢安装）。JDK 只做静态探测，
//! 探不到就把运行时标成不可用，让 UI 显示"缺 JDK"，而不是装完了启动时才炸。

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::runtime::{RuntimeCapabilities, RuntimeRef};
use crate::core::runtime_pkg::{
    RuntimeFile, RuntimeHostKind, RuntimePackage, MANIFEST_NAME, PLACEHOLDERS, RUNTIME_PKG_SCHEMA,
    SIGNATURE_NAME,
};
use crate::engine::signed;
use crate::engine::{paths, store, trust};

/// 官方运行时包的内置 Ed25519 公钥（`DESIGN.md` §14：官方签名密钥内置）。
///
/// 只放公钥；私钥在仓库外 `D:\DSH\BaKa启动器-keys\runtime\`，不进 Git。
/// `id` 会写进 `install.json` 的 `signer`，用于诊断是哪个发布者签的。
const OFFICIAL_RUNTIME_KEYS: &[(&str, &str)] = &[(
    "baka-launcher-official",
    "340dcca82ae0b0eb5e404ddcda4280d0b87222ab6a1ed403f38ecb4a1da7154f",
)];

/// 官方运行时包的发布地址前缀（GitHub Release 资产；不接受外部传入的 URL）。
const OFFICIAL_RELEASE_BASE: &str = "https://github.com/Poboking/baka-launcher/releases/download";

/// 官方分发的运行时包：`(id, version, release tag, asset name)`。
///
/// 只按固定表取地址：命令面与安装流水线都不接受任意 URL（AGENTS §1.5）。
const OFFICIAL_RUNTIME_PACKAGES: &[(&str, &str, &str, &str)] = &[(
    "era-electron",
    "5.1.0",
    "runtime-era-electron-5.1.0",
    "era-electron-5.1.0.zip",
)];

/// 包内条目上限（防 zip 炸弹的第一道闸；运行时包不可能有这么多文件）。
const MAX_ENTRIES: usize = 4096;
/// 解压后总字节上限。
const MAX_UNPACKED: u64 = 512 * 1024 * 1024;
/// 单条目上限。
const MAX_ENTRY: u64 = 256 * 1024 * 1024;
/// 公钥登记表（`runtime/trust.json`），一次添加长期有效。
const TRUST_FILE: &str = "trust.json";
/// 信任表结构版本；旧文件缺字段按 v1 读，未来版本拒绝。
const TRUST_SCHEMA_VERSION: u32 = 1;
const STAGING_PREFIX: &str = ".staging-";
const INSTALL_FILE: &str = "install.json";

/* ------------------------------- DTO ------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedKeyDto {
    pub id: String,
    pub public_key: String,
    pub added_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrustDoc {
    /// 旧文件无此字段（按 v1 处理）；高于本机版本时拒绝读取，不把未知信任表当空表。
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    keys: Vec<TrustedKeyDto>,
}

/// 读取信任表：缺失 = 空表；旧版缺版本号归一到当前版；未来版本 fail-closed。
fn load_trust_doc(layout: &paths::LauncherLayout) -> LauncherResult<TrustDoc> {
    let path = trust_path(layout);
    let Some(mut doc) = store::read_json::<TrustDoc>(&path, "运行时公钥表")? else {
        return Ok(TrustDoc::default());
    };
    if doc.schema_version > TRUST_SCHEMA_VERSION {
        return Err(LauncherErrorDto::new(
            ErrorCode::SchemaUnsupported,
            "运行时信任表版本高于本应用支持的版本，请升级应用",
        )
        .detail(format!(
            "{}：schemaVersion={}（本机支持 {}）",
            path.display(),
            doc.schema_version,
            TRUST_SCHEMA_VERSION
        )));
    }
    doc.schema_version = TRUST_SCHEMA_VERSION;
    Ok(doc)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallDoc {
    id: String,
    version: String,
    installed_at: String,
    /// 安装来源包的 SHA-256（诊断与"同一个包再装一次"的幂等判据）。
    source_sha256: String,
    signer: String,
}

/// 装好的运行时（`launcher_runtime_list` 的元素）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledRuntimeDto {
    pub id: String,
    pub version: String,
    pub kind: String,
    pub entry: String,
    pub capabilities: RuntimeCapabilities,
    pub path: String,
    /// 入口在 + 依赖满足（JDK 主版本够）才为真。
    pub available: bool,
    /// 不可用 / 值得提示的原因（人话，一条一句）。
    pub issues: Vec<String>,
    pub installed_at: String,
    /// 安装目录占用字节（递归求和；读不动的条目跳过）。
    pub size_bytes: u64,
    /// 签名者 id（安装记录里的信任公钥 id；旧安装记录为空串）。
    pub signer: String,
    /// 来源安装包 SHA-256（旧安装记录为空串）。
    pub source_sha256: String,
}

/* ------------------------------- 信任表 ------------------------------- */

fn trust_path(layout: &paths::LauncherLayout) -> PathBuf {
    layout.runtime_dir().join(TRUST_FILE)
}

pub fn trusted_keys(layout: &paths::LauncherLayout) -> LauncherResult<Vec<TrustedKeyDto>> {
    Ok(load_trust_doc(layout)?.keys)
}

/// 添加一次公钥（64 hex 字节 = 32 字节 Ed25519 公钥）。重复添加视作已存在。
pub fn add_trusted_key(
    layout: &paths::LauncherLayout,
    public_key: &str,
) -> LauncherResult<TrustedKeyDto> {
    let normalized = public_key.trim().to_ascii_lowercase();
    let bytes = hex::decode(&normalized).map_err(|_| {
        LauncherErrorDto::new(ErrorCode::TrustRequired, "公钥不是合法的十六进制串")
            .detail(format!("len={}", normalized.len()))
    })?;
    if bytes.len() != 32 {
        return Err(
            LauncherErrorDto::new(ErrorCode::TrustRequired, "公钥长度必须是 32 字节")
                .detail(format!("len={}", bytes.len())),
        );
    }
    ed25519_dalek::VerifyingKey::from_bytes(&<[u8; 32]>::try_from(bytes.as_slice()).unwrap())
        .map_err(|err| {
            LauncherErrorDto::new(ErrorCode::TrustRequired, "公钥不是合法的 Ed25519 点")
                .detail(err.to_string())
        })?;

    layout.ensure_root()?;
    let mut doc = load_trust_doc(layout)?;
    if let Some(existing) = doc
        .keys
        .iter()
        .find(|key| key.public_key.eq_ignore_ascii_case(&normalized))
    {
        return Ok(existing.clone());
    }
    let id = format!("key-{}", &normalized[..16]);
    let added = TrustedKeyDto {
        id,
        public_key: normalized,
        added_at: crate::engine::iso_now(),
    };
    doc.keys.push(added.clone());
    store::write_json(&trust_path(layout), &doc)?;
    Ok(added)
}

/* ------------------------------- 验签 ------------------------------- */

struct Candidate {
    bytes: Vec<u8>,
    signature: Vec<u8>,
}

/// 读 `runtime.json` + `runtime.sig`（都不进内存以外的地方）。
fn read_manifest(archive_path: &Path) -> LauncherResult<Candidate> {
    let file = std::fs::File::open(archive_path)
        .map_err(|err| io_failure("打开运行时包", archive_path, &err))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包不是有效的 ZIP")
            .detail(err.to_string())
    })?;
    if zip.len() > MAX_ENTRIES {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveLimit, "运行时包条目过多")
                .detail(format!("entries={} limit={MAX_ENTRIES}", zip.len())),
        );
    }
    let mut manifest = None;
    let mut signature = None;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(|err| {
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包条目不可读")
                .detail(err.to_string())
        })?;
        let Some(name) = entry.enclosed_name() else {
            return Err(
                LauncherErrorDto::new(ErrorCode::PathEscape, "运行时包里有逃逸条目")
                    .detail(entry.name().to_string()),
            );
        };
        let name = name.to_string_lossy().replace('\\', "/");
        match name.as_str() {
            MANIFEST_NAME => {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).map_err(|err| {
                    LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "清单读不出来")
                        .detail(err.to_string())
                })?;
                manifest = Some(bytes);
            }
            SIGNATURE_NAME => {
                let mut text = String::new();
                entry.read_to_string(&mut text).map_err(|err| {
                    LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "签名文件读不出来")
                        .detail(err.to_string())
                })?;
                signature = Some(text);
            }
            _ => {}
        }
    }
    let manifest = manifest.ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包缺少 runtime.json")
            .detail(archive_path.display().to_string())
    })?;
    let signature = signature.ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::TrustRequired, "运行时包没有签名")
            .detail(archive_path.display().to_string())
    })?;
    let signature = hex::decode(signature.trim())
        .map_err(|_| LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "签名不是十六进制串"))?;
    Ok(Candidate {
        bytes: manifest,
        signature,
    })
}

/// 清单自检：形状、相对路径、入口必须在 `files[]` 里、参数模板只认已声明的占位符。
fn manifest_problem(package: &RuntimePackage) -> Option<String> {
    if package.schema_version != RUNTIME_PKG_SCHEMA {
        return Some(format!(
            "schemaVersion 只认 {RUNTIME_PKG_SCHEMA}，读到 {}",
            package.schema_version
        ));
    }
    if !paths::valid_component(&package.id) {
        return Some(format!("运行时 id 形状非法：{}", package.id));
    }
    if !paths::valid_component(&package.version) {
        return Some(format!("运行时版本形状非法：{}", package.version));
    }
    if package.kind != "jar" && package.kind != "exe" {
        return Some(format!(
            "kind 只认 jar / exe / lib / framework，读到 {}",
            package.kind
        ));
    }
    if package.files.is_empty() {
        return Some("files 不能为空".to_string());
    }
    let mut seen = BTreeMap::new();
    for file in &package.files {
        match paths::normalize_relative(&file.path) {
            Ok(path) => {
                if path.is_empty() {
                    return Some("files[].path 不能为空".to_string());
                }
            }
            Err(err) => return Some(format!("files[].path 不可用：{}", err.message)),
        }
        if !is_sha256(&file.sha256) {
            return Some(format!("files[].sha256 形状非法：{}", file.path));
        }
        if file.size > MAX_ENTRY {
            return Some(format!("单文件超过上限：{}", file.path));
        }
        if seen.insert(file.path.clone(), file.size).is_some() {
            return Some(format!("files[].path 重复：{}", file.path));
        }
    }
    match paths::normalize_relative(&package.entry) {
        Ok(path) => {
            if seen.get(&path).is_none() {
                return Some(format!("入口不在 files[] 里：{path}"));
            }
        }
        Err(err) => return Some(format!("entry 不可用：{}", err.message)),
    }
    for arg in &package.args {
        if arg.chars().any(|c| c.is_control()) {
            return Some(format!("参数模板含控制字符：{arg:?}"));
        }
        let mut rest = arg.as_str();
        while let Some(at) = rest.find('{') {
            let tail = &rest[at..];
            let end = match tail.find('}') {
                Some(end) => end,
                None => return Some(format!("参数模板占位符没闭合：{arg:?}")),
            };
            let token = &tail[..=end];
            if !PLACEHOLDERS.contains(&token) {
                return Some(format!("参数模板含未知占位符 {token}"));
            }
            rest = &tail[end + 1..];
        }
    }
    None
}

fn is_sha256(raw: &str) -> bool {
    raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit())
}

/// 参与验签的公钥集合：内置官方锚在前，本机登记的公钥在后。
fn verify_keys(layout: &paths::LauncherLayout) -> LauncherResult<Vec<signed::TrustedKey>> {
    let stored = trusted_keys(layout)?;
    let mut keys: Vec<signed::TrustedKey> = OFFICIAL_RUNTIME_KEYS
        .iter()
        .filter_map(|(id, hex_text)| signed::TrustedKey::from_hex(id, hex_text))
        .collect();
    keys.extend(
        stored
            .iter()
            .filter_map(|key| signed::TrustedKey::from_hex(&key.id, &key.public_key)),
    );
    Ok(keys)
}

fn signature_problem(candidate: &Candidate, keys: &[signed::TrustedKey]) -> LauncherResult<String> {
    if keys.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::TrustRequired,
            "本机还没有登记任何运行时公钥",
        )
        .detail("请先添加发布者公钥（一次），之后的包自动校验".to_string()));
    }
    let signature = signed::signature_from_bytes(&candidate.signature)?;
    signed::verify(keys, &candidate.bytes, signature, "运行时包")
}

/// 校验一份独立保存的清单（`runtime.json` 字节 + `runtime.sig` 文本）：形状 → 签名。
///
/// 给已安装助手/运行时的读盘自检复用：不重读 200 MB 的包，也能确认盘上的清单确实由
/// 官方（或已登记）公钥签过，且随后可按其中的哈希核对关键载荷。
pub fn verify_manifest_bytes(
    layout: &paths::LauncherLayout,
    manifest: &[u8],
    signature_text: &str,
) -> LauncherResult<(RuntimePackage, String)> {
    let package: RuntimePackage = serde_json::from_slice(manifest).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "runtime.json 不是合法清单")
            .detail(err.to_string())
    })?;
    if let Some(problem) = manifest_problem(&package) {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时清单不可用").detail(problem),
        );
    }
    let total = package
        .files
        .iter()
        .try_fold(0u64, |sum, file| sum.checked_add(file.size));
    if total.is_none_or(|bytes| bytes > MAX_UNPACKED) {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveLimit, "运行时包解压后过大")
                .detail(format!("bytes={total:?} limit={MAX_UNPACKED}")),
        );
    }
    let signature = hex::decode(signature_text.trim())
        .map_err(|_| LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "签名不是十六进制串"))?;
    let keys = verify_keys(layout)?;
    let candidate = Candidate {
        bytes: manifest.to_vec(),
        signature,
    };
    let signer = signature_problem(&candidate, &keys)?;
    Ok((package, signer))
}

/// 完整校验（不落盘）：签名 → 清单自检 → 包内每个文件的大小与哈希 → 不许有多余条目。
///
/// 返回清单与签名者 id；调用方（安装）再用同一份 ZIP 写盘。
pub fn verify_archive(
    layout: &paths::LauncherLayout,
    archive_path: &Path,
) -> LauncherResult<(RuntimePackage, String)> {
    let candidate = read_manifest(archive_path)?;
    let package: RuntimePackage = serde_json::from_slice(&candidate.bytes).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "runtime.json 不是合法清单")
            .detail(err.to_string())
    })?;
    if let Some(problem) = manifest_problem(&package) {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时清单不可用").detail(problem),
        );
    }
    let keys = verify_keys(layout)?;
    let signer = signature_problem(&candidate, &keys)?;

    let file = std::fs::File::open(archive_path)
        .map_err(|err| io_failure("打开运行时包", archive_path, &err))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包不是有效的 ZIP")
            .detail(err.to_string())
    })?;
    let mut declared: BTreeMap<&str, &RuntimeFile> = package
        .files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    let mut total = 0u64;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(|err| {
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包条目不可读")
                .detail(err.to_string())
        })?;
        let Some(name) = entry.enclosed_name() else {
            return Err(
                LauncherErrorDto::new(ErrorCode::PathEscape, "运行时包里有逃逸条目")
                    .detail(entry.name().to_string()),
            );
        };
        let name = name.to_string_lossy().replace('\\', "/");
        if name == MANIFEST_NAME || name == SIGNATURE_NAME || name.ends_with('/') {
            continue;
        }
        let Some(expected) = declared.remove(name.as_str()) else {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "运行时包里有清单没写的文件",
            )
            .detail(name));
        };
        if entry.size() != expected.size {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "运行时包文件大小与清单不符",
            )
            .detail(format!(
                "{name}：清单 {} / 实际 {}",
                expected.size,
                entry.size()
            )));
        }
        total += expected.size;
        if total > MAX_UNPACKED {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveLimit, "运行时包解压后过大")
                    .detail(format!("bytes={total} limit={MAX_UNPACKED}")),
            );
        }
        let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = entry.read(&mut buffer).map_err(|err| {
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包条目读取失败")
                    .detail(format!("{name}：{err}"))
            })?;
            if read == 0 {
                break;
            }
            sha2::Digest::update(&mut hasher, &buffer[..read]);
        }
        let digest = hex::encode(sha2::Digest::finalize(hasher));
        if !digest.eq_ignore_ascii_case(&expected.sha256) {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "运行时包文件哈希与清单不符",
            )
            .detail(format!("{name}：清单 {} / 实际 {digest}", expected.sha256)));
        }
    }
    if let Some((missing, _)) = declared.into_iter().next() {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包缺少清单里的文件")
                .detail(missing.to_string()),
        );
    }
    Ok((package, signer))
}

/* ------------------------------- 安装 ------------------------------- */

fn runtime_root(
    layout: &paths::LauncherLayout,
    id: &str,
    version: &str,
) -> LauncherResult<PathBuf> {
    if !paths::valid_component(id) || !paths::valid_component(version) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "运行时 id / 版本形状非法")
                .detail(format!("{id}@{version}")),
        );
    }
    Ok(layout.runtime_dir().join(id).join(version))
}

/// 安装：校验通过后才写盘；写暂存 → 逐文件落盘 → 校验入口 → 整目录改名。
pub fn install(
    layout: &paths::LauncherLayout,
    archive_path: &Path,
) -> LauncherResult<InstalledRuntimeDto> {
    let (package, signer) = verify_archive(layout, archive_path)?;
    let target = runtime_root(layout, &package.id, &package.version)?;
    let source_sha256 = trust::sha256_file(archive_path)?.sha256;
    if target.join(MANIFEST_NAME).is_file() {
        // 同一个包再装一次是幂等，不是错误。
        return probe(layout, &package.id, &package.version);
    }

    let staging = layout.runtime_dir().join(format!(
        "{STAGING_PREFIX}{}-{}",
        package.id, package.version
    ));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|err| io_failure("清理运行时暂存", &staging, &err))?;
    }
    std::fs::create_dir_all(&staging)
        .map_err(|err| io_failure("创建运行时暂存", &staging, &err))?;

    let outcome = (|| -> LauncherResult<()> {
        let file = std::fs::File::open(archive_path)
            .map_err(|err| io_failure("打开运行时包", archive_path, &err))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|err| {
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包不是有效的 ZIP")
                .detail(err.to_string())
        })?;
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).map_err(|err| {
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包条目不可读")
                    .detail(err.to_string())
            })?;
            let Some(name) = entry.enclosed_name() else {
                return Err(
                    LauncherErrorDto::new(ErrorCode::PathEscape, "运行时包里有逃逸条目")
                        .detail(entry.name().to_string()),
                );
            };
            let relative = name.to_string_lossy().replace('\\', "/");
            if relative.ends_with('/') {
                continue;
            }
            if relative != MANIFEST_NAME && relative != SIGNATURE_NAME {
                let known = package.files.iter().any(|f| f.path == relative);
                if !known {
                    return Err(LauncherErrorDto::new(
                        ErrorCode::ArchiveInvalid,
                        "运行时包里有清单没写的文件",
                    )
                    .detail(relative));
                }
            }
            let mut bytes = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut bytes).map_err(|err| {
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包条目读取失败")
                    .detail(format!("{relative}：{err}"))
            })?;
            let path = paths::resolve_relative(&staging, &relative)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| io_failure("创建运行时目录", parent, &err))?;
            }
            store::atomic_write(&path, &bytes)?;
        }
        let entry_path = paths::resolve_relative(&staging, package.entry_relative())?;
        if !entry_path.is_file() {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时入口文件没有落盘")
                    .detail(entry_path.display().to_string()),
            );
        }
        let install_doc = InstallDoc {
            id: package.id.clone(),
            version: package.version.clone(),
            installed_at: crate::engine::iso_now(),
            source_sha256,
            signer,
        };
        store::write_json(&staging.join(INSTALL_FILE), &install_doc)?;
        Ok(())
    })();

    if let Err(err) = outcome {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }

    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| io_failure("创建运行时目录", parent, &err))?;
    }
    if target.exists() {
        std::fs::remove_dir_all(&target)
            .map_err(|err| io_failure("覆盖旧运行时", &target, &err))?;
    }
    std::fs::rename(&staging, &target).map_err(|err| {
        let _ = std::fs::remove_dir_all(&staging);
        io_failure("提交运行时目录", &target, &err)
    })?;
    probe(layout, &package.id, &package.version)
}

/* ------------------------------- 读盘 ------------------------------- */

fn read_package(dir: &Path) -> Option<RuntimePackage> {
    let bytes = std::fs::read(dir.join(MANIFEST_NAME)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// 找到可用的 `java.exe`：先 `JAVA_HOME/bin`，再 `PATH`；**不执行**任何东西。
pub fn java_executable() -> Option<PathBuf> {
    if let Ok(home) = std::env::var("JAVA_HOME") {
        let java = Path::new(&home).join("bin").join("java.exe");
        if java.is_file() {
            return Some(java);
        }
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join("java.exe"))
        .find(|java| java.is_file())
}

/// 需要 JDK 时本机缺什么（`None` = 满足或无法判定版本）。
///
/// 版本从 JDK 根目录的 `release` 文件（`JAVA_VERSION="17.0.2"`）静态读取，不 spawn `java -version`。
/// 读不到 `release`（例如系统目录里的 java 转发器）时不拦——宁可漏判也不误拦。
pub fn jdk_requirement_issue(min_version: Option<&str>) -> Option<String> {
    let Some(java) = java_executable() else {
        return Some(match min_version {
            Some(min) => format!("需要 JDK {min} 或更高版本（本机没找到 java）"),
            None => "需要 JDK（本机没找到 java）".to_string(),
        });
    };
    let min = min_version?;
    let need = min
        .trim()
        .split('.')
        .next()
        .and_then(|part| part.parse::<u32>().ok())?;
    match jdk_major_of(&java) {
        Some(have) if have < need => Some(format!("需要 JDK {min} 或更高版本（本机是 {have}）")),
        _ => None,
    }
}

fn jdk_major_of(java_exe: &Path) -> Option<u32> {
    let home = java_exe.parent()?.parent()?;
    let release = std::fs::read_to_string(home.join("release")).ok()?;
    for line in release.lines() {
        if let Some(rest) = line.strip_prefix("JAVA_VERSION=") {
            return parse_java_major(rest.trim().trim_matches('"'));
        }
    }
    None
}

fn parse_java_major(version: &str) -> Option<u32> {
    let mut parts = version.split(['.', '-', '+']);
    let first = parts.next()?;
    if first == "1" {
        return parts.next()?.parse().ok();
    }
    first.parse().ok()
}

fn evaluate(dir: &Path, package: &RuntimePackage) -> (bool, Vec<String>) {
    let mut issues = Vec::new();
    let entry = dir.join(
        package
            .entry_relative()
            .replace('/', std::path::MAIN_SEPARATOR_STR),
    );
    if !entry.is_file() {
        issues.push("入口文件缺失，建议重新安装这个运行时".to_string());
    }
    if package.kind == "jar" {
        if let Some(issue) = jdk_requirement_issue(package.requires.jdk.as_deref()) {
            issues.push(issue);
        }
    }
    // 进程内包能装、能校验、能回滚，但**本机承载器**是另一回事：如实标不可用。
    if package.host_kind() == RuntimeHostKind::InProcess
        && !crate::platform::caps::current().inprocess_host
    {
        issues.push("本机还不能承载进程内运行时（缺加载器 / 画面面 / 输入转发）".to_string());
    }
    let available = issues.is_empty();
    (available, issues)
}

pub fn probe(
    layout: &paths::LauncherLayout,
    id: &str,
    version: &str,
) -> LauncherResult<InstalledRuntimeDto> {
    let dir = runtime_root(layout, id, version)?;
    let package = read_package(&dir).ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::RuntimeMissing, "这个运行时没有安装")
            .detail(format!("{id}@{version}：{}", dir.display()))
    })?;
    let (available, issues) = evaluate(&dir, &package);
    let install_doc = store::read_json::<InstallDoc>(&dir.join(INSTALL_FILE), "运行时安装记录")?;
    let installed_at = install_doc
        .as_ref()
        .map(|doc| doc.installed_at.clone())
        .unwrap_or_default();
    let signer = install_doc
        .as_ref()
        .map(|doc| doc.signer.clone())
        .unwrap_or_default();
    let source_sha256 = install_doc
        .as_ref()
        .map(|doc| doc.source_sha256.clone())
        .unwrap_or_default();
    Ok(InstalledRuntimeDto {
        id: package.id.clone(),
        version: package.version.clone(),
        kind: package.kind.clone(),
        entry: package.entry.clone(),
        capabilities: package.capabilities,
        path: dir.display().to_string(),
        available,
        issues,
        installed_at,
        size_bytes: dir_size(&dir),
        signer,
        source_sha256,
    })
}

/// 递归求和安装目录字节；读不动的条目跳过（目录由启动器自己写，失败只影响大小展示）。
fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            total = total.saturating_add(dir_size(&entry.path()));
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// 浅层枚举 `runtime/<id>/<version>` 两层目录（不读清单、不递归安装内容）。
fn installed_version_pairs(layout: &paths::LauncherLayout) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let Ok(ids) = std::fs::read_dir(layout.runtime_dir()) else {
        return pairs;
    };
    for id_entry in ids.flatten() {
        let name = id_entry.file_name().to_string_lossy().to_string();
        if !id_entry.path().is_dir() || name.starts_with('.') || !paths::valid_component(&name) {
            continue;
        }
        let Ok(versions) = std::fs::read_dir(id_entry.path()) else {
            continue;
        };
        for version_entry in versions.flatten() {
            let version = version_entry.file_name().to_string_lossy().to_string();
            if !version_entry.path().is_dir() || !paths::valid_component(&version) {
                continue;
            }
            pairs.push((name.clone(), version));
        }
    }
    pairs.sort();
    pairs
}

/// 已安装的全部运行时（按 id、版本排序；坏记录跳过，不影响其它条目）。
pub fn list(layout: &paths::LauncherLayout) -> Vec<InstalledRuntimeDto> {
    let mut out = Vec::new();
    for (id, version) in installed_version_pairs(layout) {
        if let Ok(dto) = probe(layout, &id, &version) {
            out.push(dto);
        }
    }
    out
}

/// 官方运行时包地址（固定表，不在表内就没有官方分发）。
fn official_package_url(id: &str, version: &str) -> Option<String> {
    OFFICIAL_RUNTIME_PACKAGES
        .iter()
        .find(|(pkg_id, pkg_version, _, _)| *pkg_id == id && *pkg_version == version)
        .map(|(_, _, tag, asset)| format!("{OFFICIAL_RELEASE_BASE}/{tag}/{asset}"))
}

/// 确保官方运行时包在装：已装直接探测返回，缺失则从固定 Release 地址下载、
/// 走同一套验签/哈希/暂存安装（`DESIGN.md` §9.3）。
///
/// 调用方是安装流水线与设置页动作；启动首帧路径不调用它（启动不联网）。
pub fn install_official(
    layout: &paths::LauncherLayout,
    id: &str,
    version: &str,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<InstalledRuntimeDto> {
    if !paths::valid_component(id) || !paths::valid_component(version) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "运行时 id / 版本形状非法")
                .detail(format!("{id}@{version}")),
        );
    }
    let runtime_ref = RuntimeRef {
        id: id.to_string(),
        version: version.to_string(),
        channel: "installed".to_string(),
    };
    if resolve_installed(layout, &runtime_ref).is_ok() {
        return probe(layout, id, version);
    }
    let url = official_package_url(id, version).ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::RuntimeMissing, "没有官方分发的运行时包")
            .detail(format!("{id}@{version}"))
    })?;
    layout.ensure_root()?;
    let archive = layout
        .runtime_dir()
        .join(format!(".official-{id}-{version}.zip"));
    // 上次下完并通过验签、但安装阶段失败/退出：复用本地包，别让玩家重下 200 MB。
    if archive.is_file() {
        if verify_archive(layout, &archive).is_ok() {
            let result = install(layout, &archive);
            if result.is_ok() {
                let _ = std::fs::remove_file(&archive);
            }
            return result;
        }
        let _ = std::fs::remove_file(&archive);
    }
    let client = crate::engine::install::client()?;
    tauri::async_runtime::block_on(crate::engine::download::download(
        &client, &url, &archive, None, cancel, progress,
    ))?;
    let result = install(layout, &archive);
    if result.is_ok() {
        let _ = std::fs::remove_file(&archive);
    }
    result
}

/// 卸载一个版本；目录名先过形状闸，不允许带 `..`。
pub fn remove(layout: &paths::LauncherLayout, id: &str, version: &str) -> LauncherResult<()> {
    let dir = runtime_root(layout, id, version)?;
    if !dir.is_dir() {
        return Err(
            LauncherErrorDto::new(ErrorCode::RuntimeMissing, "这个运行时没有安装")
                .detail(format!("{id}@{version}")),
        );
    }
    std::fs::remove_dir_all(&dir).map_err(|err| io_failure("删除运行时", &dir, &err))?;
    if let Some(parent) = dir.parent() {
        if std::fs::read_dir(parent)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false)
        {
            let _ = std::fs::remove_dir(parent);
        }
    }
    Ok(())
}

/// 宿主自己用的"这个实例要的运行时在不在"。`process` 用它做启动前判定。
pub fn resolve_installed(
    layout: &paths::LauncherLayout,
    runtime: &crate::core::runtime::RuntimeRef,
) -> LauncherResult<(RuntimePackage, PathBuf)> {
    let version = if runtime.version.is_empty() {
        latest_version(layout, &runtime.id)?
    } else {
        runtime.version.clone()
    };
    let dir = runtime_root(layout, &runtime.id, &version)?;
    let package =
        read_package(&dir).ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::RuntimeMissing, "实例要的运行时没有安装")
                .detail(format!("{}@{}：{}", runtime.id, version, dir.display()))
        })?;
    Ok((package, dir))
}

fn latest_version(layout: &paths::LauncherLayout, id: &str) -> LauncherResult<String> {
    let dir = layout.runtime_dir().join(id);
    let mut versions: Vec<String> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .filter(|name| !name.starts_with('.') && paths::valid_component(name))
                .collect()
        })
        .unwrap_or_default();
    versions.sort();
    versions.pop().ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::RuntimeMissing, "这个运行时一个版本都没装")
            .detail(format!("runtimeId={id}：{}", dir.display()))
    })
}

/// 组合根调用：把已安装的运行时全部登记进引擎注册表。
///
/// 只用"能读到清单"的目录；坏安装跳过并留日志，不阻断启动。
pub fn register_installed(layout: &paths::LauncherLayout) -> usize {
    let mut count = 0;
    // 启动登记只需要 manifest 与驱动根：浅层枚举后直接 resolve_installed。
    // 不能走 list()/probe()——probe 内的 dir_size 会递归求和整个运行时目录，
    // 而登记路径根本不用 size（size 只服务运行时管理 UI 的 IPC DTO）。
    for (id, version) in installed_version_pairs(layout) {
        let runtime = crate::core::runtime::RuntimeRef {
            id,
            version,
            channel: "installed".to_string(),
        };
        match resolve_installed(layout, &runtime) {
            Ok((package, root)) => {
                super::register(Arc::new(super::ExternalRuntimeDriver::new(package, root)));
                count += 1;
            }
            Err(err) => {
                eprintln!("[launcher] 运行时 {} 登记跳过：{}", runtime.id, err.message);
            }
        }
    }
    count
}

/// 内部工具：给测试与诊断用的错误构造（避免各处在 `internal` 里拼字符串）。
#[allow(dead_code)]
pub(crate) fn broken(message: &str, detail: String) -> LauncherErrorDto {
    internal(message).detail(detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::runtime_pkg::RuntimeFile;
    use ed25519_dalek::{Signer, SigningKey};
    use std::io::Write;

    fn temp_layout(tag: &str) -> paths::LauncherLayout {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "baka-runtime-{tag}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = paths::LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();
        layout
    }

    fn temp_zip(tag: &str) -> PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "baka-runtime-{tag}-{}-{unique}.zip",
            std::process::id()
        ))
    }

    fn signing_key() -> SigningKey {
        // 固定种子：测试不需要随机，也不需要真随机数源。
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn build_package(tag: &str, tamper_payload: bool, tamper_manifest: bool) -> PathBuf {
        let payload = b"print 1".to_vec();
        let manifest = serde_json::json!({
            "schemaVersion": 1,
            "id": "kotera",
            "version": "0.4.2",
            "kind": "jar",
            "entry": "kotera-host.jar",
            "args": ["-jar", "{entry}", "{gameRoot}"],
            "capabilities": { "nativeMods": true, "sidecarSaves": true, "displayList": true, "compiledCache": false },
            "files": [{
                "path": "kotera-host.jar",
                "sha256": crate::engine::trust::sha256_bytes(&payload),
                "size": payload.len(),
            }],
            "requires": { "jdk": "17" }
        });
        // 签名必须覆盖**原始**字节：篡改只改写进 zip 的那份，否则测的是"自己签自己"。
        let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
        let signature = signing_key().sign(&bytes);
        let stored = if tamper_manifest {
            let mut tampered = bytes.clone();
            tampered.push(b'\n');
            tampered
        } else {
            bytes.clone()
        };
        let path = temp_zip(tag);
        let file = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(MANIFEST_NAME, options).unwrap();
        zip.write_all(&stored).unwrap();
        zip.start_file(SIGNATURE_NAME, options).unwrap();
        zip.write_all(hex::encode(signature.to_bytes()).as_bytes())
            .unwrap();
        zip.start_file("kotera-host.jar", options).unwrap();
        zip.write_all(if tamper_payload { b"print 2" } else { &payload })
            .unwrap();
        zip.finish().unwrap();
        path
    }

    /// 风险：没登记公钥就把包装进去，等于绕过整条签名字段。
    #[test]
    fn unknown_key_is_refused_and_stored_key_enables_install() {
        let layout = temp_layout("trust");
        let archive = build_package("trust", false, false);
        let err = install(&layout, &archive).expect_err("没公钥必须拒");
        assert_eq!(
            err.code,
            ErrorCode::TrustRequired.as_str(),
            "{}",
            err.message
        );

        add_trusted_key(
            &layout,
            &hex::encode(signing_key().verifying_key().to_bytes()),
        )
        .expect("登记公钥");
        let dto = install(&layout, &archive).expect("装了");
        assert_eq!(dto.id, "kotera");
        assert_eq!(dto.version, "0.4.2");
        assert!(dto.path.ends_with("kotera\\0.4.2") || dto.path.ends_with("kotera/0.4.2"));
        assert_eq!(list(&layout).len(), 1);

        // 幂等：再装一次不报错、也不产生第二份。
        install(&layout, &archive).expect("重复安装是幂等");
        assert_eq!(list(&layout).len(), 1);

        remove(&layout, "kotera", "0.4.2").expect("卸载");
        assert!(list(&layout).is_empty());
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：runtime/trust.json 无 schemaVersion，未来版本被当空表，未知信任公钥可能被静默接受或覆盖。
    #[test]
    fn trust_doc_future_rejected_and_legacy_version_stamped_on_add() {
        let layout = temp_layout("trust-schema");
        let trust_file = trust_path(&layout);
        std::fs::create_dir_all(trust_file.parent().unwrap()).unwrap();

        // 未来版本：读取与添加都必须拒绝，文件原文保留，不能降级覆盖。
        std::fs::write(&trust_file, r#"{"schemaVersion":99,"keys":[]}"#).unwrap();
        let err = trusted_keys(&layout).expect_err("未来信任表必须拒绝");
        assert_eq!(err.code, ErrorCode::SchemaUnsupported.as_str());
        let add_err = add_trusted_key(
            &layout,
            &hex::encode(signing_key().verifying_key().to_bytes()),
        )
        .expect_err("未来信任表下添加公钥也必须拒绝");
        assert_eq!(add_err.code, ErrorCode::SchemaUnsupported.as_str());
        assert!(std::fs::read_to_string(&trust_file)
            .unwrap()
            .contains("\"schemaVersion\":99"));

        // 旧版无版本号：读为空表，添加后盖章当前版本且公钥落盘。
        std::fs::write(&trust_file, r#"{"keys":[]}"#).unwrap();
        assert!(trusted_keys(&layout).unwrap().is_empty());
        add_trusted_key(
            &layout,
            &hex::encode(signing_key().verifying_key().to_bytes()),
        )
        .unwrap();
        let raw = std::fs::read_to_string(&trust_file).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            doc["schemaVersion"],
            serde_json::json!(TRUST_SCHEMA_VERSION)
        );
        assert_eq!(doc["keys"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：清单被改一字节还被接受，签名就白做了。
    #[test]
    fn tampered_manifest_breaks_signature() {
        let layout = temp_layout("sig");
        add_trusted_key(
            &layout,
            &hex::encode(signing_key().verifying_key().to_bytes()),
        )
        .unwrap();
        let archive = build_package("sig", false, true);
        let err = verify_archive(&layout, &archive).expect_err("改过清单必须拒");
        assert_eq!(
            err.code,
            ErrorCode::TrustRequired.as_str(),
            "{}",
            err.message
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：包里换了内容但清单没换，哈希校验必须抓出来。
    #[test]
    fn tampered_payload_is_caught_by_hash() {
        let layout = temp_layout("hash");
        add_trusted_key(
            &layout,
            &hex::encode(signing_key().verifying_key().to_bytes()),
        )
        .unwrap();
        let archive = build_package("hash", true, false);
        let err = verify_archive(&layout, &archive).expect_err("改过载荷必须拒");
        assert_eq!(
            err.code,
            ErrorCode::ArchiveInvalid.as_str(),
            "{}",
            err.message
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：官方发行的运行时包没被内置信任锚接受，EraUma 安装会卡在「准备运行环境」。
    #[test]
    #[ignore = "需要真实签名运行时包：BAKA_SMOKE_RUNTIME_ARCHIVE"]
    fn smoke_real_official_runtime_package_verifies() {
        let path = std::env::var("BAKA_SMOKE_RUNTIME_ARCHIVE")
            .expect("缺少 BAKA_SMOKE_RUNTIME_ARCHIVE（签名运行时包 ZIP 路径）");
        let layout = temp_layout("official-smoke");
        let (package, signer) =
            verify_archive(&layout, Path::new(&path)).expect("内置官方信任锚必须接受官方运行时包");
        assert_eq!(package.id, "era-electron");
        assert_eq!(package.version, "5.1.0");
        assert_eq!(package.entry, "era-electron.exe");
        assert_eq!(signer, "baka-launcher-official");
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：清单里写绝对路径或 `..`，安装时把文件写到运行时目录外。
    #[test]
    fn manifest_paths_must_stay_relative() {
        let mut package = RuntimePackage {
            schema_version: 1,
            id: "kotera".to_string(),
            version: "0.4.2".to_string(),
            kind: "jar".to_string(),
            entry: "../escape.jar".to_string(),
            args: Vec::new(),
            capabilities: Default::default(),
            files: vec![RuntimeFile {
                path: "../escape.jar".to_string(),
                sha256: "0".repeat(64),
                size: 1,
            }],
            requires: Default::default(),
        };
        assert!(manifest_problem(&package).is_some(), "逃逸入口必须拒");
        package.entry = "ok.jar".to_string();
        package.files[0].path = "ok.jar".to_string();
        assert!(manifest_problem(&package).is_none(), "正常清单必须过");
        package.args = vec!["-jar".to_string(), "{unknown}".to_string()];
        assert!(manifest_problem(&package).is_some(), "未知占位符必须拒");
    }

    // 风险：JDK 版本解析把 1.8 当主版本 1 或把带构建号的版本判成不满足，
    // 会让装了正确 JDK 的机器被误拦（或反过来放行过旧 JDK）。
    #[test]
    fn parses_java_major_versions() {
        assert_eq!(parse_java_major("17.0.2"), Some(17));
        assert_eq!(parse_java_major("1.8.0_392"), Some(8));
        assert_eq!(parse_java_major("25.0.5.1+2"), Some(25));
        assert_eq!(parse_java_major("21-ea"), Some(21));
        assert_eq!(parse_java_major("bogus"), None);
    }
}
