use super::super::*;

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
        intent: None,
        koujou_intent: None,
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
    let result =
        crate::engine::instance::finish_duplicate(&host, &instance_id, &spec, phase, move || {
            cancel_flag.load(Ordering::SeqCst)
        });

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
