//! HTTP 传输适配器：把 `FetchSpec::File` 交给 `engine::download`。
//!
//! 这里不重写任何下载逻辑——只做两件事：选下载入口（带/不带请求头、显式段数）、
//! 把下载器的 `(done, total)` 进度映射成 `FetchProgress`。

use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::{FetchPhase, FetchProgress, FetchProgressFn, FetchReport, FileFetch};
use crate::core::error::LauncherResult;
use crate::engine::{download, install};

pub(super) fn fetch_file(
    file: &FileFetch,
    dest: &Path,
    cancel: &AtomicBool,
    progress: FetchProgressFn<'_>,
) -> LauncherResult<FetchReport> {
    let client = install::client()?;
    let mapped = |done: u64, total: u64| {
        progress(FetchProgress {
            phase: FetchPhase::Download,
            done,
            total: (total > 0).then_some(total),
        });
    };
    let report = tauri::async_runtime::block_on(async {
        match (file.headers.is_empty(), file.segments) {
            (false, _) => {
                download::download_with_headers(
                    &client,
                    &file.url,
                    &file.headers,
                    dest,
                    file.expected_sha1.as_deref(),
                    cancel,
                    &mapped,
                )
                .await
            }
            (true, Some(segments)) => {
                download::download_with_segments(
                    &client,
                    &file.url,
                    dest,
                    file.expected_sha1.as_deref(),
                    cancel,
                    &mapped,
                    segments,
                )
                .await
            }
            (true, None) => {
                download::download(
                    &client,
                    &file.url,
                    dest,
                    file.expected_sha1.as_deref(),
                    cancel,
                    &mapped,
                )
                .await
            }
        }
    })?;
    Ok(FetchReport {
        bytes: report.bytes,
        revision: None,
    })
}
