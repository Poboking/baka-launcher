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

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::catalog::CatalogEntryDto;
use super::request::{CreateInstanceRequest, LaunchProfileDto};
use super::sched::{self, Lane, Priority};
use super::store;
use super::{base, download, install, overlay, process, trust};
use super::{iso_now, LauncherHost, EVENT_TASK};
use crate::core::error::{internal, LauncherErrorDto, LauncherResult};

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

/// 任务里存着的**安装意图**：失败后按它原样重放，不按当前清单的默认值重建。
///
/// `request` / `profile` 是 adapter 编译好的产物，宿主一个字都不解释（§1.2），
/// 只负责一字不改地交回去 —— 重试装出来的实例必须和第一次点「安装」时打算装的
/// 那一个完全相同：同样的名字、同样的隔离方式、同样的启动目标。
///
/// 只增不改字段、缺省读成 `None`：上一版写下的任务历史没有这一格，读进来仍然
/// 是「不可重试」，不会被凭空解释成一条可重放的意图。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TaskIntentDto {
    /// 意图形状（今天是 `catalogInstall`）；将来别的入口可重放时按这个分派。
    pub kind: String,
    /// 清单条目标识。下载地址与 SHA-1 不存：重试时重新从清单取（§1.5）。
    pub entry_id: String,
    /// 玩家可见的条目名。任务行的标题靠它：安装任务的 `instanceId` 是空的，
    /// 没有这一格，一条失败记录在界面上只剩「安装游戏」四个字。
    pub label: String,
    pub request: CreateInstanceRequest,
    pub profile: LaunchProfileDto,
    /// `stable` / `dev`。缺省 = 稳定版（老任务记录没有这一格）。
    #[serde(default)]
    pub channel: Option<String>,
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
    /// 能从失败处原样重放的任务才有这一格（今天只有在线安装）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<TaskIntentDto>,
    /// 口上资源安装的重放意图（含所选链接序号）；与 `intent` 互斥，旧任务记录缺省为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub koujou_intent: Option<super::koujou_install::KoujouInstallIntentDto>,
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
fn history_io_lock() -> std::sync::MutexGuard<'static, ()> {
    static HISTORY_IO: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    HISTORY_IO
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn is_terminal_state(state: &str) -> bool {
    matches!(state, "succeeded" | "failed" | "cancelled")
}

fn record_history(host: &LauncherHost, task: &TaskDto) {
    if !is_terminal_state(&task.state) {
        return;
    }
    // 多个 worker 同时终态化时必须串行读改写，否则后写覆盖先写丢历史。
    let _io = history_io_lock();
    let path = history_path(&host.layout);
    // 读不出旧账本（损坏 / 非法 JSON）时绝不能用空表覆盖：那会把全部历史一次性抹掉。
    // 本次终态任务只是历史记录，跳过落盘不影响任务本身成功。
    let mut items = match super::store::read_json::<Vec<TaskDto>>(&path, "任务历史") {
        Ok(Some(items)) => items,
        Ok(None) => Vec::new(),
        Err(err) => {
            eprintln!(
                "[launcher] 任务历史无法读取，跳过本次记录以免覆盖原文件：{}",
                err.message
            );
            return;
        }
    };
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
///
/// 历史是辅助账本：文件缺失按空态；损坏时不载入但必须留日志，不能静默当成「从无历史」。
pub fn load_history(host: &LauncherHost) {
    let path = history_path(&host.layout);
    let items = match super::store::read_json::<Vec<TaskDto>>(&path, "任务历史") {
        Ok(Some(items)) => items,
        Ok(None) => return,
        Err(err) => {
            eprintln!("[launcher] 任务历史读取失败，本次不载入：{}", err.message);
            return;
        }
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

pub(crate) fn emit_task(host: &LauncherHost, task: &TaskDto) {
    host.emit_event(EVENT_TASK, json!({ "task": task }));
}

/// 存并广播（任务表的唯一写入口）。
pub(crate) fn store_task(host: &LauncherHost, task: TaskDto) {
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
    drop(tasks);
    if removed > 0 {
        let _io = history_io_lock();
        let path = history_path(&host.layout);
        let items = super::store::read_json::<Vec<TaskDto>>(&path, "任务历史")
            .ok()
            .flatten()
            .unwrap_or_default()
            .into_iter()
            .filter(|item| !is_terminal_state(&item.state))
            .collect::<Vec<_>>();
        // 写盘失败只丢这一次清理，不把玩家挡在界面上。
        if let Err(err) = super::store::write_json(&path, &items) {
            eprintln!("[launcher] 任务历史清不掉：{}", err.message);
        }
    }
    removed
}

/// 摘掉一条终态任务：任务中心与盘上账本同时移除。
///
/// 与「清空已结束」不同，这是单行关闭，给没有重试意图的失败/取消行一个真动作。
/// 正在跑的任务拒绝（TaskBusy），避免把仍在执行的槽位从表里抹掉；
/// 找不到（已被清空或重启后未加载）按幂等成功处理，玩家连点关闭不会报错。
pub fn dismiss(host: &LauncherHost, task_id: &str) -> LauncherResult<()> {
    let mut tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = tasks.get(task_id) else {
        return Ok(());
    };
    if !matches!(
        slot.dto.state.as_str(),
        "succeeded" | "failed" | "cancelled"
    ) {
        return Err(LauncherErrorDto::new(
            crate::core::error::ErrorCode::TaskBusy,
            "这条任务还在进行，不能关闭",
        )
        .detail(format!("taskId={task_id} state={}", slot.dto.state)));
    }
    tasks.remove(task_id);
    drop(tasks);
    let _io = history_io_lock();
    let path = history_path(&host.layout);
    let items = super::store::read_json::<Vec<TaskDto>>(&path, "任务历史")
        .ok()
        .flatten()
        .map(|items| {
            items
                .into_iter()
                .filter(|item| item.id != task_id)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    // 写盘失败只丢这一次移除，不把玩家挡在界面上，与 clear_finished 同口径。
    if let Err(err) = super::store::write_json(&path, &items) {
        eprintln!("[launcher] 任务历史移除失败：{}", err.message);
    }
    Ok(())
}

pub fn list(host: &LauncherHost) -> Vec<TaskDto> {
    let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<TaskDto> = tasks
        .values()
        .map(|slot| summarize_task(slot.dto.clone()))
        .collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
    out
}

/// 列表只回摘要：终态 `result` 里的 `findings` 等大数组不进 IPC
/// （实测 40 条历史 × 200 findings ≈ 2.0 MB）。任务中心只认 installed/failed/ok 等小字段。
fn summarize_task(mut dto: TaskDto) -> TaskDto {
    if let Some(result) = dto.result.as_mut() {
        if let Some(obj) = result.as_object_mut() {
            if let Some(findings) = obj.remove("findings") {
                let count = findings.as_array().map(|items| items.len()).unwrap_or(0);
                obj.insert("findingCount".to_string(), serde_json::json!(count));
            }
        }
    }
    dto
}

/// 一条失败/取消任务的**重放参数**：宿主只认这一份，不重新编造。
///
/// 两类拒绝写在这里而不是界面上：还在跑的任务重试等于同一暂存目录上排第二条安装，
/// 两条都会以为自己是唯一的主人。
pub fn retry_intent(host: &LauncherHost, task_id: &str) -> LauncherResult<TaskIntentDto> {
    let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = tasks.get(task_id) else {
        return Err(LauncherErrorDto::new(
            crate::core::error::ErrorCode::Internal,
            "找不到这个任务",
        )
        .detail(format!("taskId={task_id}")));
    };
    if !matches!(slot.dto.state.as_str(), "failed" | "cancelled") {
        return Err(LauncherErrorDto::new(
            crate::core::error::ErrorCode::TaskBusy,
            "这条任务还没结束，不能重试",
        )
        .detail(format!("taskId={task_id} state={}", slot.dto.state)));
    }
    slot.dto.intent.clone().ok_or_else(|| {
        LauncherErrorDto::new(
            crate::core::error::ErrorCode::Internal,
            "这条任务没有可重试的安装参数",
        )
        .detail(format!("taskId={task_id} kind={}", slot.dto.kind))
    })
}

/// 口上资源安装任务的重放参数（实例 + 资源 + 所选链接）；与 [`retry_intent`] 同一套拒绝规则。
pub fn retry_koujou_intent(
    host: &LauncherHost,
    task_id: &str,
) -> LauncherResult<Option<(String, super::koujou_install::KoujouInstallIntentDto)>> {
    let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = tasks.get(task_id) else {
        return Err(LauncherErrorDto::new(
            crate::core::error::ErrorCode::Internal,
            "找不到这个任务",
        )
        .detail(format!("taskId={task_id}")));
    };
    let Some(intent) = slot.dto.koujou_intent.clone() else {
        return Ok(None);
    };
    if !matches!(slot.dto.state.as_str(), "failed" | "cancelled") {
        return Err(LauncherErrorDto::new(
            crate::core::error::ErrorCode::TaskBusy,
            "这条任务还没结束，不能重试",
        )
        .detail(format!("taskId={task_id} state={}", slot.dto.state)));
    }
    let instance_id = slot.dto.instance_id.clone().ok_or_else(|| {
        LauncherErrorDto::new(
            crate::core::error::ErrorCode::Internal,
            "这条任务没有可重试的安装参数",
        )
        .detail(format!("taskId={task_id} kind={}", slot.dto.kind))
    })?;
    Ok(Some((instance_id, intent)))
}

/// 取消：只置标记，**回滚由任务自己完成**（契约 §7.2）。终态任务不报错（幂等）。
///
/// `queued` 是唯一的例外：它还没有执行体，标记了也没人来收尾。若也只在标记上停手，
/// 玩家按下取消后要等到轮到这条任务才看见"已取消"——下载队列排三条的时候，这一段
/// 长得像卡死。所以排队中的直接就地落终态；执行体起来时见到的已经是终态，直接让路。
pub fn cancel(host: &LauncherHost, task_id: &str) -> LauncherResult<()> {
    let mut tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = tasks.get_mut(task_id) else {
        return Err(LauncherErrorDto::new(
            crate::core::error::ErrorCode::Internal,
            "找不到这个任务",
        )
        .detail(format!("taskId={task_id}")));
    };
    if matches!(
        slot.dto.state.as_str(),
        "succeeded" | "failed" | "cancelled"
    ) {
        return Ok(());
    }
    slot.cancel.store(true, Ordering::SeqCst);
    if slot.dto.state != "queued" {
        // 正在跑的：终态要等执行体走到检查点才落（回滚归它自己做），但这一行字
        // 必须立刻变——否则玩家按下取消后界面一动不动，读起来就是"没点上"。
        let mut dto = slot.dto.clone();
        if let Some(progress) = dto.progress.as_mut() {
            progress.message = "正在取消".to_string();
            progress.message_key = "cancelling".to_string();
        }
        slot.dto = dto.clone();
        drop(tasks);
        store_task(host, dto);
        return Ok(());
    }
    let mut dto = slot.dto.clone();
    dto.state = "cancelled".to_string();
    dto.ended_at = Some(iso_now());
    dto.error = Some(LauncherErrorDto::new(
        crate::core::error::ErrorCode::TaskCancelled,
        "已取消",
    ));
    dto.result = None;
    slot.dto = dto.clone();
    drop(tasks);
    store_task(host, dto);
    Ok(())
}

mod shared;
mod workers;

pub(crate) use shared::*;
pub use workers::*;

pub struct TaskHandle {
    pub dto: TaskDto,
    pub cancel: Arc<AtomicBool>,
}

/// 登记一条 `queued` 任务并广播，返回 `(dto, 取消旗)`。
///
/// 给"自有执行体"的任务用（工坊安装等）：登记与广播只此一份，执行体自己
/// `sched::submit` 后负责落终态。
pub fn enqueue(
    host: &LauncherHost,
    instance_id: Option<&str>,
    kind: &str,
) -> (TaskDto, Arc<AtomicBool>) {
    enqueue_with_cancel(host, instance_id, kind, true)
}

/// 不可取消的任务（数据目录迁移）：搬到一半取消会留下两棵根，回滚比拒绝更贵。
pub fn enqueue_uncancellable(
    host: &LauncherHost,
    instance_id: Option<&str>,
    kind: &str,
) -> (TaskDto, Arc<AtomicBool>) {
    enqueue_with_cancel(host, instance_id, kind, false)
}

fn enqueue_with_cancel(
    host: &LauncherHost,
    instance_id: Option<&str>,
    kind: &str,
    cancellable: bool,
) -> (TaskDto, Arc<AtomicBool>) {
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
        cancellable,
        intent: None,
        koujou_intent: None,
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
        intent: None,
        koujou_intent: None,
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

/// 终态：失败，但带着**已经完成的部分**（工坊多包安装：装好的那几个不能丢）。
///
/// 与 `fail` 的区别只在 `result`：`fail` 清空它，因为多数任务失败时确实没有
/// 可交代的结果；批量任务相反，删除这份记录等于让玩家重来一遍。
pub fn fail_partial(
    host: &LauncherHost,
    mut dto: TaskDto,
    error: LauncherErrorDto,
    result: Value,
) -> TaskDto {
    dto.state = "failed".to_string();
    dto.ended_at = Some(iso_now());
    dto.error = Some(error);
    dto.result = Some(result);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::TestDir;
    use std::sync::Arc;

    fn terminal_task(id: &str) -> TaskDto {
        TaskDto {
            id: id.to_string(),
            kind: "copy".to_string(),
            instance_id: None,
            state: "succeeded".to_string(),
            progress: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            started_at: None,
            ended_at: Some("2026-01-01T00:00:01Z".to_string()),
            error: None,
            result: None,
            cancellable: false,
            intent: None,
            koujou_intent: None,
        }
    }

    /// 风险：task-history.json 损坏时 record_history 用空表覆盖，全部历史被静默抹掉。
    #[test]
    fn corrupted_history_is_never_overwritten_by_record() {
        let app = TestDir::new("tasks-history-corrupt");
        let data = app.join("data");
        std::fs::create_dir_all(&data).expect("建数据根");
        crate::games::register_drivers();
        let host = LauncherHost::new(
            &data,
            Arc::new(|_: &str, _: serde_json::Value| {}),
            crate::games::registry(),
            crate::platform::job::containment(),
        );
        let path = history_path(&host.layout);
        std::fs::create_dir_all(path.parent().unwrap()).expect("建目录");
        std::fs::write(&path, b"{ broken json").expect("写损坏历史");
        let before = std::fs::read(&path).expect("读回");

        record_history(&host, &terminal_task("task-new-1"));

        let after = std::fs::read(&path).expect("读回");
        assert_eq!(
            before, after,
            "损坏账本必须原样保留，不得被空表或新记录覆盖"
        );
    }

    // 风险：多个 worker 同时终态化任务，读改写 task-history.json 未串行会互相覆盖丢历史。
    #[test]
    fn concurrent_record_history_never_loses_terminal_entries() {
        let app = TestDir::new("tasks-history-concurrent");
        let data = app.join("data");
        std::fs::create_dir_all(&data).expect("建数据根");
        crate::games::register_drivers();
        let host = Arc::new(LauncherHost::new(
            &data,
            Arc::new(|_: &str, _: serde_json::Value| {}),
            crate::games::registry(),
            crate::platform::job::containment(),
        ));
        let mut handles = Vec::new();
        for worker in 0..4 {
            let host = Arc::clone(&host);
            handles.push(std::thread::spawn(move || {
                for index in 0..8 {
                    record_history(&host, &terminal_task(&format!("task-{worker}-{index}")));
                }
            }));
        }
        for handle in handles {
            handle.join().expect("worker 不 panic");
        }
        let items: Vec<TaskDto> = super::store::read_json(&history_path(&host.layout), "任务历史")
            .expect("读历史")
            .expect("历史存在");
        let mut ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 32, "并发记录不得丢条目或写重复（上限 {HISTORY_KEEP} 内）");
    }

    // 风险：worker 线程 panic 后任务永远停在 running，既不能重试也不能被同条目去重释放。
    #[test]
    fn worker_panic_finalizes_task_as_retryable_failure() {
        let app = TestDir::new("tasks-panic-guard");
        let data = app.join("data");
        std::fs::create_dir_all(&data).expect("建数据根");
        crate::games::register_drivers();
        let host = LauncherHost::new(
            &data,
            Arc::new(|_: &str, _: serde_json::Value| {}),
            crate::games::registry(),
            crate::platform::job::containment(),
        );
        let (dto, _cancel) = enqueue(&host, None, "install");
        guard_worker(host.clone(), dto.clone(), || panic!("boom"))();
        let task = host
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&dto.id)
            .expect("任务仍在表中")
            .dto
            .clone();
        assert_eq!(task.state, "failed");
        assert!(task.ended_at.is_some());
        let err = task.error.expect("必须带错误");
        assert!(err.message.contains("异常终止"), "{err:?}");
        assert!(err.detail.unwrap_or_default().contains("boom"));
        assert!(err.retryable, "异常终止必须允许重试");
    }
}
