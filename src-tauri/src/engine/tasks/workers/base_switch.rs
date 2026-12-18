use super::super::*;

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
    let base_worker = base_id.to_string();
    launch(host, task, move || {
        run_base_switch(host_worker, task_id, instance_worker, base_worker)
    })
}

fn run_base_switch(host: Arc<LauncherHost>, task_id: String, instance_id: String, base_id: String) {
    // 重建 overlay 全程持共享租约：清理不会在中途删掉正在物化的目录。
    let _lease = crate::engine::lease::shared(&host.layout);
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

    match crate::engine::rollback::switch_base_with_progress(
        &host,
        &instance_id,
        &base_id,
        Some(&progress),
    ) {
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
