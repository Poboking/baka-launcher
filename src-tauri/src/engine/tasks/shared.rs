//! 任务执行共用的小工具：文件枚举、进度合并、并发闸、失败回滚。

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use walkdir::WalkDir;

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::{iso_now, LauncherHost};

use super::*;

pub(crate) fn skipped_relative(rel: &Path) -> bool {
    for component in rel.components() {
        let name = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "logs" | "tmp" | "staging" | "backups" | ".git"
        ) {
            return true;
        }
    }
    rel.extension()
        .map(|ext| ext.to_string_lossy().eq_ignore_ascii_case("log"))
        .unwrap_or(false)
}

/// 源根下的文件清单（大小，字节）。符号链接不跟随（`follow_links(false)`）。
pub(crate) fn collect_files(source: &Path, skip_roots: &[PathBuf]) -> Vec<(PathBuf, u64)> {
    let mut files = Vec::new();
    for entry in WalkDir::new(source).follow_links(false) {
        let Ok(entry) = entry else {
            continue;
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path().to_path_buf();
        if skip_roots
            .iter()
            .any(|root| crate::engine::paths::path_has_prefix(root, &path))
        {
            continue;
        }
        let Ok(rel) = path.strip_prefix(source) else {
            continue;
        };
        if skipped_relative(rel) {
            continue;
        }
        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        files.push((path, size));
    }
    files
}

pub(crate) fn update_progress(
    host: &LauncherHost,
    dto: &mut TaskDto,
    done: u64,
    total: u64,
    message: &str,
    message_key: &str,
) -> bool {
    dto.progress = Some(TaskProgressDto {
        done,
        total,
        unit: "bytes".to_string(),
        message: message.to_string(),
        message_key: message_key.to_string(),
    });
    let mut tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = tasks.get_mut(&dto.id) else {
        return false;
    };
    slot.dto.progress = dto.progress.clone();
    // 状态必须跟着进度一起走：只同步 progress 会让界面显示「排队中 6%」——
    // worker 早就把本地 dto 改成 running 了，任务表里却还停在 queued。
    // 只往前推一格（queued → running）；已经 cancelled 的不许被本地快照盖回去。
    if slot.dto.state == "queued" {
        slot.dto.state = dto.state.clone();
        slot.dto.started_at = dto.started_at.clone();
    }
    // 10 Hz 合并：进度条看不出 100 Hz 与 10 Hz 的区别，事件风暴却会卡住 UI 线程。
    let now = Instant::now();
    if now.duration_since(slot.last_emit).as_millis() < PROGRESS_INTERVAL_MS {
        return false;
    }
    slot.last_emit = now;
    drop(tasks);
    emit_task(host, dto);
    true
}

/// 后台执行体统一进并发闸（`sched`）：线程交给 Tauri 的阻塞池，同时进行数由闸控。
pub(crate) fn spawn_task<F>(work: F) -> LauncherResult<()>
where
    F: FnOnce() + Send + 'static,
{
    sched::submit(Lane::Io, Priority::UserVisible, work)
}

/// 受理或明确拒绝：拒绝时任务落 `failed` 终态，不留在 `queued` 里假装还在排队。
pub(crate) fn launch<F>(host: &Arc<LauncherHost>, task: TaskDto, work: F) -> TaskDto
where
    F: FnOnce() + Send + 'static,
{
    match spawn_task(work) {
        Ok(()) => task,
        Err(err) => fail(host, task, err),
    }
}

/// 起一个"把 `source` 抄进 `dest`"的任务。`dest` 只由 `paths::LauncherLayout` 拼。
pub(crate) fn cleanup_install_staging(host: &LauncherHost, path: Option<&Path>) {
    let Some(path) = path else {
        return;
    };
    if let Err(err) = install::cleanup_staging(&host.layout, path) {
        // 暂存残留不影响实例可用性，留给启动 GC；不把已成功的任务翻成失败。
        eprintln!(
            "[launcher] 清理安装暂存失败：{}",
            err.detail.unwrap_or(err.message)
        );
    }
}

pub(crate) fn finish_install_error(
    host: &LauncherHost,
    mut dto: TaskDto,
    err: LauncherErrorDto,
    cancel: &AtomicBool,
    staging: Option<&Path>,
) {
    if cancel.load(Ordering::SeqCst) {
        if let Some(path) = staging {
            cleanup_install_staging(host, Some(path));
        }
    }
    dto.ended_at = Some(iso_now());
    if cancel.load(Ordering::SeqCst) {
        dto.state = "cancelled".to_string();
        dto.progress = Some(TaskProgressDto {
            done: 0,
            total: 0,
            unit: "files".to_string(),
            message: "已取消，安装暂存已清理".to_string(),
            message_key: "installCancelled".to_string(),
        });
    } else {
        dto.state = "failed".to_string();
        dto.error = Some(err);
    }
    store_task(host, dto);
}

pub(crate) fn cancelled() -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消")
}

pub(crate) fn report_bounded_progress(
    host: &LauncherHost,
    task: &Mutex<TaskDto>,
    last: &Mutex<std::time::Instant>,
    done: u64,
    total: u64,
    message_key: &str,
    message: &str,
) {
    let now = std::time::Instant::now();
    {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        if now.duration_since(*last).as_millis() < 100 {
            return;
        }
        *last = now;
    }
    let snapshot = {
        let mut task = task.lock().unwrap_or_else(|e| e.into_inner());
        task.progress = Some(TaskProgressDto {
            done,
            total,
            unit: "bytes".to_string(),
            message: message.to_string(),
            message_key: message_key.to_string(),
        });
        task.clone()
    };
    store_task(host, snapshot);
}

pub(crate) fn rollback_instance(host: &LauncherHost, instance_id: &str) {
    if let Ok(root) = host.layout.instance_root(instance_id) {
        if root.exists() {
            // 删前再确认一次落点在 instances/ 下（防拼错把别处删了）
            if crate::engine::paths::path_has_prefix(&host.layout.instances_dir(), &root) {
                let _ = std::fs::remove_dir_all(&root);
            }
        }
    }
    if let Ok(mut registry) = store::load_registry(&host.layout) {
        if registry.remove(instance_id) {
            let _ = store::save_registry(&host.layout, &mut registry);
        }
    }
    host.emit_instance_change("removed", instance_id);
}

/* ═══════════════════════ 同步任务（内容包 / 存档，L3b） ═══════════════════════ */
