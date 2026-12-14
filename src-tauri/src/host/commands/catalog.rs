//! catalog / 原生选择对话框命令。

use super::*;
use crate::engine::catalog;

/* ------------------------------- 目录清单 ------------------------------- */

/// `launcher_catalog_touhou`：东方向 wiki 清单（有缓存先用缓存，`force` 才联网）。
#[tauri::command]
pub async fn launcher_catalog_touhou(
    state: HostState<'_>,
    force: Option<bool>,
) -> LauncherResult<CatalogPageDto> {
    let host = state.inner().clone();
    catalog::ensure_root(&host.layout)?;
    catalog::page(&host.layout, force.unwrap_or(false)).await
}

/// `launcher_catalog_install`：把清单条目变成在线安装任务。
///
/// 只接受清单里的 `entryId`，不接受前端拼出来的下载地址；URL/SHA-1 都从缓存清单取。
#[tauri::command]
pub async fn launcher_catalog_install(
    state: HostState<'_>,
    entry_id: String,
    request: CreateInstanceRequest,
    profile: LaunchProfileDto,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    catalog::ensure_root(&host.layout)?;
    let page = catalog::page(&host.layout, false).await?;
    let entry = catalog::entry_of(&page, &entry_id)?;
    Ok(tasks::enqueue_install(&host, entry, request, profile))
}

/// `launcher_task_retry`：按**当时的意图**重放一条失败的安装。
///
/// 意图里只有条目 id 与 adapter 编好的 `request`/`profile`，没有下载地址：
/// 地址继续从清单取（§1.5）；清单里已经没有这条时，这里给出的就是「清单中没有这个游戏」，
/// 而不是把玩家扔进一条永远下不完的任务。
///
/// 旧任务留着：任务中心要能看出「这条失败过一次，我又重来了一遍」。
#[tauri::command]
pub async fn launcher_task_retry(
    state: HostState<'_>,
    task_id: String,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    let intent = tasks::retry_intent(&host, &task_id)?;
    if intent.kind != "catalogInstall" {
        return Err(internal(format!("不认识的安装意图：{}", intent.kind)));
    }
    catalog::ensure_root(&host.layout)?;
    let page = catalog::page(&host.layout, false).await?;
    let entry = catalog::entry_of(&page, &intent.entry_id)?;
    Ok(tasks::enqueue_install(
        &host,
        entry,
        intent.request,
        intent.profile,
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
    let path = picked.path().to_path_buf();
    block("launcher_pick_source_root", move || {
        let canonical = std::fs::canonicalize(&path).map_err(|err| {
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "选中的目录不可用")
                .detail(format!("{}：{err}", path.display()))
        })?;
        // UNC / 网络盘默认拒绝：远程 exe 启动是另一类风险
        if is_unc(&canonical) {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceNotApproved,
                "不支持网络路径作为游戏根",
            )
            .detail(canonical.display().to_string()));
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
