//! 传输层：把外部字节 / 仓库树搬进调用方给的本地目录。
//!
//! 与 `engine::download`（HTTP 下载内核）同级并列，统一在这一个门面后面：
//! - `FetchSpec::File` → `http` 适配器 → `engine::download`（分段并发 / 断点续传 / SHA-1 / 429 退避）
//! - `FetchSpec::Repo` → `git`（gix 浅克隆 / 增量 fetch + 重置工作区）
//!
//! 三条不变量：
//! 1. **写落点由调用方给**：只写 `dest`（及其 `.git`），不拼任何布局路径，不认识工坊/实例；
//! 2. **不验签**：完整性/信任判定归调用方（工坊 `index::accept`），运输层只保证"东西已落地"；
//! 3. **阻塞函数**：HTTP 段内部 `block_on` 下载器，必须在阻塞上下文调用（宿主 `block()` / `spawn_blocking`），
//!    不许直接放在 tokio 工作线程上。

use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::core::error::LauncherResult;
use crate::core::fetch::HttpsRepo;

mod git;
mod http;

/// 一次获取要什么。地址合法性在构造期过闸：文件 URL 仍由下载器校验，仓库地址必须是 `HttpsRepo`。
pub(crate) enum FetchSpec {
    File(FileFetch),
    Repo(RepoFetch),
}

pub(crate) struct FileFetch {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub expected_sha1: Option<String>,
    /// `None` = 下载器自适应分段；`Some(n)` = 显式段数上限（调用方按体量给，下载器内部会再夹到 1..=12）。
    pub segments: Option<usize>,
}

pub(crate) struct RepoFetch {
    pub repo: HttpsRepo,
    /// 浅克隆深度，固定 1。
    pub depth: std::num::NonZeroU32,
}

/// 阶段：UI 只需要知道"在搬字节 / 在取对象 / 在写工作区"。
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum FetchPhase {
    Download,
    Fetching,
    Checkout,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct FetchProgress {
    pub phase: FetchPhase,
    pub done: u64,
    pub total: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct FetchReport {
    /// 落盘字节数（Git：检出文件合计）。
    pub bytes: u64,
    /// Git 传输落地的 HEAD 提交 id（hex）；文件传输为 `None`。
    pub revision: Option<String>,
}

pub(crate) type FetchProgressFn<'a> = &'a (dyn Fn(FetchProgress) + Send + Sync);

pub(crate) fn fetch(
    spec: &FetchSpec,
    dest: &Path,
    cancel: &AtomicBool,
    progress: FetchProgressFn<'_>,
) -> LauncherResult<FetchReport> {
    match spec {
        FetchSpec::File(file) => http::fetch_file(file, dest, cancel, progress),
        FetchSpec::Repo(repo) => git::sync_repo(&repo.repo, dest, repo.depth, cancel, progress),
    }
}
