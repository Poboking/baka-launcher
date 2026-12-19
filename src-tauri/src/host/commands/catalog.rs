//! catalog / 原生选择对话框命令。

use super::*;
use crate::blog;
use crate::engine::catalog;
use crate::engine::era_games;
use crate::engine::origin;

/* ------------------------------- 目录清单 ------------------------------- */

/// `launcher_catalog_touhou`：东方向 wiki 清单。
///
/// TTL + stale-while-revalidate：缓存新鲜零网络立即返回；过期先返回旧列表并后台静默刷新；
/// `force` 跳过 TTL 走前台刷新。后台刷新成功/失败经 `baka:catalog` 事件通知前端。
#[tauri::command]
pub async fn launcher_catalog_touhou(
    state: HostState<'_>,
    force: Option<bool>,
) -> LauncherResult<catalog::CatalogViewDto> {
    let host = state.inner().clone();
    catalog::ensure_root(&host.layout)?;
    // 走 emit_event 注入 seq，与进程/任务/实例事件同一套去重序号。
    let host_emit = host.clone();
    let emit: crate::engine::EmitFn = std::sync::Arc::new(move |event, payload| {
        host_emit.emit_event(event, payload);
    });
    let force = force.unwrap_or(false);
    // 网盘游戏目录就是在线安装清单的一部分：先把它的缓存/刷新走完，再组清单页。
    // 刷新失败不影响安装清单本体，仍回退内置种子。
    let _ = era_games::load_for_ui(
        &host.layout,
        force,
        Some(emit.clone()),
        host.era_games_refresh.clone(),
    )
    .await;
    catalog::load_for_ui(
        &host.layout,
        force,
        Some(emit),
        host.catalog_refresh.clone(),
    )
    .await
}

/// `launcher_catalog_install`：把清单条目变成在线安装任务。
///
/// 只接受清单里的 `entryId`，不接受前端拼出来的下载地址；URL/SHA-1 都从缓存清单取。
///
/// `channel` 为 `dev` 时，这里现场把开发分支 HEAD 取回来、把代码包重新钉到那颗 commit
/// （见 `catalog::resolve_channel`），所以安装任务的地址与清单缓存无关，仍由这一侧决定。
#[tauri::command]
pub async fn launcher_catalog_install(
    state: HostState<'_>,
    entry_id: String,
    request: CreateInstanceRequest,
    profile: LaunchProfileDto,
    channel: Option<String>,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    catalog::ensure_root(&host.layout)?;
    let page = catalog::page(&host.layout, false).await?;
    let entry = catalog::entry_of(&page, &entry_id)?;
    let channel = channel.unwrap_or_else(|| catalog::CHANNEL_STABLE.to_string());
    let entry = catalog::resolve_channel(&entry, &channel).await?;
    let mut request = request;
    if let Some(game_id) = entry.game_id.as_deref() {
        if !game_id.trim().is_empty() {
            request.game_id = game_id.to_string();
        }
    }
    if channel == catalog::CHANNEL_DEV {
        blog!(
            "[catalog] 开发版安装：{} branch={} sha={:?}",
            entry.id,
            entry
                .dev
                .as_ref()
                .map(|dev| dev.branch.as_str())
                .unwrap_or("-"),
            entry.dev.as_ref().and_then(|dev| dev.head_sha.clone())
        );
    }
    Ok(tasks::enqueue_install(
        &host, entry, request, profile, channel,
    ))
}

/// `launcher_changelog_entry`：一页仓库更新汇报（首发只有蛇版）。
///
/// `instanceId` 给了就带上「已装的 commit」，汇报里能算出落后几条；`force` 跳过
/// 15 分钟缓存重新拉。没登记来源的条目直接拒绝，不给空页 —— 空页会被读成「作者停更了」。
#[tauri::command]
pub async fn launcher_changelog_entry(
    state: HostState<'_>,
    entry_id: String,
    instance_id: Option<String>,
    force: Option<bool>,
) -> LauncherResult<crate::engine::changelog::ChangelogDto> {
    let host = state.inner().clone();
    let page = catalog::page(&host.layout, false).await.ok();
    let entry_name = page
        .as_ref()
        .and_then(|page| page.entries.iter().find(|entry| entry.id == entry_id))
        .map(|entry| entry.name.clone());
    let installed = match instance_id.as_deref() {
        Some(id) => {
            block("launcher_changelog_entry", {
                let layout = host.layout.clone();
                let id = id.to_string();
                move || {
                    let instance = store::load_instance(&layout, &id)?;
                    let dir = layout.instance_root(&instance.id)?;
                    Ok(origin::read_checked(&dir)?.and_then(|origin| {
                        let sha = origin::sha_of_parts(&origin.parts)?;
                        Some(crate::engine::changelog::Installed {
                            sha,
                            channel: origin::channel_of(&origin).to_string(),
                        })
                    }))
                }
            })
            .await?
        }
        None => None,
    };
    crate::engine::changelog::report(
        &host.layout,
        &entry_id,
        entry_name,
        installed,
        force.unwrap_or(false),
    )
    .await
}

/// `launcher_changelog_sources`：哪些清单条目有更新汇报（界面据此决定是否显示入口）。
#[tauri::command]
pub fn launcher_changelog_sources() -> Vec<&'static str> {
    crate::engine::changelog::supported_entries()
}

/// `launcher_instance_check_update` 的结论。
///
/// `state` 为 `latest` / `update_available` / `unknown`；`unknown` 必带
/// `reason` 与可执行 `action`。`confidence` 区分 `recorded` / `inferred` / `manual`。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckDto {
    pub state: String,
    pub entry_id: Option<String>,
    pub entry_name: Option<String>,
    pub installed_at: Option<String>,
    pub latest_updated_at: Option<String>,
    #[serde(default)]
    pub confidence: Option<String>,
    #[serde(default)]
    pub inferred: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
}

impl From<origin::InstanceUpdateDto> for UpdateCheckDto {
    fn from(dto: origin::InstanceUpdateDto) -> Self {
        Self {
            state: dto.state,
            entry_id: dto.entry_id,
            entry_name: dto.entry_name,
            installed_at: dto.installed_at,
            latest_updated_at: dto.latest_updated_at,
            confidence: dto.confidence,
            inferred: dto.inferred,
            reason: dto.reason,
            action: dto.action,
            evidence: dto.evidence,
        }
    }
}

/// `launcher_instance_check_update`：这个实例相对清单是不是新的。
///
/// 只认 `instanceId`：老实例缺 `origin.json` 时由引擎推断回填，推断结果带
/// `confidence = inferred`；玩家手动指定的来源优先。`force` 才联网，默认用缓存清单。
#[tauri::command]
pub async fn launcher_instance_check_update(
    state: HostState<'_>,
    instance_id: String,
    force: Option<bool>,
) -> LauncherResult<UpdateCheckDto> {
    let host = state.inner().clone();
    let layout = host.layout.clone();
    catalog::ensure_root(&layout)?;
    // 清单拉不到不算命令失败：结论给 `unknown / catalog-unavailable / refresh-catalog`，
    // 玩家能在面板上直接点「刷新清单」。真正的坏输入（实例不存在）仍在下面抛错。
    let page = match catalog::page(&layout, force.unwrap_or(false)).await {
        Ok(page) => Some(page),
        Err(err) => {
            blog!(
                "[catalog] 检查本体更新时清单不可用：{} {}",
                err.code.as_str(),
                err.message
            );
            None
        }
    };
    let host_worker = host.clone();
    let instance_id_worker = instance_id.clone();
    let dto = block("launcher_instance_check_update", move || {
        origin::evaluate_instance_by_id(&host_worker, &instance_id_worker, page.as_ref())
    })
    .await?;
    Ok(UpdateCheckDto::from(dto))
}

/// `launcher_task_retry`：按**当时的意图**重放一条失败的安装。
///
/// 意图里只有条目 id 与 adapter 编好的 `request`/`profile`，没有下载地址：
/// 地址继续从清单取（§1.5）；清单里已经没有这条时，这里给出的就是「清单中没有这个游戏」，
/// 而不是把玩家扔进一条永远下不完的任务。
///
/// 旧任务留着：任务中心要能看出「这条失败过一次，我又重来了一遍」。
#[tauri::command]
pub async fn launcher_task_retry(state: HostState<'_>, task_id: String) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    if let Some((instance_id, intent)) = tasks::retry_koujou_intent(&host, &task_id)? {
        let host_worker = host.clone();
        return block("launcher_task_retry", move || {
            if intent.manual {
                crate::engine::koujou_install::enqueue_koujou_manual(
                    &host_worker,
                    &instance_id,
                    &intent.resource_id,
                    &intent.link_indices,
                )
            } else {
                crate::engine::koujou_install::enqueue_koujou_install(
                    &host_worker,
                    &instance_id,
                    &intent.resource_id,
                    &intent.link_indices,
                )
            }
        })
        .await;
    }
    let intent = tasks::retry_intent(&host, &task_id)?;
    if intent.kind != "catalogInstall" {
        return Err(internal(format!("不认识的安装意图：{}", intent.kind)));
    }
    catalog::ensure_root(&host.layout)?;
    let page = catalog::page(&host.layout, false).await?;
    let entry = catalog::entry_of(&page, &intent.entry_id)?;
    // 重试按原渠道：开发版失败后掉包成稳定版，玩家会以为自己在测新版本。
    let channel = intent
        .channel
        .clone()
        .unwrap_or_else(|| catalog::CHANNEL_STABLE.to_string());
    let entry = catalog::resolve_channel(&entry, &channel).await?;
    Ok(tasks::enqueue_install(
        &host,
        entry,
        intent.request,
        intent.profile,
        channel,
    ))
}

/* ------------------------------- 选择对话框 ------------------------------- */

/// `launcher_pick_source_root`：原生目录对话框 + **同一命令内**登记来源根批准表。
#[tauri::command]
pub async fn launcher_pick_source_root(
    state: HostState<'_>,
    title: Option<String>,
) -> LauncherResult<Option<String>> {
    let host = state.inner().clone();
    let mut dialog = rfd::AsyncFileDialog::new();
    if let Some(title) = title.as_deref() {
        dialog = dialog.set_title(title);
    }
    let Some(picked) = dialog.pick_folder().await else {
        return Ok(None);
    };
    // 对话框在某些 Windows 版本上直接给 verbatim（`\\?\D:\…`）：先归一成玩家看得懂的写法，
    // 后面所有"是不是网络路径 / 在不在授权范围内"的判断才不会被这个前缀带偏。
    let path = paths::strip_verbatim(&picked.path().to_path_buf());
    block("launcher_pick_source_root", move || {
        let canonical = std::fs::canonicalize(&path).map_err(|err| {
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "选中的目录不可用")
                .detail(format!("{}：{err}", path.display()))
        })?;
        // UNC / 网络盘默认拒绝：远程 exe 启动是另一类风险。注意 canonical 一定是
        // verbatim 形态，判据必须先去前缀，否则本机盘也会被当成网络盘。
        if paths::is_network_path(&canonical) {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceNotApproved,
                "不支持网络路径作为游戏根",
            )
            .detail(paths::strip_verbatim(&canonical).display().to_string()));
        }
        paths::assert_not_reparse(&canonical)?;
        if !canonical.is_dir() {
            return Err(
                LauncherErrorDto::new(ErrorCode::SourceNotApproved, "选中的不是目录")
                    .detail(canonical.display().to_string()),
            );
        }
        host.layout.ensure_root()?;
        // 落盘的是用户看到的那条路径（不是 `\\?\` 形态的 canonical），比较时两侧都规范化
        store::approve_source_root(&host.layout, &path, &now())?;
        Ok(Some(path.to_string_lossy().to_string()))
    })
    .await
}

/// `launcher_pick_write_root`：原生目录对话框 + **同一命令内**登记 shared 写授权。
///
/// 粒度 = **实例 × rootId**：`rootId` 必须在该实例的 `saveRoots` / `contentRoots` 里，
/// 选中的目录必须落在该根的声明落点内（否则 `LAUNCHER_PATH_ESCAPE`）。
#[tauri::command]
pub async fn launcher_pick_write_root(
    state: HostState<'_>,
    instance_id: String,
    root_id: String,
) -> LauncherResult<Option<String>> {
    let host = state.inner().clone();
    let (declared, instance) = {
        let layout = host.layout.clone();
        let instance_id = instance_id.clone();
        let root_id = root_id.clone();
        block("launcher_pick_write_root", move || {
            let instance = store::load_instance(&layout, &instance_id)?;
            let game_root = instance.game_root(&layout)?;
            let spec = instance.root_spec(&root_id).ok_or_else(|| {
                LauncherErrorDto::new(
                    ErrorCode::SourceNotApproved,
                    "实例里没有这个内容根 / 存档根",
                )
                .detail(format!("rootId={root_id}"))
            })?;
            let relative = store::root_spec_relative_path(spec).ok_or_else(|| {
                LauncherErrorDto::new(ErrorCode::SourceNotApproved, "该根缺少 relativePath")
                    .detail(format!("rootId={root_id}"))
            })?;
            let declared = paths::resolve_relative(&game_root, relative)?;
            Ok((declared, instance))
        })
        .await?
    };

    let Some(picked) = rfd::AsyncFileDialog::new()
        .set_title("选择这个根的授权目录")
        .pick_folder()
        .await
    else {
        return Ok(None);
    };
    let path = picked.path().to_path_buf();
    block("launcher_pick_write_root 登记", move || {
        // **授权之前一个字节都不写**：声明根不存在就明确拒绝（等游戏跑过一次再来授权），
        // 而不是先替用户在游戏目录里建目录。
        if !declared.is_dir() {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceNotApproved,
                "这个根对应的目录还不存在，无法授权",
            )
            .detail(declared.display().to_string()));
        }
        // 规范化后必须落在声明根内（组件级，不是字符串前缀）
        paths::assert_inside_existing(&declared, &path)?;
        paths::assert_not_reparse(&path)?;
        store::approve_write_root(&host.layout, &instance.id, &root_id, &path, &now())?;
        Ok(Some(path.to_string_lossy().to_string()))
    })
    .await
}
