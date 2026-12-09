//! 数据目录：盘点、清理、迁移。
//!
//! 迁移的目标路径只来自原生目录对话框，且搬盘与对话框在同一个命令内完成——
//! 前端拿不到「任意写路径」的入口（与 `launcher_pick_source_root` 同一条纪律）。

use std::sync::Arc;

use tauri::State;

use super::block;
use crate::core::error::LauncherResult;
use crate::engine::storage::{self, CleanReportDto, MigrationReportDto, StorageStateDto};
use crate::engine::LauncherHost;

type HostState<'a> = State<'a, Arc<LauncherHost>>;

#[tauri::command]
pub async fn launcher_storage_state(state: HostState<'_>) -> LauncherResult<StorageStateDto> {
    let layout = state.inner().layout.clone();
    block("launcher_storage_state", move || {
        Ok(storage::state(&layout))
    })
    .await
}

/// 清理无主实例目录、无主事务、过期暂存与多余回收站。返回实际释放的字节数。
#[tauri::command]
pub async fn launcher_storage_clean(state: HostState<'_>) -> LauncherResult<CleanReportDto> {
    let host = state.inner().clone();
    block("launcher_storage_clean", move || storage::clean(&host)).await
}

/// 迁移数据根：对话框选目标目录 → 搬顶层条目 → 写指针 → 重启。
///
/// 返回 `None` 表示用户取消；成功时前端通常看不到返回值（进程随即重启）。
#[tauri::command]
pub async fn launcher_storage_migrate(
    app: tauri::AppHandle,
    state: HostState<'_>,
) -> LauncherResult<Option<MigrationReportDto>> {
    let host = state.inner().clone();
    let Some(picked) = rfd::AsyncFileDialog::new()
        .set_title("选择数据目录（实例与基座会存放在这里）")
        .pick_folder()
        .await
    else {
        return Ok(None);
    };
    let target = picked.path().to_path_buf();
    let report = block("launcher_storage_migrate", move || {
        storage::migrate(&host, &target)
    })
    .await?;
    // 给命令回包留一点时间再重启；重启后按新指针加载。
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(700));
        app.restart();
    });
    Ok(Some(report))
}
