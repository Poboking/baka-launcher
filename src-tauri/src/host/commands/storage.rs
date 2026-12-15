//! 数据目录：盘点、清理、迁移。
//!
//! 迁移的目标路径只来自原生目录对话框，且搬盘与对话框在同一个命令内完成——
//! 前端拿不到「任意写路径」的入口（与 `launcher_pick_source_root` 同一条纪律）。
//!
//! 搬迁本身是后台任务：5 GB 跨卷复制不能占着命令线程，也不能让玩家只看到
//! 一个「迁移中…」的按钮。进度走 `baka:launcher-task`，任务中心直接复用。

use std::sync::Arc;
use std::time::{Duration, Instant};

use tauri::State;

use super::block;
use crate::core::error::LauncherResult;
use crate::engine::storage::{self, CleanReportDto, StorageMetaDto, StorageStateDto};
use crate::engine::tasks::{self, TaskDto};
use crate::engine::{sched, LauncherHost};

type HostState<'a> = State<'a, Arc<LauncherHost>>;

#[tauri::command]
pub async fn launcher_storage_state(state: HostState<'_>) -> LauncherResult<StorageStateDto> {
    let layout = state.inner().layout.clone();
    block("launcher_storage_state", move || {
        Ok(storage::state(&layout))
    })
    .await
}

/// 首屏存储条元数据：O(1) 读指针与恢复结论，不做全树扫描；占用统计走显式 `launcher_storage_state`。
#[tauri::command]
pub async fn launcher_storage_meta(state: HostState<'_>) -> LauncherResult<StorageMetaDto> {
    let layout = state.inner().layout.clone();
    block("launcher_storage_meta", move || {
        Ok(storage::meta(&layout))
    })
    .await
}

/// 清理无主实例目录、无主事务、过期暂存与多余回收站。返回实际释放的字节数。
#[tauri::command]
pub async fn launcher_storage_clean(state: HostState<'_>) -> LauncherResult<CleanReportDto> {
    let host = state.inner().clone();
    // 与迁移同一把闸：搬盘途中清孤儿目录，等于在别人脚下抽地板。
    storage::ensure_idle(&host)?;
    block("launcher_storage_clean", move || storage::clean(&host)).await
}

/// 迁移数据根：对话框选目标目录 → 登记后台任务 → 搬顶层条目 → 写指针 → 重启。
///
/// 返回 `None` 表示用户取消；成功入队时返回任务快照，前端通常看不到终态
/// （迁移完成 700 ms 后进程重启）。
#[tauri::command]
pub async fn launcher_storage_migrate(
    app: tauri::AppHandle,
    state: HostState<'_>,
) -> LauncherResult<Option<TaskDto>> {
    let host = state.inner().clone();
    // 对话框之前先拒绝：已经有游戏/任务在跑时，不该让玩家选完目录才告诉他不行。
    storage::ensure_idle(&host)?;
    let Some(picked) = rfd::AsyncFileDialog::new()
        .set_title("选择数据目录（实例与基座会存放在这里）")
        .pick_folder()
        .await
    else {
        return Ok(None);
    };
    let target = picked.path().to_path_buf();
    // 对话框可能开了几分钟：玩家在这期间启动了游戏，仍然要在入队前拒绝。
    storage::ensure_idle(&host)?;
    let (task, _cancel) = tasks::enqueue_uncancellable(&host, None, "storage-migrate");
    let task_id = task.id.clone();
    let worker_host = host.clone();
    let worker_task = task.clone();
    match sched::submit(sched::Lane::Io, sched::Priority::UserVisible, move || {
        run_migration(worker_host, worker_task, task_id, target, app)
    }) {
        Ok(()) => Ok(Some(task)),
        Err(err) => Ok(Some(tasks::fail(&host, task, err))),
    }
}

fn run_migration(
    host: Arc<LauncherHost>,
    mut dto: TaskDto,
    task_id: String,
    target: std::path::PathBuf,
    app: tauri::AppHandle,
) {
    dto.state = "running".to_string();
    dto.started_at = Some(crate::engine::iso_now());
    if let Err(err) = storage::ensure_idle_except(&host, Some(&task_id)) {
        tasks::fail(&host, dto, err);
        return;
    }

    let mut last = Instant::now() - Duration::from_secs(1);
    let result = storage::migrate(&host, &target, |done, total| {
        // 10 Hz 是契约上限；跨卷复制按文件回调，不能每个文件都发一次 IPC。
        if done < total && last.elapsed() < Duration::from_millis(100) {
            return;
        }
        last = Instant::now();
        tasks::report_progress(&host, &mut dto, done, total, "正在迁移数据目录");
    });

    match result {
        Ok(report) => {
            let payload = serde_json::json!({
                "dataRoot": report.data_root,
                "bytes": report.bytes,
                "files": report.files,
                "entries": report.entries,
            });
            tasks::succeed(&host, dto, payload, "迁移完成，正在重启");
            // 给终态事件与命令回包留一点时间；重启后按新指针加载。
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(700));
                // 标记重启子进程：单实例层据此等待旧实例释放互斥体，避免重启竞争被判 Secondary 退出。
                std::env::set_var("BAKA_RESTART", "1");
                app.restart();
            });
        }
        Err(err) => {
            tasks::fail(&host, dto, err);
        }
    }
}
