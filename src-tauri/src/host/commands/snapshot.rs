//! 状态快照：前端重建状态的**唯一**依据。
//!
//! 事件只是通知，快照才是恢复依据。启动、重载、窗口聚焦都对一次快照，
//! 事件按 `seq` 去重——晚到的旧事件直接丢弃，不会把新状态覆盖回去。
//!
//! 水位先取再读：事件宁可重放（`seq` 拦得住），不可丢（丢了没有第二次机会）。

use serde::Serialize;

use super::*;
use crate::engine::process;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotDto {
    /// 本快照的单调序号；前端只接受 `seq` 大于它的事件。
    pub seq: u64,
    /// 实例摘要（§3 列表只回摘要）；完整实例走 launcher_instance_get。
    pub instances: Vec<InstanceSummaryDto>,
    pub processes: Vec<ProcessStatusDto>,
    pub tasks: Vec<TaskDto>,
}

#[tauri::command]
pub async fn launcher_snapshot(state: HostState<'_>) -> LauncherResult<SnapshotDto> {
    let host = state.inner().clone();
    block("launcher_snapshot", move || {
        let seq = host.next_seq();
        let layout = host.layout.clone();
        let instances = store::load_all_instances(&layout)?
            .iter()
            .map(|instance| instance_summary_dto(&layout, instance))
            .collect::<LauncherResult<Vec<_>>>()?;
        Ok(SnapshotDto {
            seq,
            instances,
            processes: process::list(&host),
            tasks: tasks::list(&host),
        })
    })
    .await
}
