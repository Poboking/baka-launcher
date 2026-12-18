use super::super::*;

/// 起一个「复制实例」/「装基座」的后台任务。
///
/// 参数多是因为它要把一次建基座所需的全部事实一次性交给工作线程：少一件，
/// 工作线程就得回头去读实例或清单（那是在后台任务里做 IPC 决定）。
#[allow(clippy::too_many_arguments)]
pub fn enqueue_overlay(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    game_id: &str,
    base_id: &str,
    source: PathBuf,
    skip_roots: Vec<PathBuf>,
    adopt_saves: bool,
    cleanup_staging: Option<PathBuf>,
    stamp: Option<base::BaseStamp>,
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
            stamp,
        )
    })
}

/// 起一个「复制实例」的后台任务。
///
/// 复制要铺一整棵 overlay（16k 硬链接）再搬一遍实例自有文件，真机上是几十秒；
/// 占着 IPC 线程只会让按钮灰着、玩家不知道在等什么。失败/取消都把_dir 收干净，
/// **基座不删**（那是跟别的实例共用的只读目录）。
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
    stamp: Option<base::BaseStamp>,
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
        base::import_into_with_cancel(
            &host.layout,
            &game_id,
            &base_id,
            &source,
            &skip_roots,
            &iso_now(),
            progress,
            Some(&cancel),
            stamp.as_ref(),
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
            // 外部运行时（EraElectron）的 exe 由运行时包提供，游戏根里没有可登记的程序。
            let external_exe =
                instance.runtime.is_some() && instance.executable.relative_path.trim().is_empty();
            if !external_exe {
                let target = process::resolve_executable(&instance, &root)?;
                let digest = trust::sha256_file(&target)?;
                instance.executable.sha256 = Some(digest.sha256.clone());
                instance.executable_trust = Some(trust::make_auto_trust(&digest, &iso_now()));
            }
            instance.state = "ready".to_string();
            instance.updated_at = iso_now();
            store::save_instance(layout, &instance)?;
            let mut registry = store::load_registry(layout)?;
            registry.upsert(instance.registry_entry());
            store::save_registry(layout, &mut registry)?;
            Ok(())
        })?;
        // 新基座建立后只保留最近 3 份；仍被实例引用的旧基座不删。
        let _ = crate::engine::rollback::prune_bases(&host.layout, &game_id, 3);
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
