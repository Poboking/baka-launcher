//! 实例、基座与目录命令。
//!
//! 这里只做参数搬运与线程调度；建/改/删/复制/校验的业务规则在
//! `engine::instance::service`。

use super::*;
use crate::engine::display::{self, DisplayDto, DisplayEngine, DisplayFixDto, WindowSize};
use crate::engine::instance::{
    create_instance, duplicate_instance_task, instance_dto, update_instance, verify_instance,
    verify_instance_deep, CreationDto, InstanceDto, InstancePatch, VerifyDto,
};
use crate::engine::origin::{self, OriginDto};
use crate::engine::tasks::{self, enqueue_remove, TaskDto};
use crate::engine::window;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[tauri::command]
pub async fn launcher_instance_list(
    state: HostState<'_>,
) -> LauncherResult<Vec<InstanceSummaryDto>> {
    let host = state.inner().clone();
    block("launcher_instance_list", move || {
        let layout = host.layout.clone();
        let instances = store::load_all_instances(&layout)?;
        // 列表只回摘要（§3）：完整实例走 launcher_instance_get。
        instances
            .iter()
            .map(|instance| instance_summary_dto(&layout, instance))
            .collect::<LauncherResult<Vec<_>>>()
    })
    .await
}

#[tauri::command]
pub async fn launcher_instance_get(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<InspectionDto> {
    let host = state.inner().clone();
    block("launcher_instance_get", move || {
        let layout = host.layout.clone();
        let instance = store::load_instance(&layout, &instance_id)?;
        let game_root = instance.game_root(&layout)?;
        let mut warnings: Vec<String> = Vec::new();

        let (absolute, exists, digest) =
            match paths::resolve_relative(&game_root, instance.executable.relative_path.trim()) {
                Ok(target) => {
                    let exists = target.is_file();
                    let digest = if exists {
                        trust::sha256_file_cached(&host, &target).ok()
                    } else {
                        None
                    };
                    (target, exists, digest)
                }
                Err(err) => {
                    warnings.push(format!("可执行路径不合法：{}", err.message));
                    (game_root.clone(), false, None)
                }
            };
        if !exists {
            // overlay 启动时会静默补内置引擎（process.rs），不能对玩家说「会被拦下」；
            // 其余隔离形态不补位，缺失即启动闸拒绝（LAUNCHER_EXECUTABLE_INVALID）。
            if instance.isolation == "overlay" {
                warnings.push("游戏程序缺失，启动时将自动补全运行时。".to_string());
            } else {
                warnings.push("可执行文件不存在，启动会被拦下。".to_string());
            }
        }
        let trusted = matches!(
            (&instance.executable_trust, &digest),
            (Some(trust), Some(actual)) if trust.sha256 == actual.sha256
        );
        let runtime_capabilities = instance
            .runtime
            .as_ref()
            .and_then(crate::engine::runtime::capabilities_of);
        if instance.runtime.is_some() && runtime_capabilities.is_none() {
            warnings.push("该实例声明的运行时在本机不可用（启动会被拦下）".to_string());
        }
        if instance.state != "ready" {
            warnings.push(format!("实例当前状态：{}", instance.state));
        }

        let save_roots: Vec<String> = instance
            .save_roots
            .iter()
            .filter_map(store::root_spec_relative_path)
            .filter_map(|rel| paths::resolve_relative(&game_root, rel).ok())
            .map(|path| path.to_string_lossy().to_string())
            .collect();

        let inspection = InspectionDto {
            instance: instance_dto(&layout, &instance)?,
            executable: ExecutableInspectionDto {
                absolute_path: absolute.to_string_lossy().to_string(),
                exists,
                // 现行的哈希才是「当前程序是什么」的真话；读不到现行摘要时才退回登记值。
                sha256: digest
                    .as_ref()
                    .map(|actual| actual.sha256.clone())
                    .or_else(|| instance.executable.sha256.clone()),
                trusted,
                // 只有真的算出了摘要且与登记不同才算被改；文件被占用读不到摘要不是「被篡改」。
                changed_since_trust: exists
                    && matches!(
                        (&instance.executable_trust, &digest),
                        (Some(trust), Some(actual)) if trust.sha256 != actual.sha256
                    ),
            },
            runtime: RuntimeInspectionDto {
                required: serde_json::to_value(instance.runtime.as_ref())
                    .ok()
                    .filter(|value| !value.is_null()),
                resolved: None,
                capabilities: runtime_capabilities,
            },
            paths: PathsDto {
                instance_root: layout
                    .instance_root(&instance.id)?
                    .to_string_lossy()
                    .to_string(),
                game_root: game_root.to_string_lossy().to_string(),
                save_roots,
                log_dir: layout.logs_dir(&instance.id)?.to_string_lossy().to_string(),
                backup_dir: layout
                    .backups_dir(&instance.id)?
                    .to_string_lossy()
                    .to_string(),
            },
            warnings,
        };
        Ok(inspection)
    })
    .await
}

/// `launcher_instance_usage`：实例独占占用（体积 + 条目数）。
///
/// 单独一条命令：详情页打开时不该为了一个展示字段去遍历十几万目录条目。
///
/// 口径是「这条实例自己多吃掉的盘」，不是「目录里所有文件的尺寸之和」：
/// overlay 里绝大多数文件是基座的硬链接，链接数 > 1 的字节基座已经付过账，
/// 再按满尺寸累加一遍会报出 604 MB 这种既吓人又不真实的数字，还得为它扫 16k 个条目。
/// 事务快照同理——那是内部账。
#[tauri::command]
pub async fn launcher_instance_usage(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<DiskUsageDto> {
    let host = state.inner().clone();
    block("launcher_instance_usage", move || {
        let layout = &host.layout;
        let root = layout.instance_root(&instance_id)?;
        let base_files = store::load_instance(layout, &instance_id)
            .ok()
            .and_then(|instance| {
                let base_id = instance.base_id?;
                layout.base_files_dir(&instance.game_id, &base_id).ok()
            });
        Ok(owned_usage_with_base(&root, base_files.as_deref()))
    })
    .await
}

/// `launcher_instance_verify`：按持久化清单只读校验基座，不修复、不覆盖。
///
/// 玩家不需要决定「要不要校验」：UI 在实例详情里自动调用，发现差异只展示可执行动作。
#[tauri::command]
pub async fn launcher_instance_verify(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<VerifyDto> {
    let host = state.inner().clone();
    block("launcher_instance_verify", move || {
        verify_instance(&host, &instance_id)
    })
    .await
}

/// 全量 BLAKE3 校验：不读热缓存，能抓到同尺寸且保留 mtime 的篡改。
/// 603 MB / 16k 文件在 Defender 开启时约 16 s，只应由显式动作触发。
#[tauri::command]
pub async fn launcher_instance_verify_deep(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<VerifyDto> {
    let host = state.inner().clone();
    block("launcher_instance_verify_deep", move || {
        verify_instance_deep(&host, &instance_id)
    })
    .await
}

/// `launcher_instance_create({ request, profile })`：宿主不认识 adapter，profile 由 TS 编译。
#[tauri::command]
pub async fn launcher_instance_create(
    state: HostState<'_>,
    request: CreateInstanceRequest,
    profile: LaunchProfileDto,
) -> LauncherResult<CreationDto> {
    let host = state.inner().clone();
    block("launcher_instance_create", move || {
        create_instance(&host, request, profile)
    })
    .await
}

#[tauri::command]
pub async fn launcher_instance_update(
    state: HostState<'_>,
    instance_id: String,
    patch: InstancePatch,
) -> LauncherResult<InstanceDto> {
    let host = state.inner().clone();
    block("launcher_instance_update", move || {
        update_instance(&host, &instance_id, patch)
    })
    .await
}

/// 移除实例：交给任务队列，返回任务快照。
///
/// 删一棵 1.2 GB / 数千条目的树在机械盘上要十几秒，同步命令只会给玩家一颗
/// 没有任何变化的灰按钮——他分不清是在删、还是已经卡死。返回任务之后，
/// 界面就有 done/total 可以画进度条，结束时也有一条终态可以报。
#[tauri::command]
pub async fn launcher_instance_remove(
    state: HostState<'_>,
    instance_id: String,
    delete_files: bool,
    keep_backups: Option<bool>,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    Ok(enqueue_remove(
        &host,
        &instance_id,
        delete_files,
        keep_backups.unwrap_or(false),
    ))
}

#[tauri::command]
pub async fn launcher_instance_duplicate(
    state: HostState<'_>,
    instance_id: String,
    name: Option<String>,
) -> LauncherResult<CreationDto> {
    let host = state.inner().clone();
    block("launcher_instance_duplicate", move || {
        duplicate_instance_task(&host, &instance_id, name)
    })
    .await
}

#[tauri::command]
pub async fn launcher_base_list(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<Vec<rollback::BaseVersionDto>> {
    let host = state.inner().clone();
    block("launcher_base_list", move || {
        rollback::list_bases(&host.layout, &instance_id)
    })
    .await
}

#[tauri::command]
pub async fn launcher_base_switch(
    state: HostState<'_>,
    instance_id: String,
    base_id: String,
) -> LauncherResult<tasks::TaskDto> {
    let host = state.inner().clone();
    block("launcher_base_switch", move || {
        // 先在 IPC 线程做廉价前置检查；真正的重建交给任务中心。
        let instance = store::load_instance(&host.layout, &instance_id)?;
        if instance.state != "ready" || instance.isolation != "overlay" {
            return Err(LauncherErrorDto::new(
                ErrorCode::InstanceNotReady,
                "实例还没准备好，不能切换版本",
            )
            .detail(format!(
                "state={} isolation={}",
                instance.state, instance.isolation
            )));
        }
        Ok(tasks::enqueue_base_switch(&host, &instance_id, &base_id))
    })
    .await
}

/// 修复实例文件：`incomplete` 的 overlay 实例走整实例重建；`ready` 的 overlay 实例走
/// 定向漂移恢复（只动 overlay，不碰只读基座）。其余形态不支持自动修复。
#[tauri::command]
pub async fn launcher_instance_repair(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<tasks::TaskDto> {
    let host = state.inner().clone();
    block("launcher_instance_repair", move || {
        let instance = store::load_instance(&host.layout, &instance_id)?;
        let supported = matches!(
            (instance.state.as_str(), instance.isolation.as_str()),
            ("incomplete", "overlay") | ("ready", "overlay")
        );
        if !supported {
            return Err(LauncherErrorDto::new(
                ErrorCode::InstanceNotReady,
                "当前实例不支持自动修复，请重新导入游戏或重建实例",
            )
            .detail(format!(
                "state={} isolation={}",
                instance.state, instance.isolation
            )));
        }
        Ok(tasks::enqueue_repair(&host, &instance_id))
    })
    .await
}

#[tauri::command]
pub async fn launcher_restore_points(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<Vec<transaction::RestorePointDto>> {
    let host = state.inner().clone();
    block("launcher_restore_points", move || {
        transaction::restore_points(&host.layout, &instance_id)
    })
    .await
}

#[tauri::command]
pub async fn launcher_restore_last(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<InstanceDto> {
    let host = state.inner().clone();
    block("launcher_restore_last", move || {
        let instance = rollback::restore_last(&host, &instance_id)?;
        instance_dto(&host.layout, &instance)
    })
    .await
}

/// 显示面读数：字体、字号、行高、窗口尺寸，以及「本机能不能满足」。
///
/// 这些值全在 `emuera.config` 里，玩家改坏了也只会表现成"字乱、窗口出屏"，不会报错。
/// 所以详情页要能直接看到读数与缺失状态，而不是让玩家去猜。
#[tauri::command]
pub async fn launcher_instance_display(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<DisplayDto> {
    let host = state.inner().clone();
    block("launcher_instance_display", move || {
        let layout = host.layout.clone();
        let instance = store::load_instance(&layout, &instance_id)?;
        let root = instance.game_root(&layout)?;
        // 自适应窗口默认开启：详情页打开时就把未选全屏的可写实例切到当前屏幕自适应
        // （配置还不存在的首次启动不在这里造文件，留给启动前预检）。
        let writable = matches!(instance.isolation.as_str(), "overlay" | "copy");
        if writable && !host.running_map().contains_key(&instance_id) {
            window::ensure_adaptive_default(
                &root,
                instance.runtime_id(),
                screen_work_area(),
                crate::platform::screen::system_scale(),
                false,
                false,
            );
        }
        Ok(read_display(&root, instance.runtime_id()))
    })
    .await
}

/// 一键修复：缺字体换成可用的、缺字符画字体从共享缓存补、窗口出屏就夹回工作区。
///
/// 只写可写域（overlay / copy）；外部游戏目录一个字都不动 —— 那是玩家的原目录。
#[tauri::command]
pub async fn launcher_instance_display_fix(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<DisplayFixDto> {
    let host = state.inner().clone();
    block("launcher_instance_display_fix", move || {
        let layout = host.layout.clone();
        let instance = store::load_instance(&layout, &instance_id)?;
        let root = instance.game_root(&layout)?;
        if !matches!(instance.isolation.as_str(), "overlay" | "copy") {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceNotApproved,
                "这个实例指向外部游戏目录，改动会被拒绝",
            )
            .detail(format!("isolation={}", instance.isolation)));
        }
        if window::engine_of(instance.runtime_id()) != DisplayEngine::Emuera {
            return Err(LauncherErrorDto::new(
                ErrorCode::PlatformUnsupported,
                "当前游戏引擎不支持修复显示设置",
            ));
        }
        let mut fixed: Vec<String> = Vec::new();
        if crate::engine::font_fallback::ensure(&root).is_some() {
            fixed.push("font".to_string());
        }
        match crate::engine::runtime_pack::inject_fonts_silent(&layout, &root) {
            Ok(filled) if !filled.is_empty() => fixed.push("aaFont".to_string()),
            Ok(_) => {}
            // 字体下载失败不该让「修复」整条失败：字体名与窗口可能已经修好了，
            // 报一个总失败等于把它们也白做。
            Err(err) => eprintln!("[launcher] 字符画字体补齐失败：{}", err.message),
        }
        if display::fit_root(&root).is_some() {
            fixed.push("window".to_string());
        }
        Ok(DisplayFixDto {
            display: read_display(&root, instance.runtime_id()),
            fixed,
        })
    })
    .await
}

/// 切换窗口模式（自适应窗口 / 全屏），按运行时写对应引擎的配置文件。
///
/// 不在运行中动配置：游戏退出时可能自己回写配置，盖掉我们的修改；也绝不替玩家杀游戏。
/// 只写可写域（overlay / copy），外部游戏目录与 `display_fix` 同一条边界。
#[tauri::command]
pub async fn launcher_instance_window_set(
    state: HostState<'_>,
    instance_id: String,
    mode: String,
) -> LauncherResult<DisplayDto> {
    let host = state.inner().clone();
    block("launcher_instance_window_set", move || {
        let layout = host.layout.clone();
        let instance = store::load_instance(&layout, &instance_id)?;
        let mode = window::parse_mode(&mode)?;
        let is_running = host.running_map().contains_key(&instance_id);
        if is_running {
            return Err(LauncherErrorDto::new(
                ErrorCode::InstanceBusy,
                "游戏正在运行，退出后再调整窗口设置",
            ));
        }
        if !matches!(instance.isolation.as_str(), "overlay" | "copy") {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceNotApproved,
                "这个实例指向外部游戏目录，改动会被拒绝",
            )
            .detail(format!("isolation={}", instance.isolation)));
        }
        let root = instance.game_root(&layout)?;
        let work = screen_work_area();
        let scale = crate::platform::screen::system_scale();
        window::apply(&root, instance.runtime_id(), mode, work, scale)?;
        Ok(read_display(&root, instance.runtime_id()))
    })
    .await
}

fn screen_work_area() -> Option<WindowSize> {
    crate::platform::screen::work_area().map(|rect| WindowSize {
        width: rect.width,
        height: rect.height,
    })
}

/// 读一次显示面读数。字体表只在本机取，拿不到就让 `fontInstalled` 为 null（放弃判定）。
fn read_display(root: &Path, runtime_id: Option<&str>) -> DisplayDto {
    let installed = crate::platform::fonts::families();
    window::report(
        root,
        runtime_id,
        &installed,
        screen_work_area(),
        crate::platform::screen::system_scale(),
    )
}

#[tauri::command]
pub async fn launcher_instance_open_folder(
    state: HostState<'_>,
    instance_id: String,
    which: String,
) -> LauncherResult<()> {
    let host = state.inner().clone();
    block("launcher_instance_open_folder", move || {
        let layout = host.layout.clone();
        let instance = store::load_instance(&layout, &instance_id)?;
        let target = match which.as_str() {
            "instance" => layout.instance_root(&instance_id)?,
            "game" => instance.game_root(&layout)?,
            "logs" => layout.logs_dir(&instance_id)?,
            "backups" => layout.backups_dir(&instance_id)?,
            "staging" => layout.staging_dir(&instance_id)?,
            other => {
                return Err(internal("未知的目录类型").detail(format!("which={other}")));
            }
        };
        std::fs::create_dir_all(&target)
            .map_err(|e| crate::core::error::io_failure("创建目录", &target, &e))?;
        let shown = target.display().to_string();
        if let Some(problem) = crate::platform::shell::unc_path_problem(&shown) {
            return Err(internal(problem));
        }
        // 打开目录本身：opener 的 reveal 对目录只会停在父目录并高亮它。
        crate::platform::shell::open_directory(&target)
            .map_err(|e| internal("无法打开系统资源管理器").detail(e.to_string()))
    })
    .await
}

/// 手动指定实例本体来源（清单条目 id 或 http(s) 链接），写入 `confidence = manual`。
/// 手动来源优先级最高，后续推断与批量检查都不会覆盖它。
#[tauri::command]
pub async fn launcher_instance_set_origin(
    state: HostState<'_>,
    instance_id: String,
    source: String,
) -> LauncherResult<OriginDto> {
    let host = state.inner().clone();
    block("launcher_instance_set_origin", move || {
        origin::set_manual(&host, &instance_id, &source)
    })
    .await
}

/// 后台批量检查全部实例的本体版本：受控并发、逐实例事件、可取消、单实例失败隔离。
/// 结果经 `baka:launcher-instance-updates` 事件推送，带结果缓存 TTL。
#[tauri::command]
pub async fn launcher_instance_check_all(
    state: HostState<'_>,
    force: Option<bool>,
) -> LauncherResult<TaskDto> {
    let host = state.inner().clone();
    block("launcher_instance_check_all", move || {
        let (dto, cancel) = tasks::enqueue(&host, None, "instanceCheckAll");
        let host_worker = host.clone();
        let task_id = dto.id.clone();
        let spawned = tasks::launch(&host, dto.clone(), move || {
            run_instance_check_all_worker(host_worker, task_id, force.unwrap_or(false), cancel);
        });
        Ok(spawned)
    })
    .await
}

fn run_instance_check_all_worker(
    host: Arc<LauncherHost>,
    task_id: String,
    force: bool,
    cancel: Arc<AtomicBool>,
) {
    let mut dto = match host
        .tasks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&task_id)
        .map(|slot| slot.dto.clone())
    {
        Some(dto) => dto,
        None => return,
    };
    if dto.state == "cancelled" || cancel.load(Ordering::SeqCst) {
        return;
    }
    dto.state = "running".to_string();
    dto.started_at = Some(iso_now());

    let progress_task = Arc::new(Mutex::new(dto.clone()));
    let progress_last = Mutex::new(std::time::Instant::now());
    let progress_host = host.clone();
    let progress = Arc::new(move |done: u64, total: u64| {
        tasks::report_bounded_progress(
            &progress_host,
            &progress_task,
            &progress_last,
            done,
            total,
            "instanceCheckAll",
            "正在检查本体更新",
        );
    });

    match origin::check_all(&host, force, &cancel, &*progress) {
        Ok(outcome) => {
            if outcome.cancelled {
                tasks::cancel_task(&host, dto, "已取消");
            } else {
                tasks::succeed(
                    &host,
                    dto,
                    json!({ "results": outcome.results, "fromCache": outcome.from_cache }),
                    "检查完成",
                );
            }
        }
        Err(err) => {
            tasks::fail(&host, dto, err);
        }
    }
}
