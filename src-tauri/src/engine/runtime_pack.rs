//! **内置引擎兜底**：全机共享一份通用 Emuera（`runtime/<engineDir>/`），
//! 安装时发现包里确实没有引擎才把它硬链接进游戏根。
//!
//! 为什么要有它：一批 era 包带的是作者自编的 .NET 启动器（`eraidle` 里那对
//! `新版启动器（打不开再试旧版）.exe`），本机装着 .NET 8/9/10 也照样弹
//! 「You must install or update .NET」——它们要的是更老的、已 EOL 的运行时。
//! 让玩家自己去凑版本矩阵是死路；实测换回通用 Emuera，`eraidle` / `erar2r`
//! （eraRL@&ex 0.10）/ `era-dac`（eraAS 0.066）都能正常进标题页。
//!
//! **引擎从哪来**（2026-12-15 修正）：只用「通用 Emuera」——本家 1.824 系的
//! `Emuera1824+v24`（.NET Framework 4.x / x86 / 单文件 744 KB），随安装包一起走，
//! 编译期 `include_bytes!` 进二进制，装到 `runtime/` 后硬链接进游戏根，全程零网络。
//!
//! 三条不变量：作者自带的壳**原样留着**（只决定启动目标，不删文件）；
//! 缓存只读（注入是硬链接 + 目标先 unlink，永不写穿到缓存）；
//! 版本信息编码在桶目录名里，换引擎就是换桶，老实例不会半新半旧。
//!
//! 清单来源：编译期常量（[`default_manifest`]）是内置引擎 + 在线字体；数据根下的
//! `runtime-pack.json`（带 `schemaVersion`）可覆盖引擎目录名与全部文件清单。
//! 启动首帧路径**只读本地清单、绝不联网**；远端刷新需要显式配置 `sourceUrl` 才启用。

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::LauncherLayout;
use crate::engine::signed::{self, TrustedKey};

/// 注入到游戏根后的文件名。保持 `Emuera.exe` 这一常规名，脚本里的相对路径不受影响。
pub const ENGINE_EXE: &str = "Emuera.exe";

/// 随安装包内置的通用引擎字节。改引擎就是换这个文件 + 下面两个常量 + 桶名。
///
/// 出处：`Poboking/emuera1824-v24-backup`（ninnohito 私家改造版 v24 的离线备份，
/// 上游 getuploader 条目已公告停服）。许可随包附带在同目录的 `*_readme.txt`。
const BUNDLED_ENGINE: &[u8] = include_bytes!("../../assets/engine/Emuera1824+v24.exe");
/// 内置引擎的 SHA-1（40 位十六进制），落盘后按它校验，与下载路径同一把尺。
const BUNDLED_ENGINE_SHA1: &str = "01f97b088577c3bf8cbad05dd737023b1ce86998";

/// 清单持久化结构版本。字段语义变化必须升版并在 [`parse_manifest`] 做迁移。
pub const SCHEMA_VERSION: u32 = 1;

/// 数据根下的运行时清单文件名（`<数据根>/runtime-pack.json`）。
const MANIFEST_FILE: &str = "runtime-pack.json";

/// 远端清单签名后缀：与工坊 https 源 `<url>` + `<url>.sig` 同一口径。
const MANIFEST_SIGNATURE_SUFFIX: &str = ".sig";

/// 远端清单字节上限：清单只含文件 URL/哈希，1 MiB 是明显畸形的分界。
const MAX_REMOTE_MANIFEST_BYTES: usize = 1024 * 1024;

/// 远端清单签名（Ed25519 十六进制，约 128 字符）字节上限；与工坊索引签名同口径。
const MAX_REMOTE_SIGNATURE_BYTES: usize = 4096;

/// 远端清单的稳定默认来源。**留空 = 不联网刷新**：引擎改成随安装包内置后，
/// 默认不再从任何第三方仓库（尤其是某个具体游戏的魔改分支）拉清单和引擎。
/// 需要远端通道时，在数据根 `runtime-pack.json` 里写 `sourceUrl` 显式开启。
const DEFAULT_REMOTE_MANIFEST_URL: &str = "";

/// 刷新节流状态文件（数据根）：只记上次成功刷新时间，带 `schemaVersion`。
const REFRESH_STATE_FILE: &str = "runtime-pack-refresh.json";
const REFRESH_STATE_SCHEMA_VERSION: u32 = 1;
/// 刷新节流 TTL：与 catalog / 工坊更新缓存同量级（6h）；`force` 才绕过。
const REFRESH_TTL_MS: u64 = 6 * 60 * 60 * 1000;

/// 字体在引擎桶内的固定子目录（`runtime/<engineDir>/fonts/`）。
const FONTS_DIR: &str = "fonts";

/// 引擎桶内的本包标记文件：启动 GC 靠它识别"这是 runtime_pack 的桶"，
/// 绝不误删 `runtime/<id>/<version>/` 形态的签名运行时包。
const PACK_MARKER: &str = ".runtime-pack.json";

/// 旧版编译期钉死的引擎桶名（蛇版 skia V18）。老缓存目录没有标记文件，靠这个名字 +
/// `Emuera.exe` 识别为可回收的旧内置桶：换引擎时把全机的蛇版引擎清干净。
const LEGACY_ENGINE_DIR: &str = "emuera-skia-v18";

/// 内置默认引擎桶名。桶名带版本，换引擎即换桶，不跟旧缓存混用。
const DEFAULT_ENGINE_DIR: &str = "emuera-v24";

struct EngineFile {
    name: &'static str,
    url: &'static str,
    sha1: &'static str,
    bytes: u64,
}

/// 字符画（AA）字体。era 系的口上大量用 AA 排版，缺了它不是"字难看"，
/// 是一屏错位的方块 —— 而 Emuera 不会报错，只会画成别的字形。
///
/// 与引擎同源（蛇版仓的 `font/`），也落在同一份共享缓存里：全机一份 2 MB，
/// 按需下载，装完硬链接进游戏根。**不覆盖**玩家自己换过的字体（见 `place_font_files`）。
struct FontFile {
    name: &'static str,
    url: &'static str,
    sha1: &'static str,
    bytes: u64,
}

const FONTS: &[FontFile] = &[FontFile {
    name: "Saitamaar.ttf",
    url: "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/raw/main/font/Saitamaar.ttf",
    sha1: "80ce04fc72a476d54fc6c7d02afdbdd72f256464",
    bytes: 2_015_340,
}];

/// 通用引擎。**空 url = 随安装包内置**：字节在 [`BUNDLED_ENGINE`] 里，落盘前按 sha1 校验。
///
const FILES: &[EngineFile] = &[EngineFile {
    name: ENGINE_EXE,
    url: "",
    sha1: BUNDLED_ENGINE_SHA1,
    bytes: BUNDLED_ENGINE.len() as u64,
}];

/// 清单里的一个文件：路径相对引擎桶（引擎文件）或字体目录（字体文件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackFile {
    pub path: String,
    pub url: String,
    pub sha1: String,
    pub bytes: u64,
}

/// 可落盘的运行时包清单。`schemaVersion` 是持久化结构版本；引擎目录名与全部
/// 文件清单都在这里，编译期常量只负责生成内置默认值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimePackManifest {
    pub schema_version: u32,
    /// 引擎缓存桶目录名（`runtime/` 下的单段目录）。版本切换即换桶，旧桶不复用。
    pub engine_dir: String,
    pub engine_files: Vec<PackFile>,
    pub font_files: Vec<PackFile>,
}

/// 磁盘上的原始形态：`schemaVersion` 可选——旧的无版本清单按迁移规则视为 v1，
/// 但缓存文件本身**不**因此被清空（完整性靠 sha1 重新校验，不靠删目录）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawManifest {
    #[serde(default)]
    schema_version: Option<u32>,
    #[serde(default)]
    engine_dir: Option<String>,
    #[serde(default)]
    engine_files: Vec<PackFile>,
    #[serde(default)]
    font_files: Vec<PackFile>,
}

/// 编译期内置默认清单（离线 / 首装兜底）。
pub fn default_manifest() -> RuntimePackManifest {
    RuntimePackManifest {
        schema_version: SCHEMA_VERSION,
        engine_dir: DEFAULT_ENGINE_DIR.to_string(),
        engine_files: FILES
            .iter()
            .map(|file| PackFile {
                path: file.name.to_string(),
                url: file.url.to_string(),
                sha1: file.sha1.to_string(),
                bytes: file.bytes,
            })
            .collect(),
        font_files: FONTS
            .iter()
            .map(|font| PackFile {
                path: font.name.to_string(),
                url: font.url.to_string(),
                sha1: font.sha1.to_string(),
                bytes: font.bytes,
            })
            .collect(),
    }
}

fn manifest_error(message: &str, detail: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::SchemaUnsupported, message).detail(detail)
}

fn validate_pack_file(file: &PackFile, what: &str) -> LauncherResult<()> {
    if file.path.is_empty() {
        return Err(manifest_error(
            "运行时清单文件路径为空",
            format!("{what}：path 为空"),
        ));
    }
    // 外部输入一律先过相对路径闸：拒绝对路径 / 盘符 / `..` / 反斜杠，杜绝拼出桶目录。
    crate::engine::paths::normalize_relative(&file.path).map_err(|err| {
        manifest_error(
            "运行时清单文件路径非法",
            format!("{what}：{}（{}）", file.path, err.message),
        )
    })?;
    if !file.url.starts_with("http://") && !file.url.starts_with("https://") {
        // 空 url 是合法形态：引擎随安装包内置（见 [`BUNDLED_ENGINE`]），不占网络。
        if !file.url.is_empty() {
            return Err(manifest_error(
                "运行时清单下载地址非法",
                format!("{what}：{}", file.url),
            ));
        }
    }
    let sha1_ok = file.sha1.len() == 40 && file.sha1.chars().all(|c| c.is_ascii_hexdigit());
    if !sha1_ok {
        return Err(manifest_error(
            "运行时清单校验值非法",
            format!("{what}：{} 不是 40 位十六进制 SHA-1", file.path),
        ));
    }
    Ok(())
}

/// 解析清单字节。缺 `schemaVersion` 的旧格式迁移为当前版本；版本更高 / 字段非法
/// 一律 `Err`（调用方决定回退内置默认还是报错）。
pub fn parse_manifest(bytes: &[u8]) -> LauncherResult<RuntimePackManifest> {
    let raw: RawManifest = serde_json::from_slice(bytes)
        .map_err(|err| manifest_error("运行时清单格式无效", err.to_string()))?;

    let schema_version = raw.schema_version.unwrap_or(SCHEMA_VERSION);
    if schema_version != SCHEMA_VERSION {
        return Err(manifest_error(
            "运行时清单版本不受支持",
            format!("schemaVersion={schema_version}，本机支持 {SCHEMA_VERSION}"),
        ));
    }

    let engine_dir = match raw.engine_dir.filter(|dir| !dir.trim().is_empty()) {
        Some(dir) => {
            if !crate::engine::paths::valid_component(&dir) {
                return Err(manifest_error(
                    "运行时引擎目录名非法",
                    format!("engineDir={dir}"),
                ));
            }
            dir
        }
        None => DEFAULT_ENGINE_DIR.to_string(),
    };

    if raw.engine_files.is_empty() {
        return Err(manifest_error("运行时清单缺少引擎文件", "engineFiles 为空"));
    }
    for file in &raw.engine_files {
        validate_pack_file(file, "引擎文件")?;
    }
    for font in &raw.font_files {
        validate_pack_file(font, "字体文件")?;
    }

    Ok(RuntimePackManifest {
        schema_version: SCHEMA_VERSION,
        engine_dir,
        engine_files: raw.engine_files,
        font_files: raw.font_files,
    })
}

/// 读取数据根清单；缺失 / 损坏 / 版本不识别时回退内置默认（离线兜底，不联网）。
///
/// 这是启动路径唯一的清单入口：只读本地文件。将来远端刷新的入口是
/// `拉取字节 → parse_manifest → save_manifest`，绝不在启动时触发网络。
pub fn load_manifest(layout: &LauncherLayout) -> RuntimePackManifest {
    let path = layout.root().join(MANIFEST_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => match parse_manifest(&bytes) {
            Ok(manifest) => manifest,
            Err(err) => {
                eprintln!(
                    "[launcher] 运行时清单无效，回退内置默认：{}（{}）",
                    err.message,
                    err.detail.unwrap_or_default()
                );
                default_manifest()
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => default_manifest(),
        Err(err) => {
            eprintln!("[launcher] 读取运行时清单失败，回退内置默认：{err}");
            default_manifest()
        }
    }
}

/// 原子落盘清单（带 `schemaVersion`）。远端刷新（[`refresh_manifest`]）与测试使用；启动首帧路径不写。
pub fn save_manifest(
    layout: &LauncherLayout,
    manifest: &RuntimePackManifest,
) -> LauncherResult<()> {
    let path = layout.root().join(MANIFEST_FILE);
    // `sourceUrl` 是本地配置而非远端清单字段；刷新覆盖清单时必须保留，否则远端刷新
    // 跑一次就把用户的来源配置抹掉，后续刷新永久进入 Disabled。
    let existing_source = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| value.get("sourceUrl").cloned());
    let mut value = serde_json::to_value(manifest).map_err(|err| {
        crate::core::error::internal("序列化运行时清单失败").detail(err.to_string())
    })?;
    if let (Some(source), Some(object)) = (existing_source, value.as_object_mut()) {
        object.insert("sourceUrl".to_string(), source);
    }
    let bytes = serde_json::to_vec_pretty(&value).map_err(|err| {
        crate::core::error::internal("序列化运行时清单失败").detail(err.to_string())
    })?;
    crate::engine::store::atomic_write(&path, &bytes)
}

/// 拉取并验签远端运行时包清单，通过后原子落盘；下次 [`ensure`] 按新清单分桶重下。
///
/// 口径与工坊 https 源一致：清单字节取 `url`，签名取 `url + ".sig"`（Ed25519 十六进制，
/// 覆盖清单字节原样，复用 [`signed`] 原语）。先验签再解析，验签 / 解析失败都不写本地缓存；
/// `keys` 由调用方从运行时公钥表或源信任表提供，本函数不内置信任锚。
///
/// 启动冷路径不调用本函数（冷启动零网络）；它属于安装前刷新或后台空闲通道。
pub fn refresh_manifest(
    layout: &LauncherLayout,
    url: &str,
    keys: &[TrustedKey],
    cancel: &AtomicBool,
) -> LauncherResult<RuntimePackManifest> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(LauncherErrorDto::new(
            ErrorCode::RuntimeMissing,
            "运行时清单刷新已取消",
        ));
    }
    let client = crate::engine::install::client()?;
    // 流式累计上限在接收过程中生效：超限立即中止，不先把整个响应体缓冲进内存。
    let manifest_bytes = tauri::async_runtime::block_on(fetch_remote_bytes(
        &client,
        url,
        MAX_REMOTE_MANIFEST_BYTES,
        "运行时清单",
        cancel,
    ))?;
    let signature_bytes = tauri::async_runtime::block_on(fetch_remote_bytes(
        &client,
        &format!("{url}{MANIFEST_SIGNATURE_SUFFIX}"),
        MAX_REMOTE_SIGNATURE_BYTES,
        "运行时清单签名",
        cancel,
    ))?;
    let signature_text = std::str::from_utf8(&signature_bytes)
        .map_err(|_| LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时清单签名不是文本"))?;
    let signature = signed::decode_signature(signature_text)?;
    signed::verify(keys, &manifest_bytes, signature, "运行时包清单")?;
    let manifest = parse_manifest(&manifest_bytes)?;
    save_manifest(layout, &manifest)?;
    Ok(manifest)
}

/// 拉取远端清单或签名：流式累计到 `limit` 即中止，超限沿用既有 [`ErrorCode::ArchiveLimit`]。
/// `what` 只用于玩家可见文案（清单 / 清单签名），不参与信任判定。
async fn fetch_remote_bytes(
    client: &reqwest::Client,
    url: &str,
    limit: usize,
    what: &str,
    cancel: &AtomicBool,
) -> LauncherResult<Vec<u8>> {
    use futures_util::StreamExt;
    // 清单/签名都是小文件：独立 30s 超时，并在流式接收中响应取消，
    // 单次小请求显式设 30s 总时限，不被 install client 的流式读超时拖住失败反馈。
    let response = client
        .get(url)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|err| {
            LauncherErrorDto::new(ErrorCode::RuntimeMissing, format!("拉取{what}失败"))
                .detail(format!("{url}：{err}"))
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(
            LauncherErrorDto::new(ErrorCode::RuntimeMissing, format!("拉取{what}失败"))
                .detail(format!("{url} 返回 HTTP {status}")),
        );
    }
    if let Some(length) = response.content_length() {
        if length > limit as u64 {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveLimit,
                format!("{what}过大"),
            ));
        }
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(LauncherErrorDto::new(
                ErrorCode::RuntimeMissing,
                "运行时清单刷新已取消",
            ));
        }
        let chunk = chunk.map_err(|err| {
            LauncherErrorDto::new(ErrorCode::RuntimeMissing, format!("读取{what}失败"))
                .detail(format!("{url}：{err}"))
        })?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveLimit,
                format!("{what}过大"),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// 刷新节流状态文件：只记上次成功刷新时间。失败不推进 `lastRefreshAt`，TTL 不被失败重置。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RefreshState {
    schema_version: u32,
    /// Unix 毫秒；0 = 从未成功刷新。
    #[serde(default)]
    last_refresh_at: u64,
}

impl Default for RefreshState {
    fn default() -> Self {
        Self {
            schema_version: REFRESH_STATE_SCHEMA_VERSION,
            last_refresh_at: 0,
        }
    }
}

fn refresh_state_path(layout: &LauncherLayout) -> PathBuf {
    layout.root().join(REFRESH_STATE_FILE)
}

/// 读节流状态：文件缺失 = 首次（空态）；版本不符 / 损坏只记日志并按空态处理，
/// 不阻断刷新（节流状态不是信任锚，最坏后果只是多打一次网络）。
fn read_refresh_state(layout: &LauncherLayout) -> RefreshState {
    match crate::engine::store::read_json::<RefreshState>(
        &refresh_state_path(layout),
        "运行时清单刷新状态",
    ) {
        Ok(Some(state)) if state.schema_version == REFRESH_STATE_SCHEMA_VERSION => state,
        Ok(Some(state)) => {
            crate::blog!(
                "[runtime-pack] 刷新状态版本 {} 不受支持，按空状态处理",
                state.schema_version
            );
            RefreshState::default()
        }
        Ok(None) => RefreshState::default(),
        Err(err) => {
            crate::blog!(
                "[runtime-pack] 刷新状态读取失败，按空状态处理：{}",
                err.message
            );
            RefreshState::default()
        }
    }
}

fn write_refresh_state(layout: &LauncherLayout, now_ms: u64) -> LauncherResult<()> {
    crate::engine::store::write_json(
        &refresh_state_path(layout),
        &RefreshState {
            schema_version: REFRESH_STATE_SCHEMA_VERSION,
            last_refresh_at: now_ms,
        },
    )
}

/// TTL 判定（纯函数，时钟由调用方注入）：`force` 绕过；从未成功或满 TTL 才刷新。
fn refresh_due(last_refresh_at: u64, now_ms: u128, force: bool) -> bool {
    if force || last_refresh_at == 0 {
        return true;
    }
    now_ms < u128::from(last_refresh_at)
        || now_ms - u128::from(last_refresh_at) >= u128::from(REFRESH_TTL_MS)
}

/// 本地覆盖源：数据根 `runtime-pack.json` 里可选的 `sourceUrl`。该文件本身就是受信的
/// 本地清单覆盖（[`load_manifest`] 不验签），这里只宽松取一个字符串；缺失 / 空串 /
/// 解析失败都回退写死的稳定默认地址。
fn local_source_override(layout: &LauncherLayout) -> Option<String> {
    let bytes = std::fs::read(layout.root().join(MANIFEST_FILE)).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("sourceUrl")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
}

fn is_http_source(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// 刷新来源解析：本地 `sourceUrl` 覆盖优先（必须 http/https），否则用稳定默认地址
/// （默认为空 = 不刷新，引擎随包内置）。
fn resolve_refresh_url(layout: &LauncherLayout) -> LauncherResult<String> {
    match local_source_override(layout) {
        Some(url) if is_http_source(&url) => Ok(url),
        Some(url) => Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "运行时清单来源地址非法",
        )
        .detail(format!("sourceUrl={url}（只接受 http/https）"))),
        None => Ok(DEFAULT_REMOTE_MANIFEST_URL.to_string()),
    }
}

/// 节流刷新的收口结果。调用方（安装 worker / 启动后台）只关心是否阻断；
/// 所有失败都已在内部 `blog!`，调用方一律 `let _ =` 即可。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// 拉取、验签、落盘成功，刷新状态已推进。
    Refreshed,
    /// TTL 内跳过，未联网。
    Throttled,
    /// 未配置可用信任锚，fail-closed 跳过，未联网、未写盘。
    NoTrustAnchor,
    /// 没有配置远端来源（引擎随包内置），不联网。
    Disabled,
}

/// 安装前 / 启动后台空闲通道共用的节流刷新入口。
///
/// 顺序即安全闸：取消 → 信任锚（空表 fail-closed，不联网）→ TTL → 来源地址 →
/// [`refresh_manifest`]。刷新失败只 `blog!` 一行（带稳定错误码）并返回 `Err`，
/// 调用方继续用本地清单走 [`ensure`]，绝不阻断安装 / 启动。
pub fn refresh_if_due(
    layout: &LauncherLayout,
    cancel: &AtomicBool,
    force: bool,
) -> LauncherResult<RefreshOutcome> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(LauncherErrorDto::new(
            ErrorCode::RuntimeMissing,
            "运行时清单刷新已取消",
        ));
    }

    // 信任锚只从运行时包公钥表取，不内置任何公钥；空表 / 全是非法钥 = 没有可验签的
    // 发布者，直接跳过（fail-closed），绝不在联网之后才在验签阶段失败。
    let trusted_dtos = match crate::engine::runtime::package::trusted_keys(layout) {
        Ok(keys) => keys,
        Err(err) => {
            crate::blog!(
                "[runtime-pack] 跳过远端清单刷新（信任表读取失败 {}）：{}",
                err.code,
                err.message
            );
            return Err(err);
        }
    };
    let trusted: Vec<TrustedKey> = trusted_dtos
        .iter()
        .filter_map(|key| TrustedKey::from_hex(&key.id, &key.public_key))
        .collect();
    if trusted.is_empty() {
        crate::blog!(
            "[runtime-pack] 跳过远端清单刷新：未配置运行时公钥信任锚（fail-closed，不联网）"
        );
        return Ok(RefreshOutcome::NoTrustAnchor);
    }

    let state = read_refresh_state(layout);
    let now_ms = crate::engine::unix_ms();
    if !refresh_due(state.last_refresh_at, now_ms, force) {
        return Ok(RefreshOutcome::Throttled);
    }

    let url = match resolve_refresh_url(layout) {
        Ok(url) => url,
        Err(err) => {
            crate::blog!(
                "[runtime-pack] 远端清单刷新未开始（{}）：{}",
                err.code,
                err.message
            );
            return Err(err);
        }
    };
    if url.trim().is_empty() {
        // 引擎随安装包内置：没有远端来源就没有可刷新的东西，也不该为它联网。
        return Ok(RefreshOutcome::Disabled);
    }

    match refresh_manifest(layout, &url, &trusted, cancel) {
        Ok(manifest) => {
            if let Err(err) = write_refresh_state(layout, now_ms as u64) {
                crate::blog!(
                    "[runtime-pack] 刷新状态写入失败（{}）：{}",
                    err.code,
                    err.message
                );
            }
            crate::blog!(
                "[runtime-pack] 远端清单已刷新：engineDir={}，引擎文件 {} 个、字体文件 {} 个",
                manifest.engine_dir,
                manifest.engine_files.len(),
                manifest.font_files.len()
            );
            Ok(RefreshOutcome::Refreshed)
        }
        Err(err) => {
            crate::blog!(
                "[runtime-pack] 远端清单刷新失败（{}）：{}",
                err.code,
                err.message
            );
            Err(err)
        }
    }
}

/// `launcher_runtime_pack_state` 的返回：引擎/字体当前版本、可更新判定、上次检查与信任锚。
///
/// 纯本地只读：不联网、不写盘、不做文件哈希。`update_available` 只在「远端/覆盖清单已落盘、
/// 但清单声明的引擎桶尚未下载就位」时为真——清单刷新（[`refresh_if_due`]）只更新清单字节，
/// 引擎桶仍由安装/启动的 [`ensure`] 下载，两者之间的窗口就是玩家可见的「可更新」。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimePackStatusDto {
    /// 当前生效引擎标识（清单 `engineDir`；版本编码在桶目录名里）。
    pub engine_version: String,
    /// 当前生效字体标识（清单字体文件名，逗号连接；无字体为空串）。
    pub font_version: String,
    /// 有已落盘的远端/覆盖清单且目标引擎桶未就位时为 true。
    pub update_available: bool,
    /// 可更新到的引擎标识；无更新时为 `None`。
    pub latest_engine_version: Option<String>,
    /// 上次成功刷新时间（Unix 毫秒）；0 = 从未成功刷新。
    pub last_checked_at: u64,
    /// 是否配置了可用信任锚；空表或读取失败均为 `false`（前端显示「未配置更新源」）。
    pub has_trust_anchor: bool,
}

/// 只读状态投影，供 `launcher_runtime_pack_state` 与手动刷新命令回读。
pub fn pack_status(layout: &LauncherLayout) -> RuntimePackStatusDto {
    let manifest = load_manifest(layout);
    let engine_version = manifest.engine_dir.clone();
    let font_version = manifest
        .font_files
        .iter()
        .map(|file| file.path.as_str())
        .collect::<Vec<_>>()
        .join(", ");

    // 目标桶只看引擎可执行文件在不在（存在性判定，不做 SHA-1：状态命令不扫大文件）。
    let target_installed = layout
        .runtime_dir()
        .join(&manifest.engine_dir)
        .join(ENGINE_EXE)
        .is_file();
    // 纯内置默认（数据根没有清单文件）不冒充「可更新」：那是尚未安装，不是有新版本。
    let manifest_persisted = layout.root().join(MANIFEST_FILE).is_file();
    let update_available = manifest_persisted && !target_installed;
    let latest_engine_version = if update_available {
        Some(engine_version.clone())
    } else {
        None
    };

    let last_checked_at = read_refresh_state(layout).last_refresh_at;
    // 信任表读取失败按「未配置」处理：状态命令不能因信任表损坏而报错。
    let has_trust_anchor = crate::engine::runtime::package::trusted_keys(layout)
        .map(|keys| !keys.is_empty())
        .unwrap_or(false);

    RuntimePackStatusDto {
        engine_version,
        font_version,
        update_available,
        latest_engine_version,
        last_checked_at,
        has_trust_anchor,
    }
}

fn fail(message: &str) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::RuntimeMissing, message)
}

fn cache_dir_for(layout: &LauncherLayout, manifest: &RuntimePackManifest) -> PathBuf {
    layout.runtime_dir().join(&manifest.engine_dir)
}

/// 单文件完整性：长度与 SHA-1 双判据。长度对但内容被截断 / 改一字节同样判坏。
///
/// 这里可以放心全量算 SHA-1：本函数只被安装任务（后台线程、带进度）、游戏启动时
/// 「登记 exe 缺失」的补位分支、字体缺失补全、回滚与显示修复命令调用；应用冷启动
/// （setup 到首帧可交互）只走 [`gc_old_buckets`]，不做哈希，稳态启动游戏时 exe 与
/// 字体都在，会在进入本函数前短路。不要把这条检查挪进启动首帧路径。
fn file_intact(dir: &Path, file: &PackFile) -> bool {
    let path = dir.join(&file.path);
    let Ok(meta) = std::fs::metadata(&path) else {
        return false;
    };
    if meta.len() != file.bytes {
        return false;
    }
    match crate::engine::download::sha1_file(&path) {
        Ok(actual) => actual.eq_ignore_ascii_case(&file.sha1),
        Err(_) => false,
    }
}

fn bucket_intact(dir: &Path, files: &[PackFile]) -> bool {
    files.iter().all(|file| file_intact(dir, file))
}

/// 确保缓存里有完整的一份引擎，返回缓存目录。已完整时零网络。
///
/// `progress` 收到的是**整份运行时**的字节进度（已缓存的文件也算进去），
/// 所以界面上的条只前进不回退，两段下载之间不会跳。
///
/// 生产路径不再单独调它：引擎随包内置之后，只有 [`inject`] 需要缓存，而它读的是
/// 同一份清单。这里留给测试与离线预热用。
#[cfg(test)]
pub fn ensure(
    layout: &LauncherLayout,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<PathBuf> {
    let manifest = load_manifest(layout);
    ensure_with(layout, &manifest, cancel, progress)
}

fn ensure_with(
    layout: &LauncherLayout,
    manifest: &RuntimePackManifest,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<PathBuf> {
    let dir = cache_dir_for(layout, manifest);
    if bucket_intact(&dir, &manifest.engine_files) {
        // 命中：零网络。当前桶完好后才回收旧版本桶，绝不先删可用缓存。
        write_marker(&dir, manifest);
        sweep_old_buckets(layout, &manifest.engine_dir);
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir)
        .map_err(|err| crate::core::error::io_failure("创建运行时目录", &dir, &err))?;
    // 只有真的需要下载远端文件时才构造 HTTP 客户端；纯内置引擎不能因为
    // TLS / 系统证书环境异常而在离线启动路径上被拦死。
    let needs_network = manifest
        .engine_files
        .iter()
        .any(|file| !file.url.is_empty() && !file_intact(&dir, file));
    let client = if needs_network {
        Some(crate::engine::install::client()?)
    } else {
        None
    };
    let total: u64 = manifest.engine_files.iter().map(|file| file.bytes).sum();
    let mut offset = 0u64;
    for file in &manifest.engine_files {
        let dest = dir.join(&file.path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| crate::core::error::io_failure("创建运行时子目录", parent, &err))?;
        }
        if file_intact(&dir, file) {
            offset += file.bytes;
            continue;
        }
        // 坏文件（长度不符或 SHA-1 不符）先删：`download` 遇到已存在的目标会直接拒绝。
        // 玩家可能把它改成了只读文件甚至目录，普通 remove_file 会静默失败。
        crate::platform::fs::remove_path_force(&dest)
            .map_err(|err| crate::core::error::io_failure("清理损坏的运行时文件", &dest, &err))?;
        // 空 url = 随安装包内置的字节，直接落盘（零网络），落完按同一把 sha1 校验。
        if file.url.is_empty() {
            crate::engine::store::atomic_write(&dest, BUNDLED_ENGINE)?;
            offset += file.bytes;
            continue;
        }
        let client = client.as_ref().ok_or_else(|| {
            LauncherErrorDto::new(
                ErrorCode::RuntimeMissing,
                "准备游戏程序失败，检查网络后重试",
            )
            .detail("缺少下载客户端")
        })?;
        let base = offset;
        let this = |done: u64, got_total: u64| {
            // 单个文件的自报总量不可信（重定向/续传），一律按它自己的固定长度折算。
            let scaled = if got_total == 0 {
                0
            } else {
                done.saturating_mul(file.bytes) / got_total
            };
            progress(base + scaled.min(file.bytes), total);
        };
        tauri::async_runtime::block_on(crate::engine::download::download(
            client,
            &file.url,
            &dest,
            Some(&file.sha1),
            cancel,
            &this,
        ))
        .map_err(|err| {
            LauncherErrorDto::new(
                ErrorCode::RuntimeMissing,
                "准备游戏程序失败，检查网络后重试",
            )
            .detail(err.message)
        })?;
        offset += file.bytes;
    }
    if !bucket_intact(&dir, &manifest.engine_files) {
        return Err(fail("内置运行时文件不完整").detail(dir.display().to_string()));
    }
    write_marker(&dir, manifest);
    sweep_old_buckets(layout, &manifest.engine_dir);
    Ok(dir)
}

/// 写桶标记，供启动 GC 识别本包桶。写失败不拦启动（旧内置名兜底识别）。
fn write_marker(dir: &Path, manifest: &RuntimePackManifest) {
    let marker = serde_json::json!({
        "schemaVersion": manifest.schema_version,
        "engineDir": manifest.engine_dir,
    });
    if let Err(err) = crate::engine::store::write_json(&dir.join(PACK_MARKER), &marker) {
        eprintln!("[launcher] 运行时桶标记写入失败：{}", err.message);
    }
}

/// 版本切换后回收旧引擎桶：只删带本包标记的直接子目录，或旧版内置桶名；
/// `runtime/<id>/<version>/` 形态的签名运行时包（如 Kotera）绝不碰。
///
/// 调用前提是当前桶已校验完好——新桶没备好之前不动旧桶，避免一次失败下载把
/// 玩家唯一可用的缓存删掉。
fn sweep_old_buckets(layout: &LauncherLayout, current: &str) {
    let runtime = layout.runtime_dir();
    let Ok(entries) = std::fs::read_dir(&runtime) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name == current || name.starts_with('.') {
            continue;
        }
        let is_pack_bucket = path.join(PACK_MARKER).is_file()
            || (name == LEGACY_ENGINE_DIR && path.join(ENGINE_EXE).is_file());
        if !is_pack_bucket {
            continue;
        }
        match std::fs::remove_dir_all(&path) {
            Ok(()) => eprintln!("[launcher] 已回收旧运行时桶：runtime/{name}"),
            Err(err) => eprintln!("[launcher] 旧运行时桶回收失败：{name}：{err}"),
        }
    }
}

/// 启动 GC 入口：按当前清单回收非当前版本的引擎桶（后台线程调用，失败只记日志）。
///
/// 启动路径不做 SHA-1（§13 启动预算），只用 `Emuera.exe` 存在性做廉价闸门：当前清单
/// 声明的桶尚未就位时（典型：远端清单刚刷新、引擎还没经 [`ensure`] 下载）绝不动旧桶——
/// 否则会把玩家唯一可用的旧引擎删掉，下载失败或离线时无法启动。新桶完整性与回收顺序
/// 由 [`ensure`] 保证（桶完好后才 sweep），这里只做启动期的保守清理。
pub fn gc_old_buckets(layout: &LauncherLayout) {
    let manifest = load_manifest(layout);
    let current_ready = layout
        .runtime_dir()
        .join(&manifest.engine_dir)
        .join(ENGINE_EXE)
        .is_file();
    if !current_ready {
        return;
    }
    sweep_old_buckets(layout, &manifest.engine_dir);
}

/// 游戏自带引擎是不是「CLR 2 且本机没启用 .NET Framework 3.5」。
///
/// 这种引擎直接拉起只会被 CLR 拒绝；系统弹的 3.5 安装提示又随进程的 Job 一起回收，
/// 玩家只能看到一条 crashed。改用内置引擎（.NET Framework 4.x）零安装直接跑。
pub fn exe_needs_bundled_engine(path: &Path) -> bool {
    let Some(image) = crate::platform::pe::inspect(path) else {
        return false;
    };
    if !image.runnable_on_host() {
        return true;
    }
    if image.clr_version.is_some() {
        return engine_needs_replacing(
            Some(&image),
            crate::platform::dotnet::framework35_present(),
        );
    }
    // 框架依赖的 .NET 6+ apphost 缺共享运行时时同样弹框即退，内置 v24（CLR 4）可兜底。
    crate::platform::pe::needs_core_runtime(path)
        && crate::platform::dotnet::core_runtime_issue(path).is_some()
}

/// 纯判据（单测直接锁边界）：CLR 1/2 程序集 + 本机没有 .NET Framework 3.5。
fn engine_needs_replacing(
    image: Option<&crate::platform::pe::ManagedImage>,
    has_framework35: bool,
) -> bool {
    image
        .map(|image| image.needs_legacy_framework())
        .unwrap_or(false)
        && !has_framework35
}

/// 把引擎落进游戏根，返回 `executable.relativePath` 该写的名字。
///
/// **包里已经有引擎就原样用**：`eraQueenA+.exe`、`EraSQN.exe` 这类改名引擎由游戏侧的
/// 取证探测器认出来（[`crate::engine::execprobe`]），这里直接回报它的名字，
/// 绝不为了"统一"把玩家自带的引擎换掉。找不到、或自带引擎在当前机器上不可用
/// （CLR v1/v2 缺 .NET Framework 3.5、框架依赖 .NET 6+ 缺共享运行时、PE 架构与宿主不符）
/// 时才注入内置的那份。
///
/// 目标已存在时**先 unlink**：硬链接就地覆盖会写穿到共享缓存，把全机引擎改坏。
pub fn inject(
    layout: &LauncherLayout,
    root: &Path,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<String> {
    if let Some(existing) = crate::engine::execprobe::probe(root) {
        let usable = crate::engine::paths::resolve_relative(root, &existing)
            .map(|path| !exe_needs_bundled_engine(&path))
            .unwrap_or(false);
        if usable {
            eprintln!("[launcher] 游戏自带引擎，不再注入：{existing}");
            return Ok(existing);
        }
        eprintln!(
            "[launcher] 游戏自带引擎在当前机器上不可用（缺运行时或架构不兼容），改用内置引擎：{existing}"
        );
        return inject_bundled(layout, root, cancel, progress);
    }
    inject_bundled(layout, root, cancel, progress)
}

fn inject_bundled(
    layout: &LauncherLayout,
    root: &Path,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<String> {
    let manifest = load_manifest(layout);
    let first_error = match ensure_with(layout, &manifest, cancel, progress)
        .and_then(|cache| place_engine_files(&cache, root, &manifest.engine_files))
    {
        Ok(()) => return Ok(ENGINE_EXE.to_string()),
        Err(err) => err,
    };
    if cancel.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(first_error);
    }
    // 本地清单可能被远端刷新成需要联网的版本；离线 / 远端失效 / 缓存目录异常时
    // 必须退回编译进安装包的可信引擎，而不是让玩家卡在「检查网络后重试」。
    eprintln!(
        "[launcher] 运行时清单引擎不可用（{}），回退内置引擎",
        first_error.message
    );
    let bundled = default_manifest();
    if manifest != bundled {
        if let Ok(cache) = ensure_with(layout, &bundled, cancel, progress) {
            if place_engine_files(&cache, root, &bundled.engine_files).is_ok() {
                return Ok(ENGINE_EXE.to_string());
            }
        }
    }
    // 最后兜底：缓存桶本身不可写（只读数据根 / 目录被占成文件 / 磁盘异常）时，
    // 直接把编译内置字节原子写到游戏根；只要实例写域可用就能启动。
    let last_error = match write_bundled_engine_direct(root) {
        Ok(()) => return Ok(ENGINE_EXE.to_string()),
        Err(err) => err,
    };
    let detail = match last_error.detail.as_deref() {
        Some(extra) => format!(
            "{}；内置兜底失败：{}（{extra}）",
            first_error.message, last_error.message
        ),
        None => format!(
            "{}；内置兜底失败：{}",
            first_error.message, last_error.message
        ),
    };
    // 最后一次落盘失败若是磁盘/权限等 IO 问题，保留可执行原因，别笼统报成「缺运行环境」。
    let (code, message) = if last_error.code == ErrorCode::Internal.as_str() {
        (ErrorCode::Internal, last_error.message)
    } else {
        (
            ErrorCode::RuntimeMissing,
            format!("准备游戏程序失败：{}", last_error.message),
        )
    };
    Err(LauncherErrorDto::new(code, message)
        .detail(detail)
        .with_retryable(true))
}

fn write_bundled_engine_direct(root: &Path) -> LauncherResult<()> {
    std::fs::create_dir_all(root)
        .map_err(|err| crate::core::error::io_failure("创建游戏目录", root, &err))?;
    let dest = root.join(ENGINE_EXE);
    crate::platform::fs::remove_path_force(&dest)
        .map_err(|err| crate::core::error::io_failure("清理旧的引擎文件", &dest, &err))?;
    crate::engine::store::atomic_write(&dest, BUNDLED_ENGINE)?;
    let placed = crate::engine::download::sha1_file(&dest)
        .map(|sha1| sha1.eq_ignore_ascii_case(BUNDLED_ENGINE_SHA1))
        .unwrap_or(false);
    if !placed {
        return Err(fail("内置引擎落盘校验失败").detail(dest.display().to_string()));
    }
    Ok(())
}

/// 记录里的 .exe 根本无法被 Windows 加载（0 字节、文本残尸、损坏 PE）。
///
/// 与 `exe_needs_bundled_engine` 分开：安装阶段与既有夹具允许保留探测到的自带
/// 引擎文件名（哪怕夹具是假字节）；只有真正要拉起进程的启动路径才据此替换。
pub fn exe_is_unlaunchable(path: &Path) -> bool {
    crate::platform::pe::inspect(path).is_none()
}

/// 不需要进度的地方（修复、后台自愈）：仍走同一条下载路径，只是不回报字节。
pub fn inject_silent(layout: &LauncherLayout, root: &Path) -> LauncherResult<String> {
    let cancel = AtomicBool::new(false);
    inject(layout, root, &cancel, &|_: u64, _: u64| {})
}

/// 强制把内置引擎落进游戏根，不问包里有没有自带引擎。
///
/// 给启动路径的兜底用：自带引擎本身不可用（CLR 2 缺 .NET Framework 3.5）时
/// 必须换掉，不能再让 `probe` 把同一份坏引擎报回来。
pub fn inject_bundled_silent(layout: &LauncherLayout, root: &Path) -> LauncherResult<String> {
    let cancel = AtomicBool::new(false);
    inject_bundled(layout, root, &cancel, &|_: u64, _: u64| {})
}

fn place_engine_files(cache: &Path, root: &Path, files: &[PackFile]) -> LauncherResult<()> {
    for file in files {
        let source = cache.join(&file.path);
        let dest = root.join(&file.path);
        // 目标可能是玩家改成的只读文件/目录，或仍硬链接到旧缓存：统一先断目录项，
        // 再硬链接/原子复制，绝不原地覆盖共享缓存。
        crate::platform::fs::replace_file_from(&source, &dest)
            .map_err(|err| crate::core::error::io_failure("写入引擎文件", &dest, &err))?;
    }
    Ok(())
}

/// 内置默认清单的注入（仅既有测试使用；生产走 [`place_engine_files`]）。
#[cfg(test)]
fn place(cache: &Path, root: &Path) -> LauncherResult<()> {
    place_engine_files(cache, root, &default_manifest().engine_files)
}

fn font_cache_dir_for(layout: &LauncherLayout, manifest: &RuntimePackManifest) -> PathBuf {
    cache_dir_for(layout, manifest).join(FONTS_DIR)
}

fn fonts_intact(dir: &Path, fonts: &[PackFile]) -> bool {
    bucket_intact(dir, fonts)
}

/// 确保缓存里有字符画字体，返回缓存目录。已完整时零网络。
fn ensure_fonts(
    layout: &LauncherLayout,
    manifest: &RuntimePackManifest,
) -> LauncherResult<PathBuf> {
    let dir = font_cache_dir_for(layout, manifest);
    if fonts_intact(&dir, &manifest.font_files) {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir)
        .map_err(|err| crate::core::error::io_failure("创建字体缓存", &dir, &err))?;
    let client = crate::engine::install::client()?;
    let cancel = AtomicBool::new(false);
    for font in &manifest.font_files {
        let dest = dir.join(&font.path);
        if file_intact(&dir, font) {
            continue;
        }
        crate::platform::fs::remove_path_force(&dest)
            .map_err(|err| crate::core::error::io_failure("清理损坏的字体文件", &dest, &err))?;
        tauri::async_runtime::block_on(crate::engine::download::download(
            &client,
            &font.url,
            &dest,
            Some(&font.sha1),
            &cancel,
            &|_: u64, _: u64| {},
        ))
        .map_err(|err| {
            LauncherErrorDto::new(ErrorCode::RuntimeMissing, "字符画字体下载失败")
                .detail(err.message)
        })?;
    }
    if !fonts_intact(&dir, &manifest.font_files) {
        return Err(fail("字符画字体不完整").detail(dir.display().to_string()));
    }
    Ok(dir)
}

/// 把缺的字符画字体补进游戏根，返回补了哪几个。
///
/// 只补缺失的：玩家自己换过一个同名但内容不同的字体（自定义 AA 字形很常见），
/// 那是他的选择，不能因为"文件长度不对"就覆盖掉。
pub fn inject_fonts_silent(layout: &LauncherLayout, root: &Path) -> LauncherResult<Vec<String>> {
    let manifest = load_manifest(layout);
    let missing = fonts_absent_for(root, &manifest.font_files);
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    let cache = ensure_fonts(layout, &manifest)?;
    place_font_files(&cache, root, &missing)?;
    Ok(missing)
}

/// 游戏根 `font/` 下**文件不存在**的那几份。存在即视为玩家已满足（不论内容）。
fn fonts_absent_for(root: &Path, fonts: &[PackFile]) -> Vec<String> {
    fonts
        .iter()
        .filter(|font| !root.join("font").join(&font.path).exists())
        .map(|font| font.path.clone())
        .collect()
}

/// 内置默认字体清单的缺失判定（仅既有测试使用；生产走 [`fonts_absent_for`]）。
#[cfg(test)]
fn fonts_absent_in(root: &Path) -> Vec<&'static str> {
    FONTS
        .iter()
        .filter(|font| !root.join("font").join(font.name).exists())
        .map(|font| font.name)
        .collect()
}

fn place_font_files(cache: &Path, root: &Path, names: &[String]) -> LauncherResult<()> {
    let dir = root.join("font");
    std::fs::create_dir_all(&dir)
        .map_err(|err| crate::core::error::io_failure("创建字体目录", &dir, &err))?;
    for name in names {
        let source = cache.join(name);
        let dest = dir.join(name);
        // 双保险：只补缺失，绝不覆盖玩家换过的同名字体。
        if dest.exists() {
            continue;
        }
        crate::platform::fs::replace_file_from(&source, &dest)
            .map_err(|err| crate::core::error::io_failure("写入字符画字体", &dest, &err))?;
    }
    Ok(())
}

/// 内置默认字体的放置（仅既有测试使用；返回静态名）。
#[cfg(test)]
fn place_fonts(
    cache: &Path,
    root: &Path,
    names: &[&'static str],
) -> LauncherResult<Vec<&'static str>> {
    let owned: Vec<String> = names.iter().map(|name| name.to_string()).collect();
    place_font_files(cache, root, &owned)?;
    Ok(names.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "baka-runtime-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sha1_hex(body: &[u8]) -> String {
        use sha1::{Digest, Sha1};
        let mut hasher = Sha1::new();
        hasher.update(body);
        format!("{:x}", hasher.finalize())
    }

    /// 本地 loopback 源：收到一次请求就把固定 body 发回去（默认套件零外网）。
    fn serve_once(listener: TcpListener, body: Vec<u8>, seen: mpsc::Sender<()>) {
        let (mut socket, _) = listener.accept().unwrap();
        let mut raw = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = socket.read(&mut buffer).unwrap();
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&buffer[..read]);
            if raw.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let _ = seen.send(());
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        socket.write_all(header.as_bytes()).unwrap();
        socket.write_all(&body).unwrap();
    }

    /// 测试用：同一端口按请求行是否含 `.sig` 回清单或签名，处理两次连接后通知。
    fn serve_manifest_pair(
        listener: TcpListener,
        manifest: Vec<u8>,
        signature: Vec<u8>,
        seen: mpsc::Sender<()>,
    ) {
        for _ in 0..2 {
            let Ok((mut socket, _)) = listener.accept() else {
                break;
            };
            let mut buffer = [0u8; 2048];
            let read = socket.read(&mut buffer).unwrap_or(0);
            let request_line = String::from_utf8_lossy(&buffer[..read]);
            let is_sig = request_line
                .lines()
                .next()
                .map_or(false, |line| line.contains(".sig"));
            let body = if is_sig { &signature } else { &manifest };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(header.as_bytes());
            let _ = socket.write_all(body);
            let _ = socket.flush();
        }
        let _ = seen.send(());
    }

    fn manifest(engine_dir: &str, body: &[u8], url: &str) -> RuntimePackManifest {
        RuntimePackManifest {
            schema_version: SCHEMA_VERSION,
            engine_dir: engine_dir.to_string(),
            engine_files: vec![PackFile {
                path: "Emuera.exe".to_string(),
                url: url.to_string(),
                sha1: sha1_hex(body),
                bytes: body.len() as u64,
            }],
            font_files: Vec::new(),
        }
    }

    // 风险：注入前没有 unlink 旧的 `Emuera.exe`，硬链接（或覆盖写）会直接改穿到
    // 共享缓存那一份 —— 一次安装把全机所有抽了这一行的实例一起改坏。
    #[test]
    fn inject_unlinks_target_before_linking() {
        let base = temp_dir("inject");
        let cache = base.join("cache");
        let root = base.join("game");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        for file in FILES {
            std::fs::write(cache.join(file.name), b"new").unwrap();
        }
        std::fs::write(root.join(ENGINE_EXE), b"old-launcher").unwrap();

        place(&cache, &root).unwrap();

        let placed = std::fs::read(root.join(ENGINE_EXE)).unwrap();
        assert_eq!(placed, b"new");
        let cached = std::fs::read(cache.join(ENGINE_EXE)).unwrap();
        assert_eq!(cached, b"new", "缓存不能被写成旧壳的内容");
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：本地清单被远端源刷新后，断网 / 远端失效时启动仍去下载引擎，内置兜底形同虚设；
    // 且目标被玩家做成只读/目录时清理失败，补位引擎写不进去。
    #[test]
    fn unreachable_manifest_falls_back_to_bundled_engine_over_blocked_target() {
        let base = temp_dir("bundled-fallback");
        let layout = LauncherLayout::new(&base);
        layout.ensure_root().unwrap();
        let root = base.join("game");
        std::fs::create_dir_all(root.join(ENGINE_EXE)).unwrap();
        std::fs::write(root.join(ENGINE_EXE).join("blocker"), b"x").unwrap();
        let remote = RuntimePackManifest {
            schema_version: SCHEMA_VERSION,
            engine_dir: "remote-only-v99".to_string(),
            engine_files: vec![PackFile {
                path: ENGINE_EXE.to_string(),
                url: "http://127.0.0.1:1/Emuera.exe".to_string(),
                sha1: "0".repeat(40),
                bytes: 1234,
            }],
            font_files: Vec::new(),
        };
        std::fs::write(
            base.join(MANIFEST_FILE),
            serde_json::to_vec(&remote).unwrap(),
        )
        .unwrap();

        let name = inject_bundled_silent(&layout, &root).expect("离线必须回退内置引擎");
        assert_eq!(name, ENGINE_EXE);
        let placed = std::fs::read(root.join(ENGINE_EXE)).unwrap();
        assert_eq!(placed, BUNDLED_ENGINE);
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：0 字节 / 非 PE 残尸无法被 Windows 拉起，启动路径必须能识别出来换内置引擎。
    #[test]
    fn non_pe_and_empty_targets_are_unlaunchable() {
        let base = temp_dir("non-pe");
        let empty = base.join("empty.exe");
        std::fs::write(&empty, b"").unwrap();
        let text = base.join("fake.exe");
        std::fs::write(&text, b"not-a-pe").unwrap();
        let real = base.join("real.exe");
        std::fs::write(&real, BUNDLED_ENGINE).unwrap();
        assert!(exe_is_unlaunchable(&empty));
        assert!(exe_is_unlaunchable(&text));
        assert!(!exe_is_unlaunchable(&real));
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：CLR v2 与 v4 混判 —— 缺 .NET Framework 3.5 时放行 v2 引擎（启动即 crashed），
    // 或把本机能跑的 v4 / 有 3.5 的 v2 引擎无故换成内置引擎。
    #[test]
    fn legacy_engine_is_replaced_only_when_framework35_is_missing() {
        use crate::platform::pe::ManagedImage;
        let legacy = ManagedImage {
            machine: 0x014C,
            clr_version: Some("v2.0.50727".to_string()),
        };
        let modern = ManagedImage {
            machine: 0x014C,
            clr_version: Some("v4.0.30319".to_string()),
        };
        assert!(engine_needs_replacing(Some(&legacy), false));
        assert!(!engine_needs_replacing(Some(&legacy), true));
        assert!(!engine_needs_replacing(Some(&modern), false));
        assert!(!engine_needs_replacing(None, false));
    }

    // 风险：v2 自带引擎缺 3.5 时兜底仍问「包里有没有引擎」，把同一份起不来的引擎报回来，
    // 启动陷入崩溃循环；而强制注入时误删游戏自带的 exe 也不行。
    #[test]
    fn bundled_injection_replaces_an_unusable_own_engine() {
        let base = temp_dir("bundled-force");
        let layout = LauncherLayout::new(&base);
        layout.ensure_root().unwrap();
        let root = base.join("game");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("eraQueenA+.exe"), b"legacy-engine").unwrap();

        let name = inject_bundled_silent(&layout, &root).expect("内置引擎注入必须成功");
        assert_eq!(name, ENGINE_EXE);
        assert!(root.join(ENGINE_EXE).is_file(), "必须落内置引擎");
        assert_eq!(
            std::fs::read(root.join("eraQueenA+.exe")).unwrap(),
            b"legacy-engine",
            "游戏自带的 exe 原样留着，不能因为换引擎被删"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：字符画字体"补齐"时把玩家自己换过的同名文件覆盖掉 —— 那可能是他为了
    // 某个 mod 特意改的字形，一次启动就被静默还原成官方那份。
    #[test]
    fn inject_fonts_keeps_an_existing_file() {
        let base = temp_dir("fonts");
        let root = base.join("game");
        std::fs::create_dir_all(root.join("font")).unwrap();
        let mine = root.join("font").join("Saitamaar.ttf");
        std::fs::write(&mine, b"player-custom-aa").unwrap();

        // 缓存里没有字体时也一文件都不该动：已存在即跳过，连下载都不触发。
        let cache = base.join("cache");
        let missing = fonts_absent_in(&root);
        assert!(missing.is_empty(), "已存在就不补");
        let filled = place_fonts(&cache, &root, &missing).unwrap();
        assert!(filled.is_empty());
        assert_eq!(std::fs::read(&mine).unwrap(), b"player-custom-aa");
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：只判「文件在不在」会漏掉 0 字节的残尸，游戏照样画不出 AA；
    // 而按长度判又会覆盖玩家自定义字形 —— 两种判据的边界写在这里。
    #[test]
    fn only_absent_fonts_are_copied_in() {
        let base = temp_dir("fonts-absent");
        let root = base.join("game");
        let cache = base.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        for font in FONTS {
            std::fs::write(cache.join(font.name), b"official-aa").unwrap();
        }
        let missing = fonts_absent_in(&root);
        assert_eq!(missing.len(), FONTS.len(), "一个都没有时要全部补");
        let filled = place_fonts(&cache, &root, &missing).unwrap();
        assert_eq!(filled, missing);
        for font in FONTS {
            assert_eq!(
                std::fs::read(root.join("font").join(font.name)).unwrap(),
                b"official-aa"
            );
        }
        assert!(fonts_absent_in(&root).is_empty(), "补完就不该再报缺");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 风险：内置引擎（空 url）在落盘分支上被当成"没有下载地址"直接报错，或者写出来的
    /// 字节与声明的 sha1 不符 —— 后者会让每次启动都重写一次、且把坏引擎链接进游戏根。
    #[test]
    fn bundled_engine_materializes_into_cache_with_matching_sha1() {
        let base = temp_dir("bundled");
        let layout = LauncherLayout::new(&base);
        layout.ensure_root().unwrap();
        let manifest = default_manifest();
        assert_eq!(manifest.engine_dir, "emuera-v24");
        assert_eq!(manifest.engine_files.len(), 1);
        assert_eq!(manifest.engine_files[0].sha1, BUNDLED_ENGINE_SHA1);

        let dir = ensure_with(&layout, &manifest, &AtomicBool::new(false), &|_, _| {}).unwrap();
        let placed = dir.join(ENGINE_EXE);
        assert!(placed.is_file());
        let bytes = std::fs::read(&placed).unwrap();
        assert_eq!(bytes.len(), BUNDLED_ENGINE.len());
        assert_eq!(
            crate::engine::download::sha1_file(&placed).unwrap(),
            BUNDLED_ENGINE_SHA1
        );
        // 第二次必须零写：文件已在且完整。
        let again = ensure_with(&layout, &manifest, &AtomicBool::new(false), &|_, _| {}).unwrap();
        assert_eq!(again, dir);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 风险：缓存文件长度对但内容被改一字节（截断/写坏的同长残尸），旧逻辑只比长度
    /// 会判"已就绪"，玩家启动即崩。必须判损坏、删掉重下，而不是带病放行。
    #[test]
    fn same_length_corrupt_cache_is_redownloaded() {
        let base = temp_dir("corrupt");
        let layout = LauncherLayout::new(&base);
        let body = b"engine-bytes-0123456789-abcdef".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, seen_rx) = mpsc::channel();
        let served = body.clone();
        let server = std::thread::spawn(move || serve_once(listener, served, seen_tx));

        let url = format!("http://{addr}/Emuera.exe");
        save_manifest(&layout, &manifest("test-engine-v1", &body, &url)).unwrap();
        let bucket = layout.runtime_dir().join("test-engine-v1");
        std::fs::create_dir_all(&bucket).unwrap();
        let mut corrupt = body.clone();
        corrupt[0] ^= 0xFF; // 同长度改一字节：长度判据发现不了
        std::fs::write(bucket.join("Emuera.exe"), &corrupt).unwrap();

        let dir = ensure(&layout, &AtomicBool::new(false), &|_, _| {}).unwrap();
        assert_eq!(dir, bucket);
        assert_eq!(
            std::fs::read(bucket.join("Emuera.exe")).unwrap(),
            body,
            "损坏文件必须被重下覆盖"
        );
        assert_eq!(
            seen_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            (),
            "必须触发一次下载"
        );
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 风险：清单引擎目录名变化后，旧桶被当成新版本复用（半新半旧、串味），
    /// 或旧桶永久残留成孤儿目录；同时不能误删 `runtime/<id>/<version>/` 签名包。
    #[test]
    fn manifest_switch_uses_new_bucket_and_reclaims_old() {
        let base = temp_dir("switch");
        let layout = LauncherLayout::new(&base);
        let body1 = b"engine-v1-content-0001".to_vec();
        let body2 = b"engine-v2-content-0002-different".to_vec();

        let listener1 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr1 = listener1.local_addr().unwrap();
        let (tx1, rx1) = mpsc::channel();
        let served1 = body1.clone();
        let server1 = std::thread::spawn(move || serve_once(listener1, served1, tx1));
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let (tx2, rx2) = mpsc::channel();
        let served2 = body2.clone();
        let server2 = std::thread::spawn(move || serve_once(listener2, served2, tx2));

        save_manifest(
            &layout,
            &manifest("pack-v1", &body1, &format!("http://{addr1}/e")),
        )
        .unwrap();
        let dir1 = ensure(&layout, &AtomicBool::new(false), &|_, _| {}).unwrap();
        assert_eq!(dir1, layout.runtime_dir().join("pack-v1"));
        assert!(dir1.join("Emuera.exe").is_file());

        // 签名运行时包（两级目录）与本包桶同处 runtime/，切换时绝不能被误删。
        let signed = layout.runtime_dir().join("kotera").join("1.0.0");
        std::fs::create_dir_all(&signed).unwrap();
        std::fs::write(signed.join("package.json"), b"{}").unwrap();

        save_manifest(
            &layout,
            &manifest("pack-v2", &body2, &format!("http://{addr2}/e")),
        )
        .unwrap();
        let dir2 = ensure(&layout, &AtomicBool::new(false), &|_, _| {}).unwrap();

        assert_eq!(
            dir2,
            layout.runtime_dir().join("pack-v2"),
            "必须按新版本分桶"
        );
        assert_eq!(
            std::fs::read(dir2.join("Emuera.exe")).unwrap(),
            body2,
            "新桶必须是新版本内容，不能复用旧桶"
        );
        assert!(
            !layout.runtime_dir().join("pack-v1").exists(),
            "旧版本桶在新桶完好后必须回收"
        );
        assert!(signed.exists(), "签名运行时包目录不能被当旧桶删掉");

        rx1.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        rx2.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        server1.join().unwrap();
        server2.join().unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 风险：远端清单已换代但新引擎桶尚未下载时，启动 GC 若直接按新清单 sweep，
    /// 会把玩家唯一可用的旧桶删掉；此后下载失败或离线即无法启动。启动 GC 必须在
    /// 当前桶就位后才回收旧桶，与 ensure「桶完好后才 sweep」是同一条安全前提。
    #[test]
    fn startup_gc_keeps_old_bucket_until_current_bucket_present() {
        let base = temp_dir("gc-safe");
        let layout = LauncherLayout::new(&base);

        // 旧版本桶：带本包标记与引擎 exe，模拟玩家已装好的可用引擎。
        let old_bucket = layout.runtime_dir().join("pack-v1");
        std::fs::create_dir_all(&old_bucket).unwrap();
        std::fs::write(
            old_bucket.join(PACK_MARKER),
            r#"{"schemaVersion":1,"engineDir":"pack-v1"}"#,
        )
        .unwrap();
        std::fs::write(old_bucket.join(ENGINE_EXE), b"old-engine").unwrap();

        // 远端清单已指向 pack-v2，但新桶还没下载（手动刷新只拉清单的窗口）。
        save_manifest(
            &layout,
            &manifest(
                "pack-v2",
                b"new-engine-bytes",
                "http://127.0.0.1:1/Emuera.exe",
            ),
        )
        .unwrap();

        gc_old_buckets(&layout);
        assert!(
            old_bucket.join(ENGINE_EXE).is_file(),
            "新桶未就位时启动 GC 必须保留旧桶，不能先删唯一可用缓存"
        );

        // 新桶就位后，启动 GC 仍要正常回收旧桶（稳态清理不被闸门误伤）。
        let new_bucket = layout.runtime_dir().join("pack-v2");
        std::fs::create_dir_all(&new_bucket).unwrap();
        std::fs::write(new_bucket.join(ENGINE_EXE), b"new-engine").unwrap();
        gc_old_buckets(&layout);
        assert!(!old_bucket.exists(), "当前桶就位后旧桶应被回收");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 风险：旧的无 `schemaVersion` 清单迁移时被当成"缓存全废"，把玩家已下载且
    /// 完好的缓存清空。迁移只应让缓存进入"重新校验"，sha1 过了就原样复用。
    #[test]
    fn old_unversioned_manifest_migrates_without_wiping_valid_cache() {
        let base = temp_dir("migrate");
        let layout = LauncherLayout::new(&base);
        let body = b"built-in-engine-bytes-0001".to_vec();
        let digest = sha1_hex(&body);

        // 旧格式：没有 schemaVersion，引擎目录用旧内置桶名。
        let old_json = serde_json::json!({
            "engineDir": "emuera-skia-v18",
            "engineFiles": [{
                "path": "Emuera.exe",
                "url": "http://127.0.0.1:1/Emuera.exe",
                "sha1": digest,
                "bytes": body.len()
            }],
            "fontFiles": []
        });
        std::fs::create_dir_all(layout.root()).unwrap();
        std::fs::write(
            layout.root().join(MANIFEST_FILE),
            serde_json::to_vec(&old_json).unwrap(),
        )
        .unwrap();

        let bucket = layout.runtime_dir().join(LEGACY_ENGINE_DIR);
        std::fs::create_dir_all(&bucket).unwrap();
        std::fs::write(bucket.join("Emuera.exe"), &body).unwrap();

        let migrated = load_manifest(&layout);
        assert_eq!(
            migrated.schema_version, SCHEMA_VERSION,
            "旧清单要迁移到当前版本"
        );
        assert_eq!(migrated.engine_dir, LEGACY_ENGINE_DIR);

        // 缓存 sha1 完好：ensure 必须零网络命中，文件原样保留，不做无谓清空。
        let dir = ensure(&layout, &AtomicBool::new(false), &|_, _| {}).unwrap();
        assert_eq!(dir, bucket);
        assert_eq!(std::fs::read(bucket.join("Emuera.exe")).unwrap(), body);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 风险：远端清单写入端没接通时，"版本可更新"只剩本地文件手动覆盖；接通后必须证明
    /// 拉取→验签→落盘→ensure 换代：旧 bucket 被回收、新 bucket 被下载，而不是复用旧桶。
    #[test]
    fn remote_manifest_refresh_switches_bucket_and_downloads() {
        use ed25519_dalek::Signer;
        let base = temp_dir("remote-refresh");
        let layout = LauncherLayout::new(&base);

        let body1 = b"engine-v1-content-0001".to_vec();
        let body2 = b"engine-v2-content-0002-different".to_vec();

        // 首装 v1：本地清单 + loopback 引擎源。
        let listener1 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr1 = listener1.local_addr().unwrap();
        let (tx1, rx1) = mpsc::channel();
        let served1 = body1.clone();
        let server1 = std::thread::spawn(move || serve_once(listener1, served1, tx1));
        let m1 = manifest("pack-v1", &body1, &format!("http://{addr1}/Emuera.exe"));
        save_manifest(&layout, &m1).unwrap();
        let bucket1 = layout.runtime_dir().join("pack-v1");
        let dir1 = ensure(&layout, &AtomicBool::new(false), &|_, _| {}).unwrap();
        assert_eq!(dir1, bucket1);
        assert!(bucket1.join("Emuera.exe").is_file());
        rx1.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        server1.join().unwrap();

        // 发布方密钥对 v2 清单字节原样签名（与 signed.rs 口径一致）。
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let keys = vec![crate::engine::signed::TrustedKey::from_hex(
            "publisher",
            &hex::encode(verifying_key.to_bytes()),
        )
        .unwrap()];

        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let (tx2, rx2) = mpsc::channel();
        let served2 = body2.clone();
        let server2 = std::thread::spawn(move || serve_once(listener2, served2, tx2));
        let m2 = manifest("pack-v2", &body2, &format!("http://{addr2}/Emuera.exe"));
        let m2_bytes = serde_json::to_vec(&m2).unwrap();
        let signature_hex = hex::encode(signing_key.sign(&m2_bytes).to_bytes());

        // 远端清单与签名走同一 loopback 源：refresh 依次取 <url> 与 <url>.sig。
        let manifest_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let manifest_addr = manifest_listener.local_addr().unwrap();
        let (manifest_tx, manifest_rx) = mpsc::channel();
        let manifest_server = std::thread::spawn(move || {
            serve_manifest_pair(
                manifest_listener,
                m2_bytes.clone(),
                signature_hex.as_bytes().to_vec(),
                manifest_tx,
            )
        });

        let refreshed = refresh_manifest(
            &layout,
            &format!("http://{manifest_addr}/runtime-pack.json"),
            &keys,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(refreshed.engine_dir, "pack-v2");
        assert_eq!(
            load_manifest(&layout).engine_dir,
            "pack-v2",
            "验签通过的远端清单必须落盘覆盖旧本地清单"
        );
        manifest_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        manifest_server.join().unwrap();

        // 下次 ensure 按新清单换代：下载 v2 到新桶，旧桶回收。
        let dir2 = ensure(&layout, &AtomicBool::new(false), &|_, _| {}).unwrap();
        assert_eq!(dir2, layout.runtime_dir().join("pack-v2"));
        assert_eq!(
            std::fs::read(dir2.join("Emuera.exe")).unwrap(),
            body2,
            "新桶必须下载 v2 内容"
        );
        assert!(!bucket1.exists(), "旧桶在新桶完好后必须回收");
        rx2.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        server2.join().unwrap();

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 风险：信任锚表为空时仍先联网拉清单/签名、到验签阶段才失败（既浪费流量又把
    /// “没信任”当成可刷新），或跳过前就写状态/覆盖本地清单。必须在联网前 fail-closed：
    /// 不发任何请求、不写刷新状态、不覆盖本地清单。
    #[test]
    fn refresh_without_trust_anchor_skips_before_network_and_writes_nothing() {
        let base = temp_dir("no-trust");
        let layout = LauncherLayout::new(&base);
        layout.ensure_root().unwrap();

        // loopback 哨兵：本地清单把刷新源指过来，一旦越过信任闸就会真的连入。
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let override_json = serde_json::json!({
            "schemaVersion": SCHEMA_VERSION,
            "sourceUrl": format!("http://{addr}/runtime-pack.json"),
        });
        let manifest_path = layout.root().join(MANIFEST_FILE);
        std::fs::write(&manifest_path, serde_json::to_vec(&override_json).unwrap()).unwrap();
        let before = std::fs::read(&manifest_path).unwrap();

        let outcome = refresh_if_due(&layout, &AtomicBool::new(false), false)
            .expect("空信任表是显式跳过（Ok），不是错误");
        assert_eq!(outcome, RefreshOutcome::NoTrustAnchor);

        // 零网络：loopback 没有任何连接进来。
        assert!(
            listener.accept().is_err(),
            "无信任锚必须在联网前跳过，不能发起请求"
        );
        // 不写节流状态，也不覆盖已有的本地清单。
        assert!(
            !layout.root().join(REFRESH_STATE_FILE).exists(),
            "跳过不得写刷新状态"
        );
        assert_eq!(
            std::fs::read(&manifest_path).unwrap(),
            before,
            "跳过不得改写本地清单"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 风险：清单旧写法先 `resp.bytes()` 整包缓冲、之后才判 1 MiB，恶意端点返回巨大
    /// body 时进程在判大小前先吃内存。流式闸必须在接收中/接收前中止并返回既有
    /// ArchiveLimit，且清单失败后绝不再请求 `.sig`（签名校验顺序与信任锚语义不变）。
    #[test]
    fn oversized_manifest_aborts_before_signature_fetch() {
        let base = temp_dir("oversize-manifest");
        let layout = LauncherLayout::new(&base);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut connections = 0usize;
            if let Ok((mut socket, _)) = listener.accept() {
                connections += 1;
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf);
                // 声明 2 MiB 但不发 body：客户端预检即断，不进入流式累计。
                let head =
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2097152\r\nConnection: close\r\n\r\n";
                let _ = socket.write_all(head);
                let _ = socket.flush();
                let _ = socket.read(&mut buf); // 等客户端断开
            }
            // 给可能的 `.sig` 请求一个短窗口；清单阶段失败后不应有第二次连接。
            listener.set_nonblocking(true).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(800);
            while std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        connections += 1;
                        let mut buf = [0u8; 4096];
                        let _ = socket.read(&mut buf);
                        let _ = socket.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 128\r\nConnection: close\r\n\r\n",
                        );
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
                }
            }
            let _ = tx.send(connections);
        });

        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let keys = vec![crate::engine::signed::TrustedKey::from_hex(
            "publisher",
            &hex::encode(signing_key.verifying_key().to_bytes()),
        )
        .unwrap()];

        let err = refresh_manifest(
            &layout,
            &format!("http://{addr}/runtime-pack.json"),
            &keys,
            &AtomicBool::new(false),
        )
        .expect_err("超限清单必须失败");
        assert_eq!(err.code, "LAUNCHER_ARCHIVE_LIMIT");

        let connections = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(connections, 1, "清单超限后不得继续请求 .sig");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }
}
