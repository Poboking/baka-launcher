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

    match crate::engine::rollback::repair_incomplete(&host, &instance_id, Some(&progress)) {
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
