use super::super::*;

pub fn enqueue_install(
    host: &Arc<LauncherHost>,
    entry: CatalogEntryDto,
    request: crate::engine::request::CreateInstanceRequest,
    profile: crate::engine::request::LaunchProfileDto,
    channel: String,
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
        // 失败后要能原样重来：参数在登记这一刻定死，之后清单怎么变都不影响这一次重试。
        // 渠道也钉进意图里 —— 开发版失败后重试成稳定版，是在玩家不知道的情况下掉包。
        intent: Some(TaskIntentDto {
            kind: "catalogInstall".to_string(),
            entry_id: entry.id.clone(),
            label: entry.name.clone(),
            request: request.clone(),
            profile: profile.clone(),
            channel: Some(channel.clone()),
        }),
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
        run_install(
            host_worker,
            task_id,
            entry,
            request,
            profile,
            cancel,
            channel,
        )
    }) {
        Ok(()) => task,
        Err(err) => fail(host, task, err),
    }
}

/// 清掉某个槽位的下载产物与断点（`part-N.zip` / `.part` / `.part.json` / `.part.sM`）。
fn clear_part_downloads(staging: &std::path::Path, index: usize) {
    let prefix = format!("part-{index}.");
    let Ok(entries) = std::fs::read_dir(staging) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(&prefix)
        {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// 一个 `into` 分组的所有候选（来源 + 公开直链兜底）都失败时，挑一条对玩家最有用的错误。
///
/// 只有**每一条**都是确定的「上游删包」（`SourceGone`）才按死链回报 —— 只要还有一条是
/// 网络/限流/没登录，那就会自己好，不能记进死链台账把条目永久污名化。
/// 详情按尝试顺序列出每一次失败，排障时不用再猜是哪条来源挂了。
fn combine_source_failures(
    failures: &[(String, crate::core::error::LauncherErrorDto)],
    into: Option<&str>,
) -> crate::core::error::LauncherErrorDto {
    use crate::core::error::ErrorCode;
    if failures.is_empty() {
        return internal("该条目缺少可用来源");
    }
    let gone = |err: &crate::core::error::LauncherErrorDto| {
        err.code == ErrorCode::SourceGone.as_str()
    };
    let all_gone = failures.iter().all(|(_, err)| gone(err));
    let chosen = if all_gone {
        &failures[0].1
    } else {
        failures
            .iter()
            .map(|(_, err)| err)
            .find(|err| !gone(err))
            .unwrap_or(&failures[0].1)
    };
    let mut detail = String::new();
    if let Some(into) = into {
        detail.push_str(&format!("into={into}\n"));
    }
    for (label, err) in failures {
        detail.push_str(&format!(
            "{label}: {} {}\n",
            err.code,
            err.detail.as_deref().unwrap_or(&err.message)
        ));
    }
    let mut out = chosen.clone();
    out.detail = Some(detail.trim_end().to_string());
    out
}

#[allow(clippy::too_many_arguments)]
fn run_install(
    host: Arc<LauncherHost>,
    task_id: String,
    entry: CatalogEntryDto,
    request: crate::engine::request::CreateInstanceRequest,
    mut profile: crate::engine::request::LaunchProfileDto,
    cancel: Arc<AtomicBool>,
    channel: String,
) {
    // 装包全程持共享租约：清理/迁移此时拿不到独占，不会把这里正在写的暂存删掉。
    let _lease = crate::engine::lease::shared(&host.layout);
    let mut dto = {
        let tasks = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
        match tasks.get(&task_id) {
            Some(slot) => slot.dto.clone(),
            None => return,
        }
    };
    // 排队期间就被取消的：`tasks::cancel` 已经替它落了终态，这里一步都不做。
    if dto.state == "cancelled" || cancel.load(Ordering::SeqCst) {
        return;
    }
    dto.state = "running".to_string();
    dto.started_at = Some(iso_now());
    // 阶段文案从第一步就是「正在下载安装包」：引擎改成随包内置之后，没有"先备运行时"
    // 这一步了，先报「正在准备游戏程序」反而会让玩家以为下载还没开始。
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
        let game_def = host.games.definition(&request.game_id).ok();
        let install_prefix = game_def.as_ref().and_then(|def| def.install_prefix.clone());
        let exe_from_runtime = game_def
            .as_ref()
            .map(|def| def.executable_from_runtime)
            .unwrap_or(false);
        let archive_password = game_def
            .as_ref()
            .and_then(|def| def.archive_password.clone());

        // 一个条目可以是"代码 + 素材"多个包：按 `into` 分别落位，代码包（`into` 为空）必须在前。
        // `sources[]` 时同一 `into` 的多条来源是**替代顺序**（登录网盘 → 免登录 → 原 http），
        // 依次尝试直到一条成功；不同 `into` 之间是不同包（代码 + 素材）。
        // 来源全部失败时，该 `into` 分组末尾还会挂上清单原有的公开直链（`parts` / `downloadUrl`）
        // 作为兜底 —— DESIGN §20.5：网盘挂了不能把本来能直连的包一起拖死。
        struct InstallPart {
            archive: PathBuf,
            into: Option<String>,
        }
        let mut parts: Vec<InstallPart> = Vec::new();
        let mut base_bytes = 0u64;
        if !entry.sources.is_empty() {
            use crate::core::source::{SourceKind, SourceRef, SOURCE_SCHEMA_VERSION};
            let direct = |url: String, sha1: Option<String>, into: Option<String>| SourceRef {
                schema_version: SOURCE_SCHEMA_VERSION,
                id: "fallback".to_string(),
                kind: SourceKind::Http,
                provider: "http".to_string(),
                url,
                passcode: None,
                file_id: None,
                sha1,
                into,
                label: None,
                size: None,
            };
            // (into, [(尝试标签, 来源)])
            let mut groups: Vec<(Option<String>, Vec<(String, SourceRef)>)> = Vec::new();
            let mut push = |into: Option<String>, label: String, source: SourceRef| {
                if let Some((_, list)) = groups.iter_mut().find(|(key, _)| key == &into) {
                    list.push((label, source));
                } else {
                    groups.push((into, vec![(label, source)]));
                }
            };
            for source in &entry.sources {
                push(source.into.clone(), source.id.clone(), source.clone());
            }
            if !entry.parts.is_empty() {
                for part in &entry.parts {
                    push(
                        part.into.clone(),
                        "直链".to_string(),
                        direct(part.url.clone(), part.sha1.clone(), part.into.clone()),
                    );
                }
            } else if let Some(url) = entry.download_url.clone() {
                push(
                    None,
                    "直链".to_string(),
                    direct(url, entry.sha1.clone(), None),
                );
            }
            groups.sort_by_key(|(into, _)| into.is_some());
            if !groups
                .first()
                .is_some_and(|(into, _)| into.is_none())
            {
                return Err(internal("该条目缺少游戏本体包"));
            }
            for (index, (into, candidates)) in groups.iter().enumerate() {
                let archive = staging.join(format!("part-{index}.zip"));
                let mut failures: Vec<(String, crate::core::error::LauncherErrorDto)> = Vec::new();
                let mut fetched = false;
                for (label, source) in candidates {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(cancelled());
                    }
                    let reusable = match (&source.sha1, archive.exists()) {
                        (Some(expected), true) => download::sha1_file(&archive)
                            .map(|actual| actual.eq_ignore_ascii_case(expected))
                            .unwrap_or(false),
                        _ => false,
                    };
                    if reusable {
                        fetched = true;
                        break;
                    }
                    if archive.exists() {
                        let _ = std::fs::remove_file(&archive);
                    }
                    let progress_task = Arc::new(Mutex::new(dto.clone()));
                    let progress_last = Mutex::new(std::time::Instant::now());
                    let progress_host = host.clone();
                    let offset = base_bytes;
                    let progress = |done: u64, total: u64| {
                        report_bounded_progress(
                            &progress_host,
                            &progress_task,
                            &progress_last,
                            offset + done,
                            if total == 0 { 0 } else { offset + total },
                            "installDownloading",
                            "正在下载安装包",
                        );
                    };
                    match crate::engine::source::fetch_source(
                        &host.layout,
                        source,
                        &archive,
                        &cancel,
                        &progress,
                    ) {
                        Ok(()) => {
                            fetched = true;
                            break;
                        }
                        Err(err) => {
                            if cancel.load(Ordering::SeqCst) {
                                return Err(cancelled());
                            }
                            // 换来源前把上一来源留下的 .part/断点段清干净：不同来源的字节不能拼在一起。
                            clear_part_downloads(&staging, index);
                            failures.push((label.clone(), err));
                        }
                    }
                }
                if !fetched {
                    return Err(combine_source_failures(&failures, into.as_deref()));
                }
                base_bytes += std::fs::metadata(&archive)
                    .map(|meta| meta.len())
                    .unwrap_or(0);
                parts.push(InstallPart {
                    archive,
                    into: into.clone(),
                });
                if cancel.load(Ordering::SeqCst) {
                    return Err(cancelled());
                }
            }
        } else {
            let mut raw_parts: Vec<crate::engine::catalog::CatalogPartDto> = if entry.parts.is_empty() {
                vec![crate::engine::catalog::CatalogPartDto {
                    url: entry
                        .download_url
                        .clone()
                        .ok_or_else(|| internal("该条目缺少下载地址"))?,
                    sha1: entry.sha1.clone(),
                    into: None,
                    label: None,
                }]
            } else {
                entry.parts.clone()
            };
            if !raw_parts.iter().any(|part| part.into.is_none()) {
                return Err(internal("该条目缺少游戏本体包"));
            }
            raw_parts.sort_by_key(|part| part.into.is_some());

            // 引擎不在这里预下载：以前按一份人工白名单先拉 24 MB 通用引擎，包里自带引擎的
            // 条目白烧流量，缺引擎的条目又被塞进蛇版引擎。现在改成"包解开、取证之后才知道
            // 要不要引擎"，内置的那份 744 KB 落盘即到，见下面 `target_ok` 分支。

            let client = install::client()?;
            // 多包时进度是累计的：第 2 个包的 300 MB 不会让进度条从 100% 倒回 0。
            for (index, part) in raw_parts.iter().enumerate() {
                let archive = staging.join(format!("part-{index}.zip"));
                let reusable = match (&part.sha1, archive.exists()) {
                    (Some(expected), true) => download::sha1_file(&archive)
                        .map(|actual| actual.eq_ignore_ascii_case(expected))
                        .unwrap_or(false),
                    _ => false,
                };
                if !reusable {
                    if archive.exists() {
                        let _ = std::fs::remove_file(&archive);
                    }
                    let progress_task = Arc::new(Mutex::new(dto.clone()));
                    let progress_last = Mutex::new(std::time::Instant::now());
                    let progress_host = host.clone();
                    let offset = base_bytes;
                    let progress = |done: u64, total: u64| {
                        report_bounded_progress(
                            &progress_host,
                            &progress_task,
                            &progress_last,
                            offset + done,
                            if total == 0 { 0 } else { offset + total },
                            "installDownloading",
                            "正在下载安装包",
                        );
                    };
                    tauri::async_runtime::block_on(download::download(
                        &client,
                        &part.url,
                        &archive,
                        part.sha1.as_deref(),
                        &cancel,
                        &progress,
                    ))?;
                }
                base_bytes += std::fs::metadata(&archive)
                    .map(|meta| meta.len())
                    .unwrap_or(0);
                parts.push(InstallPart {
                    archive,
                    into: part.into.clone(),
                });
                if cancel.load(Ordering::SeqCst) {
                    return Err(cancelled());
                }
            }
        }

        dto.progress = Some(TaskProgressDto {
            done: 0,
            total: 0,
            unit: "files".to_string(),
            message: "正在校验安装包".to_string(),
            message_key: "installVerifying".to_string(),
        });
        emit_task(&host, &dto);

        // 先铺代码包拿到游戏根，再把每个素材包并进它指定的子目录。
        let mut root: Option<PathBuf> = None;
        for (index, part) in parts.iter().enumerate() {
            let archive = staging.join(format!("part-{index}.zip"));
            let unpacked = staging.join(format!("part-{index}"));
            let _ = std::fs::remove_dir_all(&unpacked);
            install::extract_into_with_password(
                &part.archive,
                &unpacked,
                archive_password.as_deref(),
                Some(&cancel),
            )?;
            let inner = install::strip_single_wrapper(&unpacked)?;
            if cancel.load(Ordering::SeqCst) {
                return Err(cancelled());
            }
            match (part.into.as_deref(), root.as_ref()) {
                (None, None) => root = Some(inner),
                (into, Some(root_path)) => {
                    let target = match into {
                        Some(name) => root_path.join(name),
                        None => root_path.clone(),
                    };
                    install::merge_tree(&inner, &target)?;
                }
                (Some(_), None) => return Err(internal("素材包排在了游戏本体之前")),
            }
            let _ = archive;
        }
        let mut root = root.ok_or_else(|| internal("安装包中没有游戏文件"))?;
        if let Some(prefix) = install_prefix.as_deref() {
            root = install::ensure_prefix_root(root, &staging, prefix)?;
        }

        dto.progress = Some(TaskProgressDto {
            done: 0,
            total: 0,
            unit: "files".to_string(),
            message: "正在准备游戏文件".to_string(),
            message_key: "installPreparing".to_string(),
        });
        emit_task(&host, &dto);

        if !exe_from_runtime {
            let relative = profile.executable.relative_path.trim().to_string();
            let target_ok = !relative.is_empty()
                && crate::engine::paths::resolve_relative(&root, &relative)
                    .map(|path| {
                        path.is_file()
                            && !crate::engine::runtime_pack::exe_needs_bundled_engine(&path)
                    })
                    .unwrap_or(false);
            if !target_ok {
                // 作者自带 .NET 壳启动器、把引擎改了名（`eraQueenA+.exe`）、或自带引擎是
                // CLR 2 而本机没启用 .NET Framework 3.5：先按内容取证认出来；认不出或
                // 运行时不可用才注入内置的通用 Emuera（壳/旧引擎原样留着，只是不再当启动目标）。
                let probed = install::probe_executable(&root).filter(|probed| {
                    crate::engine::paths::resolve_relative(&root, probed)
                        .map(|path| !crate::engine::runtime_pack::exe_needs_bundled_engine(&path))
                        .unwrap_or(false)
                });
                let chosen = match probed {
                    Some(relative) => relative,
                    None => {
                        dto.progress = Some(TaskProgressDto {
                            done: 0,
                            total: 0,
                            unit: "bytes".to_string(),
                            message: "正在准备游戏程序".to_string(),
                            message_key: "installEngine".to_string(),
                        });
                        emit_task(&host, &dto);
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
                                "installEngine",
                                "正在准备游戏程序",
                            );
                        };
                        crate::engine::runtime_pack::inject(
                            &host.layout,
                            &root,
                            &cancel,
                            &progress,
                        )?
                    }
                };
                profile.executable.relative_path = chosen;
            }
        } else {
            // 可执行体由运行时包提供（EraElectron）：游戏目录里没有 exe，也不注入内置引擎。
            profile.executable.relative_path.clear();
            if let Some(def) = game_def.as_ref() {
                if let Some(version) = def.runtime_version.as_deref() {
                    let runtime_ref = crate::core::runtime::RuntimeRef {
                        id: def.runtime_id.clone(),
                        version: version.to_string(),
                        channel: "installed".to_string(),
                    };
                    if crate::engine::runtime::package::resolve_installed(
                        &host.layout,
                        &runtime_ref,
                    )
                    .is_err()
                    {
                        dto.progress = Some(TaskProgressDto {
                            done: 0,
                            total: 0,
                            unit: "bytes".to_string(),
                            message: "正在准备游戏程序".to_string(),
                            message_key: "installEngine".to_string(),
                        });
                        emit_task(&host, &dto);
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
                                "installEngine",
                                "正在准备游戏程序",
                            );
                        };
                        crate::engine::runtime::package::install_official(
                            &host.layout,
                            &def.runtime_id,
                            version,
                            &cancel,
                            &progress,
                        )?;
                    }
                    // 专用驱动（EraElectron）要在通用外部驱动登记之后覆盖上去；
                    // 装完当场登记，不用重启宿主就能启动。
                    host.games.register_runtime_drivers(&host.layout.runtime_dir());
                }
            }
        }

        let name = if request.name.trim().is_empty() {
            entry.name.clone()
        } else {
            request.name.clone()
        };
        let (instance, base_id, skip) = crate::engine::instance::register_overlay_instance(
            &host, request, profile, root, name,
        )?;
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
            Some(base::BaseStamp {
                url: entry.download_url.clone().or_else(|| {
                    entry
                        .sources
                        .iter()
                        .find(|source| source.into.is_none())
                        .map(|source| source.url.clone())
                }),
                channel: channel.clone(),
                sha: crate::engine::catalog::sha_in_url(
                    &entry
                        .parts
                        .iter()
                        .find(|part| part.into.is_none())
                        .map(|part| part.url.clone())
                        .or_else(|| entry.download_url.clone())
                        .or_else(|| {
                            entry
                                .sources
                                .iter()
                                .find(|source| source.into.is_none())
                                .map(|source| source.url.clone())
                        })
                        .unwrap_or_default(),
                ),
            }),
        );
        Ok((instance.id, overlay.id))
    })();

    match result {
        Ok((instance_id, overlay_task_id)) => {
            // 记下这一版从哪条清单条目、哪几个包来：没有它，「检查更新」只能猜。
            // 写不进也照样算安装成功（见 `origin::write` 的注）。
            if let Ok(instance_dir) = host.layout.instance_root(&instance_id) {
                let _ = crate::engine::origin::record(&instance_dir, &entry, &channel);
            }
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
        Err(err) => {
            // 上游把包删了（404/410）是**不会自愈**的事实：记进死链台账，库页立刻能标「已失效」，
            // 免得玩家对同一条目反复重试。其它错误不记账——断网、限流都会自己好。
            if err.code == crate::core::error::ErrorCode::SourceGone.as_str() {
                let _ = crate::engine::catalog::mark_dead(
                    &host.layout,
                    &entry.id,
                    err.detail.as_deref().unwrap_or("下载地址已不存在"),
                );
            }
            finish_install_error(&host, dto, err, &cancel, Some(&staging))
        }
    }
}
