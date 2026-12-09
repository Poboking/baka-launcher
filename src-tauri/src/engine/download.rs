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

/// 下载 `url` 到 `dest`；`dest` 的父目录必须已存在。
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
    let response = request
        .send()
        .await
        .map_err(|err| internal("下载失败").detail(err.to_string()))?;
    let status = response.status();

    let mut file = if status == reqwest::StatusCode::PARTIAL_CONTENT {
        let (start, total) = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range)
            .ok_or_else(|| internal("断点响应缺少 Content-Range").detail(url.to_string()))?;
        if start != resumed_from {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(&meta_file);
            return Err(internal("断点位置与源不一致，已重新开始").with_retryable(true));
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
        write_meta(&meta_file, &meta)?;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&part)
            .map_err(|err| crate::core::error::io_failure("打开断点文件", &part, &err))?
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
        write_meta(&meta_file, &meta)?;
        std::fs::File::create(&part)
            .map_err(|err| crate::core::error::io_failure("创建下载文件", &part, &err))?
    } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && resumed_from > 0 {
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&meta_file);
        return Err(internal("断点已失效，已重新开始").with_retryable(true));
    } else {
        return Err(status_error(url, status));
    };

    let total = meta.total.unwrap_or(0);
    let mut done = resumed_from;
    progress(done, total);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        if cancel.load(Ordering::SeqCst) {
            return Err(LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消"));
        }
        let chunk = chunk.map_err(|err| internal("下载中断").detail(err.to_string()))?;
        std::io::Write::write_all(&mut file, &chunk)
            .map_err(|err| crate::core::error::io_failure("写入下载文件", &part, &err))?;
        done += chunk.len() as u64;
        progress(done, total);
    }
    std::io::Write::flush(&mut file)
        .map_err(|err| crate::core::error::io_failure("刷新下载文件", &part, &err))?;
    drop(file);

    if let Some(expected) = expected_sha1 {
        let actual = sha1_file(&part)?;
        if !actual.eq_ignore_ascii_case(expected) {
            let bad = quarantine(&part);
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包校验失败").detail(format!(
                    "SHA-1 不符，已隔离到 {}（期望 {expected}，实际 {actual}）",
                    bad.display()
                )),
            );
        }
    }

    std::fs::rename(&part, dest)
        .map_err(|err| crate::core::error::io_failure("提交下载文件", dest, &err))?;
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

    fn serve(listener: TcpListener, body: Vec<u8>, seen: mpsc::Sender<String>) {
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
        let request = String::from_utf8_lossy(&raw).to_string();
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
}
