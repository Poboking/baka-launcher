//! 工坊命令面（`DESIGN.md` §10.2 / §10.3）：源、同步、搜索、安装、更新。
//!
//! 形状纪律：
//! - 只认 ID：命令参数里没有路径、没有落点、没有 URL（除"添加源"这一处玩家显式输入）；
//! - 装/卸一律返回 `TaskDto`，列表类命令永不做网络；
//! - 同步是唯一会联网的读命令，且只写缓存（`launcher/workshop/cache/<source>/`）。

use tauri::State;

use crate::core::error::LauncherResult;
use crate::engine::iso_now;
use crate::engine::workshop::index::{self, IndexPackageDto, WorkshopIndexDto};
use crate::engine::workshop::install::{self, WorkshopInstallReportDto, WorkshopUpdateDto};
use crate::engine::workshop::resolve::{self, ContentLockDto};
use crate::engine::workshop::search;
use crate::engine::workshop::source::{self, WorkshopSourceDto};
use crate::engine::workshop::updates_check;
use crate::engine::{content, install as net, tasks::TaskDto, LauncherHost};

use super::block;

type HostState<'a> = State<'a, std::sync::Arc<LauncherHost>>;

#[tauri::command]
pub async fn launcher_workshop_sources(
    state: HostState<'_>,
) -> LauncherResult<Vec<WorkshopSourceDto>> {
    let host = state.inner().clone();
    block("launcher_workshop_sources", move || {
        source::list(&host.layout)
    })
    .await
}

#[tauri::command]
pub async fn launcher_workshop_source_add(
    state: HostState<'_>,
    id: String,
    name: String,
    kind: String,
    location: String,
    public_key: String,
) -> LauncherResult<WorkshopSourceDto> {
    let host = state.inner().clone();
    block("launcher_workshop_source_add", move || {
        source::add(
            &host.layout,
            &id,
            &name,
            &kind,
            &location,
            &public_key,
            &iso_now(),
        )
    })
    .await
}

#[tauri::command]
pub async fn launcher_workshop_source_remove(
    state: HostState<'_>,
    id: String,
) -> LauncherResult<()> {
    let host = state.inner().clone();
    block("launcher_workshop_source_remove", move || {
        source::remove(&host.layout, &id)
    })
    .await
}

/// 同步一个源：`dir` 直接读盘；`https` 取索引 + 签名；`git` 浅克隆后读同一对文件。
/// 三者都**先验签再解析**，缓存落点与签名要求完全一致。
///
/// 网络跳与 git 子进程都在 `block` 里（git 会阻塞几十秒，不能占 tokio 工作线程）；
/// 只有 https 的下载本身留在 async 段。
#[tauri::command]
pub async fn launcher_workshop_sync(
    state: HostState<'_>,
    source_id: String,
) -> LauncherResult<WorkshopIndexDto> {
    let host = state.inner().clone();
    let source = source::get(&host.layout, &source_id)?;
    let (bytes, signature) = match source.kind.as_str() {
        "dir" => index::read_dir_source(&source.location)?,
        "https" => {
            let client = net::client()?;
            index::fetch_https(&client, &source.location).await?
        }
        "git" => {
            let layout = host.layout.clone();
            let source_clone = source.clone();
            block("launcher_workshop_sync", move || {
                crate::engine::workshop::git::sync(&layout, &source_clone)
            })
            .await?
        }
        other => {
            return Err(crate::core::error::LauncherErrorDto::new(
                crate::core::error::ErrorCode::SourceNotApproved,
                "这个源类型暂不支持同步",
            )
            .detail(other.to_string()))
        }
    };
    let host_worker = host.clone();
    block("launcher_workshop_sync", move || {
        let parsed = index::accept(&host_worker.layout, &source, &bytes, &signature)?;
        source::mark_synced(
            &host_worker.layout,
            &source.id,
            &iso_now(),
            parsed.packages.len(),
        )?;
        Ok(parsed)
    })
    .await
}

/// 搜索：只读缓存（离线可用），不做网络、不碰磁盘上的包。
#[tauri::command]
pub async fn launcher_workshop_search(
    state: HostState<'_>,
    source_id: String,
    query: String,
    game_id: Option<String>,
    kind: Option<String>,
    limit: Option<usize>,
) -> LauncherResult<Vec<IndexPackageDto>> {
    let host = state.inner().clone();
    block("launcher_workshop_search", move || {
        let source = source::get(&host.layout, &source_id)?;
        let Some(index) = index::read_cached_arc(&host.layout, &source)? else {
            return Ok(Vec::new());
        };
        Ok(index.search_index().search(
            &index.packages,
            &query,
            game_id.as_deref(),
            kind.as_deref(),
            limit,
        ))
    })
    .await
}

#[tauri::command]
pub async fn launcher_workshop_package(
    state: HostState<'_>,
    source_id: String,
    package_id: String,
    version: Option<String>,
) -> LauncherResult<IndexPackageDto> {
    let host = state.inner().clone();
    block("launcher_workshop_package", move || {
        let source = source::get(&host.layout, &source_id)?;
        let index = index::read_cached_arc(&host.layout, &source)?.ok_or_else(|| {
            crate::core::error::LauncherErrorDto::new(
                crate::core::error::ErrorCode::SourceNotApproved,
                "这个源还没有同步过索引",
            )
            .detail(source_id.clone())
        })?;
        search::find(&index.packages, &package_id, version.as_deref())
            .cloned()
            .ok_or_else(|| {
                crate::core::error::LauncherErrorDto::new(
                    crate::core::error::ErrorCode::ArchiveInvalid,
                    "索引里没有这个包",
                )
                .detail(package_id.clone())
            })
    })
    .await
}

/// 装：解析（依赖/冲突/版本）在返回任务前做完；任务里只搬字节。
#[tauri::command]
pub async fn launcher_workshop_install(
    state: HostState<'_>,
    instance_id: String,
    source_id: String,
    package_ids: Vec<String>,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_workshop_install", move || {
        install::enqueue_install(&host, &instance_id, &source_id, package_ids)
    })
    .await
}

/// 卸载：走内容链路的 ownership（只删这个包写过的文件），再把它从锁里摘掉。
#[tauri::command]
pub async fn launcher_workshop_uninstall(
    state: HostState<'_>,
    instance_id: String,
    package_id: String,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_workshop_uninstall", move || {
        let task = content::uninstall(&host, &instance_id, &package_id, None)?;
        if let Some(mut lock) = resolve::read_lock(&host.layout, &instance_id)? {
            lock.packages.retain(|entry| entry.id != package_id);
            lock.resolved_at = iso_now();
            resolve::write_lock(&host.layout, &instance_id, &lock)?;
        }
        Ok(task)
    })
    .await
}

/// 更新检查：锁里的版本 vs 索引最高版（不动磁盘，只给差异）。
#[tauri::command]
pub async fn launcher_workshop_updates(
    state: HostState<'_>,
    instance_id: String,
    source_id: String,
) -> LauncherResult<Vec<WorkshopUpdateDto>> {
    let host = state.inner().clone();
    block("launcher_workshop_updates", move || {
        let source = source::get(&host.layout, &source_id)?;
        let Some(index) = index::read_cached_arc(&host.layout, &source)? else {
            return Ok(Vec::new());
        };
        install::updates(&host.layout, &instance_id, &index.packages)
    })
    .await
}

/// 读实例的内容锁：这是"装了什么"的唯一真相，来源与签名者也在这里。
#[tauri::command]
pub async fn launcher_workshop_lock(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<Option<ContentLockDto>> {
    let host = state.inner().clone();
    block("launcher_workshop_lock", move || {
        crate::engine::store::load_instance(&host.layout, &instance_id)?;
        resolve::read_lock(&host.layout, &instance_id)
    })
    .await
}

/// 工坊包更新检查：跨实例汇总已装包与源索引最高版，结论落盘并带 TTL。
///
/// 默认 TTL 内零网络回持久化结论；`force` 跳过 TTL 重新刷新源索引。
/// 检查完成（含失败保留旧结论）后发 `baka:workshop-updates` 事件。
#[tauri::command]
pub async fn launcher_workshop_update_check(
    state: HostState<'_>,
    force: Option<bool>,
) -> LauncherResult<updates_check::WorkshopUpdatesStateDto> {
    let host = state.inner().clone();
    let host_emit = host.clone();
    let emit: crate::engine::EmitFn = std::sync::Arc::new(move |event, payload| {
        host_emit.emit_event(event, payload);
    });
    updates_check::check_all(&host.layout, force.unwrap_or(false), Some(emit)).await
}

/// 已持久化的工坊更新结论：启动零网络回显，不触发任何检查或联网。
#[tauri::command]
pub async fn launcher_workshop_update_state(
    state: HostState<'_>,
) -> LauncherResult<Option<updates_check::WorkshopUpdatesStateDto>> {
    let host = state.inner().clone();
    block("launcher_workshop_update_state", move || {
        updates_check::state(&host.layout)
    })
    .await
}

/// 给前端读的安装回执形状（命令结果就在 `TaskDto.result` 里，这里只为了类型对齐）。
#[allow(dead_code)]
pub(crate) type WorkshopInstallResult = WorkshopInstallReportDto;
