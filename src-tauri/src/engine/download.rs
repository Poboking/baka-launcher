//! 外部安装包下载：分段并发 + Range 断点续传 + SHA-1 来源核对。
//!
//! 只负责"URL → 本地文件"，不碰解压与实例。五条不变量：
//! - `.part` 只有完整校验通过才改名成目标文件；失败/取消都留不下目标文件；
//! - 每一段落的字节数就是这一段真实的进度，不靠内存记账（进程被杀也不会多算）；
//! - 断点只在服务端明确返回 `206` 且起点一致时接受，否则从头写；
//! - 段尾端点由总长算出，拼装前逐段核对长度，长度不符直接失败，不拼一个"差不多"的包；
//! - 哈希不符的文件移入 `.bad` 隔离，不静默删除，也不继续安装。
//!
//! 为什么要分段：`cdn.erag.eu.org` 与 `gitgud.io` 对大陆直连有**单连接**限速
//! （实测 134 KB/s / 89 KB/s，多连接聚合能到 724 / 276 KB/s）。瓶颈在每条连接上，
//! 不拆段就只能干等。反过来，源站忽略 Range（`codeload.github.com` 就是，chunked
//! 且不认 Range）时一律退回单流：硬拆只会拼出错位的包。
//!
//! 分段不是无限开：一次下载只有一条路径在跑（安装闸上限 1），并发就是段数本身，
//! 段数封顶 [`MAX_SEGMENTS`]，别把公益源站打崩。
//!
//! 限流与多策略：GitLab 的仓库归档（`gitgud.io/.../-/archive/...`）按项目限频，并发的
//! 每个 Range 请求都算一次归档下载，连发 6 条正好撞上限；且 429 没有专用处理时，重试
//! 只会继续放大并发。这里按「先少发请求、再退避、再降并发与单流、最后换等价端点」处理：
//! - 429/503 的 `Retry-After`（秒数或 HTTP-date）优先，缺失时按限流窗口指数退避；
//!   网盘以 HTTP 200 JSON 形式返回的限流也按同一套限流策略处理；
//! - 限流后逐级减半并发，仍限流则改为单流整包（一个请求），已落盘的段仍可续传；
//! - GitLab 归档地址自动准备同 commit 的 API 归档镜像，codeload 自动准备 github.com 镜像；
//! - GitHub Release 资产（自更新安装包、运行时包等）自动追加境内镜像前缀候选，直连不可达时兜底；
//! - 206 缺少/伪造 `Content-Range` 或偏移不符时切换单流或清全部断点，绝不混拼新旧字节；
//! - 单流或源忽略 Range 时沿用原有回归路径，不引入第二套下载实现。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};

/// 每段的目标字节数，同时也是"值不值得拆"的门槛。
///
/// 定在 2 MiB 是量出来的：同一个 gitgud 归档上，1/2/4/6 条连接分别是 79/151/346/434 KB/s，
/// 几乎线性——瓶颈在**每条连接**上，段小一点就能多开一条，收益远比段少时稳。
/// 以前的 8 MiB 让 10 MB 的包完全不拆，等于放着 4 倍不用。
const SEGMENT_TARGET_BYTES: u64 = 2 << 20;
/// 段数硬上限。一次下载只有一条路径在跑，所以它同时也是本进程对单个源的最大并发。
const MAX_SEGMENTS: usize = 6;
/// 大包（官方助手包 200 MB+）允许的更高并发上限：分片越多，单连接限速越难卡死整包。
/// 仅通过 [`download_with_segments`] 显式开启，别让普通来源默认吃这个并发。
const MAX_TUNED_SEGMENTS: usize = 12;
/// 进度合并窗口：与 `DESIGN.md` §13 的 10 Hz 一致，段数再多也不放大事件量。
const PROGRESS_INTERVAL_MS: u64 = 100;
/// 判定响应是不是网盘接口错误时最多窥探的字节数；错误 JSON/网页远小于此，正常包首块直接通过。
const PAYLOAD_PEEK_LIMIT: usize = 16 * 1024;
/// 断点信封版本。0 = 旧版单流（只有一个 `.part`），2 = 分段。
const META_SCHEMA: u32 = 2;
/// 境内镜像前缀表（update 清单发现、前端资源热更共用这一张表，新增镜像只改这里）；
/// 仅拼接在 GitHub 公开地址前，镜像返回的内容与原地址一致。
pub(crate) const GITHUB_MIRROR_PREFIXES: &[&str] =
    &["https://ghfast.top/", "https://gh-proxy.com/"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Segment {
    start: u64,
    /// 含尾端点。`None` = 总长还没从响应里拿到，此时只可能是唯一的一段。
    #[serde(default)]
    end: Option<u64>,
}

impl Segment {
    fn len(&self) -> Option<u64> {
        self.end.map(|end| end.saturating_sub(self.start) + 1)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResumeMeta {
    /// 旧版没有这个字段，反序列化成 0。
    #[serde(default)]
    schema: u32,
    etag: Option<String>,
    last_modified: Option<String>,
    total: Option<u64>,
    #[serde(default)]
    segments: Vec<Segment>,
    /// 源在 206 之后又对后续段回 200（忽略 Range）：记一笔，之后直接单流，不再折腾。
    #[serde(default)]
    single_stream: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadReport {
    pub bytes: u64,
    pub resumed_from: u64,
}

fn meta_path(part: &Path) -> PathBuf {
    let name = part
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "download.part".to_string());
    part.with_file_name(format!("{name}.json"))
}

/// 断点归属标记：记录这段 `.part` 来自哪个 URL / 期望哈希。
/// 同一暂存位置上换来源时，旧来源的字节绝不能拼进新来源。
fn origin_path(part: &Path) -> PathBuf {
    let name = part
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "download.part".to_string());
    part.with_file_name(format!("{name}.origin"))
}

#[derive(Debug, Serialize, Deserialize)]
struct DownloadOrigin {
    url: String,
    sha1: Option<String>,
}

/// 断点是否属于这一次的来源。没有标记文件的旧断点按兼容口径认领一次。
fn origin_accepts(path: &Path, url: &str, expected_sha1: Option<&str>) -> bool {
    match std::fs::read(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Ok(bytes) => serde_json::from_slice::<DownloadOrigin>(&bytes)
            .map(|origin| origin.url == url && origin.sha1.as_deref() == expected_sha1)
            .unwrap_or(false),
        Err(_) => false,
    }
}

fn write_origin(path: &Path, url: &str, expected_sha1: Option<&str>) -> LauncherResult<()> {
    let bytes = serde_json::to_vec(&DownloadOrigin {
        url: url.to_string(),
        sha1: expected_sha1.map(str::to_string),
    })
    .map_err(|err| internal("写入断点信息失败").detail(err.to_string()))?;
    std::fs::write(path, bytes)
        .map_err(|err| crate::core::error::io_failure("写入断点信息", path, &err))
}

/// 清掉一份下载目标的所有临时产物（`.part`、断点信封、分段、归属与坏包隔离），
/// 不删除目标本身。自更新重下损坏安装包时也必须清干净，否则旧分段会复活同一份坏包。
pub fn clear_download_artifacts(dest: &Path) {
    let part = dest.with_extension("part");
    let _ = std::fs::remove_file(&part);
    let _ = std::fs::remove_file(meta_path(&part));
    let _ = std::fs::remove_file(origin_path(&part));
    clear_segments(&part);
    let _ = std::fs::remove_file(dest.with_extension("bad"));
}

/// 第 `index` 段的落盘文件：`<name>.part.s<index>`。
fn segment_path(part: &Path, index: usize) -> PathBuf {
    let name = part
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "download.part".to_string());
    part.with_file_name(format!("{name}.s{index}"))
}

fn read_meta(path: &Path) -> ResumeMeta {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_meta(path: &Path, meta: &ResumeMeta) -> LauncherResult<()> {
    let bytes = serde_json::to_vec(meta)
        .map_err(|err| internal("写入断点信息失败").detail(err.to_string()))?;
    std::fs::write(path, bytes)
        .map_err(|err| crate::core::error::io_failure("写入断点信息", path, &err))
}

/// 段文件已有的字节数。**这就是这一段的真实进度**：不预分配、不写空洞，
/// 进程被杀时文件长度只可能少、不可能多。
///
/// 长度超过该段应有的字节数说明文件被外力动过（或上一版拼装残留），整段丢弃重下。
fn segment_present(path: &Path, expected: Option<u64>) -> u64 {
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    let len = meta.len();
    match expected {
        Some(cap) if len > cap => {
            let _ = std::fs::remove_file(path);
            0
        }
        _ => len,
    }
}

fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.trim().parse::<u64>().ok()?;
    let end = end.trim().parse::<u64>().ok()?;
    // 反了或越界的区间是坏代理/坏镜像的典型症状，不能拿它当合法 206 继续写盘。
    if end < start {
        return None;
    }
    let total = match total.trim() {
        "*" => None,
        raw => {
            let total = raw.parse::<u64>().ok()?;
            if total == 0 || end >= total {
                return None;
            }
            Some(total)
        }
    };
    Some((start, total))
}

/// 流式 SHA-1（小写十六进制）。
pub fn sha1_file(path: &Path) -> LauncherResult<String> {
    let mut file = std::fs::File::open(path)
        .map_err(|err| crate::core::error::io_failure("打开下载文件", path, &err))?;
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer)
            .map_err(|err| crate::core::error::io_failure("读取下载文件", path, &err))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn quarantine(part: &Path) -> PathBuf {
    let bad = part.with_extension("bad");
    // Windows 的 rename 不会覆盖已存在的 `.bad`：先清掉旧隔离文件，避免新的坏包
    // 继续留在 `.part` 上被下一次尝试当作完好数据重新采纳。
    let _ = std::fs::remove_file(&bad);
    if std::fs::rename(part, &bad).is_err() {
        let _ = std::fs::remove_file(part);
    }
    let _ = std::fs::remove_file(meta_path(part));
    let _ = std::fs::remove_file(origin_path(part));
    bad
}

/// 清掉所有段文件（换源重来、源不支持分段时用）。槽位要按最大分段上限清，别漏掉高并发分片。
fn clear_segments(part: &Path) {
    for index in 0..MAX_TUNED_SEGMENTS {
        let _ = std::fs::remove_file(segment_path(part, index));
    }
}

/// 源内容变化或断点失效：把段文件、断点信封一起清掉，下一次尝试必须从零重新协商，
/// 否则旧 `total`/`end` 会让每次重试都撞上同一个总长不符/416 死循环。
fn reset_resume(part: &Path, meta_file: &Path, meta: &mut ResumeMeta) {
    clear_segments(part);
    // 拼装中断遗留的 `.part` 不能让下一轮被当成 legacy 断点重新捡起来。
    let _ = std::fs::remove_file(part);
    let _ = std::fs::remove_file(meta_file);
    *meta = ResumeMeta::default();
    meta.schema = META_SCHEMA;
}

/// 源站不认/弄坏了 Range：彻底清掉分段与可能残留的 `.part`，下一轮发无 Range 原始 GET。
/// 一旦走到这里就记进 meta，后续重试/重启都不会再对同一目标试分段。
fn switch_to_single_stream(
    part: &Path,
    meta_file: &Path,
    meta: &mut ResumeMeta,
) -> LauncherResult<()> {
    clear_segments(part);
    let _ = std::fs::remove_file(part);
    *meta = ResumeMeta::default();
    meta.schema = META_SCHEMA;
    meta.single_stream = true;
    meta.segments = vec![Segment {
        start: 0,
        end: None,
    }];
    write_meta(meta_file, meta)
}

/// 拼装前先核对每段长度：任何一段少了/多了都不该交给 `assemble` 硬拼。
/// 返回错误描述而不是直接失败，调用方可以清断点重试一次，而不是把坏状态留给玩家。
fn verify_segments_complete(part: &Path, segments: &[Segment]) -> Result<(), String> {
    for (index, segment) in segments.iter().enumerate() {
        let path = segment_path(part, index);
        let len = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        if let Some(expected) = segment.len() {
            if len != expected {
                return Err(format!("第 {index} 段 {len}/{expected} 字节"));
            }
        }
    }
    Ok(())
}

/// 404 / 410 = 上游把包删了：重试永远不会成功，单列一档让界面能标「已失效」。
/// 429 = 来源限流：单列一档，最终失败时给玩家明确的「稍后重试」而不是内部错误。
fn status_error(url: &str, status: reqwest::StatusCode) -> LauncherErrorDto {
    let gone = status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE;
    let dto = if gone {
        crate::core::error::LauncherErrorDto::new(
            crate::core::error::ErrorCode::SourceGone,
            "来源已失效",
        )
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        crate::core::error::LauncherErrorDto::new(
            crate::core::error::ErrorCode::SourceRateLimited,
            "下载来源繁忙",
        )
        .with_retryable(true)
    } else {
        // 非 404/410/429 的状态（403 被网关拦截、5xx 上游故障…）是下载源不可达，
        // 不是启动器内部错误；玩家看到网络失败指引而不是「操作未能完成」。
        crate::core::error::LauncherErrorDto::new(
            crate::core::error::ErrorCode::SourceNetwork,
            "下载失败",
        )
    };
    dto.detail(format!("{url} 返回 HTTP {status}"))
}

/// 内存读取的流式累计错误：与落盘的 [`download`] 区分，这里响应体只进内存。
#[derive(Debug)]
pub(crate) enum BoundedReadError {
    /// 建连 / 发送失败。
    Connect(reqwest::Error),
    /// 非 2xx 状态。
    Status(reqwest::StatusCode),
    /// 读流中断。
    Read(reqwest::Error),
    /// 累计字节超过上限；`declared` 为 Content-Length 预检命中，`received` 为流式累计命中。
    Limit {
        declared: Option<u64>,
        received: u64,
    },
}

impl std::fmt::Display for BoundedReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BoundedReadError::Connect(err) | BoundedReadError::Read(err) => write!(f, "{err}"),
            BoundedReadError::Status(status) => write!(f, "HTTP {status}"),
            BoundedReadError::Limit {
                declared: Some(length),
                ..
            } => write!(f, "声明长度 {length} 字节超过上限"),
            BoundedReadError::Limit { received, .. } => {
                write!(f, "累计接收 {received} 字节超过上限")
            }
        }
    }
}

/// 流式读取响应体到内存，累计超过 `limit` 立即返回 [`BoundedReadError::Limit`]，
/// 不先把整个 body 缓冲进内存。Content-Length 声明超限在收 body 前直接拒绝；
/// 无声明长度（chunked 等）时逐块累计，越界块不追加。
pub(crate) async fn read_bounded_bytes(
    client: &reqwest::Client,
    url: &str,
    limit: usize,
    timeout: Option<std::time::Duration>,
) -> Result<Vec<u8>, BoundedReadError> {
    let mut request = client.get(url);
    if let Some(duration) = timeout {
        request = request.timeout(duration);
    }
    let response = request.send().await.map_err(BoundedReadError::Connect)?;
    let status = response.status();
    if !status.is_success() {
        return Err(BoundedReadError::Status(status));
    }
    if let Some(length) = response.content_length() {
        if length > limit as u64 {
            return Err(BoundedReadError::Limit {
                declared: Some(length),
                received: 0,
            });
        }
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(BoundedReadError::Read)?;
        let next_len = body.len().saturating_add(chunk.len());
        if next_len > limit {
            return Err(BoundedReadError::Limit {
                declared: None,
                received: next_len as u64,
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// 单次尝试的失败：**能不能重试由这里决定**，不靠错误码反推。
///
/// 分界线只划在"换一次请求可能就过了"的错误上：连接/超时/读流中断、429、5xx、
/// 断点横幅对不上（清掉重来）。4xx（除 408/429）、哈希不符、写盘失败一律不重试——
/// 重试只会把同一个失败放大四遍，还可能掩盖真实损坏。
struct AttemptFailure {
    error: LauncherErrorDto,
    retry: bool,
    /// 明确是 HTTP 429：调用方要降并发/必要时切单流，而不是原样再撞一遍。
    rate_limited: bool,
    /// 服务端给的等待时长（`Retry-After`）；只有 429/503 会填。
    retry_after: Option<std::time::Duration>,
}

impl AttemptFailure {
    fn fatal(error: LauncherErrorDto) -> Self {
        Self {
            error,
            retry: false,
            rate_limited: false,
            retry_after: None,
        }
    }

    fn transient(error: LauncherErrorDto) -> Self {
        Self {
            error,
            retry: true,
            rate_limited: false,
            retry_after: None,
        }
    }

    fn rate_limited(error: LauncherErrorDto, retry_after: Option<std::time::Duration>) -> Self {
        Self {
            error,
            retry: true,
            rate_limited: true,
            retry_after,
        }
    }

    fn with_retry_after(mut self, retry_after: Option<std::time::Duration>) -> Self {
        self.retry_after = retry_after;
        self
    }
}

/// 单个段的数据流失败。`RangeIgnored` 单独一支：它不代表这一趟白跑，而是
/// "这个源不支持分段"，调用方要清盘改单流，不能把它当成普通错误重试。
enum FetchError {
    Failure(AttemptFailure),
    RangeIgnored,
    /// 响应显示源文件总长/区间已变化：清断点后整轮重来，不能拿旧区间继续重试。
    SourceChanged,
}

/// 弱网重试上限（含首次）：6 次覆盖约 20 秒的抖动窗口，断点续传把每次重试的成本压到最低。
const MAX_ATTEMPTS: u32 = 6;
const BACKOFF_BASE_MS: u64 = 300;
const BACKOFF_CAP_MS: u64 = 8_000;
/// 限流（429）不是「请求太密」：GitGud 等 GitLab 归档端点按**并发槽位**限流，热门仓库
/// 全站只有一条归档槽，可能被别的用户占住几十分钟。限流期间**一个已落盘的字节都不许清**，
/// 按服务端窗口等待后从断点接着下；只有总等待预算用完才把可重试的错误交给玩家
/// （残留的分段仍在，玩家稍后重试可继续）。任务中心随时可取消，预算只限制「最多等多久」。
#[cfg(not(test))]
const RATE_LIMIT_WAIT_BUDGET: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// 测试口径缩小到 2 秒：同样走「预算用完即报限流错误」的路径，但不必让单测睡半小时。
#[cfg(test)]
const RATE_LIMIT_WAIT_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);
const RATE_LIMIT_BACKOFF_BASE_MS: u64 = 10_000;
const RATE_LIMIT_BACKOFF_CAP_MS: u64 = 60_000;
const RATE_LIMIT_MIN_WAIT_MS: u64 = 250;
/// `Retry-After` 可能被写成数小时；转成无上限的睡眠会让任务看起来卡死，这里设硬上限。
const MAX_RETRY_AFTER_SECS: u64 = 120;
/// GitLab 归档端点只允许**一条**连接：API 是一次独立归档打包，并发限流按进行中的
/// 归档下载计（同 IP 约 2 条、热门仓全站 1 条），拆段=自己和自己抢槽位，第二段必 429。
/// 从头到尾单请求跑；断线/429 后靠 Range + If-Range 续传。其他源（GitHub、静态 CDN）
/// 不受此限制，仍按调用方上限跑。
const GITLAB_ARCHIVE_MAX_CONCURRENCY: usize = 1;

fn cancelled() -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消")
}

/// 指数退避 + 抖动。抖动是必要的：多实例同时失败时，不该踩同一个节拍再撞同一台源。
fn backoff_delay(attempt: u32) -> std::time::Duration {
    let shift = attempt.saturating_sub(1).min(5);
    let exp = BACKOFF_BASE_MS
        .saturating_mul(1u64 << shift)
        .min(BACKOFF_CAP_MS);
    let span = (exp / 4).max(1);
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::from(elapsed.subsec_nanos()))
        .unwrap_or(0);
    std::time::Duration::from_millis(exp + seed % span)
}

/// 退避期间也要能取消：按 50 ms 切片轮询，最长一次也就 4 s。
async fn sleep_unless_cancelled(
    mut delay: std::time::Duration,
    cancel: &AtomicBool,
) -> Result<(), LauncherErrorDto> {
    const SLICE: std::time::Duration = std::time::Duration::from_millis(50);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        if delay.is_zero() {
            return Ok(());
        }
        let step = delay.min(SLICE);
        tokio::time::sleep(step).await;
        delay -= step;
    }
}

/// 把总长切成若干段：段数 = 总长 / [`SEGMENT_TARGET_BYTES`]，夹在 1..=[`MAX_SEGMENTS`]。
///
/// 不设"小包不拆"的例外——4 MiB 的包拆两段也是两倍。唯一的下界是别切出比 1 MiB
/// 还碎的段（那点时间全花在握手上）。
#[cfg(test)]
fn plan_segments(total: u64) -> Vec<Segment> {
    plan_segments_with(total, MAX_SEGMENTS)
}

/// 与 [`plan_segments`] 相同，但允许调用方指定并发上限（夹在 1..=[`MAX_TUNED_SEGMENTS`]）。
fn plan_segments_with(total: u64, max_segments: usize) -> Vec<Segment> {
    let cap = max_segments.clamp(1, MAX_TUNED_SEGMENTS);
    let count = (total / SEGMENT_TARGET_BYTES).clamp(1, cap as u64) as usize;
    if count <= 1 {
        return vec![Segment {
            start: 0,
            end: Some(total.saturating_sub(1)),
        }];
    }
    let chunk = total.div_ceil(count as u64);
    let mut segments = Vec::with_capacity(count);
    let mut start = 0u64;
    while start < total {
        let end = (start + chunk - 1).min(total - 1);
        segments.push(Segment {
            start,
            end: Some(end),
        });
        start = end + 1;
    }
    segments
}

/// 进度聚合：多个段共用一个计数器，10 Hz 合并后才回调。
///
/// 回调由调用方注入，可能是 UI；段数变化不能放大事件量，否则进度条会自己打自己。
struct ProgressSink<'a> {
    done: AtomicU64,
    total: AtomicU64,
    last_emit_ms: AtomicU64,
    clock: Instant,
    callback: &'a (dyn Fn(u64, u64) + Send + Sync),
}

impl<'a> ProgressSink<'a> {
    fn new(total: u64, callback: &'a (dyn Fn(u64, u64) + Send + Sync)) -> Self {
        Self {
            done: AtomicU64::new(0),
            total: AtomicU64::new(total),
            last_emit_ms: AtomicU64::new(0),
            clock: Instant::now(),
            callback,
        }
    }

    fn set_total(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
    }

    /// 丢弃已下载字节重新开始时，进度也必须回到 0，否则 resumed_from 会和新下载量叠加。
    fn reset(&self, total: u64) {
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    fn add(&self, bytes: u64) {
        let done = self.done.fetch_add(bytes, Ordering::Relaxed) + bytes;
        self.emit_if_due(done);
    }

    fn emit_if_due(&self, done: u64) {
        let now = self.clock.elapsed().as_millis() as u64;
        let last = self.last_emit_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) < PROGRESS_INTERVAL_MS {
            return;
        }
        if self
            .last_emit_ms
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            (self.callback)(done, self.total.load(Ordering::Relaxed));
        }
    }

    fn force(&self) {
        (self.callback)(
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        );
    }
}

/// 收一段的响应体、按 `limit` 截断落盘。
///
/// `limit` 为 `None` 表示"读到 EOF"（源没给总长，例如 chunked 的 codeload）：
/// 这种情形不存在"没收满"，不能按缺字节判失败。
async fn drain_body(
    response: reqwest::Response,
    path: &Path,
    limit: Option<u64>,
    prefetched: Vec<u8>,
    sink: &ProgressSink<'_>,
    cancel: &AtomicBool,
    abort: &AtomicBool,
) -> Result<(), AttemptFailure> {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|err| {
            AttemptFailure::fatal(crate::core::error::io_failure("打开分段文件", path, &err))
        })?;
    let mut remaining = limit;
    if !prefetched.is_empty() {
        let take = match remaining {
            Some(rest) => (prefetched.len() as u64).min(rest) as usize,
            None => prefetched.len(),
        };
        if take > 0 {
            std::io::Write::write_all(&mut file, &prefetched[..take]).map_err(|err| {
                AttemptFailure::fatal(crate::core::error::io_failure("写入下载文件", path, &err))
            })?;
            sink.add(take as u64);
            if let Some(rest) = remaining {
                remaining = Some(rest - take as u64);
            }
        }
    }
    if remaining != Some(0) {
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            if cancel.load(Ordering::SeqCst) {
                return Err(AttemptFailure::fatal(cancelled()));
            }
            if abort.load(Ordering::SeqCst) {
                // 兄弟段先失败了：这里安静收场，由兄弟段带回真正的错误。
                return Err(AttemptFailure::fatal(
                    internal("另一段已失败").with_retryable(true),
                ));
            }
            let chunk = chunk.map_err(|err| {
                AttemptFailure::transient(
                    LauncherErrorDto::new(ErrorCode::SourceNetwork, "下载中断")
                        .detail(err.to_string()),
                )
            })?;
            let take = match remaining {
                Some(rest) if (chunk.len() as u64) > rest => &chunk[..rest as usize],
                _ => &chunk[..],
            };
            if !take.is_empty() {
                std::io::Write::write_all(&mut file, take).map_err(|err| {
                    AttemptFailure::fatal(crate::core::error::io_failure(
                        "写入下载文件",
                        path,
                        &err,
                    ))
                })?;
                sink.add(take.len() as u64);
            }
            if let Some(rest) = remaining {
                let left = rest - take.len() as u64;
                remaining = Some(left);
                if left == 0 {
                    // 本段已满：响应体剩下的字节不归这一段，直接丢掉连接里还在路上的部分。
                    break;
                }
            }
        }
    }
    if let Some(left) = remaining {
        if left > 0 {
            return Err(AttemptFailure::transient(
                LauncherErrorDto::new(ErrorCode::SourceNetwork, "下载中断")
                    .detail(format!("这一段还缺 {left} 字节")),
            ));
        }
    }
    std::io::Write::flush(&mut file).map_err(|err| {
        AttemptFailure::fatal(crate::core::error::io_failure("刷新下载文件", path, &err))
    })?;
    Ok(())
}

/// 把来源给的请求头挂到请求上。Range/连接类头由下载器自己管，来源不得覆盖；
/// 头名/头值非法或落在这组保留头里一律当场失败，避免把凭据发错地方或写坏断点。
fn apply_headers(
    mut request: reqwest::RequestBuilder,
    headers: &[(String, String)],
) -> LauncherResult<reqwest::RequestBuilder> {
    for (name, value) in headers {
        let lower = name.trim().to_ascii_lowercase();
        if lower.is_empty()
            || matches!(
                lower.as_str(),
                "range"
                    | "if-range"
                    | "host"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
            )
        {
            return Err(internal("来源请求头不受支持").detail(format!("header={lower}")));
        }
        let header_name = reqwest::header::HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|err| internal("来源请求头名称非法").detail(err.to_string()))?;
        let header_value = reqwest::header::HeaderValue::from_str(value)
            .map_err(|err| internal("来源请求头取值非法").detail(err.to_string()))?;
        request = request.header(header_name, header_value);
    }
    Ok(request)
}

/// 拉取一个尾段（第 1..n 段）。头段复用首份响应，不走这里。
#[allow(clippy::too_many_arguments)]
async fn fetch_segment(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    part: &Path,
    index: usize,
    segment: &Segment,
    from: u64,
    validator: Option<&str>,
    expect_total: Option<u64>,
    sink: &ProgressSink<'_>,
    cancel: &AtomicBool,
    abort: &AtomicBool,
) -> Result<(), FetchError> {
    if abort.load(Ordering::SeqCst) {
        return Ok(());
    }
    let Some(end) = segment.end else {
        return Err(FetchError::Failure(AttemptFailure::fatal(
            internal("分段缺少尾端点").detail(format!("第 {index} 段")),
        )));
    };
    let mut request = apply_headers(client.get(url), headers)
        .map_err(|err| FetchError::Failure(AttemptFailure::fatal(err)))?;
    request = request.header(reqwest::header::RANGE, format!("bytes={from}-{end}"));
    // 任何 Range 请求都必须带校验器（即使恰好从段首开始）：总长不变但内容变了时，
    // 源站应回 200 让我们整包重来，而不是把新旧字节拼在一起。
    if let Some(validator) = validator {
        request = request.header(reqwest::header::IF_RANGE, validator);
    }
    let response = request.send().await.map_err(|err| {
        FetchError::Failure(AttemptFailure::transient(
            LauncherErrorDto::new(ErrorCode::SourceNetwork, "下载中断").detail(err.to_string()),
        ))
    })?;
    match response.status() {
        reqwest::StatusCode::PARTIAL_CONTENT => {
            // 缺 Content-Range 的 206 比 200 更危险：不知道落在哪一段，直接按"不认 Range"处理。
            let (start, total) = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range)
                .ok_or(FetchError::RangeIgnored)?;
            if start != from {
                // 偏移对不上说明换包/代理改写了区间；清全部断点重来，不能只删这一段后混拼。
                return Err(FetchError::SourceChanged);
            }
            if let (Some(expected), Some(actual)) = (expect_total, total) {
                if expected != actual {
                    return Err(FetchError::SourceChanged);
                }
            }
            let path = segment_path(part, index);
            drain_body(
                response,
                &path,
                Some(end - from + 1),
                Vec::new(),
                sink,
                cancel,
                abort,
            )
            .await
            .map_err(FetchError::Failure)
        }
        // 源不认 Range：整包从 0 开始发过来，这一段拿不到自己要的区间。
        reqwest::StatusCode::OK => Err(FetchError::RangeIgnored),
        // 尾段续传的起点已越过新文件末尾：说明源在下载期间变短/换包了，清断点重来。
        reqwest::StatusCode::RANGE_NOT_SATISFIABLE if from > 0 => Err(FetchError::SourceChanged),
        status => Err(FetchError::Failure(classify_status(
            url,
            status,
            response.headers(),
        ))),
    }
}

fn classify_status(
    url: &str,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> AttemptFailure {
    let retry_after = parse_retry_after(headers);
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        // 限流：退避必须看服务端窗口，且调用方要降低并发，不能原样再打一轮。
        return AttemptFailure::rate_limited(status_error(url, status), retry_after);
    }
    if status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status.as_u16() == 425
        || status.is_server_error()
    {
        // 源在抖动（过载 / 网关抽风）：退避后重试，不把"再来一次"甩给玩家。
        AttemptFailure::transient(status_error(url, status)).with_retry_after(retry_after)
    } else {
        AttemptFailure::fatal(status_error(url, status))
    }
}

/// 解析 `Retry-After`：支持 delta-seconds 与 IMF-fixdate（如 `Sun, 20 Dec 2026 09:01:38 GMT`）。
/// 值被夹在 [`MAX_RETRY_AFTER_SECS`]，避免上游写一个巨大值把任务永远挂起。
fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<std::time::Duration> {
    let raw = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if raw.is_empty() {
        return None;
    }
    let seconds = if let Ok(value) = raw.parse::<u64>() {
        value
    } else {
        let target = http_date_unix(raw)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        target.saturating_sub(now)
    };
    Some(std::time::Duration::from_secs(
        seconds.min(MAX_RETRY_AFTER_SECS),
    ))
}

/// IMF-fixdate → Unix 秒。不引日期库：只解析 HTTP 规范要求的这一种固定格式。
fn http_date_unix(raw: &str) -> Option<u64> {
    let mut parts = raw.split_whitespace();
    let _weekday = parts.next()?;
    let day: u32 = parts.next()?.parse().ok()?;
    let month = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.next()?.parse().ok()?;
    let mut clock = parts.next()?.split(':');
    let hour: u64 = clock.next()?.parse().ok()?;
    let minute: u64 = clock.next()?.parse().ok()?;
    let second: u64 = clock.next()?.parse().ok()?;
    if parts.next()? != "GMT" || day == 0 || day > 31 || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400 + hour * 3_600 + minute * 60 + second.min(59))
}

/// 公历日期 → 1970-01-01 起的天数（Howard Hinnant 算法）。
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn url_host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_string))
        .unwrap_or_else(|| "来源".to_string())
}

fn trim_text_prefix(bytes: &[u8]) -> &[u8] {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    &bytes[start..]
}

fn summarize_text(bytes: &[u8], max_chars: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() && !out.ends_with(' ') {
                if count >= max_chars {
                    break;
                }
                out.push(' ');
                count += 1;
            }
        } else {
            if count >= max_chars {
                out.push('…');
                break;
            }
            out.push(ch);
            count += 1;
        }
    }
    out.trim().to_string()
}

fn declares_text_payload(content_type: Option<&str>) -> bool {
    let lower = content_type.unwrap_or("").to_ascii_lowercase();
    lower.contains("json") || lower.contains("html") || lower.contains("xml")
}

/// 判断响应是否可能不是文件而是网盘接口错误/网页：声明了文本类型，或正文以 JSON/HTML 开头。
fn looks_like_markup_payload(content_type: Option<&str>, bytes: &[u8]) -> bool {
    if declares_text_payload(content_type) {
        return true;
    }
    matches!(
        trim_text_prefix(bytes).first().copied(),
        Some(b'{' | b'[' | b'<')
    )
}

fn payload_fallback_error(url: &str, content_type: Option<&str>, bytes: &[u8]) -> LauncherErrorDto {
    let host = url_host(url);
    let head = trim_text_prefix(bytes);
    let excerpt = summarize_text(head, 120);
    let kind = if head.first() == Some(&b'<')
        || content_type
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("html")
    {
        "网页"
    } else if matches!(head.first().copied(), Some(b'{' | b'['))
        || declares_text_payload(content_type)
    {
        "接口数据"
    } else {
        "异常内容"
    };
    LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "下载来源无法使用")
        .detail(format!("来源返回了{kind}而不是文件（{host}）：{excerpt}"))
}

fn classify_json_payload(url: &str, value: &serde_json::Value, raw: &str) -> LauncherErrorDto {
    use serde_json::Value;

    let host = url_host(url);
    let Some(obj) = value.as_object() else {
        return LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "下载来源无法使用").detail(
            format!(
                "来源返回了 JSON 数据而不是文件（{host}）：{}",
                summarize_text(trim_text_prefix(raw.as_bytes()), 120)
            ),
        );
    };
    let errno = obj
        .get("errno")
        .and_then(Value::as_i64)
        .or_else(|| obj.get("error_code").and_then(Value::as_i64))
        .or_else(|| obj.get("errcode").and_then(Value::as_i64));
    let code_text = obj.get("code").and_then(|value| {
        value
            .as_i64()
            .map(|number| number.to_string())
            .or_else(|| value.as_str().map(str::to_string))
    });
    let msg = ["errmsg", "error_msg", "message", "msg", "error"]
        .iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("");
    let lower = msg.to_ascii_lowercase();
    let label = match (&errno, code_text.as_deref()) {
        (Some(number), _) => format!("errno={number}"),
        (None, Some(code)) => format!("code={code}"),
        (None, None) => "接口错误".to_string(),
    };
    let summary = if msg.is_empty() {
        label
    } else {
        format!("{label} · {}", summarize_text(msg.as_bytes(), 80))
    };
    let detail = format!("{summary}（{host}）");
    if errno == Some(9013) || lower.contains("black uid") || msg.contains("黑名单") {
        return LauncherErrorDto::new(ErrorCode::NetdiskDownloadBlocked, "网盘拒绝下载此文件")
            .detail(format!(
                "{detail}；该分享文件被网盘拦截，请改用其他链接"
            ));
    }
    if lower.contains("rate limit")
        || lower.contains("too many")
        || lower.contains("frequent")
        || msg.contains("频繁")
        || msg.contains("限流")
    {
        return LauncherErrorDto::new(ErrorCode::NetdiskRateLimited, "网盘请求过于频繁")
            .with_retryable(true)
            .detail(detail);
    }
    if lower.contains("expired")
        || lower.contains("not found")
        || lower.contains("not exist")
        || lower.contains("deleted")
        || msg.contains("过期")
        || msg.contains("失效")
        || msg.contains("不存在")
        || msg.contains("已删除")
    {
        return LauncherErrorDto::new(ErrorCode::SourceGone, "来源已失效").detail(detail);
    }
    let has_error_shape = errno.is_some()
        || code_text.is_some()
        || obj.contains_key("errmsg")
        || obj.contains_key("error_msg")
        || obj.contains_key("error");
    if has_error_shape {
        return LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "下载来源无法使用")
            .detail(format!("来源接口返回错误：{detail}"));
    }
    LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "下载来源无法使用").detail(format!(
        "来源返回了 JSON 数据而不是文件（{host}）：{}",
        summarize_text(trim_text_prefix(raw.as_bytes()), 120)
    ))
}

/// 已经攒到完整 JSON/HTML 就返回错误；JSON 还没收完时返回 `None` 让调用方继续窥探。
fn classify_payload_error(
    url: &str,
    content_type: Option<&str>,
    bytes: &[u8],
) -> Option<LauncherErrorDto> {
    let head = trim_text_prefix(bytes);
    match head.first().copied() {
        Some(b'{') | Some(b'[') => {
            let value = serde_json::from_slice::<serde_json::Value>(head).ok()?;
            let raw = String::from_utf8_lossy(head);
            Some(classify_json_payload(url, &value, &raw))
        }
        Some(b'<') => {
            let detail = format!(
                "来源返回了网页而不是文件（{}）：{}",
                url_host(url),
                summarize_text(head, 120)
            );
            Some(
                LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "下载来源无法使用")
                    .detail(detail),
            )
        }
        _ => {
            let ct = content_type.unwrap_or("").to_ascii_lowercase();
            if (ct.contains("html") || ct.contains("json") || ct.contains("xml"))
                && !head.is_empty()
            {
                Some(payload_fallback_error(url, content_type, bytes))
            } else {
                None
            }
        }
    }
}

/// 在落盘之前窥探首块响应：网盘风控/限流常以 HTTP 200 + JSON/HTML 返回，
/// 直接当压缩包保存只会在解压阶段报「压缩包无效或已损坏」，掩盖真正的来源错误。
async fn inspect_download_start(
    response: &mut reqwest::Response,
    url: &str,
) -> Result<Vec<u8>, AttemptFailure> {
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let retry_after = parse_retry_after(response.headers());
    let payload_failure = |error: LauncherErrorDto| {
        if error.code == ErrorCode::NetdiskRateLimited.as_str() {
            // 网盘把限流藏在 HTTP 200 的 JSON 里：同样要退避重试，而不是直接判死。
            AttemptFailure::rate_limited(error, retry_after)
        } else {
            AttemptFailure::fatal(error)
        }
    };
    let first = match response.chunk().await {
        Ok(Some(chunk)) => chunk,
        Ok(None) => return Ok(Vec::new()),
        Err(err) => {
            return Err(AttemptFailure::transient(
                LauncherErrorDto::new(ErrorCode::SourceNetwork, "下载中断").detail(err.to_string()),
            ))
        }
    };
    if !looks_like_markup_payload(content_type.as_deref(), &first) {
        return Ok(first.to_vec());
    }
    let mut buffer = first.to_vec();
    loop {
        if let Some(error) = classify_payload_error(url, content_type.as_deref(), &buffer) {
            return Err(payload_failure(error));
        }
        if buffer.len() >= PAYLOAD_PEEK_LIMIT {
            return Err(AttemptFailure::fatal(payload_fallback_error(
                url,
                content_type.as_deref(),
                &buffer,
            )));
        }
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let room = PAYLOAD_PEEK_LIMIT.saturating_sub(buffer.len());
                buffer.extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
            Ok(None) => {
                return Err(AttemptFailure::fatal(payload_fallback_error(
                    url,
                    content_type.as_deref(),
                    &buffer,
                )));
            }
            Err(err) => {
                return Err(AttemptFailure::transient(
                    LauncherErrorDto::new(ErrorCode::SourceNetwork, "下载中断")
                        .detail(err.to_string()),
                ))
            }
        }
    }
}

fn accepts_ranges(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(reqwest::header::ACCEPT_RANGES)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().eq_ignore_ascii_case("bytes"))
        .unwrap_or(false)
}

/// 旧版只留一个 `.part` 的形态认成第 0 段：升级不该丢掉已经下好的几十 MB。
///
/// 只认"单段"的遗留；多段 meta 旁边若躺着 `.part`，那只能是上一轮拼装完没提交的
/// 半成品，来源不可信，直接删——重下比赌一次强。
fn adopt_legacy_part(part: &Path, meta: &mut ResumeMeta) {
    if !part.exists() {
        return;
    }
    let first = segment_path(part, 0);
    if meta.segments.len() > 1 {
        let _ = std::fs::remove_file(part);
        return;
    }
    if first.exists() {
        let _ = std::fs::remove_file(part);
        return;
    }
    if std::fs::rename(part, &first).is_err() {
        return;
    }
    if meta.segments.is_empty() {
        meta.schema = META_SCHEMA;
        meta.segments = vec![Segment {
            start: 0,
            end: meta
                .total
                .and_then(|total| (total > 0).then_some(total.saturating_sub(1))),
        }];
    }
}

/// 把各段按序拼成 `.part`。单段直接改名，不做一次多余的整包拷贝。
///
/// 拼装前逐段核对长度：条目没有 SHA-1 时（wiki 大量条目如此），错位的包只会
/// 在玩家点"启动"时炸成一句看不懂的话，那比下载失败难查得多。
fn assemble(part: &Path, segments: &[Segment]) -> LauncherResult<()> {
    for (index, segment) in segments.iter().enumerate() {
        let path = segment_path(part, index);
        let len = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        if let Some(expected) = segment.len() {
            if len != expected {
                return Err(internal("分段数据不完整")
                    .detail(format!("第 {index} 段 {len}/{expected} 字节")));
            }
        }
    }
    if segments.len() == 1 {
        let segment = segment_path(part, 0);
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&segment)
            .map_err(|err| crate::core::error::io_failure("打开分段文件", &segment, &err))?;
        handle
            .sync_all()
            .map_err(|err| crate::core::error::io_failure("同步分段文件", &segment, &err))?;
        drop(handle);
        let _ = std::fs::remove_file(part);
        std::fs::rename(&segment, part)
            .map_err(|err| crate::core::error::io_failure("提交下载文件", part, &err))?;
        return Ok(());
    }
    let mut out = std::fs::File::create(part)
        .map_err(|err| crate::core::error::io_failure("创建下载文件", part, &err))?;
    for index in 0..segments.len() {
        let path = segment_path(part, index);
        let mut source = std::fs::File::open(&path)
            .map_err(|err| crate::core::error::io_failure("打开分段文件", &path, &err))?;
        std::io::copy(&mut source, &mut out)
            .map_err(|err| crate::core::error::io_failure("拼接分段文件", part, &err))?;
    }
    std::io::Write::flush(&mut out)
        .map_err(|err| crate::core::error::io_failure("刷新下载文件", part, &err))?;
    out.sync_all()
        .map_err(|err| crate::core::error::io_failure("同步下载文件", part, &err))?;
    drop(out);
    clear_segments(part);
    Ok(())
}

/// 下载 `url` 到 `dest`；`dest` 的父目录必须已存在。
///
/// 对外只有这一层：**自动重试是行为的一部分**，调用方不需要再包一层。每次重试都
/// 从各段已落盘的字节续传，所以"重试"与"断点续传"是同一条路径，不存在两套代码。
pub async fn download(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<DownloadReport> {
    download_inner(
        client,
        url,
        &[],
        dest,
        expected_sha1,
        cancel,
        progress,
        MAX_SEGMENTS,
        RATE_LIMIT_WAIT_BUDGET,
        MAX_ATTEMPTS,
    )
    .await
}

/// 与 [`download`] 相同，但可指定遇到 429 时的总等待预算。
///
/// 安装器在「主地址 + 跨 host 兜底镜像」时会先给主地址 `Duration::ZERO`：
/// 主地址一旦被限流立刻失败并改试静态兜底包，不让玩家先干等半小时；
/// 兜底也走不通时再按默认长预算回到主地址排队。断点语义与 [`download`] 完全一致。
pub async fn download_with_rate_limit_budget(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    rate_limit_budget: std::time::Duration,
) -> LauncherResult<DownloadReport> {
    download_inner(
        client,
        url,
        &[],
        dest,
        expected_sha1,
        cancel,
        progress,
        MAX_SEGMENTS,
        rate_limit_budget,
        MAX_ATTEMPTS,
    )
    .await
}

/// 有跨 host 兜底镜像时的主地址预算：限流不等待、弱网只试一次，单次失败立刻改试镜像。
/// 否则直连被阻断时玩家要先陪主地址跑完六轮退避（每轮还可能卡在建连超时上）才轮得到镜像。
pub async fn download_fast_fallback(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<DownloadReport> {
    download_inner(
        client,
        url,
        &[],
        dest,
        expected_sha1,
        cancel,
        progress,
        MAX_SEGMENTS,
        std::time::Duration::ZERO,
        1,
    )
    .await
}

/// 与 [`download`] 相同，但可指定分段并发上限（1..=12）。
///
/// 给 200 MB 级别的官方大包用：默认 6 段时每段几十 MB，单连接限速会拖满整段时长；
/// 切成更多段后多条连接并行拉，任何一条掉速都有别的段兜住。
pub async fn download_with_segments(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    max_segments: usize,
) -> LauncherResult<DownloadReport> {
    download_inner(
        client,
        url,
        &[],
        dest,
        expected_sha1,
        cancel,
        progress,
        max_segments.clamp(1, MAX_TUNED_SEGMENTS),
        RATE_LIMIT_WAIT_BUDGET,
        MAX_ATTEMPTS,
    )
    .await
}

/// 与 [`download`] 相同，但每个请求（含各分段）都带上来来源要求的请求头
/// （蓝奏/夸克等直链常要 Referer / User-Agent / Cookie）。请求头只活在内存里。
#[allow(clippy::too_many_arguments)]
pub async fn download_with_headers(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    dest: &Path,
    expected_sha1: Option<&str>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<DownloadReport> {
    download_inner(
        client,
        url,
        headers,
        dest,
        expected_sha1,
        cancel,
        progress,
        MAX_SEGMENTS,
        RATE_LIMIT_WAIT_BUDGET,
        MAX_ATTEMPTS,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn download_inner(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    dest: &Path,
    expected_sha1: Option<&str>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    max_segments: usize,
    rate_limit_budget: std::time::Duration,
    max_attempts: u32,
) -> LauncherResult<DownloadReport> {
    if dest.exists() {
        return Err(internal("目标文件已存在").detail(dest.display().to_string()));
    }
    let parsed = reqwest::Url::parse(url).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "下载地址无效")
            .detail(format!("{url}: {err}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.host_str().is_some_and(|host| !host.is_empty())
    {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "下载地址无效")
                .detail(url.to_string()),
        );
    }
    // 主地址 + 自动推导的等价镜像：归档 UI / API 限频口径可能不同，主地址彻底失败后换端点。
    // 上一次断点落在哪个候选（如直连失败后已切到镜像下了半包），续传时优先它：
    // 否则又一次从不可达的主地址撞起，还会因为换 URL 把镜像已下的分段清掉。
    let candidates = order_candidates_by_origin(
        download_candidates(url),
        remembered_origin_url(dest).as_deref(),
    );
    let mut last_error: Option<LauncherErrorDto> = None;
    // 同一 host 共享一个并发限流器：主地址被 429 挡住后，换同 host 的 API 镜像只会再撞同一
    // 个限流器，还会因为 URL 变了让下载器清掉断点。被限流的 host 记下来，后续同 host 候选直接跳过。
    let mut rate_limited_hosts: Vec<String> = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        if let Some(host) = host_key(candidate) {
            if rate_limited_hosts.iter().any(|blocked| blocked == &host) {
                eprintln!("[launcher] 下载候选与已限流地址同源（{host}），跳过：{candidate}");
                continue;
            }
        }
        match download_candidate(
            client,
            candidate,
            headers,
            dest,
            expected_sha1,
            cancel,
            progress,
            max_segments,
            rate_limit_budget,
            max_attempts,
        )
        .await
        {
            Ok(report) => return Ok(report),
            Err(error) => {
                if error.code == ErrorCode::TaskCancelled.as_str() {
                    return Err(error);
                }
                if error.code == ErrorCode::SourceRateLimited.as_str() {
                    if let Some(host) = host_key(candidate) {
                        if !rate_limited_hosts.iter().any(|blocked| blocked == &host) {
                            rate_limited_hosts.push(host);
                        }
                    }
                }
                if index + 1 < candidates.len() {
                    eprintln!(
                        "[launcher] 下载来源失败，改试镜像（{}/{}）：{}",
                        index + 2,
                        candidates.len(),
                        error.message
                    );
                }
                // 镜像 404 不能盖掉主地址的 429/5xx：否则上层会把「限流」当「上游删包」标死。
                let mirror_gone = error.code == ErrorCode::SourceGone.as_str();
                let previous_meaningful = last_error
                    .as_ref()
                    .is_some_and(|prev| prev.code != ErrorCode::SourceGone.as_str());
                if !(mirror_gone && previous_meaningful) {
                    last_error = Some(error);
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| internal("没有可用的下载来源")))
}

/// 限流器按 host（含端口）共享；用来判断两个候选是否会被同一个 429 挡住。
fn host_key(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some(match parsed.port_or_known_default() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// 单个候选地址的重试循环。普通弱网 6 次；429 按限流窗口单独计时，
/// 只降并发、绝不清盘，等待预算内一直从已落盘的断点续传。
#[allow(clippy::too_many_arguments)]
async fn download_candidate(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    dest: &Path,
    expected_sha1: Option<&str>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    max_segments: usize,
    rate_limit_budget: std::time::Duration,
    max_attempts: u32,
) -> LauncherResult<DownloadReport> {
    let max_attempts = max_attempts.max(1);
    let plan_segments = segment_limit_for_url(url, max_segments);
    let mut active_limit = plan_segments.max(1);
    let mut weak_attempts = 1u32;
    let mut rate_attempts = 0u32;
    let mut rate_waited = std::time::Duration::ZERO;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        match attempt_download(
            client,
            url,
            headers,
            dest,
            expected_sha1,
            cancel,
            progress,
            plan_segments,
            active_limit,
        )
        .await
        {
            Ok(report) => return Ok(report),
            Err(failure) => {
                if failure.rate_limited {
                    rate_attempts = rate_attempts.saturating_add(1);
                    // 429 是来源并发槽位被占：只把并发压到 1，保留已写好的每一段字节，
                    // 等槽位空出来带着 Range/If-Range 接着下，绝不重下已下载的部分。
                    if active_limit > 1 {
                        active_limit = 1;
                    }
                }
                let delay = if failure.rate_limited {
                    rate_limit_delay(rate_attempts, failure.retry_after)
                } else if let Some(after) = failure.retry_after {
                    after
                } else {
                    backoff_delay(weak_attempts)
                };
                let can_retry = if !failure.retry {
                    false
                } else if failure.rate_limited {
                    // 预算按「已等 + 这一次要等」算，单次等待也不会把总时长顶出预算。
                    rate_waited.saturating_add(delay) <= rate_limit_budget
                } else {
                    weak_attempts < max_attempts
                };
                if !can_retry {
                    return Err(failure.error);
                }
                if failure.rate_limited {
                    rate_waited = rate_waited.saturating_add(delay);
                } else {
                    weak_attempts = weak_attempts.saturating_add(1);
                }
                eprintln!(
                    "[launcher] 下载第 {} 次失败，{:.1}s 后重试（限流={}，限流已等 {:.1}s）：{}",
                    weak_attempts.saturating_add(rate_attempts),
                    delay.as_secs_f64(),
                    failure.rate_limited,
                    rate_waited.as_secs_f64(),
                    failure.error.message
                );
                sleep_unless_cancelled(delay, cancel).await?;
            }
        }
    }
}

/// 限流退避：以服务端 `Retry-After` 为下限（没给就 10s 起），此后每轮拉长 1.5 倍，
/// 封顶 60s（但不低于服务端要求的窗口），再加 0–500ms 抖动防多实例同秒再撞。
/// 服务端窗口通常只有 10s 左右；热门仓库的归档槽位被占住时，拉长间隔能少打很多空请求。
fn rate_limit_delay(round: u32, retry_after: Option<std::time::Duration>) -> std::time::Duration {
    let floor_ms = retry_after
        .map(|after| after.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(RATE_LIMIT_BACKOFF_BASE_MS)
        .max(RATE_LIMIT_MIN_WAIT_MS);
    let mut wait_ms = floor_ms;
    for _ in 1..round.max(1) {
        wait_ms = wait_ms.saturating_mul(3) / 2;
        if wait_ms >= RATE_LIMIT_BACKOFF_CAP_MS {
            wait_ms = RATE_LIMIT_BACKOFF_CAP_MS;
            break;
        }
    }
    wait_ms = wait_ms.max(floor_ms);
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::from(elapsed.subsec_nanos()))
        .unwrap_or(0);
    std::time::Duration::from_millis(wait_ms.saturating_add(seed % 500))
}

/// 按「主地址 → 等价镜像」的顺序列出候选。镜像只由地址形状推导，不接受外部输入；
/// 推导不出就只保留原地址，行为与旧版完全一致。
///
/// 发布侧会把清单里的安装包地址写成镜像前缀（`https://gh-proxy.com/https://github.com/...`），
/// 让没有镜像候选代码的旧客户端也能直走镜像；新客户端在这里先剥回 github.com 原地址，
/// 再接其余镜像，保证镜像失效时仍有直连可退。
fn download_candidates(url: &str) -> Vec<String> {
    let origin = unwrap_github_release_mirror(url).unwrap_or_else(|| url.to_string());
    let mut list = Vec::new();
    let mut push = |candidate: String| {
        if !candidate.is_empty() && !list.contains(&candidate) {
            list.push(candidate);
        }
    };
    push(url.to_string());
    push(origin.clone());
    if let Some(mirror) = gitlab_archive_mirror(&origin) {
        push(mirror);
    }
    if let Some(mirror) = github_archive_mirror(&origin) {
        push(mirror);
    }
    for mirror in github_release_mirrors(&origin) {
        push(mirror);
    }
    list
}

/// 镜像前缀包着的 GitHub Release 资产地址 → 原地址。
/// 只认 [`GITHUB_MIRROR_PREFIXES`] 里的前缀，且剥完必须仍是一个合法的 Release 资产地址。
fn unwrap_github_release_mirror(url: &str) -> Option<String> {
    GITHUB_MIRROR_PREFIXES.iter().find_map(|prefix| {
        let rest = url.strip_prefix(prefix)?;
        (!github_release_mirrors(rest).is_empty()).then(|| rest.to_string())
    })
}

/// 上一次尝试实际写入断点的候选地址（`.part.origin`）。
fn remembered_origin_url(dest: &Path) -> Option<String> {
    let part = dest.with_extension("part");
    let bytes = std::fs::read(origin_path(&part)).ok()?;
    serde_json::from_slice::<DownloadOrigin>(&bytes)
        .ok()
        .map(|origin| origin.url)
}

/// 续传优先：断点归属的候选排到最前；它已不在候选表里（清单换源）则维持原顺序。
fn order_candidates_by_origin(candidates: Vec<String>, remembered: Option<&str>) -> Vec<String> {
    let Some(position) =
        remembered.and_then(|origin| candidates.iter().position(|candidate| candidate == origin))
    else {
        return candidates;
    };
    let mut ordered = candidates;
    let hit = ordered.remove(position);
    ordered.insert(0, hit);
    ordered
}

/// GitHub Release 资产（`https://github.com/<owner>/<repo>/releases/download/...` 或
/// `/releases/latest/download/...`）的境内镜像前缀候选：镜像代理同一个公开资产，
/// 内容与原地址一致，验签仍在下载完成后照常进行。只认 Release 资产路径，
/// 不把任意 github.com 页面拼成镜像地址。
fn github_release_mirrors(url: &str) -> Vec<String> {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return Vec::new();
    };
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !parsed
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case("github.com"))
    {
        return Vec::new();
    }
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|segments| segments.collect())
        .unwrap_or_default();
    let is_release_asset = segments.len() >= 5
        && segments[2] == "releases"
        && (segments[3] == "download"
            || (segments[3] == "latest" && segments.get(4) == Some(&"download")));
    if !is_release_asset {
        return Vec::new();
    }
    GITHUB_MIRROR_PREFIXES
        .iter()
        .map(|prefix| format!("{prefix}{url}"))
        .collect()
}

/// GitLab 仓库归档的 UI 地址 → 同项目同 ref 的 API 归档地址：
/// `https://host/<project>/-/archive/<ref>/<name>.zip`
/// → `https://host/api/v4/projects/<project 转义>/repository/archive.zip?sha=<ref>`
///
/// 两条路由生成的是同一 commit 的 zip（仅顶层目录名不同，安装器会剥单层包装），
/// 但限流/缓存/网关策略可能不同；API 归档是 chunked、不认 Range，下载器会自动切单流。
fn gitlab_archive_mirror(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let path = parsed.path().trim_start_matches('/');
    let (project, tail) = path.split_once("/-/archive/")?;
    let mut pieces = tail.split('/');
    let reference = pieces.next().filter(|value| !value.is_empty())?;
    let file = pieces.next()?;
    if pieces.next().is_some() || !file.ends_with(".zip") || project.is_empty() {
        return None;
    }
    // project 段只允许路径安全的字符；ref 只允许 sha/分支常见字符，杜绝拼出奇怪查询。
    if project.split('/').any(|segment| {
        segment.is_empty()
            || matches!(segment, "." | "..")
            || !segment
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~'))
    }) {
        return None;
    }
    if !reference
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '%'))
    {
        return None;
    }
    let host = parsed.host_str()?;
    let host_port = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let encoded = project.replace('/', "%2F");
    Some(format!(
        "{}://{host_port}/api/v4/projects/{encoded}/repository/archive.zip?sha={reference}",
        parsed.scheme()
    ))
}

/// GitHub codeload 归档 → github.com 归档（302 到同一后端，但域名/网关不同）：
/// `https://codeload.github.com/<owner>/<repo>/zip/<ref>`
/// → `https://github.com/<owner>/<repo>/archive/<ref>.zip`
fn github_archive_mirror(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "https" || parsed.host_str()? != "codeload.github.com" {
        return None;
    }
    let path = parsed.path().trim_start_matches('/');
    let mut pieces = path.split('/');
    let owner = pieces.next().filter(|value| !value.is_empty())?;
    let repo = pieces.next().filter(|value| !value.is_empty())?;
    if pieces.next()? != "zip" {
        return None;
    }
    let reference = pieces.collect::<Vec<_>>().join("/");
    if reference.is_empty()
        || owner
            .chars()
            .any(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')))
        || repo
            .chars()
            .any(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')))
    {
        return None;
    }
    let archive = if reference.ends_with(".zip") {
        reference
    } else {
        format!("{reference}.zip")
    };
    Some(format!(
        "https://github.com/{owner}/{repo}/archive/{archive}"
    ))
}

fn is_gitlab_archive_url(url: &str) -> bool {
    gitlab_archive_mirror(url).is_some()
}

/// GitLab 仓库归档的 UI 与 API 两种形态都按保守并发跑；其它地址沿用调用方上限。
fn segment_limit_for_url(url: &str, requested: usize) -> usize {
    let requested = requested.max(1);
    if is_gitlab_archive_endpoint(url) {
        requested.min(GITLAB_ARCHIVE_MAX_CONCURRENCY)
    } else {
        requested
    }
}

fn is_gitlab_archive_endpoint(url: &str) -> bool {
    if is_gitlab_archive_url(url) {
        return true;
    }
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let path = parsed.path();
    path.starts_with("/api/v4/projects/") && path.contains("/repository/archive")
}

type FetchFuture<'a> = Pin<Box<dyn Future<Output = Result<(), FetchError>> + Send + 'a>>;

#[allow(clippy::too_many_arguments)]
async fn attempt_download(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    dest: &Path,
    expected_sha1: Option<&str>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    max_segments: usize,
    active_limit: usize,
) -> Result<DownloadReport, AttemptFailure> {
    let part = dest.with_extension("part");
    let meta_file = meta_path(&part);
    let origin_file = origin_path(&part);
    if !origin_accepts(&origin_file, url, expected_sha1) {
        // 换了来源或期望哈希：上一来源的分段/整包残留一律作废，不能续拼。
        clear_download_artifacts(dest);
    }
    write_origin(&origin_file, url, expected_sha1).map_err(AttemptFailure::fatal)?;
    let mut meta = read_meta(&meta_file);
    adopt_legacy_part(&part, &mut meta);

    let fresh = meta.segments.is_empty();
    if fresh {
        meta.schema = META_SCHEMA;
        meta.segments = vec![Segment {
            start: 0,
            end: None,
        }];
        // 上一次尝试留下的段文件（meta 已丢）不能混进这一次。
        clear_segments(&part);
    }

    let mut present: Vec<u64> = meta
        .segments
        .iter()
        .enumerate()
        .map(|(index, segment)| segment_present(&segment_path(&part, index), segment.len()))
        .collect();
    let mut resumed_from: u64 = present.iter().sum();

    let sink = ProgressSink::new(meta.total.unwrap_or(0), progress);
    if resumed_from > 0 {
        sink.add(resumed_from);
        sink.force();
    }

    // 还有没下完的段吗？全部齐了就跳过网络，直接拼装校验（上一轮可能死在提交前）。
    let head: Option<usize> = meta
        .segments
        .iter()
        .enumerate()
        .find(|(index, segment)| {
            segment
                .len()
                .map(|len| present[*index] < len)
                .unwrap_or(true)
        })
        .map(|(index, _)| index);

    let abort = AtomicBool::new(false);

    if let Some(head_index) = head {
        // 首份请求只索取头段的剩余区间：既拿数据，又顺手验证源站的断点口径。
        let from = meta.segments[head_index].start + present[head_index];
        let mut request = apply_headers(client.get(url), headers).map_err(AttemptFailure::fatal)?;
        let wants_range = from > 0 || meta.segments[head_index].end.is_some();
        if wants_range {
            let range = match meta.segments[head_index].end {
                Some(end) => format!("bytes={from}-{end}"),
                None => format!("bytes={from}-"),
            };
            request = request.header(reqwest::header::RANGE, range);
        }
        // 只要有 Range 就带上 If-Range：多段续传时头段从段首（from == start）开始时，
        // 源站换包但总长相同的话，不带校验器会把新旧字节续拼成坏包。
        if wants_range {
            if let Some(validator) = meta.etag.as_deref().or(meta.last_modified.as_deref()) {
                request = request.header(reqwest::header::IF_RANGE, validator);
            }
        }

        let mut response = request.send().await.map_err(|err| {
            AttemptFailure::transient(
                LauncherErrorDto::new(ErrorCode::SourceNetwork, "下载失败").detail(err.to_string()),
            )
        })?;
        let status = response.status();
        // reqwest 的 content_length() 在读过首块后会变成剩余长度，必须在窥探前记下完整长度。
        let declared_length = response.content_length();
        // 只有响应从文件开头开始时才窥探内容：断点续传的中间片段可能恰好以 `{` 等字节开头。
        let at_file_start = status == reqwest::StatusCode::OK
            || (status == reqwest::StatusCode::PARTIAL_CONTENT && from == 0);
        let prefetched = if at_file_start {
            match inspect_download_start(&mut response, url).await {
                Ok(bytes) => bytes,
                Err(failure) => {
                    if !failure.retry {
                        clear_download_artifacts(dest);
                    }
                    return Err(failure);
                }
            }
        } else {
            Vec::new()
        };
        let ranged = status == reqwest::StatusCode::PARTIAL_CONTENT;
        let advertised = accepts_ranges(&response);

        // 这份响应正在服务第几段。206 续传时必须还是刚才点的那一段，
        // 否则会把 A 段的数据写进 B 段——那是最难查的一类坏包。
        let mut served = head_index;

        if ranged {
            let parsed_range = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range);
            let Some((start, total)) = parsed_range else {
                // 206 却给不出合法 Content-Range：别把它当 fatal 甩给玩家，退回单流整包。
                switch_to_single_stream(&part, &meta_file, &mut meta)
                    .map_err(AttemptFailure::fatal)?;
                return Err(AttemptFailure::transient(
                    internal("分段响应无效，已改为单流").with_retryable(true),
                ));
            };
            if start != from {
                // 偏移不符说明源换了/中间层改写了 Range：旧段一个都不能留。
                reset_resume(&part, &meta_file, &mut meta);
                return Err(AttemptFailure::transient(
                    internal("断点位置与源不一致，已重新开始").with_retryable(true),
                ));
            }
            if let (Some(expected), Some(actual)) = (meta.total, total) {
                if expected != actual {
                    reset_resume(&part, &meta_file, &mut meta);
                    return Err(AttemptFailure::transient(
                        internal("安装包在下载过程中变化了").with_retryable(true),
                    ));
                }
            }
            if let Some(total) = total.or(meta.total) {
                meta.total = Some(total);
            }
            meta.etag = response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
                .or(meta.etag);
            meta.last_modified = response
                .headers()
                .get(reqwest::header::LAST_MODIFIED)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
                .or(meta.last_modified);
        } else if status == reqwest::StatusCode::OK {
            // 源忽略了 Range（或本来就是从头要的）：从头写。已下的字节作废，
            // 但这次尝试不必重来——响应体就在手上。
            if wants_range {
                meta.single_stream = true;
            }
            clear_segments(&part);
            let total = declared_length;
            meta.total = total;
            meta.segments = vec![Segment {
                start: 0,
                end: total.and_then(|total| (total > 0).then_some(total.saturating_sub(1))),
            }];
            meta.etag = response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            meta.last_modified = response
                .headers()
                .get(reqwest::header::LAST_MODIFIED)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            present = vec![0];
            served = 0;
            resumed_from = 0;
            sink.reset(total.unwrap_or(0));
        } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE
            && meta.segments[head_index].start + present[head_index] > 0
        {
            reset_resume(&part, &meta_file, &mut meta);
            return Err(AttemptFailure::transient(
                internal("断点已失效，已重新开始").with_retryable(true),
            ));
        } else {
            return Err(classify_status(url, status, response.headers()));
        }

        // 总长到手后才能定段尾。能拆则拆：源明确支持 Range，且这个包值得拆。
        if let Some(total) = meta.total {
            sink.set_total(total);
            let splittable = !meta.single_stream
                && served == 0
                && meta.segments.len() == 1
                && (ranged || advertised)
                && total >= SEGMENT_TARGET_BYTES.saturating_mul(2);
            if splittable {
                let planned = plan_segments_with(total, max_segments);
                // 已下的字节得装得进新的第 0 段；装不下就别拆，硬拆等于把进度扔掉。
                let fits = planned.len() > 1
                    && planned[0]
                        .len()
                        .map(|len| present[0] < len)
                        .unwrap_or(false);
                if fits {
                    meta.segments = planned;
                    served = 0;
                }
            }
            if total > 0 {
                for segment in meta.segments.iter_mut() {
                    if segment.end.is_none() {
                        segment.end = Some(total.saturating_sub(1));
                    }
                }
            }
        }

        meta.schema = META_SCHEMA;
        write_meta(&meta_file, &meta).map_err(AttemptFailure::fatal)?;
        // 段文件先落地（空文件即可），后面一律 append 写。
        for index in 0..meta.segments.len() {
            let path = segment_path(&part, index);
            if !path.exists() {
                std::fs::File::create(&path).map_err(|err| {
                    AttemptFailure::fatal(crate::core::error::io_failure(
                        "创建分段文件",
                        &path,
                        &err,
                    ))
                })?;
            }
        }
        present = meta
            .segments
            .iter()
            .enumerate()
            .map(|(index, segment)| segment_present(&segment_path(&part, index), segment.len()))
            .collect();

        let head_limit = meta.segments[served]
            .len()
            .map(|len| len.saturating_sub(present[served]));

        // 快照：下面要在并发里读段表，而失败分支会改 `meta.segments`。
        let head_path = segment_path(&part, served);
        let validator = meta.etag.clone().or_else(|| meta.last_modified.clone());
        let total = meta.total;
        let segments = meta.segments.clone();

        let concurrency = active_limit.clamp(1, segments.len().max(1));
        let mut running: FuturesUnordered<FetchFuture<'_>> = FuturesUnordered::new();
        running.push(Box::pin(async {
            drain_body(
                response, &head_path, head_limit, prefetched, &sink, cancel, &abort,
            )
            .await
            .map_err(FetchError::Failure)
        }) as FetchFuture<'_>);

        // 未开始的段先排队：同时最多跑 `concurrency` 条连接。限流后的重试会把
        // `concurrency` 调小甚至切单流，避免旧版「每轮重试都一次性再发 6 条」的死循环。
        let mut pending: std::collections::VecDeque<(usize, &Segment, u64)> =
            std::collections::VecDeque::new();
        for (index, segment) in segments.iter().enumerate() {
            if index == served {
                continue;
            }
            if segment
                .len()
                .map(|len| present[index] >= len)
                .unwrap_or(false)
            {
                continue;
            }
            pending.push_back((index, segment, segment.start + present[index]));
        }

        loop {
            while running.len() < concurrency {
                let Some((index, segment, from)) = pending.pop_front() else {
                    break;
                };
                running.push(Box::pin(fetch_segment(
                    client,
                    url,
                    headers,
                    &part,
                    index,
                    segment,
                    from,
                    validator.as_deref(),
                    total,
                    &sink,
                    cancel,
                    &abort,
                )));
            }
            let Some(result) = running.next().await else {
                break;
            };
            match result {
                Ok(()) => {}
                Err(FetchError::RangeIgnored) => {
                    // 头段 206、尾段 200：源站口径不一致（多见于中间套了反代）。
                    // 认栽，改单流重来，并把这件事记进 meta，下一次不再试分段。
                    abort.store(true, Ordering::SeqCst);
                    while running.next().await.is_some() {}
                    switch_to_single_stream(&part, &meta_file, &mut meta)
                        .map_err(AttemptFailure::fatal)?;
                    return Err(AttemptFailure::transient(
                        internal("源不支持分段，已改为单流").with_retryable(true),
                    ));
                }
                Err(FetchError::SourceChanged) => {
                    abort.store(true, Ordering::SeqCst);
                    while running.next().await.is_some() {}
                    reset_resume(&part, &meta_file, &mut meta);
                    return Err(AttemptFailure::transient(
                        internal("安装包在下载过程中变化了").with_retryable(true),
                    ));
                }
                Err(FetchError::Failure(failure)) => {
                    abort.store(true, Ordering::SeqCst);
                    while running.next().await.is_some() {}
                    return Err(failure);
                }
            }
        }
    }

    if let Err(detail) = verify_segments_complete(&part, &meta.segments) {
        // 段长不齐只可能来自上一版残留/外部改动/磁盘截断：清断点从零重来比硬拼坏包强。
        reset_resume(&part, &meta_file, &mut meta);
        return Err(AttemptFailure::transient(
            internal("分段数据不完整，已重新开始")
                .detail(detail)
                .with_retryable(true),
        ));
    }
    assemble(&part, &meta.segments).map_err(AttemptFailure::fatal)?;

    if let Some(expected) = expected_sha1 {
        let actual = sha1_file(&part).map_err(AttemptFailure::fatal)?;
        if !actual.eq_ignore_ascii_case(expected) {
            let bad = quarantine(&part);
            return Err(AttemptFailure::fatal(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包校验失败")
                    .with_retryable(true)
                    .detail(format!(
                        "SHA-1 不符，已隔离到 {}（期望 {expected}，实际 {actual}）",
                        bad.display()
                    )),
            ));
        }
    }

    let bytes = std::fs::metadata(&part)
        .map(|meta| meta.len())
        .unwrap_or(resumed_from);
    std::fs::rename(&part, dest).map_err(|err| {
        AttemptFailure::fatal(crate::core::error::io_failure("提交下载文件", dest, &err))
    })?;
    let _ = std::fs::remove_file(&meta_file);
    let _ = std::fs::remove_file(&origin_file);
    clear_segments(&part);
    sink.force();
    Ok(DownloadReport {
        bytes,
        resumed_from,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "baka-download-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn body() -> Vec<u8> {
        (0..96 * 1024).map(|i| (i % 251) as u8).collect()
    }

    fn big_body() -> Vec<u8> {
        (0..16 * 1024 * 1024).map(|i| (i % 251) as u8).collect()
    }

    fn sha1(body: &[u8]) -> String {
        let mut hasher = Sha1::new();
        hasher.update(body);
        format!("{:x}", hasher.finalize())
    }

    fn read_request(socket: &mut TcpStream) -> String {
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
        String::from_utf8_lossy(&raw).to_string()
    }

    fn serve(listener: TcpListener, body: Vec<u8>, seen: mpsc::Sender<String>) {
        let (mut socket, _) = listener.accept().unwrap();
        let request = read_request(&mut socket);
        seen.send(request.clone()).unwrap();
        let range = request.lines().find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("range: bytes=")
                .and_then(|value| value.trim().split('-').next()?.parse::<usize>().ok())
        });
        let total = body.len();
        let (status, start) = match range {
            Some(start) if start < total => ("206 Partial Content", start),
            _ => ("200 OK", 0),
        };
        let payload = &body[start..];
        let mut header = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: \"v1\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n",
            payload.len()
        );
        if start > 0 {
            header.push_str(&format!(
                "Content-Range: bytes {start}-{}/{}\r\n",
                total - 1,
                total
            ));
        }
        header.push_str("\r\n");
        socket.write_all(header.as_bytes()).unwrap();
        socket.write_all(payload).unwrap();
    }

    fn client() -> reqwest::Client {
        #[allow(deprecated)] // rustls 0.23 的 provider 安装入口尚未有稳定替代。
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn downloads_and_verifies_sha1() {
        let dir = temp_dir("full");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let digest = sha1(&body);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, seen_rx) = mpsc::channel();
        let served = body.clone();
        let server = std::thread::spawn(move || serve(listener, served, seen_tx));

        let report = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        server.join().unwrap();
        assert_eq!(report.bytes, body.len() as u64);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(!seen_rx
            .recv()
            .unwrap()
            .to_ascii_lowercase()
            .contains("range:"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：来源要求的请求头（Referer/Cookie）没带在每个请求上，网盘直链会被 403 拒绝。
    #[tokio::test]
    async fn sends_source_headers_on_download_requests() {
        let dir = temp_dir("headers");
        let dest = dir.join("from-netdisk.zip");
        let body = b"netdisk-payload".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, seen_rx) = mpsc::channel();
        let payload = body.clone();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let request = read_request(&mut socket);
            let has_header = request
                .to_ascii_lowercase()
                .contains("referer: https://wwaxl.lanzouc.com/");
            seen_tx.send(request).unwrap();
            if !has_header {
                let _ = socket.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                return;
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            socket.write_all(head.as_bytes()).unwrap();
            socket.write_all(&payload).unwrap();
        });

        let headers = vec![(
            "Referer".to_string(),
            "https://wwaxl.lanzouc.com/".to_string(),
        )];
        let report = download_with_headers(
            &client(),
            &format!("http://{addr}/file.zip"),
            &headers,
            &dest,
            None,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();
        server.join().unwrap();
        let request = seen_rx.recv().unwrap();
        assert!(request.to_ascii_lowercase().contains("referer:"));
        assert_eq!(report.bytes, body.len() as u64);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：网盘以 HTTP 200 返回 JSON 风控错误时被原样写成 .zip，玩家只看到「压缩包无效或已损坏」。
    #[tokio::test]
    async fn json_error_payload_is_not_saved_as_archive() {
        let dir = temp_dir("json-error");
        let dest = dir.join("part-0.zip");
        let payload =
            br#"{"errno":9013,"errmsg":"hit black uid file","request_id":114577961846090962}"#
                .to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let served = payload.clone();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let _request = read_request(&mut socket);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=UTF-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                served.len()
            );
            socket.write_all(header.as_bytes()).unwrap();
            socket.write_all(&served).unwrap();
        });

        let err = download_with_headers(
            &client(),
            &format!("http://{addr}/file.zip"),
            &[],
            &dest,
            None,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap_err();

        server.join().unwrap();
        assert_eq!(err.code, "LAUNCHER_NETDISK_DOWNLOAD_BLOCKED");
        assert!(err.detail.unwrap_or_default().contains("9013"));
        assert!(!dest.exists(), "错误 JSON 不能落成目标压缩包");
        assert!(!dest.with_extension("part").exists());
        assert!(!dest.with_extension("part.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn resumes_from_part_with_if_range() {
        let dir = temp_dir("resume");
        let dest = dir.join("eraTW.zip");
        let part = dest.with_extension("part");
        let body = body();
        let digest = sha1(&body);
        std::fs::write(&part, &body[..1000]).unwrap();
        let meta = ResumeMeta {
            etag: Some("\"v1\"".to_string()),
            last_modified: None,
            total: Some(body.len() as u64),
            ..Default::default()
        };
        std::fs::write(meta_path(&part), serde_json::to_vec(&meta).unwrap()).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, seen_rx) = mpsc::channel();
        let served = body.clone();
        let server = std::thread::spawn(move || serve(listener, served, seen_tx));

        let report = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        server.join().unwrap();
        let request = seen_rx.recv().unwrap().to_ascii_lowercase();
        assert!(request.contains("range: bytes=1000-"), "{request}");
        assert!(request.contains("if-range: \"v1\""), "{request}");
        assert_eq!(report.resumed_from, 1000);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sha1_mismatch_quarantines_part() {
        let dir = temp_dir("bad");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, _seen_rx) = mpsc::channel();
        let served = body.clone();
        let server = std::thread::spawn(move || serve(listener, served, seen_tx));

        let err = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            Some(&"0".repeat(40)),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap_err();

        server.join().unwrap();
        assert_eq!(err.code, "LAUNCHER_ARCHIVE_INVALID");
        assert!(!dest.exists());
        assert!(dest.with_extension("bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：206 缺 Content-Range 时直接失败，玩家断点续传一次就卡死；
    /// 必须清断点改用单流整包重下，最终文件完整。
    #[tokio::test]
    async fn partial_without_content_range_falls_back_to_single_stream() {
        let dir = temp_dir("bad-206-no-range");
        let dest = dir.join("eraTW.zip");
        let part = dest.with_extension("part");
        let body = body();
        let digest = sha1(&body);
        std::fs::write(&part, &body[..1000]).unwrap();
        let meta = ResumeMeta {
            etag: Some("\"v1\"".to_string()),
            total: Some(body.len() as u64),
            ..Default::default()
        };
        std::fs::write(meta_path(&part), serde_json::to_vec(&meta).unwrap()).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let served = body.clone();
        let server = std::thread::spawn(move || {
            let (mut first_socket, _) = listener.accept().unwrap();
            let first = read_request(&mut first_socket);
            let _ = first_socket.write_all(
                b"HTTP/1.1 206 Partial Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let (mut second_socket, _) = listener.accept().unwrap();
            let second = read_request(&mut second_socket);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
                served.len()
            );
            second_socket.write_all(header.as_bytes()).unwrap();
            second_socket.write_all(&served).unwrap();
            (first, second)
        });

        let report = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        let (first, second) = server.join().unwrap();
        assert!(first.to_ascii_lowercase().contains("range:"));
        assert!(!second.to_ascii_lowercase().contains("range:"));
        assert_eq!(report.bytes, body.len() as u64);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：206 的 Content-Range 偏移对不上时只删当前段、保留其余旧段，
    /// 会把两个版本的字节拼成坏包；必须清空全部断点重来。
    #[tokio::test]
    async fn mismatched_content_range_start_discards_all_resume_data() {
        let dir = temp_dir("bad-206-start");
        let dest = dir.join("eraTW.zip");
        let part = dest.with_extension("part");
        let body = body();
        let digest = sha1(&body);
        std::fs::write(&part, &body[..1000]).unwrap();
        let meta = ResumeMeta {
            etag: Some("\"v1\"".to_string()),
            total: Some(body.len() as u64),
            ..Default::default()
        };
        std::fs::write(meta_path(&part), serde_json::to_vec(&meta).unwrap()).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let served = body.clone();
        let server = std::thread::spawn(move || {
            let (mut first_socket, _) = listener.accept().unwrap();
            let first = read_request(&mut first_socket);
            // 请求的是 1000-，却谎称从 0 开始：绝不能把它当续传数据。
            let _ = first_socket.write_all(
                b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-99/98304\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let (mut second_socket, _) = listener.accept().unwrap();
            let second = read_request(&mut second_socket);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
                served.len()
            );
            second_socket.write_all(header.as_bytes()).unwrap();
            second_socket.write_all(&served).unwrap();
            (first, second)
        });

        let report = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        let (first, second) = server.join().unwrap();
        assert!(first.to_ascii_lowercase().contains("range:"));
        assert!(!second.to_ascii_lowercase().contains("range:"));
        assert_eq!(report.resumed_from, 0);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：网盘把限流藏在 HTTP 200 JSON 里时被当成不可重试，玩家重试按钮都救不了；
    /// 必须把限流 JSON 标成可重试错误，交给下载器的限流退避处理。
    #[test]
    fn netdisk_rate_limit_payload_is_retryable() {
        let value = serde_json::json!({"errno": -1, "errmsg": "too many requests"});
        let raw = value.to_string();
        let err = classify_json_payload("https://pan.example.com/file", &value, &raw);
        assert_eq!(err.code, "LAUNCHER_NETDISK_RATE_LIMITED");
        assert!(err.retryable);
    }

    /// 风险：非法下载地址被当成网络抖动重试 6 轮，浪费十几秒才报错。
    #[tokio::test]
    async fn invalid_url_fails_fast_without_network() {
        let dir = temp_dir("invalid-url");
        let err = download(
            &client(),
            "ftp://example.com/eraTW.zip",
            &dir.join("eraTW.zip"),
            None,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "LAUNCHER_SOURCE_LINK_INVALID");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_content_range() {
        assert_eq!(parse_content_range("bytes 10-19/20"), Some((10, Some(20))));
        assert_eq!(parse_content_range("bytes 10-19/*"), Some((10, None)));
        assert_eq!(parse_content_range("items 10-19/20"), None);
        // 反向区间、越界区间、零总长都是坏响应，不能当合法 206 使用。
        assert_eq!(parse_content_range("bytes 19-10/20"), None);
        assert_eq!(parse_content_range("bytes 10-20/20"), None);
        assert_eq!(parse_content_range("bytes 0-0/0"), None);
    }

    #[test]
    fn plans_segments_by_size() {
        assert_eq!(plan_segments(1 << 20).len(), 1);
        assert_eq!(plan_segments(4 << 20).len(), 2);
        assert_eq!(plan_segments(12 << 20).len(), MAX_SEGMENTS);
        assert_eq!(plan_segments(91_781_309).len(), MAX_SEGMENTS);
        let large = plan_segments(802 << 20);
        assert_eq!(large.len(), MAX_SEGMENTS);
        assert_eq!(large[0].start, 0);
        assert_eq!(large[large.len() - 1].end, Some((802 << 20) - 1));
        for pair in large.windows(2) {
            assert_eq!(pair[0].end.unwrap() + 1, pair[1].start);
        }
    }

    /// 脚本化源：按顺序为每次连接给出预设响应，用来观察客户端到底重试了几次、带没带 Range。
    enum Reply {
        Status(u16),
        /// 429 + `Retry-After` 秒数：验证客户端按服务端窗口退避，而不是原样猛撞。
        RateLimited(u64),
        Full,
        /// 声明完整长度却只发一半就关连接——真实的"传到一半断了"。
        Truncated,
    }

    fn serve_script(
        listener: TcpListener,
        body: Vec<u8>,
        replies: Vec<Reply>,
        seen: mpsc::Sender<String>,
    ) {
        for reply in replies {
            let (mut socket, _) = listener.accept().unwrap();
            let request = read_request(&mut socket);
            seen.send(request.clone()).unwrap();
            let range = request.lines().find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("range: bytes=")
                    .and_then(|value| value.trim().split('-').next()?.parse::<usize>().ok())
            });
            match reply {
                Reply::Status(code) => {
                    let _ = socket.write_all(
                        format!(
                            "HTTP/1.1 {code} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                        .as_bytes(),
                    );
                }
                Reply::RateLimited(after) => {
                    let _ = socket.write_all(
                        format!(
                            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: {after}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                        .as_bytes(),
                    );
                }
                Reply::Full => {
                    let total = body.len();
                    let (status, start) = match range {
                        Some(start) if start < total => ("206 Partial Content", start),
                        _ => ("200 OK", 0),
                    };
                    let payload = &body[start..];
                    let mut header = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: \"v1\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n",
                        payload.len()
                    );
                    if start > 0 {
                        header.push_str(&format!(
                            "Content-Range: bytes {start}-{}/{}\r\n",
                            total - 1,
                            total
                        ));
                    }
                    header.push_str("\r\n");
                    let _ = socket.write_all(header.as_bytes());
                    let _ = socket.write_all(payload);
                }
                Reply::Truncated => {
                    let total = body.len();
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nETag: \"v1\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(header.as_bytes());
                    let _ = socket.write_all(&body[..total / 2]);
                    let _ = socket.flush();
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        }
    }

    fn scripted(
        listener: TcpListener,
        body: Vec<u8>,
        replies: Vec<Reply>,
    ) -> mpsc::Receiver<String> {
        let (seen_tx, seen_rx) = mpsc::channel();
        std::thread::spawn(move || serve_script(listener, body, replies, seen_tx));
        seen_rx
    }

    /// 持续回 429 的源：直到测试把 `stop` 置真才退出，用来验证「预算用完即报限流错误」
    /// 而不必预先猜客户端到底会重试几次（预算是按等待时长算的）。
    fn rate_limited_forever(
        listener: TcpListener,
    ) -> (
        Arc<AtomicBool>,
        Arc<std::sync::atomic::AtomicUsize>,
        mpsc::Receiver<String>,
    ) {
        let stop = Arc::new(AtomicBool::new(false));
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (seen_tx, seen_rx) = mpsc::channel();
        listener.set_nonblocking(true).unwrap();
        let stop_flag = stop.clone();
        let counter = count.clone();
        std::thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let _ = socket.set_nonblocking(false);
                        let request = read_request(&mut socket);
                        let _ = seen_tx.send(request);
                        counter.fetch_add(1, Ordering::SeqCst);
                        let _ = socket.write_all(
                            b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (stop, count, seen_rx)
    }

    /// 风险：源回 503 就整单失败——玩家看到"下载失败"却不知道再点一次就好。
    #[tokio::test]
    async fn retries_transient_status_then_succeeds() {
        let dir = temp_dir("retry-503");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let digest = sha1(&body);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_rx = scripted(
            listener,
            body.clone(),
            vec![Reply::Status(503), Reply::Full],
        );

        let report = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(report.resumed_from, 0);
        assert_eq!(seen_rx.try_iter().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：429 被当成立即重试的普通抖动（忽略 Retry-After、原并发再撞），
    /// 一次限流会放大成整轮失败；必须识别 429 并等够服务端窗口后继续。
    #[tokio::test]
    async fn retries_rate_limit_with_retry_after_then_succeeds() {
        let dir = temp_dir("retry-429");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let digest = sha1(&body);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_rx = scripted(
            listener,
            body.clone(),
            vec![Reply::RateLimited(0), Reply::Full],
        );

        let started = Instant::now();
        let report = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(report.bytes, body.len() as u64);

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(started.elapsed() >= std::time::Duration::from_millis(250));
        assert_eq!(seen_rx.try_iter().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：连续 429 时在限流等待预算内应一直退避重试，预算用完必须返回稳定的限流错误
    /// （可重试），而不是内部错误或无限挂住。
    #[tokio::test]
    async fn reports_rate_limit_error_after_retry_budget_exhausted() {
        let dir = temp_dir("retry-429-exhausted");
        let dest = dir.join("eraTW.zip");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, count, _seen) = rate_limited_forever(listener);

        let err = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            None,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap_err();
        stop.store(true, Ordering::SeqCst);

        assert_eq!(err.code, "LAUNCHER_SOURCE_RATE_LIMITED");
        assert!(err.retryable);
        assert!(
            count.load(Ordering::SeqCst) >= 2,
            "预算内必须继续等待重试，而不是第一次 429 就放弃：{}",
            count.load(Ordering::SeqCst)
        );
        assert!(!dest.exists(), "限流失败不能留下名为目标的半个文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：有跨 host 兜底镜像时主地址 429 若仍按 30 分钟预算干等，静态兜底形同虚设；
    /// 零预算必须首次 429 就立刻返回可重试的限流错误，把决定权交回安装器。
    #[tokio::test]
    async fn zero_rate_limit_budget_fails_over_immediately() {
        let dir = temp_dir("retry-429-zero");
        let dest = dir.join("eraTW.zip");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, count, _seen) = rate_limited_forever(listener);
        let started = std::time::Instant::now();

        let err = download_with_rate_limit_budget(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            None,
            &AtomicBool::new(false),
            &|_, _| {},
            std::time::Duration::ZERO,
        )
        .await
        .unwrap_err();
        stop.store(true, Ordering::SeqCst);

        assert_eq!(err.code, "LAUNCHER_SOURCE_RATE_LIMITED");
        assert_eq!(count.load(Ordering::SeqCst), 1, "零预算不能二次请求");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "零预算应立即返回：{:?}",
            started.elapsed()
        );
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：429 后清盘重下——用户已经下到 200+ MB，一次限流就被抹掉从零开始；
    /// 必须保留已落盘的字节，下次带 Range + If-Range 从断点续传，最终字节完整。
    #[tokio::test]
    async fn rate_limit_preserves_partial_bytes_and_resumes_with_range() {
        let dir = temp_dir("retry-429-resume");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let digest = sha1(&body);
        let half = (body.len() / 2) as u64;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_rx = scripted(
            listener,
            body.clone(),
            vec![Reply::Truncated, Reply::RateLimited(0), Reply::Full],
        );

        let report = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(
            report.resumed_from, half,
            "限流后必须从已下字节续传，不能从 0 重下"
        );
        let requests: Vec<String> = seen_rx.try_iter().collect();
        assert_eq!(requests.len(), 3, "{requests:?}");
        for request in &requests[1..] {
            let lowered = request.to_ascii_lowercase();
            assert!(
                lowered.contains(&format!("range: bytes={half}-")),
                "限流后的重试必须带着断点 Range：{request}"
            );
            assert!(
                lowered.contains("if-range: \"v1\""),
                "续传必须带 If-Range 防止新旧字节混拼：{request}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：同一 host 的 429 限流器共享；主地址被限流后去试同 host 的 API 镜像，
    /// 只会再撞同一个限流器、还因 URL 变化清掉断点。同 host 镜像必须直接跳过。
    #[tokio::test]
    async fn rate_limited_primary_skips_same_host_mirror() {
        let dir = temp_dir("retry-429-mirror-skip");
        let dest = dir.join("eraTW.zip");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, _count, seen) = rate_limited_forever(listener);
        let sha = "a".repeat(40);
        let url = format!("http://{addr}/era-games-zh/touhou/eratw-sub-modding/-/archive/{sha}/eratw-sub-modding-{sha}.zip");

        let err = download(
            &client(),
            &url,
            &dest,
            None,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap_err();
        stop.store(true, Ordering::SeqCst);

        assert_eq!(err.code, "LAUNCHER_SOURCE_RATE_LIMITED");
        let requests: Vec<String> = seen.try_iter().collect();
        assert!(!requests.is_empty());
        assert!(
            requests
                .iter()
                .all(|request| request.contains("/-/archive/")
                    && !request.contains("/repository/archive")),
            "被限流后不能换同 host 的 API 镜像再撞一次：{requests:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：GitLab 归档端点按并发归档下载限流，拆成多段=同时开多条归档打包，
    /// 第二段必 429；即使源声明支持 Range，GitLab 归档也必须单连接从头跑到尾。
    #[tokio::test]
    async fn gitlab_archive_uses_single_connection() {
        let dir = temp_dir("gitlab-single-conn");
        let dest = dir.join("eratw-resources.zip");
        let body = big_body();
        let digest = sha1(&body);
        let server = RangeServer::start(body.clone(), true, true);
        let sha = "a5e29b504c8422a2b0e3724dfd6bb70db1c07089";
        let url = format!(
            "http://{}/dominare/eratw-resources/-/archive/{sha}/eratw-resources-{sha}.zip",
            server.addr
        );

        let report = download(
            &client(),
            &url,
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(report.bytes, body.len() as u64);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let requests = server.requests();
        assert_eq!(
            requests.len(),
            1,
            "GitLab 归档只能开一条连接，不能拆段自撞并发限流：{requests:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：限流后第 2 轮仍在旧分段表上按原并发重来；连续 429 应切到单流整包，
    /// 最终成功且只发一个完整 GET（不再带 Range 分段风暴）。
    #[tokio::test]
    async fn repeated_rate_limit_collapses_to_single_stream() {
        let dir = temp_dir("retry-429-single");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let digest = sha1(&body);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_rx = scripted(
            listener,
            body.clone(),
            vec![Reply::RateLimited(0), Reply::RateLimited(0), Reply::Full],
        );

        let report = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(report.resumed_from, 0, "单流重来必须从零开始记账");
        let requests: Vec<String> = seen_rx.try_iter().collect();
        assert_eq!(requests.len(), 3);
        assert!(
            requests
                .iter()
                .all(|request| !request.to_ascii_lowercase().contains("range:")),
            "小包不应带 Range；更重要的是单流阶段不能继续分段请求"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：GitLab 归档地址推导镜像时拼错项目转义/ref，兜底直接 404，等于没有镜像。
    #[test]
    fn derives_equivalent_archive_mirrors() {
        let gitlab = "https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/archive/8ad9bd597a193a5f738e9e72a9614b8d3591db92/eratw-sub-modding-8ad9bd597a193a5f738e9e72a9614b8d3591db92.zip";
        let candidates = download_candidates(gitlab);
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            candidates[1],
            "https://gitgud.io/api/v4/projects/era-games-zh%2Ftouhou%2Feratw-sub-modding/repository/archive.zip?sha=8ad9bd597a193a5f738e9e72a9614b8d3591db92"
        );

        let codeload = "https://codeload.github.com/Paradox-Phenomenon/eratw-sub-modding-BGI_Resource/zip/refs/heads/main";
        let candidates = download_candidates(codeload);
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            candidates[1],
            "https://github.com/Paradox-Phenomenon/eratw-sub-modding-BGI_Resource/archive/refs/heads/main.zip"
        );

        let generic = "https://cdn.example.com/game.zip";
        assert_eq!(download_candidates(generic), vec![generic.to_string()]);

        // GitLab 归档（UI 与 API 两种形态）都必须压到 1 连接：服务端按进行中的归档打包
        // 并发限流（热门仓库全站仅一条槽位），拆段会自己把自己撞成 429。
        assert_eq!(segment_limit_for_url(gitlab, MAX_SEGMENTS), 1);
        let mirror = gitlab_archive_mirror(gitlab).unwrap();
        assert_eq!(segment_limit_for_url(&mirror, MAX_SEGMENTS), 1);
        assert_eq!(segment_limit_for_url(codeload, MAX_SEGMENTS), MAX_SEGMENTS);
        assert_eq!(segment_limit_for_url(generic, MAX_SEGMENTS), MAX_SEGMENTS);
        // 非法形状不猜镜像：拼不出等价地址就只保留原地址。
        assert_eq!(
            download_candidates("https://gitgud.io/a/-/archive/main/x.tar.gz").len(),
            1
        );
        assert_eq!(
            download_candidates("https://gitgud.io/a%20b/-/archive/main/x.zip").len(),
            1
        );
    }

    /// 风险：自更新安装包只走 github.com 直连——境内直连不可达时清单能查到、下载却永远失败。
    #[test]
    fn derives_mirrors_for_github_release_assets() {
        let asset = "https://github.com/Poboking/baka-launcher/releases/download/v0.1.15/Baka.Launcher_0.1.15_x64-setup.exe";
        assert_eq!(
            download_candidates(asset),
            vec![
                asset.to_string(),
                format!("https://ghfast.top/{asset}"),
                format!("https://gh-proxy.com/{asset}"),
            ]
        );
        let latest =
            "https://github.com/Poboking/baka-launcher/releases/latest/download/latest.json";
        assert_eq!(download_candidates(latest).len(), 3);
        // 只认 Release 资产路径：仓库页、raw、非 https 都不拼镜像。
        assert_eq!(
            download_candidates("https://github.com/Poboking/baka-launcher").len(),
            1
        );
        assert_eq!(
            download_candidates("https://raw.githubusercontent.com/a/b/main/x.zip").len(),
            1
        );
        assert_eq!(
            download_candidates("http://github.com/a/b/releases/download/v1/x.exe").len(),
            1
        );
    }

    /// 风险：清单把安装包地址写成镜像前缀后，新客户端剥不出 github 原地址，镜像一挂就无路可退；
    /// 或剥完没去重，把同一镜像列两遍白等一轮超时。
    #[test]
    fn mirror_prefixed_release_url_falls_back_to_github_origin() {
        let origin = "https://github.com/Poboking/baka-launcher/releases/download/v0.1.17/Baka.Launcher_0.1.17_x64-setup.exe";
        let proxied = format!("https://gh-proxy.com/{origin}");
        assert_eq!(
            download_candidates(&proxied),
            vec![
                proxied.clone(),
                origin.to_string(),
                format!("https://ghfast.top/{origin}"),
            ]
        );
        // ghfast 前缀同样可剥，自身不重复列。
        assert_eq!(
            download_candidates(&format!("https://ghfast.top/{origin}")),
            vec![
                format!("https://ghfast.top/{origin}"),
                origin.to_string(),
                format!("https://gh-proxy.com/{origin}"),
            ]
        );
        // 前缀后面不是 Release 资产形状：不剥、不添候选。
        assert_eq!(
            download_candidates("https://gh-proxy.com/https://github.com/Poboking/baka-launcher"),
            vec!["https://gh-proxy.com/https://github.com/Poboking/baka-launcher".to_string()]
        );
    }

    /// 风险：直连失败后镜像已下了半包，玩家点「继续下载」又先撞直连，换 URL 还会清掉镜像的断点。
    #[test]
    fn resume_prefers_remembered_origin_candidate() {
        let direct = "https://github.com/a/b/releases/download/v1/x.exe".to_string();
        let mirror = format!("https://gh-proxy.com/{direct}");
        let candidates = vec![direct.clone(), mirror.clone()];
        assert_eq!(
            order_candidates_by_origin(candidates.clone(), Some(mirror.as_str())),
            vec![mirror, direct]
        );
        // 没有断点、或断点来源已不在候选表（清单换源）：保持原顺序。
        assert_eq!(
            order_candidates_by_origin(candidates.clone(), None),
            candidates
        );
        assert_eq!(
            order_candidates_by_origin(candidates.clone(), Some("https://other/x.exe")),
            candidates
        );
    }

    /// 风险：`Retry-After` 的秒数与 HTTP-date 解析错位会让退避变成 0 或无限等。
    #[test]
    fn parses_retry_after_seconds_and_http_date() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, "7".parse().unwrap());
        assert_eq!(
            parse_retry_after(&headers),
            Some(std::time::Duration::from_secs(7))
        );

        headers.insert(reqwest::header::RETRY_AFTER, "3600".parse().unwrap());
        assert_eq!(
            parse_retry_after(&headers),
            Some(std::time::Duration::from_secs(MAX_RETRY_AFTER_SECS))
        );

        headers.insert(
            reqwest::header::RETRY_AFTER,
            "Sun, 20 Dec 2026 09:01:38 GMT".parse().unwrap(),
        );
        assert!(parse_retry_after(&headers).is_some());
        assert_eq!(
            http_date_unix("Sun, 20 Dec 2026 09:01:38 GMT"),
            Some(1_797_757_298)
        );
        assert_eq!(http_date_unix("not a date"), None);
    }

    /// 风险：把"包不存在"当成抖动重试四次——既拖时间又掩盖真实的源配置错误。
    #[tokio::test]
    async fn does_not_retry_client_error() {
        let dir = temp_dir("retry-404");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_rx = scripted(listener, body, vec![Reply::Status(404)]);

        let err = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            None,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap_err();

        // 404/410 现在单列一档 `SOURCE_GONE`（"上游删了包"），不再混进 `INTERNAL`：
        // 界面要拿它点亮「已失效」标签，玩家才知道重试没有意义。这条测的仍是"别重试"。
        assert_eq!(err.code, "LAUNCHER_SOURCE_GONE");
        assert!(err.detail.unwrap_or_default().contains("404"));
        assert_eq!(seen_rx.try_iter().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：传输中途断流后从零重下——大包在弱网下永远下不完，且第二段起点不对就会拼出坏包。
    #[tokio::test]
    async fn retry_after_truncated_body_resumes_from_part() {
        let dir = temp_dir("retry-truncated");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let digest = sha1(&body);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_rx = scripted(listener, body.clone(), vec![Reply::Truncated, Reply::Full]);

        let report = download(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        let requests: Vec<String> = seen_rx.try_iter().collect();
        assert_eq!(requests.len(), 2);
        // 断在半路的字节数取决于内核何时把数据交给客户端，不锁具体值；只锁"从 .part 接着下"。
        assert!(report.resumed_from > 0);
        assert!(requests[1]
            .to_ascii_lowercase()
            .contains(&format!("range: bytes={}-", report.resumed_from)));
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：服务器声明超大 Content-Length 时，旧写法要先把 body 读完才判上限；
    /// 流式闸必须在收 body 前按声明长度直接中止，一个字节 body 都不读。
    #[tokio::test]
    async fn bounded_read_rejects_declared_length_before_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf);
            // 声明 8 MiB 但不发 body：客户端必须在声明预检阶段就报错返回。
            let head = b"HTTP/1.1 200 OK\r\nContent-Length: 8388608\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(head);
            let _ = socket.flush();
        });

        let err = read_bounded_bytes(&client(), &format!("http://{addr}/big"), 64 * 1024, None)
            .await
            .expect_err("声明超长必须拒绝");
        assert!(
            matches!(
                err,
                BoundedReadError::Limit {
                    declared: Some(8388608),
                    received: 0
                }
            ),
            "应为声明长度预检命中，实际：{err:?}"
        );

        server.join().unwrap();
    }

    /// 风险：无 Content-Length（chunked / 截断）时 `response.bytes()` 会把超大 body
    /// 完整缓冲进内存；流式累计必须在越过上限的那块立即中止，累计值只比上限多一块，
    /// 而不是把整个响应体读完。
    #[tokio::test]
    async fn bounded_read_aborts_mid_stream_before_full_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf);
            let head =
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(head);
            let chunk = vec![b'a'; 4096];
            // 有限 200 KiB body：服务端写完即退出，不依赖客户端断开检测。
            for _ in 0..50 {
                let _ = socket.write_all(format!("{:x}\r\n", chunk.len()).as_bytes());
                let _ = socket.write_all(&chunk);
                let _ = socket.write_all(b"\r\n");
            }
            let _ = socket.flush();
        });

        let err = read_bounded_bytes(&client(), &format!("http://{addr}/stream"), 64 * 1024, None)
            .await
            .expect_err("累计超限时必须中止");
        let received = match err {
            BoundedReadError::Limit {
                declared: None,
                received,
            } => received,
            other => panic!("应为流式累计命中，实际：{other:?}"),
        };
        assert!(
            received > 64 * 1024 && received < 128 * 1024,
            "必须在越过 64 KiB 上限的当块中止，累计 {received} 字节，不能读完整个响应"
        );

        server.join().unwrap();
    }

    /// 能同时招待多条连接的源：分段下载天然是多连接，单线程 accept 的夹具会自锁。
    struct RangeServer {
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        requests: Arc<Mutex<Vec<String>>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl RangeServer {
        fn start(body: Vec<u8>, honour_range: bool, advertise: bool) -> Self {
            Self::with_delay(body, honour_range, advertise, None)
        }

        fn slow(body: Vec<u8>, delay: std::time::Duration) -> Self {
            Self::with_delay(body, true, true, Some(delay))
        }

        fn with_delay(
            body: Vec<u8>,
            honour_range: bool,
            advertise: bool,
            delay: Option<std::time::Duration>,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let body = Arc::new(body);
            let stop_flag = stop.clone();
            let seen = requests.clone();
            let handle = std::thread::spawn(move || {
                for incoming in listener.incoming() {
                    if stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut socket) = incoming else { break };
                    let body = body.clone();
                    let seen = seen.clone();
                    std::thread::spawn(move || {
                        let request = read_request(&mut socket);
                        seen.lock().unwrap().push(request.clone());
                        let range = parse_request_range(&request);
                        let total = body.len();
                        let (status, start, end) = match range {
                            Some((start, None)) if honour_range && start < total => {
                                ("206 Partial Content", start, total - 1)
                            }
                            Some((start, Some(end))) if honour_range && start < total => {
                                ("206 Partial Content", start, end.min(total - 1))
                            }
                            _ => ("200 OK", 0, total - 1),
                        };
                        let payload = &body[start..=end];
                        let mut header = format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: \"v1\"\r\nConnection: close\r\n",
                            payload.len()
                        );
                        if advertise {
                            header.push_str("Accept-Ranges: bytes\r\n");
                        }
                        if start > 0 || end + 1 < total {
                            header.push_str(&format!(
                                "Content-Range: bytes {start}-{end}/{total}\r\n"
                            ));
                        }
                        header.push_str("\r\n");
                        if socket.write_all(header.as_bytes()).is_err() {
                            return;
                        }
                        match delay {
                            None => {
                                let _ = socket.write_all(payload);
                            }
                            Some(delay) => {
                                for window in payload.chunks(64 * 1024) {
                                    if socket.write_all(window).is_err() {
                                        return;
                                    }
                                    std::thread::sleep(delay);
                                }
                            }
                        }
                    });
                }
            });
            Self {
                addr,
                stop,
                requests,
                handle: Some(handle),
            }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }

        fn ranges(&self) -> Vec<String> {
            self.requests()
                .into_iter()
                .filter_map(|request| {
                    request
                        .lines()
                        .find(|line| line.to_ascii_lowercase().starts_with("range:"))
                        .map(|line| line.trim().to_ascii_lowercase())
                })
                .collect()
        }
    }

    impl Drop for RangeServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            // 叫醒阻塞在 accept 上的夹具线程，让它看到 stop。
            let _ = TcpStream::connect(self.addr);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn parse_request_range(request: &str) -> Option<(usize, Option<usize>)> {
        let lowered = request.to_ascii_lowercase();
        let value = lowered
            .lines()
            .find_map(|line| line.strip_prefix("range: bytes="))?
            .trim()
            .to_string();
        let (start, end) = value.split_once('-')?;
        let start = start.trim().parse().ok()?;
        let end = match end.trim() {
            "" => None,
            end => Some(end.parse().ok()?),
        };
        Some((start, end))
    }

    /// 风险：分段拼接错位。wiki 大量条目没有 SHA-1，错位的包会被当成好的装进去，
    /// 玩家点启动才炸成一句看不懂的话。
    #[tokio::test]
    async fn parallel_segments_reassemble_in_order() {
        let dir = temp_dir("segments");
        let dest = dir.join("big.zip");
        let body = big_body();
        let server = RangeServer::start(body.clone(), true, true);

        let report = download(
            &client(),
            &format!("http://{}/big.zip", server.addr),
            &dest,
            None,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        let written = std::fs::read(&dest).unwrap();
        assert_eq!(written.len(), body.len());
        assert!(written == body, "分段拼接后必须逐字节一致");
        // 头段复用首份 200 响应，尾段才是独立的 Range 请求；拼装顺序由内容本身兜住。
        assert!(
            !server.ranges().is_empty(),
            "16 MiB 的包应拆段，实际请求：{:?}",
            server.requests()
        );
        assert_eq!(report.bytes, body.len() as u64);
        assert!(!dest.with_extension("part").exists(), "拼完不该留下 .part");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：大包高并发（>6 段）时槽位清理/拼装没覆盖新增段索引，留下 .s 文件或拼出坏包。
    #[tokio::test]
    async fn tuned_large_segments_reassemble_and_clean_up() {
        let dir = temp_dir("tuned");
        let dest = dir.join("big.zip");
        let body = big_body();
        let digest = sha1(&body);
        let server = RangeServer::start(body.clone(), true, true);

        let report = download_with_segments(
            &client(),
            &format!("http://{}/big.zip", server.addr),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
            MAX_TUNED_SEGMENTS,
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(report.bytes, body.len() as u64);
        assert_eq!(
            server.ranges().len(),
            7,
            "16 MiB 应切成 8 段（头段复用首份响应，余 7 段走 Range）：{:?}",
            server.requests()
        );
        let part = dest.with_extension("part");
        for index in 0..MAX_TUNED_SEGMENTS {
            assert!(!segment_path(&part, index).exists(), "段文件 {index} 残留");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：源忽略 Range（`codeload.github.com` 就是这样）时把 200 的整包当成某一段写进去，
    /// 拼出来的长度不对却被当成成功。
    #[tokio::test]
    async fn ignored_range_falls_back_to_single_stream() {
        let dir = temp_dir("range-ignored");
        let dest = dir.join("big.zip");
        let body = big_body();
        let digest = sha1(&body);
        // 广告 Accept-Ranges 却不认 Range：中间套了一层反代的典型症状。
        let server = RangeServer::start(body.clone(), false, true);

        let report = download(
            &client(),
            &format!("http://{}/big.zip", server.addr),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(report.bytes, body.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：源不声明总长（`codeload.github.com` 就是 chunked、无 Content-Length、
    /// 无 Accept-Ranges）。这种源既不能拆段也不能按"缺多少字节"判失败——旧写法在
    /// 收尾时按剩余量判定，会把一个正常读完的流报成"下载中断"，然后无限重试。
    #[tokio::test]
    async fn chunked_source_without_length_stays_single_stream() {
        let dir = temp_dir("chunked");
        let dest = dir.join("big.zip");
        let body = big_body();
        let digest = sha1(&body);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let served = body.clone();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let request = read_request(&mut socket);
            assert!(
                !request.to_ascii_lowercase().contains("range:"),
                "没有总长的源不该被索取区间：{request}"
            );
            let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nETag: \"c1\"\r\nConnection: close\r\n\r\n";
            socket.write_all(head.as_bytes()).unwrap();
            for window in served.chunks(64 * 1024) {
                socket
                    .write_all(format!("{:x}\r\n", window.len()).as_bytes())
                    .unwrap();
                socket.write_all(window).unwrap();
                socket.write_all(b"\r\n").unwrap();
            }
            socket.write_all(b"0\r\n\r\n").unwrap();
        });

        let report = download(
            &client(),
            &format!("http://{addr}/big.zip"),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(report.bytes, body.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：续传按"总长 - 已下"算起点，把已完成段重复写或跳过一段——
    /// 前者白烧流量，后者拼出坏包。
    #[tokio::test]
    async fn resumes_only_the_missing_tail_of_a_segment() {
        let dir = temp_dir("resume-segment");
        let dest = dir.join("big.zip");
        let body = big_body();
        let digest = sha1(&body);
        let part = dest.with_extension("part");
        let half = body.len() / 2;
        let (first_start, first_end) = (0u64, half as u64 - 1);
        let (second_start, second_end) = (half as u64, body.len() as u64 - 1);
        std::fs::write(segment_path(&part, 0), &body[..half]).unwrap();
        std::fs::write(segment_path(&part, 1), &body[half..half + half / 2]).unwrap();
        let meta = ResumeMeta {
            schema: META_SCHEMA,
            etag: Some("\"v1\"".to_string()),
            last_modified: None,
            total: Some(body.len() as u64),
            segments: vec![
                Segment {
                    start: first_start,
                    end: Some(first_end),
                },
                Segment {
                    start: second_start,
                    end: Some(second_end),
                },
            ],
            single_stream: false,
        };
        std::fs::write(meta_path(&part), serde_json::to_vec(&meta).unwrap()).unwrap();
        let server = RangeServer::start(body.clone(), true, true);

        let report = download(
            &client(),
            &format!("http://{}/big.zip", server.addr),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        let from = (half + half / 2) as u64;
        let ranges = server.ranges();
        assert_eq!(ranges.len(), 1, "只该补第二段缺的尾巴：{ranges:?}");
        assert_eq!(ranges[0], format!("range: bytes={from}-{}", body.len() - 1));
        assert_eq!(report.resumed_from, from);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：取消后留下目标文件——下次启动拿半个包去装，报一个看不出所以然的错。
    #[tokio::test]
    async fn cancel_leaves_no_target_file() {
        let dir = temp_dir("cancel");
        let dest = dir.join("big.zip");
        let body = big_body();
        let server = RangeServer::slow(body, std::time::Duration::from_millis(2));
        let cancel = AtomicBool::new(false);

        let err = download(
            &client(),
            &format!("http://{}/big.zip", server.addr),
            &dest,
            None,
            &cancel,
            &|done, _| {
                if done > 0 {
                    cancel.store(true, Ordering::SeqCst);
                }
            },
        )
        .await
        .unwrap_err();

        assert_eq!(err.code, "LAUNCHER_TASK_CANCELLED");
        assert!(!dest.exists(), "取消不能留下目标文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：源在续传期间换包（总长变化），旧的 total/end 如果不随断点信封清掉，
    /// 后续重试每次都撞同一个总长不符，4 次后整单失败，玩家永远下不到新包。
    #[tokio::test]
    async fn changed_source_total_resets_resume_and_downloads_fresh() {
        let dir = temp_dir("changed-total");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let digest = sha1(&body);
        let part = dest.with_extension("part");
        std::fs::write(segment_path(&part, 0), vec![b'x'; 100]).unwrap();
        let stale = ResumeMeta {
            schema: META_SCHEMA,
            etag: Some("\"old\"".to_string()),
            last_modified: None,
            total: Some(1000),
            segments: vec![Segment {
                start: 0,
                end: Some(999),
            }],
            single_stream: false,
        };
        std::fs::write(meta_path(&part), serde_json::to_vec(&stale).unwrap()).unwrap();
        let server = RangeServer::start(body.clone(), true, true);

        let report = download(
            &client(),
            &format!("http://{}/eraTW.zip", server.addr),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(report.bytes, body.len() as u64);
        assert_eq!(report.resumed_from, 0);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let requests = server.requests();
        assert!(
            requests.len() >= 2,
            "第一轮撞总长不符后必须重开一轮：{requests:?}"
        );
        assert!(
            !requests[1].to_ascii_lowercase().contains("range:"),
            "清掉断点后第二轮必须无 Range 从零请求：{}",
            requests[1]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：`.bad` 已存在时 Windows rename 失败，坏包留在 `.part` 被下一轮重新采纳，永远校验失败。
    #[test]
    fn quarantine_replaces_existing_bad_file_and_removes_part() {
        let dir = temp_dir("quarantine");
        let dest = dir.join("eraTW.zip");
        let part = dest.with_extension("part");
        let bad = part.with_extension("bad");
        std::fs::write(&part, b"new-bad").unwrap();
        std::fs::write(&bad, b"old-bad").unwrap();

        let isolated = quarantine(&part);

        assert_eq!(isolated, bad);
        assert!(!part.exists());
        assert_eq!(std::fs::read(&bad).unwrap(), b"new-bad");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：多段续传头段恰好从第 1 段段首开始时，不带 If-Range 会把旧包的已下段
    // 和新包的新字节拼成一个长度恰好正确的坏包。
    #[tokio::test]
    async fn resume_at_segment_boundary_sends_if_range() {
        let dir = temp_dir("if-range-boundary");
        let dest = dir.join("eraTW.zip");
        let part = dest.with_extension("part");
        let body = big_body();
        let half = body.len() / 2;
        std::fs::write(segment_path(&part, 0), &body[..half]).unwrap();
        let meta = ResumeMeta {
            schema: META_SCHEMA,
            etag: Some("\"v1\"".to_string()),
            last_modified: None,
            total: Some(body.len() as u64),
            segments: vec![
                Segment {
                    start: 0,
                    end: Some(half as u64 - 1),
                },
                Segment {
                    start: half as u64,
                    end: Some(body.len() as u64 - 1),
                },
            ],
            single_stream: false,
        };
        std::fs::write(meta_path(&part), serde_json::to_vec(&meta).unwrap()).unwrap();
        let server = RangeServer::start(body.clone(), true, true);

        let report = download(
            &client(),
            &format!("http://{}/eraTW.zip", server.addr),
            &dest,
            None,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(report.resumed_from, half as u64);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let ranged: Vec<String> = server
            .requests()
            .into_iter()
            .filter(|request| request.to_ascii_lowercase().contains("\nrange:"))
            .collect();
        assert!(!ranged.is_empty(), "必须有 Range 请求");
        for request in ranged {
            assert!(
                request.to_ascii_lowercase().contains("if-range: \"v1\""),
                "每个 Range 请求都必须带 If-Range：{request}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：暂存位置复用时沿用另一条来源的 `.part` 断点，把两条来源的字节拼在一起。
    #[tokio::test]
    async fn different_source_discards_old_resume_bytes() {
        let dir = temp_dir("source-switch");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let digest = sha1(&body);
        let part = dest.with_extension("part");
        std::fs::write(&part, vec![b'x'; 1000]).unwrap();
        let stale = ResumeMeta {
            schema: META_SCHEMA,
            etag: Some("\"v1\"".to_string()),
            last_modified: None,
            total: Some(body.len() as u64),
            ..Default::default()
        };
        std::fs::write(meta_path(&part), serde_json::to_vec(&stale).unwrap()).unwrap();
        let origin = DownloadOrigin {
            url: "http://old.example/other.zip".to_string(),
            sha1: None,
        };
        std::fs::write(origin_path(&part), serde_json::to_vec(&origin).unwrap()).unwrap();
        let server = RangeServer::start(body.clone(), true, true);

        let report = download(
            &client(),
            &format!("http://{}/eraTW.zip", server.addr),
            &dest,
            Some(&digest),
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        assert_eq!(report.resumed_from, 0, "换来源后必须从零重下");
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let requests = server.requests();
        assert!(
            !requests[0].to_ascii_lowercase().contains("range:"),
            "旧来源断点不能续到新来源：{}",
            requests[0]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：0 字节响应把段尾算成 0，被当成缺 1 字节无限重试。
    #[tokio::test]
    async fn zero_length_source_completes() {
        let dir = temp_dir("zero-length");
        let dest = dir.join("empty.zip");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let _request = read_request(&mut socket);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });

        download(
            &client(),
            &format!("http://{addr}/empty.zip"),
            &dest,
            None,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        .unwrap();

        server.join().unwrap();
        assert_eq!(std::fs::metadata(&dest).unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：清残留只删 `.part`，旧分段和断点信封留下，下一轮仍会复活坏包。
    #[test]
    fn clear_download_artifacts_removes_every_partial_file() {
        let dir = temp_dir("clear-artifacts");
        let dest = dir.join("setup.exe");
        let part = dest.with_extension("part");
        std::fs::write(&dest, b"target-kept").unwrap();
        std::fs::write(&part, b"part").unwrap();
        std::fs::write(meta_path(&part), b"{}").unwrap();
        std::fs::write(origin_path(&part), b"{}").unwrap();
        for index in 0..MAX_TUNED_SEGMENTS {
            std::fs::write(segment_path(&part, index), b"seg").unwrap();
        }
        std::fs::write(dest.with_extension("bad"), b"bad").unwrap();

        clear_download_artifacts(&dest);

        assert!(dest.is_file(), "不能连目标本身一起删");
        assert!(!part.exists());
        assert!(!meta_path(&part).exists());
        assert!(!origin_path(&part).exists());
        assert!(!dest.with_extension("bad").exists());
        for index in 0..MAX_TUNED_SEGMENTS {
            assert!(!segment_path(&part, index).exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：403/5xx 等上游失败被归成「启动器内部错误」，玩家只看到操作未能完成，
    // 不知道这是网络/代理问题；只有 404/410 才是来源失效、429 才是限流。
    #[test]
    fn upstream_http_failure_is_network_not_internal() {
        for status in [
            reqwest::StatusCode::FORBIDDEN,
            reqwest::StatusCode::BAD_GATEWAY,
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
        ] {
            let err = status_error("https://gitgud.io/x.zip", status);
            assert_eq!(err.code, ErrorCode::SourceNetwork.as_str(), "{status}");
        }
        assert_eq!(
            status_error("https://gitgud.io/x.zip", reqwest::StatusCode::GONE).code,
            ErrorCode::SourceGone.as_str()
        );
        assert_eq!(
            status_error(
                "https://gitgud.io/x.zip",
                reqwest::StatusCode::TOO_MANY_REQUESTS
            )
            .code,
            ErrorCode::SourceRateLimited.as_str()
        );
    }

    // 风险：有跨 host 兜底候选时主地址还跑满六轮弱网退避，直连被阻断的玩家要干等
    // 多轮连接超时才能轮到镜像；快速兜底预算下一次失败就必须结束当前候选。
    #[tokio::test]
    async fn fast_fallback_stops_after_single_transient_failure() {
        let dir = temp_dir("fast-fallback");
        let dest = dir.join("eraTW.zip");
        let body = body();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_rx = scripted(listener, body, vec![Reply::Status(503)]);

        let err = match download_fast_fallback(
            &client(),
            &format!("http://{addr}/eraTW.zip"),
            &dest,
            None,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .await
        {
            Ok(_) => panic!("503 应失败并交给下一个候选"),
            Err(err) => err,
        };

        assert_eq!(err.code, ErrorCode::SourceNetwork.as_str());
        assert_eq!(
            seen_rx.try_iter().count(),
            1,
            "有兜底候选时主地址不得退避重试"
        );
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
