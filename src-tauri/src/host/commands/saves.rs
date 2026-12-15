//! 存档命令。

use super::*;
use crate::engine::saves;

/* ------------------------------- 存档 ------------------------------- */

#[tauri::command]
pub async fn launcher_save_list(
    state: HostState<'_>,
    instance_id: String,
    offset: Option<u64>,
    limit: Option<u64>,
) -> LauncherResult<SaveListingDto> {
    let host = state.inner().clone();
    block("launcher_save_list", move || {
        saves::list_paged(&host, &instance_id, offset, limit)
    })
    .await
}

#[tauri::command]
pub async fn launcher_save_backups(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<Vec<SaveBackupDto>> {
    let host = state.inner().clone();
    block("launcher_save_backups", move || {
        saves::backups(&host, &instance_id)
    })
    .await
}

#[tauri::command]
pub async fn launcher_save_backup(
    state: HostState<'_>,
    instance_id: String,
    req: SaveBackupRequestDto,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_save_backup", move || {
        saves::backup(&host, &instance_id, req)
    })
    .await
}

/// `launcher_save_adopt_source`：把源目录的存档搬进实例（先留 `pre-restore` 备份）。
#[tauri::command]
pub async fn launcher_save_adopt_source(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<SourceAdoptDto> {
    let host = state.inner().clone();
    block("launcher_save_adopt_source", move || {
        saves::adopt_source_saves(&host, &instance_id)
    })
    .await
}

/// `launcher_save_restore`：宿主内**必然**先自动备份当前（`backupCurrent` 默认 true）。
#[tauri::command]
pub async fn launcher_save_restore(
    state: HostState<'_>,
    instance_id: String,
    backup_id: String,
    opts: Option<RestoreOptionsDto>,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_save_restore", move || {
        saves::restore(&host, &instance_id, &backup_id, opts.unwrap_or_default())
    })
    .await
}

#[tauri::command]
pub async fn launcher_save_delete_backup(
    state: HostState<'_>,
    instance_id: String,
    backup_id: String,
) -> LauncherResult<()> {
    let host = state.inner().clone();
    block("launcher_save_delete_backup", move || {
        saves::delete_backup(&host, &instance_id, &backup_id)
    })
    .await
}

#[tauri::command]
pub async fn launcher_save_import(
    state: HostState<'_>,
    instance_id: String,
    archive_path: String,
) -> LauncherResult<SaveImportPlanDto> {
    let host = state.inner().clone();
    block("launcher_save_import", move || {
        saves::plan_import(&host, &instance_id, &archive_path)
    })
    .await
}

#[tauri::command]
pub async fn launcher_save_apply_import(
    state: HostState<'_>,
    plan_id: String,
    resolutions: Option<Vec<SaveResolutionDto>>,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_save_apply_import", move || {
        saves::apply_import(&host, &plan_id, resolutions)
    })
    .await
}

/// `launcher_save_export`：原生保存对话框 + **同一命令内写 ZIP**（对话框即授权）。
#[tauri::command]
pub async fn launcher_save_export(
    state: HostState<'_>,
    instance_id: String,
    req: SaveExportRequestDto,
) -> LauncherResult<Option<String>> {
    let host = state.inner().clone();
    let suggested = {
        let host = host.clone();
        let instance_id = instance_id.clone();
        block("launcher_save_export 命名", move || {
            Ok(saves::suggested_export_name(&host, &instance_id))
        })
        .await?
    };
    let Some(picked) = rfd::AsyncFileDialog::new()
        .set_title("导出存档备份")
        .set_file_name(&suggested)
        .add_filter("ZIP 压缩包", &["zip"])
        .save_file()
        .await
    else {
        return Ok(None);
    };
    let path = picked.path().to_path_buf();
    block("launcher_save_export 写入", move || {
        saves::export_to(&host, &instance_id, req, &path)?;
        Ok(Some(path.to_string_lossy().to_string()))
    })
    .await
}
