use super::super::*;

/// 移除实例是一条能跑十几秒的磁盘活（数千个条目 + 备份搬进回收站），
/// 必须走任务队列：否则界面只有一颗灰按钮，玩家分不清是在删还是已经死了。
pub fn enqueue_remove(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    delete_files: bool,
    keep_backups: bool,
) -> TaskDto {
    let task = TaskDto {
        id: new_task_id(host),
        kind: "instance-remove".to_string(),
        instance_id: Some(instance_id.to_string()),
        state: "queued".to_string(),
        progress: None,
        created_at: iso_now(),
        started_at: None,
        ended_at: None,
        error: None,
        result: None,
        // 删一半停下的目录比不删更难收拾：这个任务不接受取消，但必须给进度。
        cancellable: false,
        intent: None,
        koujou_intent: None,
    };
    host.tasks
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .insert(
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
        run_remove(
            host_worker,
            task_id,
            instance_worker,
            delete_files,
            keep_backups,
        )
    })
}

fn run_remove(
    host: Arc<LauncherHost>,
    task_id: String,
    instance_id: String,
    delete_files: bool,
    keep_backups: bool,
) {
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
        message: "正在移除实例".to_string(),
        message_key: "removing".to_string(),
    });
    store_task(&host, dto.clone());

    let progress_task = Arc::new(Mutex::new(dto.clone()));
    let progress_last = Mutex::new(std::time::Instant::now());
    let progress_host = host.clone();
    let progress = |done: u64, total: u64| {
        report_remove_progress(&progress_host, &progress_task, &progress_last, done, total);
    };
    // 阶段事件（基座回收等无文件量纲的长阶段）：保留最后一次文件计数，只换文案，
    // 进度条不会从接近 100% 跳回 0；阶段边界稀少，不走 10 Hz 合并。
    let stage = |message_key: &str, message: &str| {
        let snapshot = {
            let mut task = progress_task
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let (done, total) = task
                .progress
                .as_ref()
                .map(|p| (p.done, p.total))
                .unwrap_or((0, 0));
            task.progress = Some(TaskProgressDto {
                done,
                total,
                unit: "files".to_string(),
                message: message.to_string(),
                message_key: message_key.to_string(),
            });
            task.clone()
        };
        store_task(&progress_host, snapshot);
    };

    match crate::engine::instance::remove_instance_with_progress(
        &host,
        &instance_id,
        delete_files,
        keep_backups,
        Some(&progress),
        Some(&stage),
    ) {
        Ok(()) => {
            dto.state = "succeeded".to_string();
            dto.ended_at = Some(iso_now());
            dto.progress = Some(TaskProgressDto {
                done: 1,
                total: 1,
                unit: "files".to_string(),
                message: "实例已移除".to_string(),
                message_key: "removeDone".to_string(),
            });
            dto.result = Some(json!({ "instanceId": instance_id }));
            store_task(&host, dto);
        }
        Err(err) => {
            fail(&host, dto, err);
        }
    }
}

/// 10 Hz 合并：删几千个条目时每一次都广播会把事件桥刷爆，界面反而更卡。
fn report_remove_progress(
    host: &LauncherHost,
    task: &Mutex<TaskDto>,
    last: &Mutex<std::time::Instant>,
    done: u64,
    total: u64,
) {
    let now = std::time::Instant::now();
    {
        let mut last = last.lock().unwrap_or_else(|poison| poison.into_inner());
        // 终态 100% 必须放行：最后几个目录条目删得比 100ms 节流窗口快时，
        // 最后一次 report(total,total) 会被丢掉，界面就永远停在 99.9%。
        if done < total && now.duration_since(*last).as_millis() < PROGRESS_INTERVAL_MS {
            return;
        }
        *last = now;
    }
    let snapshot = {
        let mut task = task.lock().unwrap_or_else(|poison| poison.into_inner());
        task.progress = Some(TaskProgressDto {
            done,
            total,
            unit: "files".to_string(),
            message: "正在移除实例".to_string(),
            message_key: "removing".to_string(),
        });
        task.clone()
    };
    store_task(host, snapshot);
}
