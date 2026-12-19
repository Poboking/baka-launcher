//! 登录型网盘的外接伴随进程适配（`DESIGN.md` §20.4）。
//!
//! YunX 是 AGPL-3.0 的独立仓库/独立进程，**不合并进主仓**；这里只实现与它之间的
//! stdio JSON Lines 协议 v1：`hello / status / connect / resolve / direct / cleanup`。
//! 主仓对它零链接依赖：助手不在就是 `LAUNCHER_NETDISK_SIDECAR_UNAVAILABLE`，
//! 前端据此提示安装助手，而不是把玩家丢去浏览器手动下。

use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::source::{RemoteEntry, ResolvedLink, SourceKind, SourceRef};
use crate::engine::paths::LauncherLayout;

use super::helpers::{helper_program, status_of, YUNX_HELPER};
use super::mega::choose_entry;
use super::sidecar::SidecarClient;

/// 已接入的登录型网盘（顺序即界面展示顺序）。
pub const LOGIN_PROVIDERS: [&str; 5] = ["quark", "uc", "pan123", "baidu", "aliyun"];
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(45);
const DIRECT_TIMEOUT: Duration = Duration::from_secs(45);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(300);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

/// 会话收尾：无论解析成功、失败还是取消都要 best-effort 通知助手清理临时直链/缓存。
fn cleanup_session(client: &mut SidecarClient) {
    let _ = client.call("cleanup", json!({}), None, None, Some(CLEANUP_TIMEOUT));
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStatusDto {
    pub id: String,
    /// `anon` / `connected` / `expired` / `disconnected` / `unavailable`
    pub status: String,
}

fn normalize_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "connected" | "ok" | "online" => "connected",
        "expired" => "expired",
        "anon" | "anonymous" => "anon",
        "unavailable" => "unavailable",
        _ => "disconnected",
    }
}

/// 返回值统一成固定顺序的 5 项；助手没提的按未连接，不因为一项缺失整页报错。
fn collect_statuses(response: &Value) -> Vec<ProviderStatusDto> {
    let raw = response
        .get("providers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut lookup = std::collections::BTreeMap::<String, String>::new();
    for item in raw {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let status = item.get("status").and_then(Value::as_str).unwrap_or("");
        lookup.insert(id.to_string(), normalize_status(status).to_string());
    }
    LOGIN_PROVIDERS
        .iter()
        .map(|id| ProviderStatusDto {
            id: (*id).to_string(),
            status: lookup
                .remove(*id)
                .unwrap_or_else(|| "disconnected".to_string()),
        })
        .collect()
}

/// 助手缺失时，五项统一 unavailable（前端只显示安装助手，不逐项试连）。
pub fn unavailable_statuses() -> Vec<ProviderStatusDto> {
    LOGIN_PROVIDERS
        .iter()
        .map(|id| ProviderStatusDto {
            id: (*id).to_string(),
            status: "unavailable".to_string(),
        })
        .collect()
}

/// 常驻的网盘登录助手：启动器初始化时预热一次，之后所有状态/解析/登录复用同一进程，
/// 不再每次点击下载都重新冷启动 JVM。进程随宿主退出由 Job Object 一并收掉。
fn warm_slot() -> &'static Mutex<Option<SidecarClient>> {
    static WARM: OnceLock<Mutex<Option<SidecarClient>>> = OnceLock::new();
    WARM.get_or_init(|| Mutex::new(None))
}

fn warm_lock() -> MutexGuard<'static, Option<SidecarClient>> {
    warm_slot().lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn spawn_helper(layout: &LauncherLayout) -> LauncherResult<Option<SidecarClient>> {
    let status = status_of(layout, YUNX_HELPER);
    if !status.available {
        if status.state == "outdated" {
            return Err(LauncherErrorDto::new(
                ErrorCode::NetdiskSidecarVersion,
                "网盘登录组件版本不匹配",
            )
            .detail(format!(
                "installed={:?} required={:?}",
                status.version, status.required_version
            )));
        }
        return Ok(None);
    }
    let Some((program, _)) = helper_program(layout, YUNX_HELPER) else {
        return Ok(None);
    };
    let args = vec!["--baka-rpc".to_string()];
    let client = SidecarClient::spawn(
        &program,
        &args,
        "网盘登录组件",
        "yunx",
        ErrorCode::NetdiskSidecarUnavailable,
        ErrorCode::NetdiskSidecarVersion,
        HANDSHAKE_TIMEOUT,
    )?;
    Ok(Some(client))
}

/// 在常驻助手进程上执行一次操作；进程不存在/已退出时重新拉起，业务错误不误杀进程。
fn with_warm_client<T>(
    layout: &LauncherLayout,
    op: impl FnOnce(&mut SidecarClient) -> LauncherResult<T>,
) -> LauncherResult<Option<T>> {
    let mut slot = warm_lock();
    if slot.as_mut().is_some_and(|client| !client.is_alive()) {
        *slot = None;
    }
    if slot.is_none() {
        let Some(client) = spawn_helper(layout)? else {
            return Ok(None);
        };
        *slot = Some(client);
    }
    let Some(client) = slot.as_mut() else {
        return Ok(None);
    };
    let outcome = op(client);
    if !client.is_alive() {
        // 超时/取消会 terminate 子进程；从槽里拿走并 drop，下一次调用重新冷启动。
        *slot = None;
    }
    outcome.map(Some)
}

/// 启动器进入就绪后调用：后台预热已安装的网盘登录助手（只完成 hello 握手，不联网、不阻塞启动）。
pub fn prewarm(layout: &LauncherLayout) {
    if !status_of(layout, YUNX_HELPER).available {
        return;
    }
    let layout = layout.clone();
    let _ = std::thread::Builder::new()
        .name("yunx-prewarm".to_string())
        .spawn(move || {
            let result = with_warm_client(&layout, |_| Ok(()));
            if let Err(err) = result {
                crate::blog!(
                    "[source] 网盘登录助手预热失败：{} {}",
                    err.code,
                    err.message
                );
            }
        });
}

/// 尽力关闭常驻助手（测试/退出用）；宿主退出时 Job Object 也会兜底收尸。
#[allow(dead_code)]
pub fn shutdown_warm() {
    *warm_lock() = None;
}

pub fn statuses(layout: &LauncherLayout) -> LauncherResult<Vec<ProviderStatusDto>> {
    // 助手缺失/版本不符只代表「网盘不可用」，不能把整个设置页状态命令打挂。
    let helper = match with_warm_client(layout, |client| {
        let response = client.call("status", json!({}), None, None, Some(STATUS_TIMEOUT))?;
        cleanup_session(client);
        Ok(response)
    }) {
        Ok(Some(response)) => response,
        Ok(None) => return Ok(unavailable_statuses()),
        Err(err)
            if matches!(
                err.code.as_str(),
                "LAUNCHER_NETDISK_SIDECAR_UNAVAILABLE" | "LAUNCHER_NETDISK_SIDECAR_VERSION"
            ) =>
        {
            return Ok(unavailable_statuses());
        }
        Err(_) => return Ok(unavailable_statuses()),
    };
    Ok(collect_statuses(&helper))
}

/// 触发指定网盘的登录流程（助手内嵌登录窗/二维码）；等待登录完成并返回最新状态。
pub fn connect(layout: &LauncherLayout, provider: &str) -> LauncherResult<Vec<ProviderStatusDto>> {
    if !LOGIN_PROVIDERS.contains(&provider) {
        return Err(
            LauncherErrorDto::new(ErrorCode::NetdiskUnsupported, "暂不支持这个网盘")
                .detail(format!("provider={provider}")),
        );
    }
    let connected = with_warm_client(layout, |client| {
        client.call(
            "connect",
            json!({ "provider": provider }),
            None,
            None,
            Some(CONNECT_TIMEOUT),
        )?;
        // status 失败不能伪造 connected：否则玩家看到"已连接"，点下载却解析失败。
        let response = client.call("status", json!({}), None, None, Some(STATUS_TIMEOUT))?;
        cleanup_session(client);
        Ok(response)
    })?;
    let Some(response) = connected else {
        return Err(LauncherErrorDto::new(
            ErrorCode::NetdiskSidecarUnavailable,
            "网盘登录组件不可用",
        )
        .detail("需要先安装云析助手"));
    };
    Ok(collect_statuses(&response))
}

fn parse_headers(value: Option<&Value>) -> LauncherResult<Vec<(String, String)>> {
    let mut out = Vec::new();
    match value {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) => {
            for (name, raw) in map {
                let Some(text) = raw.as_str() else {
                    continue;
                };
                out.push((name.clone(), text.to_string()));
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(pair) = item.as_array() {
                    if pair.len() == 2 {
                        if let (Some(name), Some(text)) = (pair[0].as_str(), pair[1].as_str()) {
                            out.push((name.to_string(), text.to_string()));
                        }
                    }
                }
            }
        }
        Some(_) => {
            return Err(
                LauncherErrorDto::new(ErrorCode::NetdiskParseFailed, "网盘链接解析失败")
                    .detail("direct 响应的 headers 形状不支持"),
            );
        }
    }
    Ok(out)
}

fn parse_entries(response: &Value) -> LauncherResult<Vec<RemoteEntry>> {
    let raw = response
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::NetdiskParseFailed, "网盘链接解析失败")
                .detail("resolve 响应缺少 entries")
        })?;
    raw.iter()
        .map(|item| serde_json::from_value::<RemoteEntry>(item.clone()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| {
            LauncherErrorDto::new(ErrorCode::NetdiskParseFailed, "网盘链接解析失败")
                .detail(err.to_string())
        })
}

fn is_archive_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    const ARCHIVE_SUFFIXES: &[&str] = &[
        ".zip", ".7z", ".rar", ".tar", ".gz", ".tgz", ".bz2", ".xz", ".zst", ".001",
    ];
    ARCHIVE_SUFFIXES.iter().any(|suffix| lower.ends_with(suffix))
}

/// 网盘分享常把资源放在多层文件夹里，文件夹中可能还混着说明/校验文件或同款多个版本：
/// 唯一压缩包优先；多个压缩包取体积最大的一个；其它情况仍按「必须唯一文件」报错，不瞎猜。
fn choose_yunx_entry(entries: &[RemoteEntry]) -> LauncherResult<RemoteEntry> {
    let files: Vec<&RemoteEntry> = entries.iter().filter(|entry| !entry.is_dir).collect();
    if files.len() <= 1 {
        return choose_entry(entries, None);
    }
    let archives: Vec<&RemoteEntry> = files
        .iter()
        .copied()
        .filter(|entry| is_archive_name(&entry.name))
        .collect();
    match archives.as_slice() {
        [one] => Ok((*one).clone()),
        many if many.len() > 1 => {
            let picked = many
                .iter()
                .copied()
                .max_by_key(|entry| (entry.size.unwrap_or(0), entry.name.clone()))
                .expect("非空压缩包列表");
            Ok(picked.clone())
        }
        _ => choose_entry(entries, None),
    }
}

/// Resolve 模式：让伴随进程出直链 + 请求头，下载仍走 `engine/download.rs`。
pub fn resolve_direct(
    layout: &LauncherLayout,
    source: &SourceRef,
    cancel: &AtomicBool,
) -> LauncherResult<ResolvedLink> {
    source.validate()?;
    if source.kind != SourceKind::Netdisk {
        return Err(
            LauncherErrorDto::new(ErrorCode::NetdiskUnsupported, "暂不支持这个来源")
                .detail(format!("kind={:?}", source.kind)),
        );
    }
    if !LOGIN_PROVIDERS.contains(&source.provider.as_str()) {
        return Err(
            LauncherErrorDto::new(ErrorCode::NetdiskUnsupported, "暂不支持这个网盘")
                .detail(format!("provider={}", source.provider)),
        );
    }
    let result = with_warm_client(layout, |client| {
        let outcome = (|| -> LauncherResult<ResolvedLink> {
            let entry_id = if let Some(id) = source.file_id.as_deref() {
                id.to_string()
            } else {
                let resolved = client.call(
                    "resolve",
                    json!({
                        "provider": source.provider,
                        "shareUrl": source.url,
                        "passcode": source.passcode,
                    }),
                    Some(cancel),
                    None,
                    Some(RESOLVE_TIMEOUT),
                )?;
                let entries = parse_entries(&resolved)?;
                choose_yunx_entry(&entries)?.entry_id
            };

            let direct = client.call(
                "direct",
                json!({
                    "provider": source.provider,
                    "entryId": entry_id,
                    "shareUrl": source.url,
                }),
                Some(cancel),
                None,
                Some(DIRECT_TIMEOUT),
            )?;

            let url = direct
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| text.starts_with("https://") || text.starts_with("http://"))
                .ok_or_else(|| {
                    LauncherErrorDto::new(ErrorCode::NetdiskParseFailed, "网盘链接解析失败")
                        .detail("direct 响应缺少合法的 url")
                })?
                .to_string();
            let headers = parse_headers(direct.get("headers"))?;
            let expires_at_ms = direct.get("expiresAtMs").and_then(Value::as_u64);
            Ok(ResolvedLink {
                url,
                headers,
                expires_at_ms,
            })
        })();
        // 直链带有临时凭据，不能留在助手缓存里；只清 cleanup 队列，不关闭常驻进程。
        cleanup_session(client);
        outcome
    });
    match result {
        Ok(Some(link)) => Ok(link),
        Ok(None) => Err(LauncherErrorDto::new(
            ErrorCode::NetdiskSidecarUnavailable,
            "网盘登录组件不可用",
        )
        .detail("需要先安装云析助手")),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：direct 响应里 headers 的两种形状（对象/二元数组）只认一种，直链下载漏掉 Referer/Cookie。
    #[test]
    fn parses_both_header_shapes() {
        let object = parse_headers(Some(
            &json!({"Referer":"https://pan.quark.cn/","User-Agent":"UA"}),
        ))
        .unwrap();
        assert!(object
            .iter()
            .any(|(name, value)| name == "Referer" && value == "https://pan.quark.cn/"));
        let pairs = parse_headers(Some(&json!([["Cookie", "a=b"], ["Referer", "x"]]))).unwrap();
        assert!(pairs.contains(&("Cookie".to_string(), "a=b".to_string())));
        assert!(parse_headers(Some(&json!("bad"))).is_err());
    }

    // 风险：助手返回未知状态或漏项导致整张网盘卡报错；未知值必须收敛成未连接而不是假装已连接。
    #[test]
    fn statuses_normalize_to_fixed_five() {
        let response = json!({
            "providers": [
                {"id": "quark", "status": "connected"},
                {"id": "baidu", "status": "expired"},
                {"id": "uc", "status": "weird"}
            ]
        });
        let list = collect_statuses(&response);
        assert_eq!(list.len(), LOGIN_PROVIDERS.len());
        assert_eq!(list[0].id, "quark");
        assert_eq!(list[0].status, "connected");
        assert_eq!(
            list.iter().find(|item| item.id == "baidu").unwrap().status,
            "expired"
        );
        assert_eq!(
            list.iter().find(|item| item.id == "uc").unwrap().status,
            "disconnected"
        );
        assert_eq!(
            list.iter().find(|item| item.id == "aliyun").unwrap().status,
            "disconnected"
        );
    }

    fn remote(id: &str, name: &str, size: Option<u64>, is_dir: bool) -> RemoteEntry {
        RemoteEntry {
            entry_id: id.to_string(),
            name: name.to_string(),
            size,
            is_dir,
        }
    }

    // 风险：分享根是文件夹/夹着说明文件时直接报「没有可下载的文件」，口上资源整条失败。
    #[test]
    fn recursive_share_prefers_unique_archive() {
        let entries = vec![
            remote("/资源", "资源", None, true),
            remote("readme", "使用说明.txt", Some(120), false),
            remote("zip", "eraTW_口上.zip", Some(1024), false),
        ];
        let picked = choose_yunx_entry(&entries).unwrap();
        assert_eq!(picked.entry_id, "zip");
    }

    // 风险：多个压缩包时不确定选择，导致每次安装落到不同版本/重复下载。
    #[test]
    fn multiple_archives_pick_largest_deterministically() {
        let entries = vec![
            remote("small", "patch.7z", Some(10), false),
            remote("big", "full.7z", Some(999), false),
            remote("mid", "old.zip", Some(500), false),
        ];
        let picked = choose_yunx_entry(&entries).unwrap();
        assert_eq!(picked.entry_id, "big");
    }

    // 风险：多个非压缩包仍必须报错，不能把说明/素材当游戏包。
    #[test]
    fn multiple_non_archives_still_error() {
        let entries = vec![
            remote("a", "a.erb", Some(1), false),
            remote("b", "b.erb", Some(2), false),
        ];
        assert!(choose_yunx_entry(&entries).is_err());
    }
}
