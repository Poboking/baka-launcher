//! 前端资源热更：内嵌 dist 兜底 + 数据根签名资源包（`webview-assets/`）。
//!
//! 红线：指针缺失/损坏、版本目录缺失、入口缺失、清单或签名校验失败，
//! 启动解析一律回落内嵌 dist（[`resolve_active`] 永不返回 `Err`），白屏即返工。
//!
//! 包格式：zip（扁平根）+ `assets-manifest.json`（每文件 BLAKE3 + 总树哈希）
//! + `assets-manifest.sig`（ed25519，复用 [`crate::engine::signed`]）。
//! 安装先全量校验、解压到暂存目录，再原子切换版本目录与 `current.json` 指针；
//! 上一版目录保留，`launcher_assets_rollback` 交换指针即可回滚。

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::error::{io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths;
use crate::engine::signed::{self, TrustedKey};
use crate::engine::store;

pub const ASSETS_DIR: &str = "webview-assets";
pub const POINTER_FILE: &str = "current.json";
/// 包内清单文件名（同时落进版本目录供启动期复核）。
pub const MANIFEST_FILE: &str = "assets-manifest.json";
pub const SIGNATURE_FILE: &str = "assets-manifest.sig";
pub const TRUST_FILE: &str = "trusted-keys.json";
/// 官方前端资源签名信任锚（与发布流水线 `BAKA_ASSETS_SIGNER` / `BAKA_ASSETS_SIGNING_KEY`
/// 对应）。启动时由 [`ensure_builtin_trust`] 幂等写入数据根 `trusted-keys.json`，
/// 让每个安装实例开箱即可接收官方签名热更包；信任模型仍是 fail-closed，只信列出的公钥。
pub const BUILTIN_TRUST_KEYS: &[(&str, &str)] = &[(
    "baka-official",
    "7f2522e91a08631b97dcf360c9f43f6e828ec473f073e67f083e2d50f7fe8e0a",
)];
/// 入口文件；缺失即视为该版本不可用。
pub const ENTRY_FILE: &str = "index.html";

/// 持久化元数据版本；字段语义变化必须升版 + 迁移。
pub const SCHEMA_VERSION: u32 = 1;

/// 清单字节上限（安装侧读取闸；打包侧产出的清单远小于此）。
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// 单文件解压上限；打包器扫描 dist 时复用同一阈值，避免产出必被拒的包。
pub const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 10_000;

/// 前端资源里绝不允许出现的可执行/脚本扩展名（`.js`/`.mjs` 是前端本体，允许）。
/// 打包 bin 与运行时安装闸共用这一份黑名单，禁止两边各抄一份导致漂移。
pub const FORBIDDEN_EXT: &[&str] = &[
    "exe", "dll", "sys", "com", "scr", "cpl", "msi", "msp", "mst", "bat", "cmd", "ps1", "psm1",
    "vbs", "vbe", "wsf", "wsh", "hta", "lnk", "url", "jar", "msix", "appx",
];

/// `current.json`：当前生效版本 + 上一版（回滚用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetsPointer {
    pub schema_version: u32,
    pub current: Option<String>,
    pub previous: Option<String>,
    pub updated_at: Option<String>,
}

/// 包内清单：版本、总树哈希、逐文件哈希。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetManifest {
    pub schema_version: u32,
    pub version: String,
    pub tree_hash: String,
    pub files: Vec<AssetFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetFileEntry {
    pub path: String,
    pub blake3: String,
    pub size: u64,
}

/// `trusted-keys.json`：资源包签名信任锚（fail-closed，空清单 = 拒装）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetTrustDoc {
    pub schema_version: u32,
    #[serde(default)]
    pub keys: Vec<AssetTrustKey>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetTrustKey {
    pub id: String,
    pub public_key: String,
}

/// 命令面返回的资源状态。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetsState {
    /// `embedded`（内嵌 dist）或 `hot`（数据根热更版本）。
    pub source: String,
    pub active_version: Option<String>,
    pub current_version: Option<String>,
    pub previous_version: Option<String>,
    pub rollback_available: bool,
    pub assets_dir: String,
    /// 已下载落盘、待下次启动生效的版本；`None` 表示没有待重启的更新。
    /// 纯内存投影，不对应任何持久化字段（台账在 `auto-update.json`）。
    pub pending_version: Option<String>,
}

/// 安装结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallReport {
    pub version: String,
    pub signer: String,
    pub files: usize,
    pub bytes: u64,
    pub previous_version: Option<String>,
}

/// 启动解析结果（协议处理器也用它定位版本目录）。
#[derive(Debug, Clone)]
pub struct ActiveAssets {
    pub source: &'static str,
    pub version: Option<String>,
    pub dir: Option<PathBuf>,
}

pub fn assets_root(data_root: &Path) -> PathBuf {
    data_root.join(ASSETS_DIR)
}

fn pointer_path(root: &Path) -> PathBuf {
    root.join(POINTER_FILE)
}

fn trust_path(root: &Path) -> PathBuf {
    root.join(TRUST_FILE)
}

fn version_dir(root: &Path, version: &str) -> PathBuf {
    root.join(version)
}

/// 读指针；任何损坏/版本不符都返回 `None`（调用方按内嵌兜底）。
fn read_pointer(root: &Path) -> Option<AssetsPointer> {
    let bytes = std::fs::read(pointer_path(root)).ok()?;
    let pointer: AssetsPointer = serde_json::from_slice(&bytes).ok()?;
    if pointer.schema_version != SCHEMA_VERSION {
        return None;
    }
    Some(pointer)
}

fn write_pointer(root: &Path, pointer: &AssetsPointer) -> LauncherResult<()> {
    store::write_json(&pointer_path(root), pointer)
}

/// 加载资源包信任公钥；文件缺失 = 空清单（验签必失败，fail-closed）。
/// 入参为数据根，内部拼 `webview-assets/`。
pub fn load_trusted_keys(data_root: &Path) -> LauncherResult<Vec<TrustedKey>> {
    let root = assets_root(data_root);
    let doc = match store::read_json::<AssetTrustDoc>(&trust_path(&root), "前端资源信任清单")?
    {
        Some(doc) => doc,
        None => return Ok(Vec::new()),
    };
    if doc.schema_version != SCHEMA_VERSION {
        return Err(LauncherErrorDto::new(
            ErrorCode::TrustRequired,
            "前端资源信任清单版本不受支持",
        ));
    }
    Ok(doc
        .keys
        .iter()
        .filter_map(|key| TrustedKey::from_hex(&key.id, &key.public_key))
        .collect())
}

/// 确保数据根信任清单包含内置官方公钥：缺失/损坏重建、已有自定义公钥保留、重复调用幂等。
pub fn ensure_builtin_trust(data_root: &Path) -> LauncherResult<()> {
    let root = assets_root(data_root);
    std::fs::create_dir_all(&root).map_err(|e| io_failure("创建资源目录", &root, &e))?;
    let existing = store::read_json::<AssetTrustDoc>(&trust_path(&root), "前端资源信任清单")
        .ok()
        .flatten();
    let mut doc = match existing {
        Some(doc) if doc.schema_version == SCHEMA_VERSION => doc,
        _ => AssetTrustDoc {
            schema_version: SCHEMA_VERSION,
            keys: Vec::new(),
        },
    };
    let mut changed = false;
    for (id, public_key) in BUILTIN_TRUST_KEYS {
        match doc.keys.iter_mut().find(|key| key.id == *id) {
            Some(existing) => {
                if !existing.public_key.eq_ignore_ascii_case(public_key) {
                    existing.public_key = (*public_key).to_string();
                    changed = true;
                }
            }
            None => {
                doc.keys.push(AssetTrustKey {
                    id: (*id).to_string(),
                    public_key: (*public_key).to_string(),
                });
                changed = true;
            }
        }
    }
    if changed {
        store::write_json(&trust_path(&root), &doc)?;
    }
    Ok(())
}

/// 当前原生程序版本（`Cargo.toml` 的 version，由 `scripts/version.mjs sync` 与
/// `tauri.conf.json`、`package.json` 对齐）。
pub fn native_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// 资源包版本必须属于当前原生版本线：`<native>` 或 `<native>.<纯数字热修号>`
/// （如 `0.1.18`、`0.1.18.1`）。原生程序升级后，上一版本线留下的热更前端不再覆盖新内嵌
/// dist；指针推给别的原生版本线的热更包也不会被加载，避免新旧外壳与前端错配。
///
/// 边界必须按 `.` 对齐：`0.1.18` 不能匹配 `0.1.180.1`；热修号只接受单一纯数字段。
pub fn hot_version_matches_native(resource_version: &str, native_version: &str) -> bool {
    if native_version.is_empty() {
        return false;
    }
    if resource_version == native_version {
        return true;
    }
    let Some(rest) = resource_version.strip_prefix(native_version) else {
        return false;
    };
    let Some(hotfix) = rest.strip_prefix('.') else {
        return false;
    };
    !hotfix.is_empty() && hotfix.bytes().all(|b| b.is_ascii_digit())
}

/// [`resolve_active`] 加原生版本线闸门：热更版本不属于 `native_version` 线时回落内嵌。
/// 生产启动路径与 `baka://` 协议入口都走这一个口径。
pub fn resolve_active_for_version(data_root: &Path, native_version: &str) -> ActiveAssets {
    let active = resolve_active(data_root);
    if active
        .version
        .as_deref()
        .is_some_and(|version| !hot_version_matches_native(version, native_version))
    {
        return ActiveAssets {
            source: "embedded",
            version: None,
            dir: None,
        };
    }
    active
}

/// 解析当前应加载的资源来源。**永不返回 `Err`**：任何异常都回落内嵌。
pub fn resolve_active(data_root: &Path) -> ActiveAssets {
    let root = assets_root(data_root);
    let embedded = ActiveAssets {
        source: "embedded",
        version: None,
        dir: None,
    };

    let Some(pointer) = read_pointer(&root) else {
        return embedded;
    };
    let Some(current) = pointer.current.filter(|v| paths::valid_component(v)) else {
        return embedded;
    };
    let dir = version_dir(&root, &current);
    if !dir.is_dir() || !dir.join(ENTRY_FILE).is_file() {
        return embedded;
    }
    // 启动期只做廉价的清单结构 + 签名复核；逐文件 BLAKE3 在安装时已全量校验。
    if !runtime_manifest_valid(data_root, &current, &dir) {
        return embedded;
    }

    ActiveAssets {
        source: "hot",
        version: Some(current),
        dir: Some(dir),
    }
}

fn runtime_manifest_valid(data_root: &Path, version: &str, dir: &Path) -> bool {
    let manifest_bytes = match std::fs::read(dir.join(MANIFEST_FILE)) {
        Ok(bytes) => bytes,
        Err(_) => return false,
    };
    let signature_bytes = match std::fs::read(dir.join(SIGNATURE_FILE)) {
        Ok(bytes) => bytes,
        Err(_) => return false,
    };
    let manifest: AssetManifest = match serde_json::from_slice(&manifest_bytes) {
        Ok(manifest) => manifest,
        Err(_) => return false,
    };
    if manifest.schema_version != SCHEMA_VERSION || manifest.version != version {
        return false;
    }
    let keys = match load_trusted_keys(data_root) {
        Ok(keys) => keys,
        Err(_) => return false,
    };
    let signature = match signed::signature_from_bytes(&signature_bytes) {
        Ok(signature) => signature,
        Err(_) => return false,
    };
    signed::verify(&keys, &manifest_bytes, signature, "前端资源包").is_ok()
}

/// 命令面状态：生效版本/来源/可回滚版本。
pub fn state(data_root: &Path) -> AssetsState {
    let root = assets_root(data_root);
    let active = resolve_active(data_root);
    state_from_active(data_root, &root, active)
}

/// 与 [`state`] 相同，但 `source`/`activeVersion` 走原生版本线闸门：
/// 热更目录不属于 `native_version` 线时如实报告 `embedded`，与启动期和 `baka://` 同口径。
pub fn state_for_version(data_root: &Path, native_version: &str) -> AssetsState {
    let root = assets_root(data_root);
    let active = resolve_active_for_version(data_root, native_version);
    state_from_active(data_root, &root, active)
}

fn state_from_active(data_root: &Path, root: &Path, active: ActiveAssets) -> AssetsState {
    let pointer = read_pointer(root);
    let current_version = pointer.as_ref().and_then(|p| p.current.clone());
    let previous_version = pointer.as_ref().and_then(|p| p.previous.clone());
    let rollback_available = previous_version.as_ref().is_some_and(|v| {
        if !paths::valid_component(v) {
            return false;
        }
        let dir = version_dir(root, v);
        dir.join(ENTRY_FILE).is_file() && runtime_manifest_valid(data_root, v, &dir)
    });

    AssetsState {
        source: active.source.to_string(),
        active_version: active.version,
        current_version,
        previous_version,
        rollback_available,
        assets_dir: root.display().to_string(),
        // 启动快照与台账比对在命令层完成（需要宿主持有的本次启动版本）；
        // 纯磁盘读路径不臆测待生效版本。
        pending_version: None,
    }
}

/// 校验并安装本地已下载的签名资源包，通过后原子切换指针。
/// 生产路径统一走 [`install_package_for_native_line`]；保留无闸门入口仅供测试夹具直接构造任意版本线。
#[cfg(test)]
pub fn install_package(
    data_root: &Path,
    package_path: &Path,
    keys: &[TrustedKey],
) -> LauncherResult<InstallReport> {
    install_package_inner(data_root, package_path, keys, None, None)
}

/// 与 [`install_package_for_native_line`] / [`install_package_for_version`] 共用同一验签安装实现，
/// 但要求包内清单版本必须等于 `expected_version`；远端热更通道用指针版本约束包版本，避免合法旧签名包被误装成降级。
pub fn install_package_for_version(
    data_root: &Path,
    package_path: &Path,
    keys: &[TrustedKey],
    expected_version: &str,
) -> LauncherResult<InstallReport> {
    install_package_inner(data_root, package_path, keys, Some(expected_version), None)
}

/// 手动安装本地资源包入口：除签名/哈希/路径闸外，还要求版本属于当前原生版本线，
/// 避免把别线前端装进指针、导致启动解析与界面状态错配。
pub fn install_package_for_native_line(
    data_root: &Path,
    package_path: &Path,
    keys: &[TrustedKey],
    native_version: &str,
) -> LauncherResult<InstallReport> {
    install_package_inner(data_root, package_path, keys, None, Some(native_version))
}

fn install_package_inner(
    data_root: &Path,
    package_path: &Path,
    keys: &[TrustedKey],
    expected_version: Option<&str>,
    native_version: Option<&str>,
) -> LauncherResult<InstallReport> {
    let root = assets_root(data_root);
    std::fs::create_dir_all(&root).map_err(|e| io_failure("创建资源目录", &root, &e))?;

    let file = std::fs::File::open(package_path)
        .map_err(|e| io_failure("打开资源包", package_path, &e))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| invalid("资源包不是有效的 ZIP").detail(e.to_string()))?;
    if zip.len() > MAX_ENTRIES {
        return Err(archive_limit("资源包条目过多"));
    }

    let manifest_bytes = read_embedded_entry(&mut zip, MANIFEST_FILE, package_path)?;
    let signature_bytes = read_embedded_entry(&mut zip, SIGNATURE_FILE, package_path)?;
    let signature = signed::signature_from_bytes(&signature_bytes)?;
    let signer = signed::verify(keys, &manifest_bytes, signature, "前端资源包")?;

    let manifest: AssetManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| invalid("资源清单无法解析").detail(e.to_string()))?;
    validate_manifest(&manifest)?;
    if let Some(expected) = expected_version {
        if manifest.version != expected {
            return Err(invalid("资源包版本与指针不符")
                .detail(format!("指针 {expected} / 包内 {}", manifest.version)));
        }
    }
    if let Some(native) = native_version {
        if !hot_version_matches_native(&manifest.version, native) {
            return Err(invalid("资源包版本不属于当前启动器版本").detail(format!(
                "资源包 {} / 当前原生 {}",
                manifest.version, native
            )));
        }
    }
    verify_tree_hash(&manifest)?;

    // 第一遍：逐条路径/扩展名/大小/哈希闸，全部不动盘。
    // 清单路径统一归一化后作键，避免 `./a.js` 与 zip 内 `a.js` 匹配不上。
    let mut declared: std::collections::BTreeMap<String, AssetFileEntry> =
        std::collections::BTreeMap::new();
    for file in &manifest.files {
        let key = paths::normalize_relative(&file.path)
            .map_err(|_| LauncherErrorDto::new(ErrorCode::PathEscape, "资源清单内路径非法"))?;
        declared.insert(key, file.clone());
    }
    let mut seen = std::collections::HashSet::new();
    let mut total_bytes = 0u64;

    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|e| invalid("资源包条目不可读").detail(e.to_string()))?;
        let name = entry.name().to_string();
        if name == MANIFEST_FILE || name == SIGNATURE_FILE || name.ends_with('/') {
            continue;
        }
        let normalized = paths::normalize_relative(&name).map_err(|_| {
            LauncherErrorDto::new(ErrorCode::PathEscape, "资源包内有非法路径").detail(name.clone())
        })?;
        if let Some(ext) = forbidden_extension(&normalized) {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "资源包内带可执行文件，已拒绝",
            )
            .detail(format!("{normalized}（.{ext}）")));
        }
        if !seen.insert(normalized.to_lowercase()) {
            return Err(invalid("资源包内有重复条目").detail(normalized));
        }
        let Some(declared_file) = declared.remove(&normalized) else {
            return Err(invalid("资源包里有清单没写的文件").detail(normalized));
        };
        if entry.size() != declared_file.size {
            return Err(invalid("资源文件大小与清单不符").detail(format!(
                "{normalized}：清单 {} / 实际 {}",
                declared_file.size,
                entry.size()
            )));
        }
        if entry.size() > MAX_ENTRY_BYTES {
            return Err(archive_limit("资源包内有超大文件"));
        }
        total_bytes = total_bytes.saturating_add(entry.size());
        if total_bytes > MAX_UNPACKED_BYTES {
            return Err(archive_limit("资源包解压后过大"));
        }
        let digest = blake3_of(&mut entry)
            .map_err(|e| invalid("资源文件读取失败").detail(format!("{normalized}：{e}")))?;
        if !digest.eq_ignore_ascii_case(&declared_file.blake3) {
            return Err(invalid("资源文件哈希与清单不符").detail(normalized));
        }
    }
    if let Some(missing) = declared.keys().next() {
        return Err(invalid("资源包缺少清单里的文件").detail(missing.clone()));
    }
    if !manifest.files.iter().any(|f| {
        paths::normalize_relative(&f.path)
            .map(|p| p == ENTRY_FILE)
            .unwrap_or(false)
    }) {
        return Err(invalid("资源包缺少入口文件 index.html"));
    }

    // 第二遍：解压到暂存目录（条目已在第一遍全部校验）。
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(&root)
        .map_err(|e| io_failure("创建暂存目录", &root, &e))?;
    let staging_path = staging.path().to_path_buf();
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|e| invalid("资源包条目不可读").detail(e.to_string()))?;
        let name = entry.name().to_string();
        if name == MANIFEST_FILE || name == SIGNATURE_FILE || name.ends_with('/') {
            continue;
        }
        let normalized = paths::normalize_relative(&name)
            .map_err(|_| LauncherErrorDto::new(ErrorCode::PathEscape, "资源包内有非法路径"))?;
        let target = paths::resolve_relative(&staging_path, &normalized)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| io_failure("创建资源子目录", parent, &e))?;
        }
        let mut out =
            std::fs::File::create(&target).map_err(|e| io_failure("写入资源文件", &target, &e))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| io_failure("解压资源文件", &target, &e))?;
    }
    std::fs::write(staging_path.join(MANIFEST_FILE), &manifest_bytes)
        .map_err(|e| io_failure("写入资源清单", &staging_path.join(MANIFEST_FILE), &e))?;
    std::fs::write(staging_path.join(SIGNATURE_FILE), &signature_bytes)
        .map_err(|e| io_failure("写入资源签名", &staging_path.join(SIGNATURE_FILE), &e))?;
    if !staging_path.join(ENTRY_FILE).is_file() {
        return Err(invalid("解压后缺少入口文件 index.html"));
    }

    // 原子切换版本目录：旧版改名备份 → 暂存改名到位 → 删备份；失败尽量还原旧版。
    let final_dir = version_dir(&root, &manifest.version);
    let backup_dir = root.join(format!(".old-{}", manifest.version));
    if final_dir.exists() {
        let _ = std::fs::remove_dir_all(&backup_dir);
        std::fs::rename(&final_dir, &backup_dir)
            .map_err(|e| io_failure("备份旧资源版本", &final_dir, &e))?;
    }
    if let Err(err) = std::fs::rename(&staging_path, &final_dir) {
        if backup_dir.exists() {
            let _ = std::fs::rename(&backup_dir, &final_dir);
        }
        return Err(io_failure("安装资源版本", &final_dir, &err));
    }
    if backup_dir.exists() {
        let _ = std::fs::remove_dir_all(&backup_dir);
    }
    drop(staging);

    // 指针最后切换：旧 current 合法且目录还在 → 记为 previous 供回滚。
    let previous = read_pointer(&root).and_then(|p| p.current).filter(|v| {
        paths::valid_component(v)
            && v != &manifest.version
            && runtime_manifest_valid(data_root, v, &version_dir(&root, v))
    });
    let pointer = AssetsPointer {
        schema_version: SCHEMA_VERSION,
        current: Some(manifest.version.clone()),
        previous: previous.clone(),
        updated_at: Some(crate::engine::iso_now()),
    };
    write_pointer(&root, &pointer)?;

    Ok(InstallReport {
        version: manifest.version,
        signer,
        files: manifest.files.len(),
        bytes: total_bytes,
        previous_version: previous,
    })
}

/// 回滚到上一版：交换 current/previous 指针，两版目录都保留。
pub fn rollback(data_root: &Path) -> LauncherResult<AssetsState> {
    let root = assets_root(data_root);
    let pointer = read_pointer(&root)
        .ok_or_else(|| LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "没有可回滚的资源版本"))?;
    let previous = pointer
        .previous
        .filter(|v| {
            paths::valid_component(v)
                && runtime_manifest_valid(data_root, v, &version_dir(&root, v))
        })
        .ok_or_else(|| LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "没有可回滚的资源版本"))?;
    let old_current = pointer
        .current
        .filter(|v| paths::valid_component(v) && version_dir(&root, v).is_dir());

    let next = AssetsPointer {
        schema_version: SCHEMA_VERSION,
        current: Some(previous),
        previous: old_current,
        updated_at: Some(crate::engine::iso_now()),
    };
    write_pointer(&root, &next)?;
    Ok(state(data_root))
}

/// 把 `baka://` 请求路径映射到生效版本目录内的文件；任何逃逸/缺失都返回 `None`（404）。
pub fn resolve_protocol_file(active_dir: &Path, uri_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode(uri_path);
    let mut rel = decoded.trim_start_matches('/').to_string();
    if rel.is_empty() || rel.ends_with('/') {
        rel.push_str(ENTRY_FILE);
    }
    let normalized = paths::normalize_relative(&rel).ok()?;
    let joined = paths::resolve_relative(active_dir, &normalized).ok()?;
    if !joined.is_file() {
        return None;
    }
    // 词法校验之外再做 canonicalize 前缀校验，挡符号链接逃逸。
    paths::assert_inside_existing(active_dir, &joined).ok()?;
    Some(joined)
}

/// 按扩展名返回 MIME；未知类型按二进制，不猜文本。
pub fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs" | "cjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map" | "webmanifest") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("txt") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn invalid(message: &str) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::ArchiveInvalid, message)
}

fn archive_limit(message: &str) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::ArchiveLimit, message)
}

fn read_embedded_entry<R: std::io::Read + std::io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    name: &str,
    package_path: &Path,
) -> LauncherResult<Vec<u8>> {
    let mut entry = zip.by_name(name).map_err(|_| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "资源包缺少清单或签名")
            .detail(name.to_string())
    })?;
    if entry.size() > MAX_MANIFEST_BYTES {
        return Err(archive_limit("资源清单过大"));
    }
    let mut buf = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut buf)
        .map_err(|e| io_failure("读取资源包条目", package_path, &e))?;
    Ok(buf)
}

/// 清单结构闸（schema/版本形状/哈希形状/重复路径）。打包器签名前必须先过这道闸，
/// 保证产出的清单与客户端安装时的判定完全一致。
pub fn validate_manifest(manifest: &AssetManifest) -> LauncherResult<()> {
    if manifest.schema_version != SCHEMA_VERSION {
        return Err(
            invalid("资源清单 schemaVersion 不受支持").detail(manifest.schema_version.to_string())
        );
    }
    if !paths::valid_component(&manifest.version) {
        return Err(invalid("资源版本号形状非法"));
    }
    if manifest.files.is_empty() {
        return Err(invalid("资源清单没有文件"));
    }
    if !is_hex64(&manifest.tree_hash) {
        return Err(invalid("资源树哈希形状非法"));
    }
    let mut seen = std::collections::BTreeSet::new();
    for file in &manifest.files {
        paths::normalize_relative(&file.path).map_err(|_| {
            LauncherErrorDto::new(ErrorCode::PathEscape, "资源清单内路径非法")
                .detail(file.path.clone())
        })?;
        if !is_hex64(&file.blake3) {
            return Err(invalid("资源文件哈希形状非法").detail(file.path.clone()));
        }
        if file.size == 0 {
            return Err(invalid("资源文件大小非法").detail(file.path.clone()));
        }
        if !seen.insert(file.path.to_lowercase()) {
            return Err(invalid("资源清单内有重复路径").detail(file.path.clone()));
        }
    }
    Ok(())
}

/// 总树哈希：按路径字节序排序后，逐文件喂 `path\0blake3hex\0`。
fn verify_tree_hash(manifest: &AssetManifest) -> LauncherResult<()> {
    let actual = compute_tree_hash(&manifest.files);
    if !actual.eq_ignore_ascii_case(&manifest.tree_hash) {
        return Err(invalid("资源树哈希与清单不符"));
    }
    Ok(())
}

/// 总树哈希：按路径字节序排序后，逐文件喂 `path\0blake3hex\0`。
/// 打包器与安装复核共用同一实现，避免两处排序/喂字节口径漂移。
pub fn compute_tree_hash(files: &[AssetFileEntry]) -> String {
    let mut sorted = files.to_vec();
    sorted.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    let mut hasher = blake3::Hasher::new();
    for file in &sorted {
        hasher.update(file.path.as_bytes());
        hasher.update(&[0u8]);
        hasher.update(file.blake3.as_bytes());
        hasher.update(&[0u8]);
    }
    hex::encode(hasher.finalize().as_bytes())
}

/// 流式 BLAKE3（64KiB 块）；打包器逐文件哈希与安装侧共用。
pub fn blake3_of<R: std::io::Read>(reader: &mut R) -> std::io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize().as_bytes()))
}

/// 取 basename 最后一个点后的小写扩展名；无 stem（如 `.gitignore`）不算可执行。
/// 打包器扫描 dist 与安装侧 zip 条目共用这一判定。
pub fn forbidden_extension(name: &str) -> Option<String> {
    let file = name.rsplit('/').next().unwrap_or(name);
    let (stem, ext) = file.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    let ext = ext.to_ascii_lowercase();
    FORBIDDEN_EXT.contains(&ext.as_str()).then_some(ext)
}

fn is_hex64(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(high * 16 + low);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::io::Write;

    // 风险：自定义协议路径参数未做逃逸校验，可读到数据根以外的文件。
    #[test]
    fn protocol_resolver_rejects_escape_and_serves_entry() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(ENTRY_FILE), b"<html></html>").unwrap();
        std::fs::create_dir(dir.path().join("assets")).unwrap();
        std::fs::write(dir.path().join("assets/app.js"), b"console.log(1)").unwrap();

        assert!(resolve_protocol_file(dir.path(), "/index.html").is_some());
        assert!(resolve_protocol_file(dir.path(), "/assets/app.js").is_some());
        assert!(resolve_protocol_file(dir.path(), "/").is_some());
        assert!(resolve_protocol_file(dir.path(), "/assets/").is_none()); // 目录无 index

        for bad in [
            "../etc/passwd",
            "/etc/passwd",
            "C:/Windows/win.ini",
            "\\\\server\\share\\x",
            "foo/../../bar",
            "%2e%2e%2fetc%2fpasswd",
            "..%2f..%2fetc%2fpasswd",
            "assets/../../secret",
        ] {
            assert!(
                resolve_protocol_file(dir.path(), bad).is_none(),
                "逃逸路径必须被拒：{bad}"
            );
        }
    }

    // 风险：指针损坏/目录缺失时仍走内嵌，白屏即返工。
    #[test]
    fn resolve_active_falls_back_when_pointer_broken() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(resolve_active(root.path()).source, "embedded");

        let assets = root.path().join(ASSETS_DIR);
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join(POINTER_FILE), b"{not json").unwrap();
        assert_eq!(resolve_active(root.path()).source, "embedded");

        std::fs::write(
            assets.join(POINTER_FILE),
            serde_json::to_vec(&AssetsPointer {
                schema_version: SCHEMA_VERSION,
                current: Some("9.9.9".into()),
                previous: None,
                updated_at: None,
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(resolve_active(root.path()).source, "embedded"); // 版本目录不存在

        let version_dir = assets.join("9.9.9");
        std::fs::create_dir_all(&version_dir).unwrap();
        std::fs::write(version_dir.join(ENTRY_FILE), b"<html>").unwrap();
        assert_eq!(resolve_active(root.path()).source, "embedded"); // 缺清单/签名
    }

    // 风险：内置信任锚没落到数据根/覆盖掉自定义公钥，热更通道要么永远 NoTrust，要么挤掉人工信任配置。
    #[test]
    fn builtin_trust_anchor_is_seeded_idempotently_and_keeps_custom_keys() {
        let root = tempfile::tempdir().unwrap();
        ensure_builtin_trust(root.path()).unwrap();
        assert_eq!(
            load_trusted_keys(root.path()).unwrap().len(),
            BUILTIN_TRUST_KEYS.len()
        );
        let path = trust_path(&assets_root(root.path()));
        let first = std::fs::read(&path).unwrap();
        ensure_builtin_trust(root.path()).unwrap();
        assert_eq!(first, std::fs::read(&path).unwrap(), "重复登记必须幂等");

        // 已有自定义公钥保留并追加内置键。
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let pub_hex = hex::encode(key.verifying_key().to_bytes());
        write_trust_doc(root.path(), &pub_hex);
        ensure_builtin_trust(root.path()).unwrap();
        assert_eq!(
            load_trusted_keys(root.path()).unwrap().len(),
            1 + BUILTIN_TRUST_KEYS.len()
        );

        // 损坏的信任清单自愈回内置锚。
        std::fs::write(&path, b"{broken").unwrap();
        ensure_builtin_trust(root.path()).unwrap();
        assert_eq!(
            load_trusted_keys(root.path()).unwrap().len(),
            BUILTIN_TRUST_KEYS.len()
        );
    }

    // 风险：原生升级后旧热更资源仍被加载（新旧外壳/前端错配），或热修包被误判进别的版本线。
    #[test]
    fn hot_assets_only_apply_to_their_native_version_line() {
        assert!(hot_version_matches_native("0.1.18", "0.1.18"));
        assert!(hot_version_matches_native("0.1.18.1", "0.1.18"));
        assert!(hot_version_matches_native("0.1.18.12", "0.1.18"));
        assert!(!hot_version_matches_native("0.1.181", "0.1.18"));
        // 风险：字符串前缀未按 `.` 对齐时，0.1.180.1 会被误判成 0.1.18 的热修。
        assert!(!hot_version_matches_native("0.1.180.1", "0.1.18"));
        assert!(!hot_version_matches_native("0.1.18.1.2", "0.1.18"));
        assert!(!hot_version_matches_native("0.1.18.", "0.1.18"));
        assert!(!hot_version_matches_native("0.1.17.1", "0.1.18"));
        assert!(!hot_version_matches_native("0.1.18.1-rc", "0.1.18"));
        assert!(!hot_version_matches_native("0.1.18.x", "0.1.18"));

        let root = tempfile::tempdir().unwrap();
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let pub_hex = hex::encode(key.verifying_key().to_bytes());
        write_trust_doc(root.path(), &pub_hex);
        let trusted = TrustedKey::from_hex("test", &pub_hex).unwrap();
        let zip_path = root.path().join("assets-0.1.18.1.zip");
        build_signed_zip(
            &zip_path,
            "0.1.18.1",
            &key,
            &[("index.html", b"<html>hf</html>")],
            &[],
        );
        install_package(root.path(), &zip_path, std::slice::from_ref(&trusted)).unwrap();

        let active = resolve_active_for_version(root.path(), "0.1.18");
        assert_eq!(active.source, "hot");
        assert_eq!(active.version.as_deref(), Some("0.1.18.1"));
        assert_eq!(
            resolve_active_for_version(root.path(), "0.1.19").source,
            "embedded"
        );
    }

    // 风险：手动安装/状态查询绕过原生版本线闸门，会把别线前端装进指针或向界面谎报生效版本。
    #[test]
    fn native_line_gate_blocks_cross_line_manual_install_and_reports_truthful_state() {
        let root = tempfile::tempdir().unwrap();
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let pub_hex = hex::encode(key.verifying_key().to_bytes());
        write_trust_doc(root.path(), &pub_hex);
        let trusted = TrustedKey::from_hex("test", &pub_hex).unwrap();

        let foreign_zip = root.path().join("foreign.zip");
        build_signed_zip(
            &foreign_zip,
            "0.1.19.1",
            &key,
            &[("index.html", b"<html>foreign</html>")],
            &[],
        );
        let err = install_package_for_native_line(
            root.path(),
            &foreign_zip,
            std::slice::from_ref(&trusted),
            "0.1.18",
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ArchiveInvalid.as_str());
        assert_eq!(state(root.path()).current_version, None, "别线包不得切指针");
        assert!(!root.path().join(ASSETS_DIR).join("0.1.19.1").exists());

        let good_zip = root.path().join("good.zip");
        build_signed_zip(
            &good_zip,
            "0.1.18.1",
            &key,
            &[("index.html", b"<html>good</html>")],
            &[],
        );
        install_package_for_native_line(
            root.path(),
            &good_zip,
            std::slice::from_ref(&trusted),
            "0.1.18",
        )
        .unwrap();
        let on_line = state_for_version(root.path(), "0.1.18");
        assert_eq!(on_line.source, "hot");
        assert_eq!(on_line.active_version.as_deref(), Some("0.1.18.1"));
        let other_line = state_for_version(root.path(), "0.1.19");
        assert_eq!(other_line.source, "embedded");
        assert_eq!(other_line.active_version, None);
        // 指针/目录仍在，只是别的原生版本线不激活它。
        assert_eq!(
            other_line.current_version.as_deref(),
            Some("0.1.18.1")
        );
    }

    // 风险：签名不过的包不许安装；exe/dll 一律拒装；安装后指针切换且可回滚。
    #[test]
    fn install_gate_signature_executable_and_rollback() {
        let root = tempfile::tempdir().unwrap();
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let other = SigningKey::from_bytes(&[99u8; 32]);
        let pub_hex = hex::encode(key.verifying_key().to_bytes());
        write_trust_doc(root.path(), &pub_hex);
        let trusted = TrustedKey::from_hex("test", &pub_hex).unwrap();

        let zip_path = root.path().join("assets-1.0.0.zip");
        build_signed_zip(
            &zip_path,
            "1.0.0",
            &key,
            &[("index.html", b"<html>v1</html>")],
            &[],
        );
        let report =
            install_package(root.path(), &zip_path, std::slice::from_ref(&trusted)).unwrap();
        assert_eq!(report.version, "1.0.0");
        assert_eq!(report.signer, "test");
        let st = state(root.path());
        assert_eq!(st.source, "hot");
        assert_eq!(st.active_version.as_deref(), Some("1.0.0"));

        let zip_path2 = root.path().join("assets-1.1.0.zip");
        build_signed_zip(
            &zip_path2,
            "1.1.0",
            &key,
            &[("index.html", b"<html>v2</html>")],
            &[],
        );
        let report2 =
            install_package(root.path(), &zip_path2, std::slice::from_ref(&trusted)).unwrap();
        assert_eq!(report2.previous_version.as_deref(), Some("1.0.0"));
        let rolled = rollback(root.path()).unwrap();
        assert_eq!(rolled.current_version.as_deref(), Some("1.0.0"));
        assert_eq!(rolled.source, "hot");

        let bad_zip = root.path().join("bad.zip");
        build_signed_zip(&bad_zip, "2.0.0", &other, &[("index.html", b"x")], &[]);
        let err =
            install_package(root.path(), &bad_zip, std::slice::from_ref(&trusted)).unwrap_err();
        assert_eq!(err.code, ErrorCode::TrustRequired.as_str());
        assert_eq!(state(root.path()).current_version.as_deref(), Some("1.0.0"));

        let exe_zip = root.path().join("exe.zip");
        build_signed_zip(
            &exe_zip,
            "3.0.0",
            &key,
            &[("index.html", b"x")],
            &[("tool.exe", b"MZ\x90\x00")],
        );
        let err =
            install_package(root.path(), &exe_zip, std::slice::from_ref(&trusted)).unwrap_err();
        assert_eq!(err.code, ErrorCode::ArchiveInvalid.as_str());
        assert!(!root.path().join(ASSETS_DIR).join("3.0.0").exists());
        assert_eq!(state(root.path()).current_version.as_deref(), Some("1.0.0"));

        let fresh = tempfile::tempdir().unwrap();
        write_trust_doc(fresh.path(), &pub_hex);
        let fresh_zip = fresh.path().join("a.zip");
        build_signed_zip(&fresh_zip, "1.0.0", &key, &[("index.html", b"x")], &[]);
        install_package(fresh.path(), &fresh_zip, std::slice::from_ref(&trusted)).unwrap();
        assert!(rollback(fresh.path()).is_err());
    }

    fn write_trust_doc(root: &Path, pub_hex: &str) {
        let assets = root.join(ASSETS_DIR);
        std::fs::create_dir_all(&assets).unwrap();
        let doc = AssetTrustDoc {
            schema_version: SCHEMA_VERSION,
            keys: vec![AssetTrustKey {
                id: "test".into(),
                public_key: pub_hex.into(),
            }],
        };
        store::write_json(&assets.join(TRUST_FILE), &doc).unwrap();
    }

    fn build_signed_zip(
        path: &Path,
        version: &str,
        key: &SigningKey,
        files: &[(&str, &[u8])],
        extra: &[(&str, &[u8])],
    ) {
        let entries: Vec<AssetFileEntry> = files
            .iter()
            .map(|(name, data)| AssetFileEntry {
                path: (*name).to_string(),
                blake3: hex::encode(blake3::hash(data).as_bytes()),
                size: data.len() as u64,
            })
            .collect();
        let manifest = AssetManifest {
            schema_version: SCHEMA_VERSION,
            version: version.to_string(),
            tree_hash: compute_tree_hash(&entries),
            files: entries,
        };
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let signature = key.sign(&manifest_bytes);
        let sig_bytes = signature.to_bytes();

        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file(MANIFEST_FILE, opts).unwrap();
        zip.write_all(&manifest_bytes).unwrap();
        zip.start_file(SIGNATURE_FILE, opts).unwrap();
        zip.write_all(&sig_bytes).unwrap();
        for (name, data) in files {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        for (name, data) in extra {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    // 风险：打包器产出的签名包必须走通客户端真实安装闸（schema/treeHash/raw ed25519/
    // 禁用扩展/入口/逐文件 BLAKE3）；改 1 字节树内文件必须被拒且不污染当前版本指针。
    // 默认 #[ignore]：需要 pack-assets 产出的真实 zip 与对应公钥（env 见下）。
    // 运行：
    //   $env:BAKA_PACK_ZIP='...\web-assets-0.1.6.zip'
    //   $env:BAKA_PACK_PUBKEY='<种子对应 32 字节 hex 公钥>'
    //   cargo test --manifest-path src-tauri/Cargo.toml --lib real_packaged_zip -- --ignored --nocapture
    #[test]
    #[ignore = "需要真实签名包：BAKA_PACK_ZIP / BAKA_PACK_PUBKEY"]
    fn real_packaged_zip_installs_and_tamper_is_rejected() {
        use std::io::Read as _;
        use zip::ZipArchive;

        let zip_path = std::env::var("BAKA_PACK_ZIP")
            .expect("缺少 BAKA_PACK_ZIP（pack-assets 产出的 zip 路径）");
        let public_key_hex = std::env::var("BAKA_PACK_PUBKEY")
            .expect("缺少 BAKA_PACK_PUBKEY（与打包 --key 种子对应的公钥）");
        let zip_path = Path::new(&zip_path);
        assert!(zip_path.is_file(), "资源包不存在：{}", zip_path.display());

        let root = tempfile::tempdir().unwrap();
        let assets_dir = root.path().join(ASSETS_DIR);
        std::fs::create_dir_all(&assets_dir).unwrap();
        let trust_doc = AssetTrustDoc {
            schema_version: SCHEMA_VERSION,
            keys: vec![AssetTrustKey {
                id: "ci-pack".into(),
                public_key: public_key_hex.trim().into(),
            }],
        };
        store::write_json(&assets_dir.join(TRUST_FILE), &trust_doc).unwrap();

        let keys = load_trusted_keys(root.path()).unwrap();
        assert_eq!(keys.len(), 1, "信任锚应解析出 1 把公钥");

        let report = install_package(root.path(), zip_path, &keys)
            .expect("签名资源包必须通过客户端安装校验");
        assert!(report.files > 0, "安装报告文件数应大于 0");
        assert!(!report.version.is_empty(), "安装报告应带版本");

        let zip_file = std::fs::File::open(zip_path).unwrap();
        let mut archive = ZipArchive::new(zip_file).unwrap();

        let mut manifest_bytes = Vec::new();
        archive
            .by_name(MANIFEST_FILE)
            .unwrap()
            .read_to_end(&mut manifest_bytes)
            .unwrap();
        let manifest: AssetManifest = serde_json::from_slice(&manifest_bytes).unwrap();
        assert_eq!(manifest.schema_version, SCHEMA_VERSION);
        assert_eq!(manifest.tree_hash.len(), 64);
        assert_eq!(compute_tree_hash(&manifest.files), manifest.tree_hash);

        let mut signature_bytes = Vec::new();
        archive
            .by_name(SIGNATURE_FILE)
            .unwrap()
            .read_to_end(&mut signature_bytes)
            .unwrap();
        assert_eq!(signature_bytes.len(), 64, "签名必须是 64 字节 raw ed25519");

        let mut has_entry = false;
        for index in 0..archive.len() {
            let entry = archive.by_index(index).unwrap();
            let name = entry.name();
            if name == ENTRY_FILE {
                has_entry = true;
            }
            if let Some(ext) = forbidden_extension(name) {
                panic!("包内出现禁用扩展名 .{ext}：{name}");
            }
        }
        assert!(has_entry, "包内必须有 index.html");

        // 篡改树内 1 字节后重打包：清单与签名原样（签名覆盖清单字节，仍有效），
        // 失败点落在逐文件 BLAKE3；安装必须拒绝且当前版本指针不被污染。
        let mutated_path = root.path().join("mutated.zip");
        mutate_one_tree_byte(zip_path, &mutated_path);
        let error = install_package(root.path(), &mutated_path, &keys)
            .expect_err("篡改 1 字节的包必须被拒绝");
        assert!(
            matches!(
                error.code.as_str(),
                "LAUNCHER_ARCHIVE_INVALID" | "LAUNCHER_TRUST_REQUIRED"
            ),
            "篡改包应在哈希/签名闸被拒，实际错误码：{}（{}）",
            error.code,
            error.message
        );
        assert_eq!(
            state(root.path()).current_version.as_deref(),
            Some(report.version.as_str()),
            "拒绝坏包后当前版本必须保持为已安装的好版本"
        );
    }

    /// 复制 zip 到 dst，把第一个树内文件（非清单/签名）首字节翻转 1 位；
    /// 清单与签名原样保留，因此失败点落在逐文件哈希而非 zip 结构。
    fn mutate_one_tree_byte(src: &Path, dst: &Path) {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;
        use zip::ZipArchive;

        let src_file = std::fs::File::open(src).unwrap();
        let mut src_zip = ZipArchive::new(src_file).unwrap();
        let dst_file = std::fs::File::create(dst).unwrap();
        let mut dst_zip = zip::ZipWriter::new(dst_file);
        let options = SimpleFileOptions::default();

        let mut mutated = false;
        for index in 0..src_zip.len() {
            let mut entry = src_zip.by_index(index).unwrap();
            let name = entry.name().to_string();
            if name.ends_with('/') {
                continue;
            }
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();
            if !mutated && name != MANIFEST_FILE && name != SIGNATURE_FILE && !data.is_empty() {
                data[0] ^= 0x01;
                mutated = true;
            }
            dst_zip.start_file(&name, options).unwrap();
            dst_zip.write_all(&data).unwrap();
        }
        assert!(mutated, "源包内没有可篡改的树内文件");
        dst_zip.finish().unwrap();
    }

    // 风险：上一版本目录被损坏或签名失效时，回滚把 current 指向坏目录并谎报可回滚。
    #[test]
    fn rollback_rejects_tampered_previous_version_dir() {
        let root = tempfile::tempdir().unwrap();
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let pub_hex = hex::encode(key.verifying_key().to_bytes());
        write_trust_doc(root.path(), &pub_hex);
        let trusted = TrustedKey::from_hex("test", &pub_hex).unwrap();

        for (ver, name) in [("1.0.0", "a-1.0.0.zip"), ("1.1.0", "a-1.1.0.zip")] {
            let zip_path = root.path().join(name);
            build_signed_zip(
                &zip_path,
                ver,
                &key,
                &[("index.html", b"<html>ok</html>")],
                &[],
            );
            install_package(root.path(), &zip_path, std::slice::from_ref(&trusted)).unwrap();
        }
        assert!(state(root.path()).rollback_available);
        let dir1 = version_dir(&assets_root(root.path()), "1.0.0");
        std::fs::write(dir1.join(MANIFEST_FILE), b"{ bad manifest").unwrap();

        assert!(!state(root.path()).rollback_available, "损坏版本不得报可回滚");
        assert!(rollback(root.path()).is_err(), "损坏版本不得执行回滚");
        assert_eq!(state(root.path()).current_version.as_deref(), Some("1.1.0"));
    }
}
