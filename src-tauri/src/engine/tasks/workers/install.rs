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
        koujou_intent: None,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut table = host.tasks.lock().unwrap_or_else(|e| e.into_inner());
        // 同一目录条目已有在途安装任务（重复点击/多入口并发）：合并返回已有任务，不并行下载两份。
        if let Some(slot) = table.values().find(|slot| {
            slot.dto.kind == "install"
                && matches!(slot.dto.state.as_str(), "queued" | "running" | "cancelling")
                && slot.dto.intent.as_ref().is_some_and(|intent| {
                    intent.kind == "catalogInstall" && intent.entry_id == entry.id
                })
        }) {
            return slot.dto.clone();
        }
        table.insert(
            task.id.clone(),
            TaskSlot {
                dto: task.clone(),
                cancel: cancel.clone(),
                last_emit: Instant::now(),
            },
        );
    }
    emit_task(host, &task);

    let host_worker = host.clone();
    let task_id = task.id.clone();
    let guard_host = host.clone();
    let guard_task = task.clone();
    // 安装是下载 + 解压 + 物化一条龙：走 Install 闸（上限 1），不与第二份安装抢磁盘。
    match sched::submit(
        Lane::Install,
        Priority::UserVisible,
        guard_worker(guard_host, guard_task, move || {
            run_install(
                host_worker,
                task_id,
                entry,
                request,
                profile,
                cancel,
                channel,
            )
        }),
    ) {
        Ok(()) => task,
        Err(err) => fail(host, task, err),
    }
}

/// `into` 是清单/网盘包给的目标子目录：先过与解压同一套相对路径闸，拒绝 `..`、盘符、
/// 绝对路径与 Windows 保留名。多包合并前必须先校验，不能等落盘时再拼路径。
fn normalize_into(
    raw: Option<&str>,
    context: &str,
) -> crate::core::error::LauncherResult<Option<String>> {
    match raw {
        None => Ok(None),
        Some(value) => crate::engine::paths::normalize_relative(value)
            .map(Some)
            .map_err(|_| {
                crate::core::error::LauncherErrorDto::new(
                    crate::core::error::ErrorCode::ArchiveInvalid,
                    "安装包路径非法",
                )
                .detail(format!("{context}.into={value}"))
            }),
    }
}

fn validate_part_url(raw: &str, context: &str) -> crate::core::error::LauncherResult<()> {
    let text = raw.trim();
    let parsed = reqwest::Url::parse(text).ok();
    let valid = parsed
        .as_ref()
        .map(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some_and(|host| !host.is_empty())
        })
        .unwrap_or(false);
    if !valid {
        return Err(crate::core::error::LauncherErrorDto::new(
            crate::core::error::ErrorCode::SourceLinkInvalid,
            "下载地址无效",
        )
        .detail(format!("{context}.url={raw}")));
    }
    Ok(())
}

/// 归档旁边的来源标记：无 SHA-1 的包也能判断暂存里这个 zip 是否还是同一条来源的完整产物。
fn archive_source_path(archive: &std::path::Path) -> std::path::PathBuf {
    let name = archive
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "archive.zip".to_string());
    archive.with_file_name(format!("{name}.source"))
}

fn archive_reusable(archive: &std::path::Path, sha1: Option<&str>, identity: &str) -> bool {
    if !archive.is_file() {
        return false;
    }
    if let Some(expected) = sha1 {
        return crate::engine::download::sha1_file(archive)
            .map(|actual| actual.eq_ignore_ascii_case(expected))
            .unwrap_or(false);
    }
    std::fs::read_to_string(archive_source_path(archive))
        .map(|saved| saved == identity)
        .unwrap_or(false)
}

fn mark_archive_source(archive: &std::path::Path, identity: &str) {
    let _ = std::fs::write(archive_source_path(archive), identity);
}

fn clear_archive(archive: &std::path::Path) {
    let _ = std::fs::remove_file(archive);
    let _ = std::fs::remove_file(archive_source_path(archive));
}

/// 把清单展示用的体积（如 `938 MB`）换算成字节预算；只用于进度分母，解析不了就不做假百分比。
fn parse_display_size(text: Option<&str>) -> Option<u64> {
    let mut fields = text?.trim().split_whitespace();
    let number: f64 = fields.next()?.parse().ok()?;
    let unit = fields.next()?.to_ascii_uppercase();
    let multiplier = match unit.as_str() {
        "B" => 1u64,
        "KB" => 1024,
        "MB" => 1024 * 1024,
        "GB" => 1024 * 1024 * 1024,
        _ => return None,
    };
    let bytes = number * multiplier as f64;
    if bytes.is_finite() && bytes >= 0.0 {
        Some(bytes.round() as u64)
    } else {
        None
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
    let gone =
        |err: &crate::core::error::LauncherErrorDto| err.code == ErrorCode::SourceGone.as_str();
    // 只要有一条候选是「助手缺失/版本不符」失败，就优先把它作为任务错误上报：
    // 免助手候选失败后的回退点需要前端据此弹门控、装完助手再重放任务，不能被前一条网络错误盖掉。
    let helper_blocked = |err: &crate::core::error::LauncherErrorDto| {
        matches!(
            err.code.as_str(),
            "LAUNCHER_SOURCE_HELPER_UNAVAILABLE"
                | "LAUNCHER_SOURCE_HELPER_VERSION"
                | "LAUNCHER_NETDISK_SIDECAR_UNAVAILABLE"
                | "LAUNCHER_NETDISK_SIDECAR_VERSION"
        )
    };
    let all_gone = failures.iter().all(|(_, err)| gone(err));
    let chosen = if all_gone {
        &failures[0].1
    } else if let Some(helper_err) = failures
        .iter()
        .map(|(_, err)| err)
        .find(|err| helper_blocked(err))
    {
        helper_err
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
fn declared_native_executable(
    root: &std::path::Path,
    game_def: Option<&crate::core::ports::games::GameDefinitionView>,
) -> Option<String> {
    let def = game_def?;
    // Emuera 系仍走原有内容取证/探针，避免改变已经验证过的引擎识别口径。
    if def.runtime_id == "emuera" {
        return None;
    }
    let files: Vec<String> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
        })
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    let ordered = def
        .executables
        .iter()
        .filter(|known| known.recommended)
        .chain(def.executables.iter().filter(|known| !known.recommended));
    for known in ordered {
        if let Some(name) = files
            .iter()
            .find(|name| name.eq_ignore_ascii_case(&known.file))
        {
            if root.join(name).is_file() {
                return Some(name.clone());
            }
        }
    }
    None
}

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
        let archive_password =
            super::super::super::era_games::unpack_password_for_catalog_id(&host.layout, &entry.id)
                .or_else(|| {
                    game_def
                        .as_ref()
                        .and_then(|def| def.archive_password.clone())
                });
        // 在下载第一个字节之前先把所有目标子目录与直链形状验完：坏条目不该先骗玩家下完一个包才报错。
        let source_intos: Vec<Option<String>> = entry
            .sources
            .iter()
            .enumerate()
            .map(|(index, source)| {
                normalize_into(
                    source.into.as_deref(),
                    &format!("sources[{index}]({})", source.id),
                )
            })
            .collect::<crate::core::error::LauncherResult<_>>()?;
        let part_intos: Vec<Option<String>> = entry
            .parts
            .iter()
            .enumerate()
            .map(|(index, part)| normalize_into(part.into.as_deref(), &format!("parts[{index}]")))
            .collect::<crate::core::error::LauncherResult<_>>()?;
        if let Some(url) = entry.download_url.as_deref() {
            validate_part_url(url, "downloadUrl")?;
        }
        for (index, part) in entry.parts.iter().enumerate() {
            validate_part_url(&part.url, &format!("parts[{index}]"))?;
            for (mirror_index, mirror) in part.mirrors.iter().enumerate() {
                validate_part_url(mirror, &format!("parts[{index}].mirrors[{mirror_index}]"))?;
            }
        }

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
            let mut groups: Vec<(Option<String>, Vec<(String, SourceRef)>)> = Vec::new();
            let mut push = |into: Option<String>, label: String, source: SourceRef| {
                if let Some((_, list)) = groups.iter_mut().find(|(key, _)| key == &into) {
                    list.push((label, source));
                } else {
                    groups.push((into, vec![(label, source)]));
                }
            };
            for (index, source) in entry.sources.iter().enumerate() {
                let mut source = source.clone();
                source.into = source_intos[index].clone();
                push(source.into.clone(), source.id.clone(), source);
            }
            if !entry.parts.is_empty() {
                for (index, part) in entry.parts.iter().enumerate() {
                    let into = part_intos[index].clone();
                    push(
                        into.clone(),
                        "直链".to_string(),
                        direct(part.url.clone(), part.sha1.clone(), into.clone()),
                    );
                    for (mirror_index, mirror) in part.mirrors.iter().enumerate() {
                        push(
                            into.clone(),
                            format!("备用直链 {}", mirror_index + 1),
                            direct(mirror.clone(), part.sha1.clone(), into.clone()),
                        );
                    }
                }
            } else if let Some(url) = entry.download_url.clone() {
                push(
                    None,
                    "直链".to_string(),
                    direct(url, entry.sha1.clone(), None),
                );
            }
            groups.sort_by_key(|(into, _)| into.is_some());
            if !groups.first().is_some_and(|(into, _)| into.is_none()) {
                return Err(internal("该条目缺少游戏本体包"));
            }
            // 进度总预算：每条来源候选自带 size 时按固定总长分摊；缺 size 的多包条目
            // 只报累计字节（total=0），绝不出现第二包开始时百分比从 100% 倒回 2%。
            let shares: Vec<Option<u64>> = groups
                .iter()
                .map(|(_, candidates)| {
                    candidates
                        .iter()
                        .find_map(|(_, source)| source.size.filter(|size| *size > 0))
                })
                .collect();
            let planned_budget: Option<(u64, Vec<u64>, Vec<u64>)> =
                if shares.iter().all(|s| s.is_some()) && !shares.is_empty() {
                    let mut offsets = Vec::with_capacity(shares.len());
                    let mut values = Vec::with_capacity(shares.len());
                    let mut total = 0u64;
                    for share in shares {
                        let share = share.unwrap_or(0);
                        offsets.push(total);
                        values.push(share);
                        total = total.saturating_add(share);
                    }
                    (total > 0).then_some((total, offsets, values))
                } else {
                    None
                };
            let multi_group = groups.len() > 1;
            let reported_max = std::sync::atomic::AtomicU64::new(0);
            for (index, (into, candidates)) in groups.iter().enumerate() {
                let archive = staging.join(format!("part-{index}.zip"));
                let group_offset = planned_budget
                    .as_ref()
                    .map(|(_, offsets, _)| offsets[index])
                    .unwrap_or(base_bytes);
                let group_share = planned_budget
                    .as_ref()
                    .map(|(_, _, shares)| shares[index])
                    .unwrap_or(0);
                let planned_total = planned_budget.as_ref().map(|(total, _, _)| *total);
                let mut failures: Vec<(String, crate::core::error::LauncherErrorDto)> = Vec::new();
                let mut fetched = false;
                for (label, source) in candidates {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(cancelled());
                    }
                    let identity = source.url.as_str();
                    let reusable = archive_reusable(&archive, source.sha1.as_deref(), identity);
                    if reusable {
                        fetched = true;
                        break;
                    }
                    if archive.exists() {
                        clear_archive(&archive);
                    }
                    let progress_task = Arc::new(Mutex::new(dto.clone()));
                    let progress_last = Mutex::new(std::time::Instant::now());
                    let progress_host = host.clone();
                    let progress = |done: u64, total: u64| {
                        let (mut emit_done, emit_total) = if let Some(grand) = planned_total {
                            let scaled = if total == 0 {
                                done.min(group_share)
                            } else {
                                ((done.min(total) as u128 * group_share as u128) / total as u128)
                                    as u64
                            };
                            (group_offset.saturating_add(scaled.min(group_share)), grand)
                        } else if multi_group {
                            (group_offset.saturating_add(done), 0)
                        } else if total == 0 {
                            (group_offset.saturating_add(done), 0)
                        } else {
                            (
                                group_offset.saturating_add(done),
                                group_offset.saturating_add(total),
                            )
                        };
                        if planned_total.is_some() || multi_group {
                            let previous = reported_max.fetch_max(emit_done, Ordering::SeqCst);
                            emit_done = emit_done.max(previous);
                        }
                        report_bounded_progress(
                            &progress_host,
                            &progress_task,
                            &progress_last,
                            emit_done,
                            emit_total,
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
                        Ok(_) => {
                            mark_archive_source(&archive, identity);
                            fetched = true;
                            break;
                        }
                        Err(err) => {
                            if cancel.load(Ordering::SeqCst) {
                                return Err(cancelled());
                            }
                            // 失败的候选不留下半成品归档；`.part` 断点留给 downloader 按来源身份判断
                            // 能否续传（换来源时它会自动清掉旧来源的字节，不混拼）。
                            if archive.exists() {
                                clear_archive(&archive);
                            }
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
            // 每个包连它校验后的 `into` 一起参与排序，避免排序后 index 与 part_intos 错位。
            let mut raw_parts: Vec<(crate::engine::catalog::CatalogPartDto, Option<String>)> =
                if entry.parts.is_empty() {
                    vec![(
                        crate::engine::catalog::CatalogPartDto {
                            url: entry
                                .download_url
                                .clone()
                                .ok_or_else(|| internal("该条目缺少下载地址"))?,
                            sha1: entry.sha1.clone(),
                            into: None,
                            label: None,
                            mirrors: Vec::new(),
                        },
                        None,
                    )]
                } else {
                    entry
                        .parts
                        .iter()
                        .enumerate()
                        .map(|(index, part)| (part.clone(), part_intos[index].clone()))
                        .collect()
                };
            if !raw_parts.iter().any(|(part, _)| part.into.is_none()) {
                return Err(internal("该条目缺少游戏本体包"));
            }
            raw_parts.sort_by_key(|(part, _)| part.into.is_some());

            // 引擎不在这里预下载：以前按一份人工白名单先拉 24 MB 通用引擎，包里自带引擎的
            // 条目白烧流量，缺引擎的条目又被塞进蛇版引擎。现在改成"包解开、取证之后才知道
            // 要不要引擎"，内置的那份 744 KB 落盘即到，见下面 `target_ok` 分支。

            let client = install::client()?;
            let multi_part = raw_parts.len() > 1;
            let fixed_budget = if multi_part {
                parse_display_size(entry.size.as_deref()).filter(|budget| *budget > 0)
            } else {
                None
            };
            let reported_max = std::sync::atomic::AtomicU64::new(0);
            for (index, (part, into)) in raw_parts.iter().enumerate() {
                let archive = staging.join(format!("part-{index}.zip"));
                // 部件候选：主地址优先，失败后按 mirrors 顺序兜底（同一份字节、同一个 sha1）。
                // 有跨地址兜底时先给每个候选「首次 429 立刻返回」的零等待预算：
                // GitGud 限流时秒切静态兜底包，而不是让玩家在主地址干等半小时；
                // 兜底也走不通，再把主地址排回默认长预算队列按 Retry-After 等槽位。
                let candidates: Vec<String> = std::iter::once(part.url.clone())
                    .chain(part.mirrors.iter().cloned())
                    .collect();
                let has_fallback = candidates.len() > 1;
                let mut attempts: Vec<(String, String, Option<std::time::Duration>)> = candidates
                    .iter()
                    .enumerate()
                    .map(|(candidate_index, url)| {
                        let label = if candidate_index == 0 {
                            "主地址".to_string()
                        } else {
                            format!("备用地址 {candidate_index}")
                        };
                        let budget = has_fallback.then_some(std::time::Duration::ZERO);
                        (label, url.clone(), budget)
                    })
                    .collect();
                let mut failures: Vec<(String, crate::core::error::LauncherErrorDto)> = Vec::new();
                let mut fetched = false;
                let mut attempt_index = 0usize;
                while attempt_index < attempts.len() {
                    let (label, candidate_url, budget) = attempts[attempt_index].clone();
                    attempt_index += 1;
                    if cancel.load(Ordering::SeqCst) {
                        return Err(cancelled());
                    }
                    let identity = candidate_url.as_str();
                    let reusable = archive_reusable(&archive, part.sha1.as_deref(), identity);
                    if reusable {
                        fetched = true;
                        break;
                    }
                    if archive.exists() {
                        clear_archive(&archive);
                    }
                    let progress_task = Arc::new(Mutex::new(dto.clone()));
                    let progress_last = Mutex::new(std::time::Instant::now());
                    let progress_host = host.clone();
                    let progress = |done: u64, total: u64| {
                        let (mut emit_done, emit_total) = if let Some(budget) = fixed_budget {
                            (base_bytes.saturating_add(done).min(budget), budget)
                        } else if multi_part {
                            // 没有可用总体积（只可能是未来清单缺 size）：报累计字节，不画假百分比。
                            (base_bytes.saturating_add(done), 0)
                        } else {
                            (done, total)
                        };
                        if fixed_budget.is_some() || multi_part {
                            let previous = reported_max.fetch_max(emit_done, Ordering::SeqCst);
                            emit_done = emit_done.max(previous);
                        }
                        report_bounded_progress(
                            &progress_host,
                            &progress_task,
                            &progress_last,
                            emit_done,
                            emit_total,
                            "installDownloading",
                            "正在下载安装包",
                        );
                    };
                    // 后面还有跨 host 兜底候选时，当前候选只给一次机会：直连被阻断/限流后立刻
                    // 换静态镜像，不让玩家陪不通的主地址跑完六轮退避和限流等待。
                    let more_candidates = has_fallback && attempt_index < attempts.len();
                    let result = if more_candidates {
                        tauri::async_runtime::block_on(download::download_fast_fallback(
                            &client,
                            &candidate_url,
                            &archive,
                            part.sha1.as_deref(),
                            &cancel,
                            &progress,
                        ))
                    } else {
                        match budget {
                            Some(budget) => tauri::async_runtime::block_on(
                                download::download_with_rate_limit_budget(
                                    &client,
                                    &candidate_url,
                                    &archive,
                                    part.sha1.as_deref(),
                                    &cancel,
                                    &progress,
                                    budget,
                                ),
                            ),
                            None => tauri::async_runtime::block_on(download::download(
                                &client,
                                &candidate_url,
                                &archive,
                                part.sha1.as_deref(),
                                &cancel,
                                &progress,
                            )),
                        }
                    };
                    match result {
                        Ok(_) => {
                            mark_archive_source(&archive, identity);
                            fetched = true;
                            break;
                        }
                        Err(err) => {
                            if cancel.load(Ordering::SeqCst) {
                                return Err(cancelled());
                            }
                            if archive.exists() {
                                clear_archive(&archive);
                            }
                            let primary_rate_limited = has_fallback
                                && label == "主地址"
                                && err.code
                                    == crate::core::error::ErrorCode::SourceRateLimited.as_str();
                            failures.push((label, err));
                            if primary_rate_limited && attempts.len() == candidates.len() {
                                attempts.push((
                                    "主地址（排队）".to_string(),
                                    candidates[0].clone(),
                                    None,
                                ));
                            }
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
        }

        dto.progress = Some(TaskProgressDto {
            done: 0,
            total: 0,
            unit: "files".to_string(),
            message: "正在校验安装包".to_string(),
            message_key: "installVerifying".to_string(),
        });
        emit_task(&host, &dto);

        let mut root: Option<PathBuf> = None;
        // 目录明确给了压缩包密码就优先用它；没给或不对时，再试各网盘来源的提取码
        // （不少作者把分享提取码兼作压缩包密码）。
        let mut passwords: Vec<String> = Vec::new();
        let explicit = archive_password
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if let Some(password) = explicit {
            passwords.push(password.to_string());
        }
        for source in &entry.sources {
            if let Some(code) = source
                .passcode
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                if !passwords.iter().any(|item| item == code) {
                    passwords.push(code.to_string());
                }
            }
        }
        for (index, part) in parts.iter().enumerate() {
            let archive = staging.join(format!("part-{index}.zip"));
            let unpacked = staging.join(format!("part-{index}"));
            let _ = std::fs::remove_dir_all(&unpacked);
            if let Err(err) = install::extract_into_with_passwords(
                &part.archive,
                &unpacked,
                &passwords,
                Some(&cancel),
            ) {
                if err.code == crate::core::error::ErrorCode::TaskCancelled.as_str() {
                    return Err(err);
                }
                // 无法解压的归档不再留到下一轮重试：否则无 SHA-1 的包会每次复用同一份坏 zip 死循环。
                clear_archive(&part.archive);
                return Err(err);
            }
            let inner = if part.into.is_some() {
                install::resolve_payload_root(&unpacked)?
            } else {
                install::resolve_extracted_root(&unpacked, Some(&entry.name))?
            };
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
                let declared = declared_native_executable(&root, game_def.as_ref());
                let probed = if declared.is_none() {
                    install::probe_executable(&root).filter(|probed| {
                        crate::engine::paths::resolve_relative(&root, probed)
                            .map(|path| {
                                !crate::engine::runtime_pack::exe_needs_bundled_engine(&path)
                            })
                            .unwrap_or(false)
                    })
                } else {
                    None
                };
                let chosen = match declared.or(probed) {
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
                    host.games
                        .register_runtime_drivers(&host.layout.runtime_dir());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::error::ErrorCode;

    // 风险：多部件 `into` 未校验就把 `../` 拼到游戏根，zip slip 之外再多一条清单驱动的路径逃逸。
    #[test]
    fn part_into_rejects_escape_and_keeps_nested_path() {
        for bad in [
            "..",
            "../escape",
            "res/../../x",
            "/abs",
            "C:/win",
            "a\\b",
            "res/",
        ] {
            assert!(
                normalize_into(Some(bad), "parts[0]").is_err(),
                "必须拒绝非法 into：{bad}"
            );
        }
        assert_eq!(
            normalize_into(Some("res/sub"), "parts[1]")
                .unwrap()
                .as_deref(),
            Some("res/sub")
        );
        assert!(normalize_into(None, "parts[0]").unwrap().is_none());
    }

    // 风险：无 SHA-1 的 900 MB 多部件包失败重试时无条件重下，或换 URL 后误用旧包。
    #[test]
    fn archive_without_sha_reuses_only_the_same_source_url() {
        let dir = std::env::temp_dir().join(format!(
            "baka-install-reuse-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("part-0.zip");
        std::fs::write(&archive, b"complete-archive").unwrap();
        assert!(!archive_reusable(&archive, None, "https://a/1.zip"));
        mark_archive_source(&archive, "https://a/1.zip");
        assert!(archive_reusable(&archive, None, "https://a/1.zip"));
        assert!(!archive_reusable(&archive, None, "https://a/2.zip"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：直链先超时、回退网盘又缺助手时，合并错误只留下超时，前端无法在回退点弹门控续跑。
    #[test]
    fn helper_failure_wins_over_earlier_network_failure() {
        let timeout =
            crate::core::error::LauncherErrorDto::new(ErrorCode::SourceNetwork, "网络连接失败");
        let helper = crate::core::error::LauncherErrorDto::new(
            ErrorCode::SourceHelperUnavailable,
            "下载助手不可用",
        );
        let combined = combine_source_failures(
            &[("http".to_string(), timeout), ("baidu".to_string(), helper)],
            None,
        );
        assert_eq!(combined.code, "LAUNCHER_SOURCE_HELPER_UNAVAILABLE");
        let detail = combined.detail.unwrap_or_default();
        assert!(detail.contains("http") && detail.contains("baidu"));
    }

    // 风险：展示体积换算错单位，进度分母大 1000 倍，百分比永远停在 1%。
    #[test]
    fn display_size_parses_catalog_units() {
        assert_eq!(parse_display_size(Some("938 MB")), Some(938 * 1024 * 1024));
        assert_eq!(parse_display_size(Some("481 KB")), Some(481 * 1024));
        assert_eq!(
            parse_display_size(Some("1.5 GB")),
            Some(3 * 512 * 1024 * 1024)
        );
        assert_eq!(parse_display_size(Some("")), None);
        assert_eq!(parse_display_size(Some("many MB")), None);
    }
}
