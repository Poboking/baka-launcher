//! 登录型网盘的外接伴随进程适配（`DESIGN.md` §20.4）。
//!
//! YunX 是 AGPL-3.0 的独立仓库/独立进程，**不合并进主仓**；这里只实现与它之间的
//! stdio JSON Lines 协议 v1：`hello / status / connect / resolve / direct / cleanup`。
//! 主仓对它零链接依赖：助手不在就是 `LAUNCHER_NETDISK_SIDECAR_UNAVAILABLE`，
//! 前端据此提示安装助手，而不是把玩家丢去浏览器手动下。

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::source::{RemoteEntry, ResolvedLink, SourceKind, SourceRef};
use crate::engine::paths::LauncherLayout;

use super::helpers::{helper_program, status_of, YUNX_HELPER};
use super::mega::choose_entry;
use super::sidecar::{default_route, CallPolicy, SidecarClient, SidecarProcess};

/// 已接入的登录型网盘（顺序即界面展示顺序）。
pub const LOGIN_PROVIDERS: [&str; 9] = [
    "quark", "uc", "pan123", "baidu", "xunlei", "c139", "pan115", "guangya", "ilanzou",
];
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(45);
const DIRECT_TIMEOUT: Duration = Duration::from_secs(45);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(300);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
/// 退出时给助手的优雅收尾宽限：覆盖取消在途请求（关登录窗）、断开收尾、checkpoint 数据库与释放 CEF 的时间。
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// 会话收尾：无论解析成功还是失败都 best-effort 通知助手清理临时转存目录。
/// 只清缓存队列，既不取消也不杀进程——等不到响应就放弃，绝不动常驻助手。
fn cleanup_session(client: &mut SidecarClient) {
    let _ = client.call_with(
        "cleanup",
        json!({}),
        None,
        None,
        Some(CLEANUP_TIMEOUT),
        CallPolicy::BEST_EFFORT,
    );
}

/// 取消路径的收尾：助手还在跑被放弃的请求，同步等 cleanup 只会排到它后面白等超时，
/// 但已转存的临时目录又绝不能不清。把 cleanup 写进协议流就返回，助手忙完会顺序执行；
/// 迟到响应按 id 被后续调用丢弃。
fn queue_cleanup_session(client: &mut SidecarClient) {
    if let Err(err) = client.send_no_wait("cleanup", json!({})) {
        crate::blog!(
            "[source] 网盘临时目录清理请求未送出：{} {}",
            err.code,
            err.message
        );
    }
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

/// 常驻的网盘登录助手：首次用到网盘（设置页状态/登录/解析）时懒启动，之后复用同一进程。
/// 启动器启动时不预热——没碰网盘的玩家不白养一棵 JVM，也避免启动期任何助手窗口。
/// 进程随宿主退出由 [`shutdown_warm_on_exit`] 优雅收尾，Job Object 做兜底。
fn warm_slot() -> &'static Mutex<Option<SidecarClient>> {
    static WARM: OnceLock<Mutex<Option<SidecarClient>>> = OnceLock::new();
    WARM.get_or_init(|| Mutex::new(None))
}

fn warm_lock() -> MutexGuard<'static, Option<SidecarClient>> {
    warm_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 创建子进程的闸门：`spawn_process` 只在「CreateProcess → 挂进 Job」这一段持有读锁
/// （握手和业务调用不持锁）；退出路径取写锁等待这一段走完，确保宿主退出时不会有一个
/// 「已经创建、还没来得及进 Job」的助手子进程被丢成孤儿。
fn spawn_gate() -> &'static RwLock<()> {
    static GATE: OnceLock<RwLock<()>> = OnceLock::new();
    GATE.get_or_init(|| RwLock::new(()))
}

/// 当前常驻助手的进程控制句柄（弱引用，不延长进程寿命）。
///
/// 单独登记而不是从 `warm_slot` 取：业务线程可能正拿着槽锁阻塞在 `call` 里（典型是开着
/// 登录窗的 `connect`，最长 5 分钟），退出路径不能因此拿不到进程来关 stdin。
fn active_process() -> &'static Mutex<Option<Weak<SidecarProcess>>> {
    static ACTIVE: OnceLock<Mutex<Option<Weak<SidecarProcess>>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(None))
}

fn register_active_process(process: &Arc<SidecarProcess>) {
    *active_process()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::downgrade(process));
}

/// 对登记的活跃助手进程发起优雅关闭：关 stdin 让助手取消在途请求、冲清理队列、checkpoint、释放 CEF，
/// 宽限期内没退由 Job 强杀。与助手是否被业务调用占用无关。
fn shutdown_active_process() {
    let process = active_process()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
        .and_then(|weak| weak.upgrade());
    if let Some(process) = process {
        process.shutdown(SHUTDOWN_GRACE);
    }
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
    // 助手 1.3.6 起启动器 stub 把 `--baka-rpc` 视为无界面入口：不初始化 WinForms、不画启动闪屏、
    // 错误只写 stderr；1.3.7 起 RPC 循环读执行分离，EOF 能取消在途请求（关登录窗）并持久化清理队列。
    // 1.3.5 及更早的 stub 会为 RPC 模式画出「正在准备运行环境」闪屏并滞留 45 s，
    // 所以官方表要求 1.3.9（旧版状态为 outdated，由前端引导更新）。
    let args = vec!["--baka-rpc".to_string()];
    // 读锁护住「创建→挂 Job→登记控制句柄」：退出路径取写锁等这一段走完，确保不会漏掉
    // 刚创建还没登记的助手；登记后立刻放行，握手与业务调用不持锁。
    let gate = spawn_gate()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut client = SidecarClient::spawn_process(
        &program,
        &args,
        "网盘登录组件",
        ErrorCode::NetdiskSidecarUnavailable,
        &default_route(),
        HANDSHAKE_TIMEOUT,
    )?;
    register_active_process(&client.process_handle());
    drop(gate);
    client.handshake("yunx", ErrorCode::NetdiskSidecarVersion)?;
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
        // 硬超时/进程崩溃已把子进程收掉；从槽里拿走并 drop，下一次调用重新冷启动。
        *slot = None;
    }
    outcome.map(Some)
}

/// 收掉常驻助手（助手更新后/测试用）：关 stdin 让助手自行收尾（取消在途请求、冲清理队列、
/// checkpoint 数据库、释放 CEF），宽限期内没退再由 Job 强杀。不等业务槽锁——即使正开着登录窗
/// 也能立刻让助手取消并退出；槽里的旧客户端在下次调用时因 `is_alive=false` 被替换。
pub fn shutdown_warm() {
    {
        let _gate = spawn_gate()
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        shutdown_active_process();
    }
    if let Ok(mut slot) = warm_slot().try_lock() {
        if slot.as_ref().is_some_and(|client| !client.is_alive()) {
            *slot = None;
        }
    }
}

/// 启动器退出路径调用：先在 [`spawn_gate`] 上等在途的「创建→挂 Job→登记」走完，再直接对登记的
/// 活跃助手进程发起优雅关闭——不依赖拿到常驻槽锁，挂在登录窗/解析上的业务线程不会挡住收尾。
pub fn shutdown_warm_on_exit() {
    let _gate = spawn_gate()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    shutdown_active_process();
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
    ARCHIVE_SUFFIXES
        .iter()
        .any(|suffix| lower.ends_with(suffix))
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
            let (entry_id, entry_name) = if let Some(id) = source.file_id.as_deref() {
                (id.to_string(), None)
            } else {
                let resolved = client.call_with(
                    "resolve",
                    json!({
                        "provider": source.provider,
                        "shareUrl": source.url,
                        "passcode": source.passcode,
                    }),
                    Some(cancel),
                    None,
                    Some(RESOLVE_TIMEOUT),
                    CallPolicy::SOFT_CANCEL,
                )?;
                let entries = parse_entries(&resolved)?;
                let chosen = choose_yunx_entry(&entries)?;
                // 直链返回的是原始字节流，扩展名只存在于网盘条目名里：单文件口上（直接放 .erb）
                // 全靠这个名字才知道自己不是压缩包。
                let name = chosen.name.trim();
                (
                    chosen.entry_id,
                    (!name.is_empty()).then(|| name.to_string()),
                )
            };

            let direct = client.call_with(
                "direct",
                json!({
                    "provider": source.provider,
                    "entryId": entry_id,
                    "shareUrl": source.url,
                }),
                Some(cancel),
                None,
                Some(DIRECT_TIMEOUT),
                CallPolicy::SOFT_CANCEL,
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
                name: entry_name,
            })
        })();
        // 直链带有临时凭据、转存可能留下云端临时目录，每次会话结束都要清 cleanup 队列。
        // 取消是软返回：取消本身必须立刻返回，但清理不能省——改成把 cleanup 排进协议流不等响应。
        if outcome
            .as_ref()
            .is_err_and(|err| err.code == ErrorCode::TaskCancelled.as_str())
        {
            queue_cleanup_session(client);
        } else {
            cleanup_session(client);
        }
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
    fn statuses_normalize_to_fixed_providers() {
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
            list.iter()
                .find(|item| item.id == "guangya")
                .unwrap()
                .status,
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
