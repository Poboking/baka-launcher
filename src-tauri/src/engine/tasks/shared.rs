//! 任务执行共用的小工具：文件枚举、进度合并、并发闸、失败回滚。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};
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
    // 并行目录遍历；被跳过的根目录与 logs/tmp 子树直接剪枝，不白扫。
    let prune = |abs: &Path, rel: &Path| {
        skip_roots
            .iter()
            .any(|root| crate::engine::paths::path_has_prefix(root, abs))
            || skipped_relative(rel)
    };
    crate::core::walk::walk_tree_lenient_pruned(source, &prune)
        .files
        .into_iter()
        .filter(|file| !skipped_relative(&file.relative))
        .map(|file| (file.absolute, file.metadata.len()))
        .collect()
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

/// 给后台任务执行体套一层 panic 兜底：线程里未捕获的 panic 不能把任务永远留在 `running`。
pub(crate) fn guard_worker<F>(
    host: Arc<LauncherHost>,
    fallback: TaskDto,
    work: F,
) -> impl FnOnce() + Send + 'static
where
    F: FnOnce() + Send + 'static,
{
    move || {
        if let Err(payload) = catch_unwind(AssertUnwindSafe(work)) {
            fail_after_panic(&host, fallback, payload.as_ref());
        }
    }
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "未知错误".to_string()
    }
}

/// panic 后把任务落成终态；已经结束的任务（例如成功落盘后才在析构里 panic）不覆盖。
fn fail_after_panic(host: &LauncherHost, fallback: TaskDto, payload: &(dyn std::any::Any + Send)) {
    let panic = panic_text(payload);
    eprintln!(
        "[launcher] 后台任务异常终止 task={} kind={}：{panic}",
        fallback.id, fallback.kind
    );
    let (mut dto, cancel) = {
        let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
        match tasks.get(&fallback.id) {
            Some(slot) => {
                if matches!(
                    slot.dto.state.as_str(),
                    "succeeded" | "failed" | "cancelled"
                ) {
                    return;
                }
                (slot.dto.clone(), slot.cancel.clone())
            }
            None => (fallback.clone(), Arc::new(AtomicBool::new(false))),
        }
    };
    dto.ended_at = Some(iso_now());
    dto.result = None;
    if cancel.load(Ordering::SeqCst) {
        dto.state = "cancelled".to_string();
        dto.error = Some(cancelled());
    } else {
        dto.state = "failed".to_string();
        dto.error = Some(
            internal("后台任务异常终止")
                .detail(format!("{}：{panic}", fallback.kind))
                .with_retryable(true),
        );
    }
    store_task(host, dto);
}

/// 受理或明确拒绝：拒绝时任务落 `failed` 终态，不留在 `queued` 里假装还在排队。
pub(crate) fn launch<F>(host: &Arc<LauncherHost>, task: TaskDto, work: F) -> TaskDto
where
    F: FnOnce() + Send + 'static,
{
    let guarded = guard_worker(Arc::clone(host), task.clone(), work);
    match spawn_task(guarded) {
        Ok(()) => task,
        Err(err) => fail(host, task, err),
    }
}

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
    {
        let _guard = host.manifest_io.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(mut registry) = store::load_registry(&host.layout) {
            if registry.remove(instance_id) {
                let _ = store::save_registry(&host.layout, &mut registry);
            }
        }
    }
    host.emit_instance_change("removed", instance_id);
}
