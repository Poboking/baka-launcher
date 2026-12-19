//! MEGA 来源 Materialize（`DESIGN.md` §21.2）：Rust 侧只走协议，不内置 MEGA 算法。
//!
//! 助手 `baka-mega-helper` 与主程序同协议（[`super::sidecar`]）：`hello` / `list` /
//! `fetch` / `cancel`；把解密后的明文直接写到我们给的暂存路径，随后由安装流水线做
//! SHA-1 校验、解包与事务提交。`#key` 只存在内存与协议参数里，不进日志/错误详情。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::source::{RemoteEntry, SourceKind, SourceRef};
use crate::engine::paths::LauncherLayout;
use crate::platform::proxy::ProxyEnv;

use super::helpers::{helper_program, status_of, MEGA_HELPER};
use super::sidecar::{sidecar_routes_for, SidecarClient};

const FETCH_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// PAC 脚本按目标 URL 决定出口；MEGA 的 API 与 CDN 都在这个域下。
const MEGA_API_TARGET: &str = "https://g.api.mega.co.nz/cs";

/// 从文件夹列表里选一个文件：显式 `fileId` 优先；没给时必须**恰好一个**非目录条目，
/// 多个就报错让清单补 `fileId`，不猜哪一个才是游戏包。
pub fn choose_entry(
    entries: &[RemoteEntry],
    preferred: Option<&str>,
) -> LauncherResult<RemoteEntry> {
    if let Some(id) = preferred.filter(|value| !value.trim().is_empty()) {
        return entries
            .iter()
            .find(|entry| entry.entry_id == id)
            .cloned()
            .ok_or_else(|| {
                LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "来源链接无效")
                    .detail(format!("分享里没有条目 {id}"))
            });
    }
    let files: Vec<&RemoteEntry> = entries.iter().filter(|entry| !entry.is_dir).collect();
    match files.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "来源链接无效")
                .detail("分享里没有可下载的文件"),
        ),
        many => Err(
            LauncherErrorDto::new(
                ErrorCode::SourceLinkInvalid,
                "分享里有多个文件，需要指定要下载的文件",
            )
            .detail(format!(
                "分享里有 {} 个文件；来源未携带 fileId。请在来源记录中补 fileId，或改用单文件分享链接",
                many.len()
            )),
        ),
    }
}

fn helper_missing() -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::SourceHelperUnavailable, "下载助手不可用")
        .detail("需要先安装 MEGA 下载助手")
}

fn spawn_helper(layout: &LauncherLayout, proxy: &ProxyEnv) -> LauncherResult<SidecarClient> {
    let status = status_of(layout, MEGA_HELPER);
    if !status.available {
        if status.state == "outdated" {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceHelperVersion,
                "下载助手版本不匹配",
            )
            .detail(format!(
                "installed={:?} required={:?}",
                status.version, status.required_version
            )));
        }
        return Err(helper_missing());
    }
    let Some((program, _)) = helper_program(layout, MEGA_HELPER) else {
        return Err(helper_missing());
    };
    let args = vec!["--baka-rpc".to_string()];
    SidecarClient::spawn_with_proxy(
        &program,
        &args,
        "MEGA 下载助手",
        "mega",
        ErrorCode::SourceHelperUnavailable,
        ErrorCode::SourceHelperVersion,
        HANDSHAKE_TIMEOUT,
        proxy,
    )
}

fn parse_entries(response: &Value) -> LauncherResult<Vec<RemoteEntry>> {
    let raw = response
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "来源链接无效")
                .detail("助手响应缺少 entries")
        })?;
    raw.iter()
        .map(|item| serde_json::from_value::<RemoteEntry>(item.clone()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| {
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "来源链接无效")
                .detail(err.to_string())
        })
}

/// 把 MEGA 链接内容下载到 `dest`（暂存路径）。失败或取消时不留下 `dest`。
pub fn materialize(
    layout: &LauncherLayout,
    source: &SourceRef,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<PathBuf> {
    source.validate()?;
    if source.kind != SourceKind::Mega || source.provider != "mega" {
        return Err(
            LauncherErrorDto::new(ErrorCode::NetdiskUnsupported, "暂不支持这个来源")
                .detail(format!("provider={}", source.provider)),
        );
    }
    if dest.exists() {
        return Err(
            crate::core::error::internal("暂存目标已存在").detail(dest.display().to_string())
        );
    }
    // 用户的出口可能有多条合法候选（环境代理 / 系统手动代理 / PAC / 直连）。
    // 任一跳遇到网络级失败就换下一跳重试整包，不把用户锁死在某一种预想环境里。
    let routes = sidecar_routes_for(MEGA_API_TARGET);
    let mut last_error: Option<LauncherErrorDto> = None;
    for (index, route) in routes.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err(LauncherErrorDto::new(
                ErrorCode::TaskCancelled,
                "操作已取消",
            ));
        }
        match materialize_via_route(layout, source, dest, cancel, progress, route) {
            Ok(path) => return Ok(path),
            Err(err) => {
                let retryable = err.code == ErrorCode::SourceNetwork.as_str();
                let has_next = index + 1 < routes.len();
                let _ = std::fs::remove_file(dest);
                if retryable && has_next {
                    last_error = Some(err);
                    continue;
                }
                return Err(err);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| crate::core::error::internal("MEGA 下载失败")))
}

/// 用指定出口跑完一次 `list → choose_entry → fetch`；失败时不留下暂存文件。
fn materialize_via_route(
    layout: &LauncherLayout,
    source: &SourceRef,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    route: &ProxyEnv,
) -> LauncherResult<PathBuf> {
    let mut client = spawn_helper(layout, route)?;
    let url = source.url.trim().to_string();

    let entry_id = if let Some(id) = source.file_id.as_deref() {
        id.to_string()
    } else if url.to_ascii_lowercase().contains("/file/") {
        String::new()
    } else {
        let listed = client.call(
            "list",
            json!({ "ref": url }),
            Some(cancel),
            None,
            Some(LIST_TIMEOUT),
        )?;
        let entries = parse_entries(&listed)?;
        choose_entry(&entries, None)?.entry_id
    };

    let mut on_progress = |done: u64, total: u64| progress(done, total);
    client.call(
        "fetch",
        json!({
            "ref": url,
            "entryId": entry_id,
            "dest": dest.to_string_lossy(),
        }),
        Some(cancel),
        Some(&mut on_progress),
        Some(FETCH_IDLE_TIMEOUT),
    )?;
    if !dest.is_file() {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceLinkInvalid, "来源链接无效")
                .detail("助手没有写出目标文件"),
        );
    }
    Ok(dest.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, name: &str, is_dir: bool) -> RemoteEntry {
        RemoteEntry {
            entry_id: id.to_string(),
            name: name.to_string(),
            size: None,
            is_dir,
        }
    }

    // 风险：文件夹里有多个文件时胡乱挑一个当游戏包，玩家装到的可能是素材/说明/另一个版本的压缩包。
    #[test]
    fn folder_with_multiple_files_requires_explicit_file_id() {
        let entries = vec![
            entry("a", "game.zip", false),
            entry("b", "res.zip", false),
            entry("d", "sub", true),
        ];
        let err = choose_entry(&entries, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::SourceLinkInvalid.as_str());
        let picked = choose_entry(&entries, Some("b")).expect("显式 fileId 必须命中");
        assert_eq!(picked.entry_id, "b");
        assert!(choose_entry(&entries, Some("missing")).is_err());
    }

    // 风险：单文件分享的文件夹/列表返回混有目录时被误算成多个文件。
    #[test]
    fn single_non_dir_entry_is_selected() {
        let entries = vec![entry("a", "game.zip", false), entry("d", "folder", true)];
        let picked = choose_entry(&entries, None).unwrap();
        assert_eq!(picked.entry_id, "a");
    }
}
