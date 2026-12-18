use super::super::*;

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
fn run_copy(
    host: Arc<LauncherHost>,
    task_id: String,
    instance_id: String,
    source: PathBuf,
    dest: PathBuf,
    skip_roots: Vec<PathBuf>,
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
    store_task(&host, dto.clone());

    // collect_files 递归枚举并 stat 整棵源树（上万文件），枚举完成前没有字节进度；
    // 先落阶段文案，避免复制开始前任务行长时间无变化。
    dto.progress = Some(TaskProgressDto {
        done: 0,
        total: 0,
        unit: "files".to_string(),
        message: "正在统计游戏文件".to_string(),
        message_key: "copyScanning".to_string(),
    });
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
