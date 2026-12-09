//! 后台任务：P0 只有实例复制 / 复制实例（`enqueue_copy`，异步 + 可取消）；
//! 内容包与存档的操作走**同步任务**（`begin` / `succeed` / `fail` / `cancel_task`）——
//! §7.2 那些命令要返回终态 `LauncherTask` 快照（TS 会立刻读 `result.backupId`），
//! 但取消语义照旧：`launcher_task_cancel` 置同一条槽的标志，执行体在自己的检查点上收工。
//!
//! 任务的存在理由：`copy` 档实例要把整棵游戏目录抄进 `instances/{id}/game/`，几 GB 的
//! 复制不能占着命令线程，也不能让"创建实例"这个动作看起来卡死。于是：
//! - `launcher_instance_create` 同步建清单（`state=preparing`）并**立即返回任务**；
//! - 工作线程按文件复制、每 100 ms 报一次进度、任意时刻可取消；
//! - 成功 → `state=ready`；失败 / 取消 → **删掉整个实例目录并从注册表摘除**（不留半成品）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use walkdir::WalkDir;

use super::catalog::CatalogEntryDto;
use super::sched::{self, Lane, Priority};
use super::store;
use super::{base, download, install, overlay, process, trust};
use super::{iso_now, LauncherHost, EVENT_TASK};
use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};

/// 任务进度（`LauncherTask.progress` 同形）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TaskProgressDto {
    pub done: u64,
    pub total: u64,
    pub unit: String,
    pub message: String,
    /// 玩家可见文案的稳定键；`message` 只作日志/兼容，不直接展示。
    pub message_key: String,
}

/// 任务（`LauncherTask` 同形）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDto {
    pub id: String,
    pub kind: String,
    pub instance_id: Option<String>,
    pub state: String,
    pub progress: Option<TaskProgressDto>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub error: Option<LauncherErrorDto>,
    pub result: Option<Value>,
    pub cancellable: bool,
}

pub struct TaskSlot {
    pub dto: TaskDto,
    pub cancel: Arc<AtomicBool>,
    /// 上次广播进度的时刻（10 Hz 合并用；不落盘、不序列化）。
    pub last_emit: Instant,
}

/// 进度事件的合并间隔（契约：≥100 ms）。
const PROGRESS_INTERVAL_MS: u128 = 100;

/// 终态任务留多少条（够玩家回看上一次装了什么，也不让文件长起来）。
const HISTORY_KEEP: usize = 40;
const HISTORY_FILE: &str = "task-history.json";

fn history_path(layout: &super::paths::LauncherLayout) -> std::path::PathBuf {
    layout.root().join(HISTORY_FILE)
}

/// 只记终态：正在跑的任务不落盘，重启后也就不会被「复活」成永远 running。
fn record_history(host: &LauncherHost, task: &TaskDto) {
    if !matches!(task.state.as_str(), "succeeded" | "failed" | "cancelled") {
        return;
    }
    let path = history_path(&host.layout);
    let mut items = super::store::read_json::<Vec<TaskDto>>(&path, "任务历史")
        .ok()
        .flatten()
        .unwrap_or_default();
    items.retain(|item| item.id != task.id);
    items.push(task.clone());
    items.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
    items.truncate(HISTORY_KEEP);
    // 历史是给人看的小账本，写不出来不该把任务本身弄失败。
    if let Err(err) = super::store::write_json(&path, &items) {
        eprintln!("[launcher] 任务历史写不进去：{}", err.message);
    }
}

/// 启动时把上轮的终态任务接回任务中心（不动 `queued`/`running`）。
pub fn load_history(host: &LauncherHost) {
    let path = history_path(&host.layout);
    let Ok(Some(items)) = super::store::read_json::<Vec<TaskDto>>(&path, "任务历史") else {
        return;
    };
    let mut tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
    for dto in items {
        if !matches!(dto.state.as_str(), "succeeded" | "failed" | "cancelled") {
            continue;
        }
        tasks.entry(dto.id.clone()).or_insert(TaskSlot {
            dto,
            cancel: Arc::new(AtomicBool::new(false)),
            last_emit: Instant::now(),
        });
    }
}

pub fn new_task_id(host: &LauncherHost) -> String {
    format!(
        "task-{}-{}-{:04}",
        super::session_stamp(),
        std::process::id(),
        host.next_seq()
    )
}

fn emit_task(host: &LauncherHost, task: &TaskDto) {
    host.emit_event(EVENT_TASK, json!({ "task": task }));
}

/// 存并广播（任务表的唯一写入口）。
fn store_task(host: &LauncherHost, task: TaskDto) {
    let cancel = host
        .tasks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&task.id)
        .map(|slot| slot.cancel.clone())
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    host.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(
        task.id.clone(),
        TaskSlot {
            dto: task.clone(),
            cancel,
            last_emit: Instant::now(),
        },
    );
    emit_task(host, &task);
    record_history(host, &task);
}

/// 清掉已经结束的记录：任务中心和盘上的账本一起摘，正在跑的一个不动。
///
/// 返回清掉几条；没东西可清也返回 0，不当错误。
pub fn clear_finished(host: &LauncherHost) -> usize {
    let mut tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let before = tasks.len();
    tasks.retain(|_, slot| {
        !matches!(
            slot.dto.state.as_str(),
            "succeeded" | "failed" | "cancelled"
        )
    });
    let removed = before - tasks.len();
    let remaining: Vec<TaskDto> = tasks.values().map(|slot| slot.dto.clone()).collect();
    drop(tasks);
    if removed > 0 {
        let path = history_path(&host.layout);
        // 写盘失败只丢这一次清理，不把玩家挡在界面上。
        if let Err(err) = super::store::write_json(&path, &remaining) {
            eprintln!("[launcher] 任务历史清不掉：{}", err.message);
        }
    }
    removed
}

pub fn list(host: &LauncherHost) -> Vec<TaskDto> {
    let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<TaskDto> = tasks.values().map(|slot| slot.dto.clone()).collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
    out
}

/// 取消：只置标记，**回滚由任务自己完成**（契约 §7.2）。终态任务不报错（幂等）。
pub fn cancel(host: &LauncherHost, task_id: &str) -> LauncherResult<()> {
    let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = tasks.get(task_id) else {
        return Err(
            LauncherErrorDto::new(crate::core::error::ErrorCode::Internal, "找不到这个任务")
                .detail(format!("taskId={task_id}")),
        );
    };
    if matches!(
        slot.dto.state.as_str(),
        "succeeded" | "failed" | "cancelled"
    ) {
        return Ok(());
    }
    slot.cancel.store(true, Ordering::SeqCst);
    Ok(())
}

fn skipped_relative(rel: &Path) -> bool {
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
fn collect_files(source: &Path, skip_roots: &[PathBuf]) -> Vec<(PathBuf, u64)> {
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
            .any(|root| super::paths::path_has_prefix(root, &path))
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

fn update_progress(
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
fn spawn_task<F>(work: F) -> LauncherResult<()>
where
    F: FnOnce() + Send + 'static,
{
    sched::submit(Lane::Io, Priority::UserVisible, work)
}

/// 受理或明确拒绝：拒绝时任务落 `failed` 终态，不留在 `queued` 里假装还在排队。
fn launch<F>(host: &Arc<LauncherHost>, task: TaskDto, work: F) -> TaskDto
where
    F: FnOnce() + Send + 'static,
{
    match spawn_task(work) {
        Ok(()) => task,
        Err(err) => fail(host, task, err),
    }
}

/// 起一个"把 `source` 抄进 `dest`"的任务。`dest` 只由 `paths::LauncherLayout` 拼。
pub fn enqueue_copy(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    kind: &'static str,
    source: PathBuf,
    dest: PathBuf,
    skip_roots: Vec<PathBuf>,
) -> TaskDto {
    let task = TaskDto {
        id: new_task_id(host),
        kind: kind.to_string(),
        instance_id: Some(instance_id.to_string()),
        state: "queued".to_string(),
        progress: None,
        created_at: iso_now(),
        started_at: None,
        ended_at: None,
        error: None,
        result: None,
        cancellable: true,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    host.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(
        task.id.clone(),
        TaskSlot {
            dto: task.clone(),
            cancel: cancel.clone(),
            last_emit: Instant::now(),
        },
    );
    emit_task(host, &task);

    let host_worker = host.clone();
    let task_id = task.id.clone();
    let instance_worker = instance_id.to_string();
    launch(host, task, move || {
        run_copy(
            host_worker,
            task_id,
            instance_worker,
            source,
            dest,
            skip_roots,
            cancel,
        )
    })
}

/// 起一个「导入基座 → 物化 overlay → 登记可执行文件」的后台任务。
///
/// 建实例命令只落 `state=preparing` 的清单并立即返回任务，不让 600 MB / 1.6 万文件的
/// 复制与硬链接占住 IPC 线程；失败/取消同时删实例与刚建的基座，不留半成品。
pub fn enqueue_overlay(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    game_id: &str,
    base_id: &str,
    source: PathBuf,
    skip_roots: Vec<PathBuf>,
    adopt_saves: bool,
    cleanup_staging: Option<PathBuf>,
) -> TaskDto {
    let task = TaskDto {
        id: new_task_id(host),
        kind: "instance-overlay".to_string(),
        instance_id: Some(instance_id.to_string()),
        state: "queued".to_string(),
        progress: None,
        created_at: iso_now(),
        started_at: None,
        ended_at: None,
        error: None,
        result: None,
        cancellable: true,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    host.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(
        task.id.clone(),
        TaskSlot {
            dto: task.clone(),
            cancel: cancel.clone(),
            last_emit: Instant::now(),
        },
    );
    emit_task(host, &task);

    let host_worker = host.clone();
    let task_id = task.id.clone();
    let instance_worker = instance_id.to_string();
    let game_worker = game_id.to_string();
    let base_worker = base_id.to_string();
    launch(host, task, move || {
        run_overlay(
            host_worker,
            task_id,
            instance_worker,
            game_worker,
            base_worker,
            source,
            skip_roots,
            adopt_saves,
            cancel,
            cleanup_staging,
        )
    })
}

/// 起一个「复制实例」的后台任务。
///
/// 复制要铺一整棵 overlay（16k 硬链接）再搬一遍实例自有文件，真机上是几十秒；
/// 占着 IPC 线程只会让按钮灰着、玩家不知道在等什么。失败/取消都把_dir 收干净，
/// **基座不删**（那是跟别的实例共用的只读目录）。
pub fn enqueue_duplicate(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    spec: crate::engine::instance::DuplicateSpec,
) -> TaskDto {
    let task = TaskDto {
        id: new_task_id(host),
        kind: "instance-duplicate".to_string(),
        instance_id: Some(instance_id.to_string()),
        state: "queued".to_string(),
        progress: None,
        created_at: iso_now(),
        started_at: None,
        ended_at: None,
        error: None,
        result: None,
        cancellable: true,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    host.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(
        task.id.clone(),
        TaskSlot {
            dto: task.clone(),
            cancel: cancel.clone(),
            last_emit: Instant::now(),
        },
    );
    emit_task(host, &task);

    let host_worker = host.clone();
    let task_id = task.id.clone();
    let instance_worker = instance_id.to_string();
    launch(host, task, move || {
        run_duplicate(host_worker, task_id, instance_worker, spec, cancel)
    })
}

fn run_duplicate(
    host: Arc<LauncherHost>,
    task_id: String,
    instance_id: String,
    spec: crate::engine::instance::DuplicateSpec,
    cancel: Arc<AtomicBool>,
) {
    let mut dto = {
        let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
        match tasks.get(&task_id) {
            Some(slot) => slot.dto.clone(),
            None => return,
        }
    };
    dto.state = "running".to_string();
    dto.started_at = Some(iso_now());
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total: 0,
        unit: "files".to_string(),
        message: "正在复制实例".to_string(),
        message_key: "duplicateLinking".to_string(),
    });
    store_task(&host, dto.clone());

    // 阶段推进：进度条不知道总文件数，所以只报「在做什么」，不报假百分比。
    let progress_host = host.clone();
    let progress_task = Arc::new(Mutex::new(dto.clone()));
    let phase = |key: &str, message: &str| {
        let snapshot = {
            let mut task = progress_task.lock().unwrap_or_else(|e| e.into_inner());
            task.progress = Some(TaskProgressDto {
                done: 0,
                total: 0,
                unit: "files".to_string(),
                message: message.to_string(),
                message_key: key.to_string(),
            });
            task.clone()
        };
        store_task(&progress_host, snapshot);
    };
    let cancel_flag = cancel.clone();
    let result = crate::engine::instance::finish_duplicate(
        &host,
        &instance_id,
        &spec,
        phase,
        move || cancel_flag.load(Ordering::SeqCst),
    );

    match result {
        Ok(()) => {
            dto.state = "succeeded".to_string();
            dto.ended_at = Some(iso_now());
            dto.progress = Some(TaskProgressDto {
                done: 1,
                total: 1,
                unit: "files".to_string(),
                message: "复制完成".to_string(),
                message_key: "duplicateDone".to_string(),
            });
            store_task(&host, dto);
        }
        Err(err) => {
            // 副本目录 + 索引条目一起收；基座留着给源实例用。
            crate::engine::instance::discard_duplicate(&host.layout, &instance_id);
            dto.ended_at = Some(iso_now());
            if cancel.load(Ordering::SeqCst) {
                dto.state = "cancelled".to_string();
                dto.progress = Some(TaskProgressDto {
                    done: 0,
                    total: 0,
                    unit: "files".to_string(),
                    message: "已取消，副本已清理".to_string(),
                    message_key: "duplicateCancelled".to_string(),
                });
            } else {
                dto.state = "failed".to_string();
                dto.error = Some(err);
            }
            store_task(&host, dto);
            host.emit_instance_change("removed", &instance_id);
        }
    }
}

/// 起一个「切换实例基座版本」的后台任务。
///
/// 切换要重建整棵 overlay（16k 硬链接约 7s），不能占着 IPC 线程；事务保证失败可回滚，
/// 任务只负责进度与终态，不提供取消（回滚比中断更安全）。
pub fn enqueue_base_switch(host: &Arc<LauncherHost>, instance_id: &str, base_id: &str) -> TaskDto {
    let task = TaskDto {
        id: new_task_id(host),
        kind: "base-switch".to_string(),
        instance_id: Some(instance_id.to_string()),
        state: "queued".to_string(),
        progress: None,
        created_at: iso_now(),
        started_at: None,
        ended_at: None,
        error: None,
        result: None,
        cancellable: false,
    };
    host.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(
        task.id.clone(),
        TaskSlot {
            dto: task.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            last_emit: Instant::now(),
        },
    );
    emit_task(host, &task);

    let host_worker = host.clone();
    let task_id = task.id.clone();
    let instance_worker = instance_id.to_string();
    let base_worker = base_id.to_string();
    launch(host, task, move || {
        run_base_switch(host_worker, task_id, instance_worker, base_worker)
    })
}

fn run_base_switch(host: Arc<LauncherHost>, task_id: String, instance_id: String, base_id: String) {
    let mut dto = {
        let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
        match tasks.get(&task_id) {
            Some(slot) => slot.dto.clone(),
            None => return,
        }
    };
    dto.state = "running".to_string();
    dto.started_at = Some(iso_now());
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total: 0,
        unit: "files".to_string(),
        message: "正在切换版本".to_string(),
        message_key: "baseSwitching".to_string(),
    });
    store_task(&host, dto.clone());

    let progress_task = Arc::new(Mutex::new(dto.clone()));
    let progress_last = Mutex::new(std::time::Instant::now());
    let progress_host = host.clone();
    let progress = |done: u64, total: u64| {
        let now = std::time::Instant::now();
        {
            let mut last = progress_last.lock().unwrap_or_else(|e| e.into_inner());
            if now.duration_since(*last).as_millis() < PROGRESS_INTERVAL_MS {
                return;
            }
            *last = now;
        }
        let snapshot = {
            let mut task = progress_task.lock().unwrap_or_else(|e| e.into_inner());
            task.progress = Some(TaskProgressDto {
                done,
                total,
                unit: "files".to_string(),
                message: "正在重建实例文件".to_string(),
                message_key: "baseSwitching".to_string(),
            });
            task.clone()
        };
        store_task(&progress_host, snapshot);
    };

    match super::rollback::switch_base_with_progress(&host, &instance_id, &base_id, Some(&progress))
    {
        Ok(instance) => {
            dto.state = "succeeded".to_string();
            dto.ended_at = Some(iso_now());
            dto.progress = Some(TaskProgressDto {
                done: 1,
                total: 1,
                unit: "files".to_string(),
                message: "版本已切换".to_string(),
                message_key: "baseSwitchDone".to_string(),
            });
            dto.result = Some(json!({
                "instanceId": instance.id,
                "baseId": instance.base_id,
            }));
            store_task(&host, dto);
            host.emit_instance_change("updated", &instance_id);
        }
        Err(err) => {
            dto.state = "failed".to_string();
            dto.ended_at = Some(iso_now());
            dto.error = Some(err);
            store_task(&host, dto);
        }
    }
}

/// 修复一个 `incomplete` 实例：上次准备被打断，没有线程能替它收尾。
///
/// 走任务中心而不是直接同步做：可能要按基座重建一两万个文件。
pub fn enqueue_repair(host: &Arc<LauncherHost>, instance_id: &str) -> TaskDto {
    let task = TaskDto {
        id: new_task_id(host),
        kind: "instance-repair".to_string(),
        instance_id: Some(instance_id.to_string()),
        state: "queued".to_string(),
        progress: None,
        created_at: iso_now(),
        started_at: None,
        ended_at: None,
        error: None,
        result: None,
        cancellable: false,
    };
    host.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(
        task.id.clone(),
        TaskSlot {
            dto: task.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            last_emit: Instant::now(),
        },
    );
    emit_task(host, &task);

    let host_worker = host.clone();
    let task_id = task.id.clone();
    let instance_worker = instance_id.to_string();
    launch(host, task, move || {
        run_repair(host_worker, task_id, instance_worker)
    })
}

fn run_repair(host: Arc<LauncherHost>, task_id: String, instance_id: String) {
    let mut dto = {
        let tasks = host.tasks.lock().unwrap_or_else(|poison| poison.into_inner());
        match tasks.get(&task_id) {
            Some(slot) => slot.dto.clone(),
            None => return,
        }
    };
    dto.state = "running".to_string();
    dto.started_at = Some(iso_now());
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total: 0,
        unit: "files".to_string(),
        message: "正在重新准备实例".to_string(),
        message_key: "repairing".to_string(),
    });
    store_task(&host, dto.clone());

    let progress_task = Arc::new(Mutex::new(dto.clone()));
    let progress_last = Mutex::new(std::time::Instant::now());
    let progress_host = host.clone();
    let progress = |done: u64, total: u64| {
        let now = std::time::Instant::now();
        {
            let mut last = progress_last.lock().unwrap_or_else(|e| e.into_inner());
            if now.duration_since(*last).as_millis() < PROGRESS_INTERVAL_MS {
                return;
            }
            *last = now;
        }
        let snapshot = {
            let mut task = progress_task.lock().unwrap_or_else(|e| e.into_inner());
            task.progress = Some(TaskProgressDto {
                done,
                total,
                unit: "files".to_string(),
                message: "正在重新准备实例".to_string(),
                message_key: "repairing".to_string(),
            });
            task.clone()
        };
        store_task(&progress_host, snapshot);
    };

    match super::rollback::repair_incomplete(&host, &instance_id, Some(&progress)) {
        Ok(instance) => {
            dto.state = "succeeded".to_string();
            dto.ended_at = Some(iso_now());
            dto.progress = Some(TaskProgressDto {
                done: 1,
                total: 1,
                unit: "files".to_string(),
                message: "实例已重新准备好".to_string(),
                message_key: "repairDone".to_string(),
            });
            dto.result = Some(json!({ "instanceId": instance.id, "state": instance.state }));
            store_task(&host, dto);
            host.emit_instance_change("updated", &instance_id);
        }
        Err(err) => {
            dto.state = "failed".to_string();
            dto.ended_at = Some(iso_now());
            dto.error = Some(err);
            store_task(&host, dto);
        }
    }
}

/// 起一个「下载 → 校验 → 解包 → 建实例」的在线安装任务。
///
/// 实例在解包完成后才登记，所以任务本身没有 `instanceId`；前端用全局任务条展示
/// 下载/解包进度，登记后由紧随其后的 overlay 任务接管实例卡片。
pub fn enqueue_install(
    host: &Arc<LauncherHost>,
    entry: CatalogEntryDto,
    request: super::request::CreateInstanceRequest,
    profile: super::request::LaunchProfileDto,
) -> TaskDto {
    let task = TaskDto {
        id: new_task_id(host),
        kind: "install".to_string(),
        instance_id: None,
        state: "queued".to_string(),
        progress: None,
        created_at: iso_now(),
        started_at: None,
        ended_at: None,
        error: None,
        result: None,
        cancellable: true,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    host.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(
        task.id.clone(),
        TaskSlot {
            dto: task.clone(),
            cancel: cancel.clone(),
            last_emit: Instant::now(),
        },
    );
    emit_task(host, &task);

    let host_worker = host.clone();
    let task_id = task.id.clone();
    // 安装是下载 + 解压 + 物化一条龙：走 Install 闸（上限 1），不与第二份安装抢磁盘。
    match sched::submit(Lane::Install, Priority::UserVisible, move || {
        run_install(host_worker, task_id, entry, request, profile, cancel)
    }) {
        Ok(()) => task,
        Err(err) => fail(host, task, err),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_overlay(
    host: Arc<LauncherHost>,
    task_id: String,
    instance_id: String,
    game_id: String,
    base_id: String,
    source: PathBuf,
    skip_roots: Vec<PathBuf>,
    adopt_saves: bool,
    cancel: Arc<AtomicBool>,
    cleanup_staging: Option<PathBuf>,
) {
    let mut dto = {
        let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
        match tasks.get(&task_id) {
            Some(slot) => slot.dto.clone(),
            None => return,
        }
    };
    dto.state = "running".to_string();
    dto.started_at = Some(iso_now());
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total: 0,
        unit: "files".to_string(),
        message: "正在导入游戏文件".to_string(),
        message_key: "overlayImporting".to_string(),
    });
    store_task(&host, dto.clone());

    let progress_task = Arc::new(Mutex::new(dto.clone()));
    let progress_last = Mutex::new(std::time::Instant::now());
    let progress_host = host.clone();
    let progress = |done: u64, total: u64| {
        let now = std::time::Instant::now();
        {
            let mut last = progress_last.lock().unwrap_or_else(|e| e.into_inner());
            if now.duration_since(*last).as_millis() < 100 {
                return;
            }
            *last = now;
        }
        let snapshot = {
            let mut task = progress_task.lock().unwrap_or_else(|e| e.into_inner());
            task.progress = Some(TaskProgressDto {
                done,
                total,
                unit: "bytes".to_string(),
                message: "正在导入游戏文件".to_string(),
                message_key: "overlayImporting".to_string(),
            });
            task.clone()
        };
        store_task(&progress_host, snapshot);
    };

    let result: LauncherResult<()> = (|| {
        if cancel.load(Ordering::SeqCst) {
            return Err(LauncherErrorDto::new(
                crate::core::error::ErrorCode::TaskCancelled,
                "已取消",
            ));
        }
        base::import_into_with(
            &host.layout,
            &game_id,
            &base_id,
            &source,
            &skip_roots,
            &iso_now(),
            progress,
        )?;
        if cancel.load(Ordering::SeqCst) {
            return Err(LauncherErrorDto::new(
                crate::core::error::ErrorCode::TaskCancelled,
                "已取消",
            ));
        }
        dto.progress = Some(TaskProgressDto {
            done: 0,
            total: 0,
            unit: "files".to_string(),
            message: "正在准备实例文件".to_string(),
            message_key: "overlayPreparing".to_string(),
        });
        emit_task(&host, &dto);
        let base_files = host.layout.base_files_dir(&game_id, &base_id)?;
        let report = overlay::materialize(&host.layout, &instance_id, &base_files)?;
        // 源目录里的存档抄进 overlay（copy 而非 link：sav/ 会被游戏原地覆盖写）。
        if adopt_saves {
            overlay::adopt_save_roots(&host.layout, &instance_id, &source, &skip_roots)?;
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(LauncherErrorDto::new(
                crate::core::error::ErrorCode::TaskCancelled,
                "已取消",
            ));
        }

        host.with_manifest(|layout| {
            let mut instance = store::load_instance(layout, &instance_id)?;
            if report.copied > report.detached {
                instance.overlay_mode = "copy".to_string();
            }
            let root = instance.game_root(layout)?;
            let target = process::resolve_executable(&instance, &root)?;
            let digest = trust::sha256_file(&target)?;
            instance.executable.sha256 = Some(digest.sha256.clone());
            instance.executable_trust = Some(trust::make_auto_trust(&digest, &iso_now()));
            instance.state = "ready".to_string();
            instance.updated_at = iso_now();
            store::save_instance(layout, &instance)?;
            let mut registry = store::load_registry(layout)?;
            registry.upsert(instance.registry_entry());
            store::save_registry(layout, &mut registry)?;
            Ok(())
        })?;
        // 新基座建立后只保留最近 3 份；仍被实例引用的旧基座不删。
        let _ = super::rollback::prune_bases(&host.layout, &game_id, 3);
        Ok(())
    })();

    if let Err(err) = result {
        rollback_instance(&host, &instance_id);
        base::remove_dir(&host.layout, &game_id, &base_id);
        dto.ended_at = Some(iso_now());
        if cancel.load(Ordering::SeqCst) {
            dto.state = "cancelled".to_string();
            dto.progress = Some(TaskProgressDto {
                done: 0,
                total: 0,
                unit: "files".to_string(),
                message: "已取消，半成品已清理".to_string(),
                message_key: "overlayCancelled".to_string(),
            });
        } else {
            dto.state = "failed".to_string();
            dto.error = Some(err);
        }
        store_task(&host, dto);
        cleanup_install_staging(&host, cleanup_staging.as_deref());
        return;
    }

    host.emit_instance_change("state", &instance_id);
    dto.state = "succeeded".to_string();
    dto.ended_at = Some(iso_now());
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total: 0,
        unit: "files".to_string(),
        message: "准备完成".to_string(),
        message_key: "overlayDone".to_string(),
    });
    dto.result = Some(json!({ "instanceId": instance_id }));
    store_task(&host, dto);
    cleanup_install_staging(&host, cleanup_staging.as_deref());
}

fn cleanup_install_staging(host: &LauncherHost, path: Option<&Path>) {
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

fn run_install(
    host: Arc<LauncherHost>,
    task_id: String,
    entry: CatalogEntryDto,
    request: super::request::CreateInstanceRequest,
    mut profile: super::request::LaunchProfileDto,
    cancel: Arc<AtomicBool>,
) {
    let mut dto = {
        let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
        match tasks.get(&task_id) {
            Some(slot) => slot.dto.clone(),
            None => return,
        }
    };
    dto.state = "running".to_string();
    dto.started_at = Some(iso_now());
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total: 0,
        unit: "bytes".to_string(),
        message: "正在下载安装包".to_string(),
        message_key: "installDownloading".to_string(),
    });
    store_task(&host, dto.clone());

    let staging = match host.layout.install_task_dir(&entry.id) {
        Ok(path) => path,
        Err(err) => {
            finish_install_error(&host, dto, err, &cancel, None);
            return;
        }
    };
    let result: LauncherResult<(String, String)> = (|| {
        std::fs::create_dir_all(&staging)
            .map_err(|err| crate::core::error::io_failure("创建安装暂存目录", &staging, &err))?;
        let url = entry
            .download_url
            .clone()
            .ok_or_else(|| internal("该条目缺少下载地址"))?;
        let archive = staging.join("package.zip");
        let reusable = match (&entry.sha1, archive.exists()) {
            (Some(expected), true) => download::sha1_file(&archive)
                .map(|actual| actual.eq_ignore_ascii_case(expected))
                .unwrap_or(false),
            _ => false,
        };
        if !reusable && archive.exists() {
            let _ = std::fs::remove_file(&archive);
        }
        let client = install::client()?;
        if !reusable {
            let progress_task = Arc::new(Mutex::new(dto.clone()));
            let progress_last = Mutex::new(std::time::Instant::now());
            let progress_host = host.clone();
            let progress = |done: u64, total: u64| {
                report_bounded_progress(
                    &progress_host,
                    &progress_task,
                    &progress_last,
                    done,
                    total,
                    "installDownloading",
                    "正在下载安装包",
                );
            };
            tauri::async_runtime::block_on(download::download(
                &client,
                &url,
                &archive,
                entry.sha1.as_deref(),
                &cancel,
                &progress,
            ))?;
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }

        dto.progress = Some(TaskProgressDto {
            done: 0,
            total: 0,
            unit: "files".to_string(),
            message: "正在校验安装包".to_string(),
            message_key: "installVerifying".to_string(),
        });
        emit_task(&host, &dto);

        let extracted = install::extract(&staging)?;
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        dto.progress = Some(TaskProgressDto {
            done: 0,
            total: 0,
            unit: "files".to_string(),
            message: "正在准备游戏文件".to_string(),
            message_key: "installPreparing".to_string(),
        });
        emit_task(&host, &dto);

        let root = install::strip_single_wrapper(&extracted)?;
        let relative = profile.executable.relative_path.trim().to_string();
        let target_ok = super::paths::resolve_relative(&root, &relative)
            .map(|path| path.is_file())
            .unwrap_or(false);
        if !target_ok {
            let probed = install::probe_executable(&root).ok_or_else(|| {
                LauncherErrorDto::new(ErrorCode::ExecutableInvalid, "安装包中没有找到游戏程序")
                    .detail(root.display().to_string())
            })?;
            profile.executable.relative_path = probed;
        }

        let name = if request.name.trim().is_empty() {
            entry.name.clone()
        } else {
            request.name.clone()
        };
        let (instance, base_id, skip) =
            super::instance::register_overlay_instance(&host, request, profile, root, name)?;
        if cancel.load(Ordering::SeqCst) {
            rollback_instance(&host, &instance.id);
            base::remove_dir(&host.layout, &instance.game_id, &base_id);
            return Err(cancelled());
        }
        let overlay = enqueue_overlay(
            &host,
            &instance.id,
            &instance.game_id,
            &base_id,
            instance
                .source_root
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_default(),
            skip,
            // 工坊包里的存档不属于玩家，安装时一律不采纳。
            false,
            Some(staging.clone()),
        );
        Ok((instance.id, overlay.id))
    })();

    match result {
        Ok((instance_id, overlay_task_id)) => {
            dto.state = "succeeded".to_string();
            dto.ended_at = Some(iso_now());
            dto.progress = Some(TaskProgressDto {
                done: 0,
                total: 0,
                unit: "files".to_string(),
                message: "安装包已就绪".to_string(),
                message_key: "installDone".to_string(),
            });
            dto.result = Some(json!({
                "instanceId": instance_id,
                "taskId": overlay_task_id,
            }));
            store_task(&host, dto);
        }
        Err(err) => finish_install_error(&host, dto, err, &cancel, Some(&staging)),
    }
}

fn finish_install_error(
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

fn cancelled() -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消")
}

fn report_bounded_progress(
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

fn run_copy(
    host: Arc<LauncherHost>,
    task_id: String,
    instance_id: String,
    source: PathBuf,
    dest: PathBuf,
    skip_roots: Vec<PathBuf>,
    cancel: Arc<AtomicBool>,
) {
    let mut dto = {
        let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
        match tasks.get(&task_id) {
            Some(slot) => slot.dto.clone(),
            None => return,
        }
    };
    dto.state = "running".to_string();
    dto.started_at = Some(iso_now());
    store_task(&host, dto.clone());

    let files = collect_files(&source, &skip_roots);
    let total: u64 = files.iter().map(|(_, size)| *size).sum();
    let mut done: u64 = 0;
    let mut last_emit = std::time::Instant::now();

    let mut failure: Option<LauncherErrorDto> = None;
    let mut cancelled = false;
    for (src, size) in &files {
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            break;
        }
        let rel = match src.strip_prefix(&source) {
            Ok(rel) => rel.to_path_buf(),
            Err(_) => {
                failure = Some(internal("复制路径无法相对化").detail(src.display().to_string()));
                break;
            }
        };
        let target = dest.join(&rel);
        let result = (|| -> std::io::Result<()> {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(src, &target)?;
            Ok(())
        })();
        if let Err(err) = result {
            failure = Some(crate::core::error::io_failure("复制文件", &target, &err));
            break;
        }
        done = done.saturating_add(*size);
        if last_emit.elapsed().as_millis() >= PROGRESS_INTERVAL_MS {
            update_progress(
                &host,
                &mut dto,
                done,
                total,
                "正在复制游戏目录",
                "copyRunning",
            );
            emit_task(&host, &dto);
            last_emit = std::time::Instant::now();
        }
    }

    if cancelled {
        rollback_instance(&host, &instance_id);
        dto.state = "cancelled".to_string();
        dto.ended_at = Some(iso_now());
        dto.progress = Some(TaskProgressDto {
            done,
            total,
            unit: "bytes".to_string(),
            message: "已取消，半成品实例已清理".to_string(),
            message_key: "copyCancelled".to_string(),
        });
        store_task(&host, dto);
        return;
    }

    if let Some(err) = failure {
        rollback_instance(&host, &instance_id);
        dto.state = "failed".to_string();
        dto.ended_at = Some(iso_now());
        dto.error = Some(err);
        store_task(&host, dto);
        return;
    }

    // 复制完成 → 实例转 ready（清单 + 注册表 + 事件）
    let mark = host.with_manifest(|layout| {
        let mut instance = store::load_instance(layout, &instance_id)?;
        instance.state = "ready".to_string();
        instance.updated_at = iso_now();
        store::save_instance(layout, &instance)?;
        let mut registry = store::load_registry(layout)?;
        let mut entry = instance.registry_entry();
        entry.state = "ready".to_string();
        registry.upsert(entry);
        store::save_registry(layout, &mut registry)
    });
    if let Err(err) = mark {
        rollback_instance(&host, &instance_id);
        dto.state = "failed".to_string();
        dto.ended_at = Some(iso_now());
        dto.error = Some(err);
        store_task(&host, dto);
        return;
    }
    host.emit_instance_change("state", &instance_id);

    dto.state = "succeeded".to_string();
    dto.ended_at = Some(iso_now());
    dto.progress = Some(TaskProgressDto {
        done,
        total,
        unit: "bytes".to_string(),
        message: "复制完成".to_string(),
        message_key: "copyDone".to_string(),
    });
    dto.result = Some(json!({ "instanceId": instance_id }));
    store_task(&host, dto);
}

/// 失败 / 取消的回滚：删实例目录（只在实例根内）→ 从注册表摘除 → 发事件。
fn rollback_instance(host: &LauncherHost, instance_id: &str) {
    if let Ok(root) = host.layout.instance_root(instance_id) {
        if root.exists() {
            // 删前再确认一次落点在 instances/ 下（防拼错把别处删了）
            if super::paths::path_has_prefix(&host.layout.instances_dir(), &root) {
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

/// 同步任务句柄：登记即拿到取消标志，执行体在**自己的检查点**读它。
///
/// 与 `enqueue_copy` 的异步任务不同，内容包应用 / 存档备份是**命令内跑完**的：
/// §7.2 返回 `LauncherTask`，而 TS 侧 `SaveManager` 会**立刻**从返回快照里读
/// `result.backupId`（`createPreRestoreBackup`）——所以这些命令必须回终态快照。
/// 进度仍走 `baka:launcher-task`，取消仍走 `launcher_task_cancel`（置同一个标志位）。
pub struct TaskHandle {
    pub dto: TaskDto,
    pub cancel: Arc<AtomicBool>,
}

/// 登记一条 `queued` 任务并广播，返回 `(dto, 取消旗)`。
///
/// 给"自有执行体"的任务用（工坊安装等）：登记与广播只此一份，执行体自己
/// `sched::submit` 后负责落终态。
pub fn enqueue(host: &LauncherHost, instance_id: Option<&str>, kind: &str) -> (TaskDto, Arc<AtomicBool>) {
    let dto = TaskDto {
        id: new_task_id(host),
        kind: kind.to_string(),
        instance_id: instance_id.map(|id| id.to_string()),
        state: "queued".to_string(),
        progress: None,
        created_at: iso_now(),
        started_at: None,
        ended_at: None,
        error: None,
        result: None,
        cancellable: true,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    host.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(
        dto.id.clone(),
        TaskSlot {
            dto: dto.clone(),
            cancel: cancel.clone(),
            last_emit: Instant::now(),
        },
    );
    emit_task(host, &dto);
    (dto, cancel)
}

/// 登记一条同步任务（`queued` → 立刻 `running`，并广播一次）。
pub fn begin(host: &LauncherHost, instance_id: Option<&str>, kind: &str) -> TaskHandle {
    let dto = TaskDto {
        id: new_task_id(host),
        kind: kind.to_string(),
        instance_id: instance_id.map(|id| id.to_string()),
        state: "running".to_string(),
        progress: None,
        created_at: iso_now(),
        started_at: Some(iso_now()),
        ended_at: None,
        error: None,
        result: None,
        cancellable: true,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    host.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(
        dto.id.clone(),
        TaskSlot {
            dto: dto.clone(),
            cancel: cancel.clone(),
            last_emit: Instant::now(),
        },
    );
    emit_task(host, &dto);
    TaskHandle { dto, cancel }
}

/// 进度（只在检查点调用；`done`/`total` 单位由调用方给）。
///
/// 广播由 `update_progress` 按 10 Hz 合并；这里不再直接发事件，避免一条任务
/// 在密集检查点上把 IPC 与 React 一起打满。
pub fn report_progress(
    host: &LauncherHost,
    dto: &mut TaskDto,
    done: u64,
    total: u64,
    message: &str,
) {
    update_progress(host, dto, done, total, message, "");
}

/// 终态：成功。返回**落盘后的终态快照**（命令返回它）。
pub fn succeed(host: &LauncherHost, mut dto: TaskDto, result: Value, message: &str) -> TaskDto {
    if let Some(progress) = dto.progress.as_mut() {
        progress.message = message.to_string();
    }
    dto.state = "succeeded".to_string();
    dto.ended_at = Some(iso_now());
    dto.error = None;
    dto.result = Some(result);
    store_task(host, dto.clone());
    dto
}

/// 终态：失败（宿主码原样保留，不改成同名近义词）。
pub fn fail(host: &LauncherHost, mut dto: TaskDto, error: LauncherErrorDto) -> TaskDto {
    dto.state = "failed".to_string();
    dto.ended_at = Some(iso_now());
    dto.error = Some(error);
    dto.result = None;
    store_task(host, dto.clone());
    dto
}

/// 终态：取消（回滚由执行体自己完成，见 `content::rollback`）。
pub fn cancel_task(host: &LauncherHost, mut dto: TaskDto, message: &str) -> TaskDto {
    dto.state = "cancelled".to_string();
    dto.ended_at = Some(iso_now());
    dto.error = Some(LauncherErrorDto::new(
        crate::core::error::ErrorCode::TaskCancelled,
        message.to_string(),
    ));
    dto.result = None;
    store_task(host, dto.clone());
    dto
}

