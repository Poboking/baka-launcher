//! 前端资源后台自更新：启动后在后台 Io 通道拉取 `latest-web.json` 指针，
//! 下载签名资源包并复用 [`crate::engine::assets::install_package`] 验签落版，
//! 成功只更新 `current.json` 指针（下次启动生效）；运行中不替换页面、不 reload、不退出。
//!
//! 信任模型：指针只是发现元数据，包本身仍走 ed25519 + BLAKE3 树校验，
//! 指针被篡改最多把下载引到一个验不过的包；信任锚 fail-closed 不变。
//!
//! 节流与幂等：`auto-update.json` 持久化 `lastCheckedAt` / `appliedVersion`，
//! TTL 与清单缓存同量级（6h）；同版本（指针 current 或本通道 applied）不重复下载。
//! 失败语义：无网络 / 无信任锚 / 坏签名 / 半截下载一律 `blog!` 一行并保留当前版本；
//! 下载临时目录由 TempDir 兜底清理，安装暂存由 `install_package` 自行清理，不留半截目录。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::assets;
use crate::engine::sched;
use crate::engine::store;

/// 稳定指针地址：与启动器自更新共用同一个 Release 资产目录。
/// 指针文件名固定，版本号只出现在包名里，客户端无需先知道最新版本。
pub const DEFAULT_POINTER_URL: &str =
    "https://github.com/Poboking/baka-launcher/releases/latest/download/latest-web.json";
/// 真机 / 本地验证覆盖入口（仅调试用；生产默认官方地址）。
const POINTER_URL_ENV: &str = "BAKA_WEB_ASSETS_POINTER_URL";

/// 检查节流 TTL：与 `update::MANIFEST_CACHE_TTL_MS`（6h）同量级。
pub const CHECK_TTL_MS: u64 = 6 * 60 * 60 * 1000;
/// 指针文档 schema 版本。
pub const POINTER_SCHEMA_VERSION: u32 = 1;
/// 本通道持久化状态 schema 版本；字段语义变化必须升版 + 幂等迁移。
pub const STATE_SCHEMA_VERSION: u32 = 1;
/// 状态文件名（与 `current.json` / `trusted-keys.json` 同目录；assets 模块不清理它）。
pub const STATE_FILE: &str = "auto-update.json";

const MAX_POINTER_BYTES: u64 = 64 * 1024;
const MAX_PACKAGE_BYTES: u64 = 256 * 1024 * 1024;
const POINTER_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 大资源包不能用总超时：慢网下载几分钟很正常；只要持续有字节就不该中断。
const PACKAGE_READ_TIMEOUT: Duration = Duration::from_secs(120);
/// 国内网络镜像前缀（与 update / 下载层共用同一张表）；仅对 github 主机追加。
const MIRROR_PREFIXES: &[&str] = crate::engine::download::GITHUB_MIRROR_PREFIXES;

/// `latest-web.json`：远端资源指针。`url` 为绝对 http(s) 地址或相对指针目录的路径。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebAssetsPointer {
    pub schema_version: u32,
    pub version: String,
    pub url: String,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
}

/// `auto-update.json`：本通道的节流与已应用版本台账。
///
/// 全新文件，无旧形态迁移；缺失 / 损坏 / 未知 schema 一律按默认态幂等重建，
/// 原子写保证不会留下半份 JSON。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetsAutoState {
    pub schema_version: u32,
    pub last_checked_at: u64,
    pub applied_version: Option<String>,
    #[serde(default)]
    pub last_error_code: Option<String>,
    #[serde(default)]
    pub last_error_at: Option<u64>,
}

/// 一次后台检查的终态（测试与诊断用；生产日志在 `run_check` 内落 `blog!`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    /// TTL 内已检查过，未联网。
    SkippedFresh,
    /// 远端指针版本不属于当前原生版本线，未下载。
    SkippedOtherVersionLine,
    /// 无信任锚 / 信任清单不可用（fail-closed），未联网。
    NoTrust,
    /// 远端版本与当前 / 已应用一致或更低，未下载。
    AlreadyCurrent,
    /// 已下载验签并切换指针，下次启动生效。
    Applied,
    /// 检查失败（网络 / 指针 / 验签 / 下载 / 安装），当前版本保留。
    Failed,
}

/// 窗口可交互后调用：把一次检查丢进后台 Io 通道，立即返回，绝不阻塞首帧 / show。
///
/// 进程内 `AtomicBool` 防重复受理（`launcher_window_ready` 理论上只触发一次，防御重复）；
/// 跨进程的重复下载由持久化 TTL 与版本幂等挡住。
pub fn spawn_background_check(data_root: PathBuf) {
    static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
    if IN_FLIGHT.swap(true, Ordering::SeqCst) {
        return;
    }
    let pointer_url = pointer_url();
    let submitted = sched::submit(sched::Lane::Io, sched::Priority::Background, move || {
        let client = match build_client() {
            Ok(client) => client,
            Err(err) => {
                IN_FLIGHT.store(false, Ordering::SeqCst);
                crate::blog!("[assets-auto] HTTP 客户端初始化失败：{}", err.message);
                return;
            }
        };
        let now_ms = crate::engine::unix_ms() as u64;
        let _ = tauri::async_runtime::block_on(run_check_for_native(
            &data_root,
            &client,
            now_ms,
            &pointer_url,
            assets::native_version(),
        ));
        IN_FLIGHT.store(false, Ordering::SeqCst);
    });
    if let Err(err) = submitted {
        IN_FLIGHT.store(false, Ordering::SeqCst);
        crate::blog!("[assets-auto] 后台检查未受理：{}", err.message);
    }
}

fn build_client() -> LauncherResult<reqwest::Client> {
    // reqwest 用 `rustls-no-provider`：进程内 provider 只安一次，重复调用返回 Err 忽略。
    #[allow(deprecated)]
    // rustls 0.23 的 provider 安装入口尚未有稳定替代；与 install/catalog 同源。
    let _ = rustls::crypto::ring::default_provider().install_default();
    crate::engine::http::with_system_proxy(reqwest::Client::builder())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(PACKAGE_READ_TIMEOUT)
        .build()
        .map_err(|err| {
            LauncherErrorDto::new(ErrorCode::Internal, "初始化资源更新 HTTP 客户端失败")
                .detail(err.to_string())
        })
}

/// 指针地址：环境变量覆盖仅用于真机 / 本地验证；非法值回退官方地址。
fn pointer_url() -> String {
    match std::env::var(POINTER_URL_ENV) {
        Ok(value) if !value.trim().is_empty() && is_http_url(value.trim()) => {
            value.trim().to_string()
        }
        Ok(value) => {
            crate::blog!("[assets-auto] 忽略非法 {POINTER_URL_ENV}={value}，回退官方指针");
            DEFAULT_POINTER_URL.to_string()
        }
        Err(_) => DEFAULT_POINTER_URL.to_string(),
    }
}

/// 跑一次完整检查。`now_ms` 注入便于测试；生产传当前 Unix 毫秒。
///
/// 测试入口不做原生版本线闸门（既有测试用任意版本号指针验证下载/验签主链）；
/// 生产后台检查走 [`run_check_for_native`]，额外拒绝不属于当前原生版本线的指针。
#[cfg(test)]
pub async fn run_check(
    data_root: &Path,
    client: &reqwest::Client,
    now_ms: u64,
    pointer_url: &str,
) -> CheckOutcome {
    run_check_inner(data_root, client, now_ms, pointer_url, None).await
}

/// 生产入口：在完整检查之上加原生版本线闸门（`0.1.18` 客户端只接收 `0.1.18[.N]`）。
async fn run_check_for_native(
    data_root: &Path,
    client: &reqwest::Client,
    now_ms: u64,
    pointer_url: &str,
    native_version: &str,
) -> CheckOutcome {
    run_check_inner(data_root, client, now_ms, pointer_url, Some(native_version)).await
}

async fn run_check_inner(
    data_root: &Path,
    client: &reqwest::Client,
    now_ms: u64,
    pointer_url: &str,
    native_version: Option<&str>,
) -> CheckOutcome {
    let assets_dir = assets::assets_root(data_root);
    let mut state = load_state(&assets_dir);

    // 1) 持久化节流：TTL 内不联网。
    if state.last_checked_at > 0
        && now_ms >= state.last_checked_at
        && now_ms - state.last_checked_at < CHECK_TTL_MS
    {
        return CheckOutcome::SkippedFresh;
    }

    // 2) 信任锚 fail-closed：空清单 / 清单损坏都不联网、不下载。
    let keys = match assets::load_trusted_keys(data_root) {
        Ok(keys) if !keys.is_empty() => keys,
        Ok(_) => {
            crate::blog!(
                "[assets-auto] 跳过：本机未登记前端资源信任公钥（code={}）",
                ErrorCode::TrustRequired.as_str()
            );
            return CheckOutcome::NoTrust;
        }
        Err(err) => {
            crate::blog!(
                "[assets-auto] 跳过：前端资源信任清单不可用 code={} reason={}",
                err.code,
                err.message
            );
            return CheckOutcome::NoTrust;
        }
    };

    // 3) 拉指针（默认地址先按正式版 tag 钉死发现，避免被同仓非版本 Release 顶走；含镜像回退）。
    let (pointer, resolved_pointer_url) = match fetch_pointer(client, pointer_url).await {
        Ok(pointer) => pointer,
        Err(err) => {
            record_failure(
                &assets_dir,
                &mut state,
                now_ms,
                None,
                &err.code,
                &err.message,
            );
            return CheckOutcome::Failed;
        }
    };

    // 4) 指针字段校验。
    if pointer.schema_version != POINTER_SCHEMA_VERSION {
        let err = LauncherErrorDto::new(
            ErrorCode::SchemaUnsupported,
            "资源指针 schemaVersion 不受支持",
        )
        .detail(pointer.schema_version.to_string());
        record_failure(
            &assets_dir,
            &mut state,
            now_ms,
            Some(&pointer.version),
            &err.code,
            &err.message,
        );
        return CheckOutcome::Failed;
    }
    if !crate::engine::paths::valid_component(&pointer.version) {
        let err = LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "资源指针版本号形状非法")
            .detail(pointer.version.clone());
        record_failure(
            &assets_dir,
            &mut state,
            now_ms,
            Some(&pointer.version),
            &err.code,
            &err.message,
        );
        return CheckOutcome::Failed;
    }
    if let Some(sha) = pointer.sha256.as_deref() {
        let sha = sha.trim();
        if sha.len() != 64 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            let err = LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "资源指针校验和非法")
                .detail(sha.to_string());
            record_failure(
                &assets_dir,
                &mut state,
                now_ms,
                Some(&pointer.version),
                &err.code,
                &err.message,
            );
            return CheckOutcome::Failed;
        }
    }
    let package_url = match resolve_package_url(&resolved_pointer_url, &pointer.url) {
        Ok(url) if is_http_url(&url) => url,
        Ok(url) => {
            let err = LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "资源包地址必须是 http(s)")
                .detail(url);
            record_failure(
                &assets_dir,
                &mut state,
                now_ms,
                Some(&pointer.version),
                &err.code,
                &err.message,
            );
            return CheckOutcome::Failed;
        }
        Err(err) => {
            record_failure(
                &assets_dir,
                &mut state,
                now_ms,
                Some(&pointer.version),
                &err.code,
                &err.message,
            );
            return CheckOutcome::Failed;
        }
    };

    // 4.5) 原生版本线闸门：生产通道只接收当前原生版本线的热更（`<native>` 或 `<native>.<热修号>`）；
    //      别的原生版本线指针（例如跳过原生升级后遇到的新版本热修）不下载、不切指针。
    if let Some(native) = native_version {
        if !assets::hot_version_matches_native(&pointer.version, native) {
            state.last_checked_at = now_ms;
            state.last_error_code = None;
            state.last_error_at = None;
            save_state(&assets_dir, &state);
            crate::blog!(
                "[assets-auto] 远端资源 {} 不属于当前原生版本线 {}，跳过下载",
                pointer.version,
                native
            );
            return CheckOutcome::SkippedOtherVersionLine;
        }
    }

    // 5) 幂等：指针 current、本通道 applied，或指针版本正是当前原生版本（内嵌 dist 即该版本）
    //    → 不重复下载。
    let current_version = assets::state(data_root).current_version;
    let embedded_is_pointer = native_version == Some(pointer.version.as_str());
    if embedded_is_pointer
        || current_version.as_deref() == Some(pointer.version.as_str())
        || state.applied_version.as_deref() == Some(pointer.version.as_str())
    {
        state.last_checked_at = now_ms;
        state.last_error_code = None;
        state.last_error_at = None;
        save_state(&assets_dir, &state);
        crate::blog!("[assets-auto] 已是最新版本 {}，跳过下载", pointer.version);
        return CheckOutcome::AlreadyCurrent;
    }
    // 防降级：远端版本低于当前指针版本时不自动回退（显式回滚走手动命令）。
    if let Some(current) = current_version.as_deref() {
        if version_cmp(&pointer.version, current) == Some(std::cmp::Ordering::Less) {
            state.last_checked_at = now_ms;
            state.last_error_code = None;
            state.last_error_at = None;
            save_state(&assets_dir, &state);
            crate::blog!(
                "[assets-auto] 远端版本 {} 低于当前 {}，跳过",
                pointer.version,
                current
            );
            return CheckOutcome::AlreadyCurrent;
        }
    }

    // 6) 下载到资源目录下的临时目录（同卷，结束即删，半截文件不留）。
    let temp_dir = match tempfile::Builder::new()
        .prefix(".dl-")
        .tempdir_in(&assets_dir)
    {
        Ok(dir) => dir,
        Err(err) => {
            let dto = LauncherErrorDto::new(ErrorCode::Internal, "创建资源下载临时目录失败")
                .detail(err.to_string());
            record_failure(
                &assets_dir,
                &mut state,
                now_ms,
                Some(&pointer.version),
                &dto.code,
                &dto.message,
            );
            return CheckOutcome::Failed;
        }
    };
    let zip_path = temp_dir.path().join("web-assets.zip");
    if let Err(err) =
        download_package(client, &package_url, &zip_path, pointer.sha256.as_deref()).await
    {
        // temp_dir drop 会清掉整个 `.dl-*`；这里再删一次目标文件双保险。
        let _ = std::fs::remove_file(&zip_path);
        record_failure(
            &assets_dir,
            &mut state,
            now_ms,
            Some(&pointer.version),
            &err.code,
            &err.message,
        );
        return CheckOutcome::Failed;
    }

    // 7) 复用接收端安装：验签 + 版本约束 + 清单 + 落版本目录 + 原子切 current.json。
    let report =
        match assets::install_package_for_version(data_root, &zip_path, &keys, &pointer.version) {
            Ok(report) => report,
            Err(err) => {
                record_failure(
                    &assets_dir,
                    &mut state,
                    now_ms,
                    Some(&pointer.version),
                    &err.code,
                    &err.message,
                );
                return CheckOutcome::Failed;
            }
        };

    // 8) 成功：记台账（下次启动生效，运行中不 reload / 不退出）。
    state.schema_version = STATE_SCHEMA_VERSION;
    state.last_checked_at = now_ms;
    state.applied_version = Some(report.version.clone());
    state.last_error_code = None;
    state.last_error_at = None;
    save_state(&assets_dir, &state);
    crate::blog!(
        "[assets-auto] 已应用前端资源 {}（signer={}, files={}, bytes={}），下次启动生效",
        report.version,
        report.signer,
        report.files,
        report.bytes
    );
    CheckOutcome::Applied
}

async fn fetch_pointer(
    client: &reqwest::Client,
    pointer_url: &str,
) -> LauncherResult<(WebAssetsPointer, String)> {
    if pointer_url == DEFAULT_POINTER_URL {
        // 1) 当前原生版本线对应的正式 Release 指针优先：即使同仓已有更高原生版本 Release，
        //    旧线客户端仍只认自己版本线的指针；也避免多 tag 并发竞速被旧指针抢先。
        let native_tag = format!("v{}", assets::native_version());
        let native_pinned =
            crate::engine::update::release_asset_url_for_tag(&native_tag, "latest-web.json");
        if let Ok(hit) = race_pointer(client, candidate_urls(&native_pinned)).await {
            return Ok(hit);
        }
        // 2) 该 Release 尚无 latest-web.json（或 tag 不存在）时按正式 tag 顺序逐个发现；
        //    tag 内部镜像并发竞速，tag 之间严格保持「新版本优先」，绝不并发抢答。
        let tags = crate::engine::update::discover_release_tags(client).await;
        for tag in tags
            .iter()
            .filter(|tag| tag.as_str() != native_tag)
            .take(3)
        {
            let pinned =
                crate::engine::update::release_asset_url_for_tag(tag, "latest-web.json");
            if let Ok(hit) = race_pointer(client, candidate_urls(&pinned)).await {
                return Ok(hit);
            }
        }
    }
    race_pointer(client, candidate_urls(pointer_url)).await
}

async fn race_pointer(
    client: &reqwest::Client,
    urls: Vec<String>,
) -> LauncherResult<(WebAssetsPointer, String)> {
    use std::future::Future;
    use std::pin::Pin;
    type PointerFuture<'a> =
        Pin<Box<dyn Future<Output = LauncherResult<(WebAssetsPointer, String)>> + Send + 'a>>;
    let mut futures: Vec<PointerFuture<'_>> = Vec::with_capacity(urls.len());
    for url in urls {
        let client = client.clone();
        futures.push(Box::pin(async move {
            let pointer = fetch_pointer_one(&client, &url).await?;
            Ok((pointer, url))
        }));
    }
    if futures.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::Internal,
            "没有可用的资源指针地址",
        ));
    }
    match tokio::time::timeout(POINTER_TIMEOUT, futures_util::future::select_ok(futures)).await {
        Ok(Ok((hit, _remaining))) => Ok(hit),
        Ok(Err(err)) if err.code == ErrorCode::ArchiveLimit.as_str() => Err(err),
        Ok(Err(err)) => Err(
            LauncherErrorDto::new(ErrorCode::Internal, "拉取资源指针失败")
                .detail(format!("{}：{}", err.code, err.message)),
        ),
        Err(_) => {
            Err(LauncherErrorDto::new(ErrorCode::Internal, "拉取资源指针失败").detail("请求超时"))
        }
    }
}

async fn fetch_pointer_one(
    client: &reqwest::Client,
    url: &str,
) -> LauncherResult<WebAssetsPointer> {
    // 指针只含版本/包地址/哈希，流式累计 64 KiB 即中止，不先整包缓冲。
    let bytes = match crate::engine::download::read_bounded_bytes(
        client,
        url,
        MAX_POINTER_BYTES as usize,
        Some(POINTER_TIMEOUT),
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(crate::engine::download::BoundedReadError::Limit { .. }) => {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveLimit,
                "资源指针过大",
            ));
        }
        Err(err) => {
            return Err(
                LauncherErrorDto::new(ErrorCode::Internal, "拉取资源指针失败")
                    .detail(err.to_string()),
            );
        }
    };
    serde_json::from_slice(&bytes).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "资源指针无法解析").detail(err.to_string())
    })
}

async fn download_package(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha256: Option<&str>,
) -> LauncherResult<()> {
    let mut last_error = String::new();
    for candidate in candidate_urls(url) {
        match download_one(client, &candidate, dest, expected_sha256).await {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_error = format!("{}：{}", err.code, err.message);
                let _ = std::fs::remove_file(dest);
            }
        }
    }
    Err(LauncherErrorDto::new(ErrorCode::Internal, "下载资源包失败").detail(last_error))
}

async fn download_one(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha256: Option<&str>,
) -> LauncherResult<()> {
    use futures_util::StreamExt;
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    let response = client.get(url).send().await.map_err(|err| {
        LauncherErrorDto::new(ErrorCode::Internal, "连接资源包下载地址失败").detail(err.to_string())
    })?;
    if !response.status().is_success() {
        return Err(
            LauncherErrorDto::new(ErrorCode::Internal, "资源包下载地址返回错误状态")
                .detail(format!("HTTP {}", response.status())),
        );
    }
    if let Some(length) = response.content_length() {
        if length > MAX_PACKAGE_BYTES {
            return Err(LauncherErrorDto::new(ErrorCode::ArchiveLimit, "资源包过大"));
        }
    }

    let mut file = tokio::fs::File::create(dest).await.map_err(|err| {
        LauncherErrorDto::new(ErrorCode::Internal, "创建资源包临时文件失败").detail(err.to_string())
    })?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| {
            LauncherErrorDto::new(ErrorCode::Internal, "读取资源包数据流失败")
                .detail(err.to_string())
        })?;
        total = total.saturating_add(chunk.len() as u64);
        if total > MAX_PACKAGE_BYTES {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveLimit,
                "资源包下载超过大小上限",
            ));
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(|err| {
            LauncherErrorDto::new(ErrorCode::Internal, "写入资源包临时文件失败")
                .detail(err.to_string())
        })?;
    }
    file.flush().await.map_err(|err| {
        LauncherErrorDto::new(ErrorCode::Internal, "刷新资源包临时文件失败").detail(err.to_string())
    })?;

    if let Some(expected) = expected_sha256 {
        let actual = hex::encode(hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "资源包校验和不符")
                    .detail(format!("expected={expected} actual={actual}")),
            );
        }
    }
    Ok(())
}

/// 候选下载地址：原地址优先；github 主机追加国内镜像前缀（镜像只代理公开 Release 资产）。
fn candidate_urls(url: &str) -> Vec<String> {
    let mut candidates = vec![url.to_string()];
    if is_github_host(url) {
        for prefix in MIRROR_PREFIXES {
            candidates.push(format!("{prefix}{url}"));
        }
    }
    candidates
}

fn is_github_host(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == "github.com" || host.ends_with(".githubusercontent.com")
}

fn is_http_url(url: &str) -> bool {
    reqwest::Url::parse(url).ok().is_some_and(|parsed| {
        matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some()
    })
}

/// 把指针里的包地址解析成绝对 URL：绝对地址原样；`/path` 拼 origin；相对路径拼指针目录。
fn resolve_package_url(pointer_url: &str, package_url: &str) -> LauncherResult<String> {
    let package_url = package_url.trim();
    if package_url.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "资源包地址为空",
        ));
    }
    let absolute = if package_url.starts_with("http://") || package_url.starts_with("https://") {
        reqwest::Url::parse(package_url)
    } else {
        reqwest::Url::parse(pointer_url).and_then(|base| base.join(package_url))
    }
    .map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "资源包地址非法").detail(err.to_string())
    })?;
    if !matches!(absolute.scheme(), "http" | "https") || absolute.host_str().is_none() {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "资源包地址必须是 http(s)")
                .detail(absolute.to_string()),
        );
    }
    Ok(absolute.to_string())
}

/// 纯数字点分版本比较（任意长度数字段按十进制字符串比较，不做整数解析，避免溢出）；
/// 任一形态不可解析返回 `None`。
fn version_cmp(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    fn parse(value: &str) -> Option<Vec<&str>> {
        let parts: Vec<&str> = value.split('.').collect();
        if parts.is_empty()
            || parts
                .iter()
                .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        Some(parts)
    }
    fn trimmed(part: &str) -> &str {
        let trimmed = part.trim_start_matches('0');
        if trimmed.is_empty() {
            "0"
        } else {
            trimmed
        }
    }
    let left = parse(a)?;
    let right = parse(b)?;
    let width = left.len().max(right.len());
    for index in 0..width {
        let x = trimmed(left.get(index).copied().unwrap_or("0"));
        let y = trimmed(right.get(index).copied().unwrap_or("0"));
        match x.len().cmp(&y.len()).then_with(|| x.cmp(y)) {
            std::cmp::Ordering::Equal => continue,
            ordering => return Some(ordering),
        }
    }
    Some(std::cmp::Ordering::Equal)
}

fn state_path(assets_dir: &Path) -> PathBuf {
    assets_dir.join(STATE_FILE)
}

/// 读台账：缺失 / 损坏 / 未知 schema 一律按默认态幂等重建（本文件为新增，无旧形态迁移）。
fn load_state(assets_dir: &Path) -> AssetsAutoState {
    match store::read_json::<AssetsAutoState>(&state_path(assets_dir), "前端资源自动更新状态")
    {
        Ok(Some(state)) if state.schema_version == STATE_SCHEMA_VERSION => state,
        Ok(_) => AssetsAutoState {
            schema_version: STATE_SCHEMA_VERSION,
            ..AssetsAutoState::default()
        },
        Err(_) => AssetsAutoState {
            schema_version: STATE_SCHEMA_VERSION,
            ..AssetsAutoState::default()
        },
    }
}

fn save_state(assets_dir: &Path, state: &AssetsAutoState) {
    if let Err(err) = store::write_json(&state_path(assets_dir), state) {
        crate::blog!("[assets-auto] 状态落盘失败：{}", err.message);
    }
}

/// 设置页「已更新、重启后生效」的版本。
///
/// 台账 `appliedVersion` 是后台下载并已切指针的版本；运行中的 WebView 不会 reload，
/// 因此还要满足：它仍是当前指针版本（未被手动回滚），且不同于本次进程启动时实际加载的
/// 版本（重启后 `resolve_active` 已加载它，不再提示）。
///
/// 台账缺失 / 损坏 / 未知 schema 由 [`load_state`] 兜底为默认态，这里一律返回 `None`：
/// 这是窗口首帧会调的只读路径，不报错、不 panic、不写盘、不缓存。
pub fn pending_version(
    data_root: &Path,
    current_version: Option<&str>,
    boot_version: Option<&str>,
) -> Option<String> {
    let applied = load_state(&assets::assets_root(data_root)).applied_version?;
    if !crate::engine::paths::valid_component(&applied) {
        return None;
    }
    // 原生版本升级后，上一版本线的热更资源不会被加载（resolve_active_for_version 回落内嵌），
    // 不能提示用户「重启生效」。
    if !assets::hot_version_matches_native(&applied, assets::native_version()) {
        return None;
    }
    // 已回滚或指针已被别的通道切换：台账版本不再是待生效版本。
    if current_version != Some(applied.as_str()) {
        return None;
    }
    // 指针对应的热更目录/清单/签名必须真实可解析；损坏时重启也不会生效，不能给假提示。
    let active = assets::resolve_active_for_version(data_root, assets::native_version());
    if active.version.as_deref() != Some(applied.as_str()) {
        return None;
    }
    // 本次启动已加载该版本（重启后）：不再提示重启。
    if boot_version == Some(applied.as_str()) {
        return None;
    }
    Some(applied)
}

/// 终态失败：推进检查时间（避免坏端点每次启动都打），记错误码与时间，保留已应用版本。
fn record_failure(
    assets_dir: &Path,
    state: &mut AssetsAutoState,
    now_ms: u64,
    version: Option<&str>,
    code: &str,
    reason: &str,
) {
    state.schema_version = STATE_SCHEMA_VERSION;
    state.last_checked_at = now_ms;
    state.last_error_code = Some(code.to_string());
    state.last_error_at = Some(now_ms);
    save_state(assets_dir, state);
    crate::blog!(
        "[assets-auto] 检查失败 version={} code={code} reason={reason}",
        version.unwrap_or("-")
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::assets::{
        self, AssetFileEntry, AssetManifest, AssetTrustDoc, AssetTrustKey, MANIFEST_FILE,
        SCHEMA_VERSION as ASSETS_SCHEMA, SIGNATURE_FILE,
    };
    use ed25519_dalek::{Signer, SigningKey};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    /// 风险：下载并验签通过后指针必须切到新版本；TTL 内与同版本过 TTL 都不得重复下载。
    #[test]
    fn happy_path_applies_pointer_and_throttles_same_version() {
        let root = tempfile::tempdir().unwrap();
        let key = SigningKey::from_bytes(&[7u8; 32]);
        write_trust(root.path(), &hex::encode(key.verifying_key().to_bytes()));
        let zip = build_signed_zip("1.0.0", &key, &[("index.html", b"<html>v1</html>")]);
        let pointer = serde_json::json!({
            "schemaVersion": 1,
            "version": "1.0.0",
            "url": "web-assets-1.0.0.zip"
        })
        .to_string();
        let (addr, requests, _server) = spawn_server(
            vec![
                ("/latest-web.json".to_string(), pointer.into_bytes()),
                ("/web-assets-1.0.0.zip".to_string(), zip),
            ],
            false,
        );
        let client = build_client().expect("HTTP 客户端");
        let url = format!("http://{addr}/latest-web.json");

        let outcome =
            tauri::async_runtime::block_on(run_check(root.path(), &client, 1_000_000, &url));
        assert_eq!(outcome, CheckOutcome::Applied);
        let state = assets::state(root.path());
        assert_eq!(state.source, "hot");
        assert_eq!(state.active_version.as_deref(), Some("1.0.0"));
        let persisted: AssetsAutoState =
            store::read_json(&root.path().join(assets::ASSETS_DIR).join(STATE_FILE), "s")
                .unwrap()
                .unwrap();
        assert_eq!(persisted.applied_version.as_deref(), Some("1.0.0"));
        assert_eq!(persisted.last_checked_at, 1_000_000);
        assert_eq!(requests.load(Ordering::SeqCst), 2, "指针 + 包各一次");

        let outcome =
            tauri::async_runtime::block_on(run_check(root.path(), &client, 1_001_000, &url));
        assert_eq!(outcome, CheckOutcome::SkippedFresh);
        assert_eq!(requests.load(Ordering::SeqCst), 2);

        let outcome = tauri::async_runtime::block_on(run_check(
            root.path(),
            &client,
            1_000_000 + CHECK_TTL_MS + 1,
            &url,
        ));
        assert_eq!(outcome, CheckOutcome::AlreadyCurrent);
        assert_eq!(requests.load(Ordering::SeqCst), 3, "只多一次指针请求");
    }

    /// 风险：坏签名不得切换指针；半截下载 / 失败安装不得在资源目录留临时垃圾。
    #[test]
    fn bad_signature_and_truncated_download_keep_pointer_and_no_garbage() {
        let root = tempfile::tempdir().unwrap();
        let trusted = SigningKey::from_bytes(&[7u8; 32]);
        let attacker = SigningKey::from_bytes(&[99u8; 32]);
        write_trust(
            root.path(),
            &hex::encode(trusted.verifying_key().to_bytes()),
        );

        let bad_zip = build_signed_zip("2.0.0", &attacker, &[("index.html", b"x")]);
        let pointer = serde_json::json!({
            "schemaVersion": 1,
            "version": "2.0.0",
            "url": "web-assets-2.0.0.zip"
        })
        .to_string();
        let (addr, _requests, _server) = spawn_server(
            vec![
                ("/latest-web.json".to_string(), pointer.into_bytes()),
                ("/web-assets-2.0.0.zip".to_string(), bad_zip),
            ],
            false,
        );
        let client = build_client().expect("HTTP 客户端");
        let url = format!("http://{addr}/latest-web.json");

        let outcome =
            tauri::async_runtime::block_on(run_check(root.path(), &client, 2_000_000, &url));
        assert_eq!(outcome, CheckOutcome::Failed);
        assert_eq!(
            assets::state(root.path()).current_version,
            None,
            "坏签名不得切指针"
        );
        let assets_dir = root.path().join(assets::ASSETS_DIR);
        assert!(!assets_dir.join("2.0.0").exists());
        assert_no_temp_leftover(&assets_dir);

        let pointer2 = serde_json::json!({
            "schemaVersion": 1,
            "version": "3.0.0",
            "url": "truncated.zip"
        })
        .to_string();
        let (addr2, _requests2, _server2) = spawn_server(
            vec![
                ("/latest-web.json".to_string(), pointer2.into_bytes()),
                ("/truncated.zip".to_string(), vec![0u8; 10]),
            ],
            true,
        );
        let url2 = format!("http://{addr2}/latest-web.json");
        let outcome = tauri::async_runtime::block_on(run_check(
            root.path(),
            &client,
            2_000_000 + CHECK_TTL_MS + 1,
            &url2,
        ));
        assert_eq!(outcome, CheckOutcome::Failed);
        assert_eq!(assets::state(root.path()).current_version, None);
        assert!(!assets_dir.join("3.0.0").exists());
        assert_no_temp_leftover(&assets_dir);
    }

    /// 风险：auto-update.json 缺失/损坏/未知 schema 时，设置页状态读路径必须回落「无待生效版本」，
    /// 不能把整个设置页打挂（窗口首帧只读路径，fail-safe）。
    #[test]
    fn pending_version_fail_safe_on_unreadable_state() {
        let root = tempfile::tempdir().unwrap();
        let assets_dir = root.path().join(assets::ASSETS_DIR);

        assert_eq!(pending_version(root.path(), Some("1.0.0"), None), None);

        std::fs::create_dir_all(&assets_dir).unwrap();
        std::fs::write(assets_dir.join(STATE_FILE), b"{not json").unwrap();
        assert_eq!(pending_version(root.path(), Some("1.0.0"), None), None);

        std::fs::write(
            assets_dir.join(STATE_FILE),
            serde_json::json!({
                "schemaVersion": 99,
                "lastCheckedAt": 1,
                "appliedVersion": "1.0.0"
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(pending_version(root.path(), Some("1.0.0"), None), None);
    }

    // 风险：生产通道把别原生版本线的热更包装进指针并下载，或同线热修被误拦。
    #[test]
    fn production_check_gates_native_version_line_and_skips_embedded_version() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let client = build_client().expect("HTTP 客户端");

        let root = tempfile::tempdir().unwrap();
        write_trust(root.path(), &hex::encode(key.verifying_key().to_bytes()));
        let foreign_zip = build_signed_zip("0.2.0.1", &key, &[("index.html", b"x")]);
        let pointer = serde_json::json!({
            "schemaVersion": 1,
            "version": "0.2.0.1",
            "url": "web-assets-0.2.0.1.zip"
        })
        .to_string();
        let (addr, requests, _server) = spawn_server(
            vec![
                ("/latest-web.json".to_string(), pointer.into_bytes()),
                ("/web-assets-0.2.0.1.zip".to_string(), foreign_zip),
            ],
            false,
        );
        let url = format!("http://{addr}/latest-web.json");
        let outcome = tauri::async_runtime::block_on(run_check_for_native(
            root.path(),
            &client,
            5_000_000,
            &url,
            "0.1.18",
        ));
        assert_eq!(outcome, CheckOutcome::SkippedOtherVersionLine);
        assert_eq!(requests.load(Ordering::SeqCst), 1, "跨线指针不得下载资源包");
        assert_eq!(assets::state(root.path()).current_version, None);

        let root2 = tempfile::tempdir().unwrap();
        write_trust(root2.path(), &hex::encode(key.verifying_key().to_bytes()));
        let own_zip = build_signed_zip("0.1.18.1", &key, &[("index.html", b"<html>hf</html>")]);
        let pointer2 = serde_json::json!({
            "schemaVersion": 1,
            "version": "0.1.18.1",
            "url": "web-assets-0.1.18.1.zip"
        })
        .to_string();
        let (addr2, requests2, _server2) = spawn_server(
            vec![
                ("/latest-web.json".to_string(), pointer2.into_bytes()),
                ("/web-assets-0.1.18.1.zip".to_string(), own_zip),
            ],
            false,
        );
        let url2 = format!("http://{addr2}/latest-web.json");
        let outcome2 = tauri::async_runtime::block_on(run_check_for_native(
            root2.path(),
            &client,
            5_000_000,
            &url2,
            "0.1.18",
        ));
        assert_eq!(outcome2, CheckOutcome::Applied);
        assert_eq!(requests2.load(Ordering::SeqCst), 2);

        // 指针版本正好等于原生版本：内嵌 dist 即该版本，不重复下载。
        let root3 = tempfile::tempdir().unwrap();
        write_trust(root3.path(), &hex::encode(key.verifying_key().to_bytes()));
        let pointer3 = serde_json::json!({
            "schemaVersion": 1,
            "version": assets::native_version(),
            "url": "web-assets-any.zip"
        })
        .to_string();
        let (addr3, requests3, _server3) = spawn_server(
            vec![("/latest-web.json".to_string(), pointer3.into_bytes())],
            false,
        );
        let url3 = format!("http://{addr3}/latest-web.json");
        let outcome3 = tauri::async_runtime::block_on(run_check_for_native(
            root3.path(),
            &client,
            5_000_000,
            &url3,
            assets::native_version(),
        ));
        assert_eq!(outcome3, CheckOutcome::AlreadyCurrent);
        assert_eq!(requests3.load(Ordering::SeqCst), 1);
    }

    // 风险：热修版本号超出 u64 或带前导零时降级比较失效，旧热修被误判成可安装。
    #[test]
    fn version_cmp_orders_four_segment_hotfix_and_huge_numbers() {
        use std::cmp::Ordering;
        assert_eq!(version_cmp("0.1.18.1", "0.1.18"), Some(Ordering::Greater));
        assert_eq!(version_cmp("0.1.18", "0.1.18.0"), Some(Ordering::Equal));
        assert_eq!(version_cmp("0.1.18.2", "0.1.18.10"), Some(Ordering::Less));
        assert_eq!(version_cmp("0.1.18.01", "0.1.18.1"), Some(Ordering::Equal));
        assert_eq!(
            version_cmp(
                "0.1.18.999999999999999999999999999999",
                "0.1.18.2"
            ),
            Some(Ordering::Greater)
        );
        assert_eq!(version_cmp("0.1.18-beta", "0.1.18"), None);
    }

    fn assert_no_temp_leftover(dir: &Path) {
        for entry in std::fs::read_dir(dir).expect("资源目录存在") {
            let name = entry.unwrap().file_name().to_string_lossy().to_string();
            assert!(
                !name.starts_with(".dl-")
                    && !name.starts_with(".staging-")
                    && !name.starts_with(".old-"),
                "残留临时目录/文件：{name}"
            );
        }
    }

    fn write_trust(root: &Path, pub_hex: &str) {
        let dir = root.join(assets::ASSETS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let doc = AssetTrustDoc {
            schema_version: ASSETS_SCHEMA,
            keys: vec![AssetTrustKey {
                id: "test".to_string(),
                public_key: pub_hex.to_string(),
            }],
        };
        store::write_json(&dir.join(assets::TRUST_FILE), &doc).unwrap();
    }

    /// 造一个合法签名资源包（扁平根 + 清单 + 64 字节 raw ed25519 签名）。
    fn build_signed_zip(version: &str, key: &SigningKey, files: &[(&str, &[u8])]) -> Vec<u8> {
        let entries: Vec<AssetFileEntry> = files
            .iter()
            .map(|(name, data)| AssetFileEntry {
                path: (*name).to_string(),
                blake3: hex::encode(blake3::hash(data).as_bytes()),
                size: data.len() as u64,
            })
            .collect();
        let manifest = AssetManifest {
            schema_version: ASSETS_SCHEMA,
            version: version.to_string(),
            tree_hash: assets::compute_tree_hash(&entries),
            files: entries,
        };
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let signature = key.sign(&manifest_bytes).to_bytes();

        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file(MANIFEST_FILE, opts).unwrap();
            zip.write_all(&manifest_bytes).unwrap();
            zip.start_file(SIGNATURE_FILE, opts).unwrap();
            zip.write_all(&signature).unwrap();
            for (name, data) in files {
                zip.start_file(*name, opts).unwrap();
                zip.write_all(data).unwrap();
            }
            zip.finish().unwrap();
        }
        buf
    }

    /// 极简本地 HTTP 服务器：按路径回文件；`truncate` 时对 `/truncated.zip` 发半截响应。
    fn spawn_server(
        files: Vec<(String, Vec<u8>)>,
        truncate: bool,
    ) -> (String, Arc<AtomicU32>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let requests = Arc::new(AtomicU32::new(0));
        let counter = requests.clone();
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let request_line = String::from_utf8_lossy(&buf);
                let path = request_line
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .to_string();

                if truncate && path == "/truncated.zip" {
                    let head = b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nContent-Type: application/zip\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(head);
                    let _ = stream.write_all(b"partial-body");
                    let _ = stream.flush();
                    continue;
                }

                let Some((_, body)) = files.iter().find(|(name, _)| name == &path) else {
                    let head =
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(head);
                    let _ = stream.flush();
                    continue;
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });
        (addr, requests, handle)
    }
}
