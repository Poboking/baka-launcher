use super::super::*;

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
        intent: None,
        koujou_intent: None,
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
    let _lease = crate::engine::lease::shared(&host.layout);
    let mut dto = {
        let tasks = host
            .tasks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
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
    let Ok(_mutate) = crate::engine::content::instance_mutation_flight(&host.layout, &instance_id) else {
        dto.state = "failed".to_string();
        dto.ended_at = Some(iso_now());
        dto.error = Some(crate::core::error::LauncherErrorDto::new(
            crate::core::error::ErrorCode::TaskBusy,
            "该实例正在执行其他变更，请等它结束",
        ));
        store_task(&host, dto);
        return;
    };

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

    // ready 的 overlay 实例走定向漂移恢复；incomplete（或其它历史形态）走整实例重建。
    // 命令面已先拦一道，这里再按真实状态分派，避免 ready 被重建路径以“没有待修复的准备过程”拒掉。
    let kind = crate::engine::store::load_instance(&host.layout, &instance_id)
        .map(|i| (i.state, i.isolation))
        .ok();
    let outcome = match kind
        .as_ref()
        .map(|(state, isolation)| (state.as_str(), isolation.as_str()))
    {
        Some(("ready", "overlay")) => {
            crate::engine::rollback::repair_overlay_drift(&host, &instance_id).map(|i| (i, true))
        }
        _ => crate::engine::rollback::repair_incomplete(&host, &instance_id, Some(&progress))
            .map(|i| (i, false)),
    };

    match outcome {
        Ok((instance, _drift)) => {
            dto.state = "succeeded".to_string();
            dto.ended_at = Some(iso_now());
            dto.progress = Some(TaskProgressDto {
                done: 1,
                total: 1,
                unit: "files".to_string(),
                message: "实例已修复完成".to_string(),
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
