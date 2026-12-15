//! 内容包命令。

use super::*;
use crate::engine::content;

/* ------------------------------- 内容包 ------------------------------- */

/// `launcher_pick_archive`：原生文件对话框，**只选不读不写**（§7.2）。
///
/// 返回的路径随后作为 `archivePath` 传给 `content_plan` / `save_import`——那是"输入件"，
/// 不是"写落点"；写落点仍然全部由 `paths::LauncherLayout` 拼。
#[tauri::command]
pub async fn launcher_pick_archive(title: Option<String>) -> LauncherResult<Option<String>> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(title.unwrap_or_else(|| "选择压缩包".to_string()))
        .add_filter("ZIP 压缩包", &["zip"]);
    let Some(picked) = dialog.pick_file().await else {
        return Ok(None);
    };
    // 原生对话框可能直接给 `\\?\D:\…`：归一成 DOS 形态再交给前端，
    // 否则这条路径会原样回传、落进计划文件与"技术详情"里，玩家看到的就是怪前缀。
    Ok(Some(
        crate::engine::paths::strip_verbatim(&picked.path().to_path_buf())
            .to_string_lossy()
            .to_string(),
    ))
}

#[tauri::command]
pub async fn launcher_content_list(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<Vec<InstalledContentDto>> {
    let host = state.inner().clone();
    block("launcher_content_list", move || {
        let packs = content::list(&host, &instance_id)?;
        // 列表只回摘要：manifest.files（sha256+size）与 ownedFiles 是包明细，
        // 300 包 ×20 文件实测 1.24 MB；明细清空，文件数/总字节走 fileCount/totalBytes。
        // 卸载时后端以 ownership 为权威，不依赖列表回传的文件快照。
        Ok(packs
            .into_iter()
            .map(|mut pack| {
                pack.manifest.files.clear();
                pack.owned_files.clear();
                pack
            })
            .collect())
    })
    .await
}

/* ------------------------------- 内容 ------------------------------- */

/// `launcher_content_plan({ instanceId, archivePath, opts })`：解到暂存 + 出计划，**不写游戏根**。
#[tauri::command]
pub async fn launcher_content_plan(
    state: HostState<'_>,
    instance_id: String,
    archive_path: String,
    opts: Option<PlanOptionsDto>,
) -> LauncherResult<ContentPlanDto> {
    let host = state.inner().clone();
    block("launcher_content_plan", move || {
        let limits = opts.and_then(|opts| opts.limits);
        content::plan(&host, &instance_id, &archive_path, limits)
    })
    .await
}

#[tauri::command]
pub async fn launcher_content_apply(
    state: HostState<'_>,
    plan_id: String,
    resolutions: Option<Vec<ResolutionDto>>,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_content_apply", move || {
        content::apply(&host, &plan_id, resolutions)
    })
    .await
}

/// `launcher_content_uninstall`：`files` = TS 侧算出的「本包独占」快照；ownership 仍是权威。
#[tauri::command]
pub async fn launcher_content_uninstall(
    state: HostState<'_>,
    instance_id: String,
    pack_id: String,
    files: Option<Vec<FileRefDto>>,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_content_uninstall", move || {
        content::uninstall(&host, &instance_id, &pack_id, files)
    })
    .await
}

#[tauri::command]
pub async fn launcher_content_set_enabled(
    state: HostState<'_>,
    instance_id: String,
    pack_id: String,
    enabled: bool,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_content_set_enabled", move || {
        content::set_enabled(&host, &instance_id, &pack_id, enabled)
    })
    .await
}

#[tauri::command]
pub async fn launcher_content_set_order(
    state: HostState<'_>,
    instance_id: String,
    pack_ids: Vec<String>,
) -> LauncherResult<()> {
    let host = state.inner().clone();
    block("launcher_content_set_order", move || {
        content::set_order(&host, &instance_id, &pack_ids)
    })
    .await
}

#[tauri::command]
pub async fn launcher_content_diagnose(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<DiagnosisDto> {
    let host = state.inner().clone();
    block("launcher_content_diagnose", move || {
        content::diagnose(&host, &instance_id)
    })
    .await
}
