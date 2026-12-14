//! 外部安装包下载：单流 + Range 断点续传 + SHA-1 来源核对。
//!
//! 只负责"URL → 本地文件"，不碰解压与实例。三条不变量：
//! - `.part` 只有完整校验通过才改名成目标文件；失败/取消都留不下目标文件；
//! - 断点只在服务端明确返回 `206` 且起点一致时接受，否则从头写；
//! - 哈希不符的文件移入 `.bad` 隔离，不静默删除，也不继续安装。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResumeMeta {
    etag: Option<String>,
    last_modified: Option<String>,
    total: Option<u64>,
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

fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let total = total.trim().parse().ok();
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
    let _ = std::fs::rename(part, &bad);
    let _ = std::fs::remove_file(meta_path(part));
    bad
}

fn status_error(url: &str, status: reqwest::StatusCode) -> LauncherErrorDto {
    internal("下载失败").detail(format!("{url} 返回 HTTP {status}"))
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
        if length as usize > limit {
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
}

impl AttemptFailure {
    fn fatal(error: LauncherErrorDto) -> Self {
        Self {
            error,
            retry: false,
        }
    }

    fn transient(error: LauncherErrorDto) -> Self {
        Self {
            error,
            retry: true,
        }
    }
}

/// 弱网重试上限（含首次）：4 次足够跨过一次镜像抖动，又不让玩家干等。
const MAX_ATTEMPTS: u32 = 4;
const BACKOFF_BASE_MS: u64 = 250;
const BACKOFF_CAP_MS: u64 = 4_000;

fn cancelled() -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消")
}

/// 指数退避 + 抖动。抖动是必要的：多实例同时失败时，不该踩同一个节拍再撞同一台源。
fn backoff_delay(attempt: u32) -> std::time::Duration {
    let shift = attempt.saturating_sub(1).min(4);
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

/// 下载 `url` 到 `dest`；`dest` 的父目录必须已存在。
///
/// 对外只有这一层：**自动重试是行为的一部分**，调用方不需要再包一层。每次重试都
/// 从 `.part` 续传，所以"重试"与"断点续传"是同一条路径，不存在两套代码。
pub async fn download(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<DownloadReport> {
    if dest.exists() {
        return Err(internal("目标文件已存在").detail(dest.display().to_string()));
    }
    let mut attempt = 1;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        match attempt_download(client, url, dest, expected_sha1, cancel, progress).await {
            Ok(report) => return Ok(report),
            Err(failure) => {
                if !failure.retry || attempt >= MAX_ATTEMPTS {
                    return Err(failure.error);
                }
                eprintln!(
                    "[launcher] 下载第 {attempt} 次失败，退避后重试（{}/{}）：{}",
                    attempt + 1,
                    MAX_ATTEMPTS,
                    failure.error.message
                );
                sleep_unless_cancelled(backoff_delay(attempt), cancel).await?;
                attempt += 1;
            }
        }
    }
}

async fn attempt_download(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> Result<DownloadReport, AttemptFailure> {
    let part = dest.with_extension("part");
    let meta_file = meta_path(&part);
    let mut resumed_from = std::fs::metadata(&part).map(|meta| meta.len()).unwrap_or(0);
    let mut meta = read_meta(&meta_file);

    let mut request = client.get(url);
    if resumed_from > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={resumed_from}-"));
        if let Some(etag) = meta.etag.as_deref() {
            request = request.header(reqwest::header::IF_RANGE, etag);
        }
    }
    let response = request.send().await.map_err(|err| {
        AttemptFailure::transient(internal("下载失败").detail(err.to_string()))
    })?;
    let status = response.status();

    let mut file = if status == reqwest::StatusCode::PARTIAL_CONTENT {
        let (start, total) = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range)
            .ok_or_else(|| {
                AttemptFailure::fatal(
                    internal("断点响应缺少 Content-Range").detail(url.to_string()),
                )
            })?;
        if start != resumed_from {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(&meta_file);
            return Err(AttemptFailure::transient(
                internal("断点位置与源不一致，已重新开始").with_retryable(true),
            ));
        }
        meta.total = total.or(meta.total);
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
        write_meta(&meta_file, &meta).map_err(AttemptFailure::fatal)?;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&part)
            .map_err(|err| {
                AttemptFailure::fatal(crate::core::error::io_failure("打开断点文件", &part, &err))
            })?
    } else if status == reqwest::StatusCode::OK {
        resumed_from = 0;
        meta = ResumeMeta {
            etag: response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string),
            last_modified: response
                .headers()
                .get(reqwest::header::LAST_MODIFIED)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string),
            total: response.content_length(),
        };
        write_meta(&meta_file, &meta).map_err(AttemptFailure::fatal)?;
        std::fs::File::create(&part).map_err(|err| {
            AttemptFailure::fatal(crate::core::error::io_failure("创建下载文件", &part, &err))
        })?
    } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && resumed_from > 0 {
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&meta_file);
        return Err(AttemptFailure::transient(
            internal("断点已失效，已重新开始").with_retryable(true),
        ));
    } else if status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
    {
        // 源在抖动（限流 / 过载 / 网关抽风）：退避后重试，不把"再来一次"甩给玩家。
        return Err(AttemptFailure::transient(status_error(url, status)));
    } else {
        return Err(AttemptFailure::fatal(status_error(url, status)));
    };

    let total = meta.total.unwrap_or(0);
    let mut done = resumed_from;
    progress(done, total);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        if cancel.load(Ordering::SeqCst) {
            return Err(AttemptFailure::fatal(cancelled()));
        }
        let chunk = chunk.map_err(|err| {
            AttemptFailure::transient(internal("下载中断").detail(err.to_string()))
        })?;
        std::io::Write::write_all(&mut file, &chunk).map_err(|err| {
            AttemptFailure::fatal(crate::core::error::io_failure("写入下载文件", &part, &err))
        })?;
        done += chunk.len() as u64;
        progress(done, total);
    }
    std::io::Write::flush(&mut file).map_err(|err| {
        AttemptFailure::fatal(crate::core::error::io_failure("刷新下载文件", &part, &err))
    })?;
    drop(file);

    if let Some(expected) = expected_sha1 {
        let actual = sha1_file(&part).map_err(AttemptFailure::fatal)?;
        if !actual.eq_ignore_ascii_case(expected) {
            let bad = quarantine(&part);
            return Err(AttemptFailure::fatal(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包校验失败").detail(format!(
                    "SHA-1 不符，已隔离到 {}（期望 {expected}，实际 {actual}）",
                    bad.display()
                )),
            ));
        }
    }

    std::fs::rename(&part, dest).map_err(|err| {
        AttemptFailure::fatal(crate::core::error::io_failure("提交下载文件", dest, &err))
    })?;
    let _ = std::fs::remove_file(&meta_file);
    Ok(DownloadReport {
        bytes: done,
        resumed_from,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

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

    fn sha1(body: &[u8]) -> String {
        let mut hasher = Sha1::new();
        hasher.update(body);
        format!("{:x}", hasher.finalize())
    }

    fn read_request(socket: &mut std::net::TcpStream) -> String {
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

    #[test]
    fn parses_content_range() {
        assert_eq!(parse_content_range("bytes 10-19/20"), Some((10, Some(20))));
        assert_eq!(parse_content_range("bytes 10-19/*"), Some((10, None)));
        assert_eq!(parse_content_range("items 10-19/20"), None);
    }

    /// 脚本化源：按顺序为每次连接给出预设响应，用来观察客户端到底重试了几次、带没带 Range。
    enum Reply {
        Status(u16),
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

    fn scripted(listener: TcpListener, body: Vec<u8>, replies: Vec<Reply>) -> mpsc::Receiver<String> {
        let (seen_tx, seen_rx) = mpsc::channel();
        std::thread::spawn(move || serve_script(listener, body, replies, seen_tx));
        seen_rx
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

        assert_eq!(err.code, "LAUNCHER_INTERNAL");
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
            let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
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
}
