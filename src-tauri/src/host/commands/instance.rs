//! 实例、基座与目录命令。

use super::*;
use crate::engine::process;

/* ------------------------------- 窗口 ------------------------------- */

/// `launcher_window_ready`：前端首帧画完后的"可以显示了"。
///
/// 窗口在 `tauri.conf` 里是 `visible:false`，前端用这一条命令负责 show：
/// 放在前端是为了等 React 真正提交完首帧；写成一个宿主命令是为了**不把
/// `@tauri-apps/api/window` 拖进主包**（+16 KB raw 就为了调一次 show 不划算）。
#[tauri::command]
pub async fn launcher_window_ready(app: tauri::AppHandle) -> LauncherResult<()> {
    use tauri::Manager;
    if let Some(window) = app.get_webview_window("main") {
        return window
            .show()
            .map_err(|err| internal("显示窗口失败").detail(err.to_string()));
    }
    Ok(())
}

/// `launcher_window_background`：把窗口底色换成当前主题的底色。
///
/// WebView 提交首帧以前，屏幕上露出的是宿主窗口的底色；`tauri.conf` 只能写死一个值，
/// 浅色主题冷启动就会先闪一下深色。前端在 show 之前把 `--color-background` 的计算值
/// 递进来，宿主只做解析与设置，**不复制调色板**——颜色仍然只有 `tokens.css` 一份。
///
/// 设置失败不报错：不支持改底色的平台最多退回配置里的颜色，不值得拦住启动。
#[tauri::command]
pub async fn launcher_window_background(
    app: tauri::AppHandle,
    color: String,
) -> LauncherResult<()> {
    use tauri::Manager;
    let Some([red, green, blue, alpha]) = parse_hex_rgb(&color) else {
        return Err(internal("窗口底色格式无效").detail(color));
    };
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.set_background_color(Some(tauri::window::Color(red, green, blue, alpha)));
    }
    Ok(())
}

/// `#rrggbb` → RGBA。只认这一种写法：前端递的是 CSS 变量的计算值，格式由
/// `tokens.css` 定死，宿主不需要第二套颜色语法。
fn parse_hex_rgb(value: &str) -> Option<[u8; 4]> {
    let body = value.strip_prefix('#').filter(|body| body.len() == 6)?;
    let mut rgba = [0_u8, 0, 0, 255];
    for (slot, pair) in rgba.iter_mut().zip(body.as_bytes().chunks(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(rgba)
}

/* ------------------------------- 实例 ------------------------------- */

#[tauri::command]
pub async fn launcher_instance_list(state: HostState<'_>) -> LauncherResult<Vec<InstanceDto>> {
    let host = state.inner().clone();
    block("launcher_instance_list", move || {
        let layout = host.layout.clone();
        let instances = store::load_all_instances(&layout)?;
        instances
            .iter()
            .map(|instance| instance_dto(&layout, instance))
            .collect()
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
                        trust::sha256_file(&target).ok()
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
            warnings.push("可执行文件不存在（启动会被拦下）".to_string());
        }
        let trusted = match (&instance.executable_trust, &digest) {
            (Some(trust), Some(digest)) => trust.sha256 == digest.sha256,
            _ => false,
        };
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
                sha256: instance
                    .executable
                    .sha256
                    .clone()
                    .or_else(|| digest.as_ref().map(|d| d.sha256.clone())),
                trusted,
                changed_since_trust: instance.executable_trust.is_some() && exists && !trusted,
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
        let root = host.layout.instance_root(&instance_id)?;
        Ok(owned_usage(&root))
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

pub(crate) fn verify_instance(host: &LauncherHost, instance_id: &str) -> LauncherResult<VerifyDto> {
    verify_instance_mode(host, instance_id, false)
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

pub(crate) fn verify_instance_deep(
    host: &LauncherHost,
    instance_id: &str,
) -> LauncherResult<VerifyDto> {
    verify_instance_mode(host, instance_id, true)
}

fn verify_instance_mode(
    host: &LauncherHost,
    instance_id: &str,
    deep: bool,
) -> LauncherResult<VerifyDto> {
    let layout = host.layout.clone();
    let instance = store::load_instance(&layout, instance_id)?;
    let base_id = instance.base_id.clone().ok_or_else(|| {
        LauncherErrorDto::new(
            ErrorCode::InstanceNotReady,
            "该实例未使用基座，无法校验文件",
        )
    })?;
    let base = store::load_base(&layout, &instance.game_id, &base_id)?;
    let manifest_path = layout.base_manifest_file(&instance.game_id, &base_id)?;
    let bytes = std::fs::read(&manifest_path).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::InstanceNotReady, "基座清单缺失")
            .detail(format!("{}：{err}", manifest_path.display()))
    })?;
    let manifest = Manifest::decode(&bytes).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::InstanceNotReady, "基座清单不可读").detail(err.to_string())
    })?;
    let files_dir = layout.base_files_dir(&instance.game_id, &base_id)?;
    let cache_path = layout.base_verify_cache_file(&instance.game_id, &base_id)?;
    let (findings, next_cache) = if deep {
        let findings = manifest.verify(&files_dir).map_err(|err| {
            internal("校验基座失败").detail(format!("{}：{err}", files_dir.display()))
        })?;
        (findings, None)
    } else {
        let cache = std::fs::read(&cache_path)
            .ok()
            .and_then(|bytes| VerifyCache::decode(&bytes).ok());
        let (findings, cache) = manifest
            .verify_with_cache(&files_dir, cache.as_ref())
            .map_err(|err| {
                internal("校验基座失败").detail(format!("{}：{err}", files_dir.display()))
            })?;
        (findings, Some(cache))
    };

    if let Some(next_cache) = next_cache {
        if let Ok(bytes) = next_cache.encode() {
            if let Err(err) = store::atomic_write(&cache_path, &bytes) {
                // 缓存只影响下次校验速度，不能把“校验通过/失败”变成写盘结果。
                eprintln!(
                    "[launcher] 写校验缓存失败：path={} err={}",
                    cache_path.display(),
                    err.message
                );
            }
        }
    }
    let identity = manifest.identity();
    let identity_matches = base.identity.is_empty() || base.identity == identity;
    Ok(VerifyDto {
        ok: findings.is_empty() && identity_matches,
        identity,
        recorded_identity: base.identity,
        identity_matches,
        checked_at: now(),
        findings,
    })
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

pub(crate) fn create_instance(
    host: &Arc<LauncherHost>,
    request: CreateInstanceRequest,
    profile: LaunchProfileDto,
) -> LauncherResult<CreationDto> {
    host.layout.ensure_root()?;
    let name = clamp_name(&request.name)?;
    let isolation = request.isolation.clone();
    match isolation.as_str() {
        "shared" | "copy" | "overlay" => {}
        other => {
            return Err(internal("未知的隔离模式").detail(other.to_string()));
        }
    }

    let source = PathBuf::from(&request.source_root);
    if !source.is_absolute() || is_unc(&source) {
        return Err(LauncherErrorDto::new(
            ErrorCode::SourceNotApproved,
            "游戏根必须是本机绝对路径",
        )
        .detail(request.source_root.clone()));
    }
    let canonical_source = std::fs::canonicalize(&source).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::SourceNotApproved, "游戏根目录不可用")
            .detail(format!("{}：{err}", source.display()))
    })?;
    if !canonical_source.is_dir() {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "游戏根不是目录")
                .detail(canonical_source.display().to_string()),
        );
    }
    if !store::is_source_approved(&host.layout, &canonical_source)? {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "这个目录还没有经过批准").detail(
                format!(
                    "{}：请先用「选择游戏目录」走原生对话框授权",
                    canonical_source.display()
                ),
            ),
        );
    }

    if isolation == "overlay" {
        return create_overlay_instance(host, request, profile, canonical_source, name);
    }

    let id = new_instance_id();
    let timestamp = now();
    let instance = StoredInstance {
        schema_version: store::INSTANCE_SCHEMA_VERSION,
        id: id.clone(),
        name,
        adapter_id: request.adapter_id.clone(),
        game_id: request.game_id.clone(),
        created_at: timestamp.clone(),
        updated_at: timestamp,
        source_root: Some(canonical_source.to_string_lossy().to_string()),
        isolation: isolation.to_string(),
        state: if isolation == "copy" {
            "preparing".to_string()
        } else {
            "ready".to_string()
        },
        // P1 才建立 BaseInstall；在此之前 shared 实例保持 legacy 原地启动，不谎报 hardlink。
        base_id: None,
        overlay_mode: if isolation == "copy" {
            "copy".to_string()
        } else {
            "legacy".to_string()
        },
        save_policy: if isolation == "copy" {
            "copy".to_string()
        } else {
            "legacy".to_string()
        },
        executable: StoredExecutable {
            relative_path: profile.executable.relative_path.clone(),
            args: profile.executable.args.clone(),
            env: profile.executable.env.clone(),
            window_mode: profile.executable.window_mode.clone(),
            // 哈希由宿主算；JS 传的值根本进不来
            sha256: None,
        },
        runtime: request.runtime_id.clone().map(store::RuntimeRef::from_id),
        content: Default::default(),
        locale: profile.locale.clone().or_else(|| request.locale.clone()),
        encoding: profile
            .encoding
            .clone()
            .or_else(|| request.encoding.clone()),
        save_roots: profile.save_roots.clone(),
        content_roots: profile.content_roots.clone(),
        executable_trust: None,
        launch_count: 0,
        last_launched_at: None,
        last_exit: None,
        notes: request.notes.clone(),
        tags: None,
    };

    // 校验链第 2~5 步 + 建库时的哈希（此时游戏根是**源根**：copy 还没发生）
    let target = process::resolve_executable(&instance, &canonical_source)?;
    let digest = trust::sha256_file(&target)?;
    let mut instance = instance;
    instance.executable.sha256 = Some(digest.sha256.clone());
    // 玩家不做信任裁决：实例建立时由宿主直接登记（启动前仍会逐次复算）。
    instance.executable_trust = Some(trust::make_auto_trust(&digest, &now()));

    host.layout.ensure_instance_dirs(&id)?;
    if isolation == "copy" {
        // 空源目录也要有 `game/`：复制任务只按文件流抄，不会替实例建根。
        // 建目录放在**写清单之前**——否则建不出来时会留下一个已登记的"准备中"僵尸实例。
        let dest = host.layout.game_dir(&id)?;
        std::fs::create_dir_all(&dest)
            .map_err(|err| crate::engine::error::io_failure("创建实例游戏目录", &dest, &err))?;
    }
    store::save_instance(&host.layout, &instance)?;
    {
        let mut registry = store::load_registry(&host.layout)?;
        registry.upsert(instance.registry_entry());
        store::save_registry(&host.layout, &mut registry)?;
    }
    host.emit_instance_change("created", &id);

    let task = if isolation == "copy" {
        let dest = host.layout.game_dir(&id)?;
        let skip = if request.include_saves {
            Vec::new()
        } else {
            save_root_paths(&instance, &canonical_source)
        };
        Some(tasks::enqueue_copy(
            host,
            &id,
            "instance-copy",
            canonical_source.clone(),
            dest,
            skip,
        ))
    } else {
        None
    };

    Ok(CreationDto {
        instance: instance_dto(&host.layout, &instance)?,
        task,
    })
}

/// 新建 overlay 实例：由引擎落 `preparing` 清单；命令侧只负责组装请求并起任务。
use crate::engine::instance::register_overlay_instance;

fn create_overlay_instance(
    host: &Arc<LauncherHost>,
    request: CreateInstanceRequest,
    profile: LaunchProfileDto,
    source: PathBuf,
    name: String,
) -> LauncherResult<CreationDto> {
    // 本地目录导入：源目录的 sav/ 一并带进 overlay（默认带，见 CreateInstanceRequest）。
    let adopt_saves = request.include_saves;
    let (instance, base_id, skip) =
        register_overlay_instance(host, request, profile, source.clone(), name)?;
    let task = tasks::enqueue_overlay(
        host,
        &instance.id,
        &instance.game_id,
        &base_id,
        source,
        skip,
        adopt_saves,
        None,
    );
    Ok(CreationDto {
        instance: instance_dto(&host.layout, &instance)?,
        task: Some(task),
    })
}

#[tauri::command]
pub async fn launcher_instance_update(
    state: HostState<'_>,
    instance_id: String,
    patch: InstancePatch,
) -> LauncherResult<InstanceDto> {
    let host = state.inner().clone();
    block("launcher_instance_update", move || {
        let layout = host.layout.clone();
        let _guard = host.manifest_io.lock().unwrap_or_else(|e| e.into_inner());
        let mut instance = store::load_instance(&layout, &instance_id)?;

        if let Some(name) = patch.name.as_deref() {
            instance.name = clamp_name(name)?;
        }
        if let Some(args) = patch.args {
            process::validate_argv(&args)?;
            instance.executable.args = args;
        }
        if let Some(env) = patch.env {
            // 形状闸与启动时同一份（别让坏 key 拖到启动才炸）
            process::build_env(&env)?;
            instance.executable.env = env;
        }
        if let Some(locale) = patch.locale {
            instance.locale = Some(locale);
        }
        if let Some(encoding) = patch.encoding {
            instance.encoding = Some(encoding);
        }
        if let Some(runtime_id) = patch.runtime_id {
            match runtime_id {
                Some(id) => {
                    let mut runtime = instance
                        .runtime
                        .take()
                        .unwrap_or_else(|| store::RuntimeRef::from_id(id.clone()));
                    runtime.id = id;
                    instance.runtime = Some(runtime);
                }
                None => instance.runtime = None,
            }
        }
        if patch.notes.is_some() {
            instance.notes = patch.notes;
        }
        if patch.tags.is_some() {
            instance.tags = patch.tags;
        }
        if let Some(relative) = patch.executable_relative_path.as_deref() {
            let relative = relative.trim().to_string();
            if relative != instance.executable.relative_path {
                let mut candidate = instance.clone();
                candidate.executable.relative_path = relative;
                let game_root = candidate.game_root(&layout)?;
                let target = process::resolve_executable(&candidate, &game_root)?;
                let digest = trust::sha256_file(&target)?;
                instance.executable.relative_path = candidate.executable.relative_path;
                instance.executable.sha256 = Some(digest.sha256);
                // 换 exe = 信任作废（ADR-0008 决策 1）
                instance.executable_trust = None;
            }
        }
        instance.updated_at = now();
        store::save_instance(&layout, &instance)?;
        let mut registry = store::load_registry(&layout)?;
        registry.upsert(instance.registry_entry());
        store::save_registry(&layout, &mut registry)?;
        drop(_guard);
        host.emit_instance_change("updated", &instance_id);
        instance_dto(&layout, &instance)
    })
    .await
}

#[tauri::command]
pub async fn launcher_instance_remove(
    state: HostState<'_>,
    instance_id: String,
    delete_files: bool,
    keep_backups: Option<bool>,
) -> LauncherResult<()> {
    let host = state.inner().clone();
    block("launcher_instance_remove", move || {
        remove_instance(
            &host,
            &instance_id,
            delete_files,
            keep_backups.unwrap_or(false),
        )
    })
    .await
}

/// `launcher_instance_remove` 的同步实现（抽出来给测试直调；三条硬顺序写在函数里）。
pub(crate) fn remove_instance(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    delete_files: bool,
    keep_backups: bool,
) -> LauncherResult<()> {
    let layout = host.layout.clone();
    // 先停进程（"先停再删"是硬顺序）
    if host.running_map().contains_key(instance_id) {
        let _ = process::stop_blocking(host, instance_id, true, Some(10_000));
    }
    if host.running_map().contains_key(instance_id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::InstanceBusy, "进程还没停下来，实例未删除")
                .detail(format!("instance={instance_id}")),
        );
    }
    let instance = store::load_instance(&layout, instance_id)?;
    if instance.state == "preparing" {
        return Err(
            LauncherErrorDto::new(ErrorCode::InstanceBusy, "实例正在准备，稍后再移除")
                .detail(format!("instance={instance_id} state=preparing")),
        );
    }
    if delete_files {
        let root = layout.instance_root(instance_id)?;
        if keep_backups {
            let backups = layout.backups_dir(instance_id)?;
            if backups.exists() {
                let trash = layout
                    .trash_dir()
                    .join(crate::engine::session_stamp())
                    .join(instance_id);
                std::fs::create_dir_all(&trash)
                    .map_err(|e| crate::engine::error::io_failure("创建回收目录", &trash, &e))?;
                std::fs::rename(&backups, trash.join("backups")).map_err(|e| {
                    crate::engine::error::io_failure("移动备份到回收目录", &backups, &e)
                })?;
            }
        }
        if root.exists() {
            // 删前复核落点（组件级）：只删实例根内的东西
            if !paths::path_has_prefix(&layout.instances_dir(), &root) {
                return Err(LauncherErrorDto::new(
                    ErrorCode::PathEscape,
                    "实例目录不在实例根内，拒绝删除",
                )
                .detail(root.display().to_string()));
            }
            std::fs::remove_dir_all(&root)
                .map_err(|e| crate::engine::error::io_failure("删除实例目录", &root, &e))?;
        }
    }
    // 删文件成功之后才摘索引：反过来做失败时会把实例变成"没人认领的目录"
    {
        let _guard = host.manifest_io.lock().unwrap_or_else(|e| e.into_inner());
        let mut registry = store::load_registry(&layout)?;
        registry.remove(instance_id);
        store::save_registry(&layout, &mut registry)?;
    }
    if let Some(base_id) = instance.base_id.as_deref() {
        // 基座只被这个实例引用时才回收；读不出全量实例就保守保留。
        let still_used = store::load_all_instances(&layout)
            .map(|all| {
                all.iter()
                    .any(|item| item.base_id.as_deref() == Some(base_id))
            })
            .unwrap_or(true);
        if !still_used {
            base::remove_dir(&layout, &instance.game_id, base_id);
        }
    }
    host.emit_instance_change("removed", instance_id);
    if delete_files && keep_backups {
        prune_trash(&layout);
    }
    eprintln!(
        "[launcher] 实例已移除：{}（{}）",
        instance.id,
        if delete_files {
            "含文件"
        } else {
            "保留文件"
        }
    );
    Ok(())
}

/// 回收目录只留最近 20 份：玩家要翻旧存档还翻得到，磁盘不会无限长。
///
/// 目录名是 `session_stamp`（字典序即时间序）。清理失败只记账——它不能挡住移除本身。
pub(crate) fn prune_trash(layout: &crate::engine::paths::LauncherLayout) {
    const KEEP: usize = 20;
    let root = layout.trash_dir();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    let mut stamps: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    if stamps.len() <= KEEP {
        return;
    }
    let overflow = stamps.len() - KEEP;
    stamps.sort();
    for path in stamps.into_iter().take(overflow) {
        if std::fs::remove_dir_all(&path).is_err() {
            eprintln!("[launcher] 回收目录清理失败：{}", path.display());
        }
    }
}

#[tauri::command]
pub async fn launcher_instance_duplicate(    state: HostState<'_>,
    instance_id: String,
    name: Option<String>,
) -> LauncherResult<CreationDto> {
    let host = state.inner().clone();
    block("launcher_instance_duplicate", move || {
        duplicate_instance_task(&host, &instance_id, name)
    })
    .await
}

pub(crate) fn duplicate_instance(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    name: Option<String>,
) -> LauncherResult<CreationDto> {
    host.layout.ensure_root()?;
    let source = store::load_instance(&host.layout, instance_id)?;
    let source_game_root = source.game_root(&host.layout)?;
    let target_name = match name {
        Some(raw) => clamp_name(&raw)?,
        None => clamp_name(&format!("{} 副本", source.name))?,
    };
    if source.isolation == "overlay" {
        return duplicate_overlay_instance(host, &source, target_name);
    }
    let id = new_instance_id();
    let timestamp = now();
    let mut instance = StoredInstance {
        schema_version: store::INSTANCE_SCHEMA_VERSION,
        id: id.clone(),
        name: target_name,
        adapter_id: source.adapter_id.clone(),
        game_id: source.game_id.clone(),
        created_at: timestamp.clone(),
        updated_at: timestamp,
        source_root: source.source_root.clone(),
        isolation: source.isolation.clone(),
        state: if source.isolation == "copy" {
            "preparing".to_string()
        } else {
            "ready".to_string()
        },
        base_id: source.base_id.clone(),
        overlay_mode: source.overlay_mode.clone(),
        save_policy: source.save_policy.clone(),
        executable: source.executable.clone(),
        runtime: source.runtime.clone(),
        content: source.content.clone(),
        locale: source.locale.clone(),
        encoding: source.encoding.clone(),
        save_roots: source.save_roots.clone(),
        content_roots: source.content_roots.clone(),
        // 复制出的实例**不继承信任记录**：信任是对某个具体文件的确认，换一份就该重新确认
        executable_trust: None,
        launch_count: 0,
        last_launched_at: None,
        last_exit: None,
        notes: source.notes.clone(),
        tags: source.tags.clone(),
    };
    let target = process::resolve_executable(&instance, &source_game_root)?;
    let digest = trust::sha256_file(&target)?;
    instance.executable.sha256 = Some(digest.sha256);

    host.layout.ensure_instance_dirs(&id)?;
    if source.isolation == "copy" {
        let dest = host.layout.game_dir(&id)?;
        std::fs::create_dir_all(&dest)
            .map_err(|err| crate::engine::error::io_failure("创建实例游戏目录", &dest, &err))?;
    }
    store::save_instance(&host.layout, &instance)?;
    {
        let mut registry = store::load_registry(&host.layout)?;
        registry.upsert(instance.registry_entry());
        store::save_registry(&host.layout, &mut registry)?;
    }
    host.emit_instance_change("created", &id);

    let task = if source.isolation == "copy" {
        let dest = host.layout.game_dir(&id)?;
        Some(tasks::enqueue_copy(
            host,
            &id,
            "instance-duplicate",
            source_game_root,
            dest,
            Vec::new(),
        ))
    } else {
        None
    };
    Ok(CreationDto {
        instance: instance_dto(&host.layout, &instance)?,
        task,
    })
}

/// overlay 实例复制：复用只读基座，只为新实例重新物化 overlay，不复制游戏本体。
///
/// **同步版**：给测试与「复制完就该看到文件」的调用方用。真机命令走
/// `duplicate_instance_task`，同一套登记/收尾逻辑在任务线程里跑。
fn duplicate_overlay_instance(
    host: &Arc<LauncherHost>,
    source: &StoredInstance,
    name: String,
) -> LauncherResult<CreationDto> {
    let (instance, spec) = crate::engine::instance::register_duplicate(host, source, name)?;
    if let Err(err) = crate::engine::instance::finish_duplicate(
        host,
        &instance.id,
        &spec,
        |_, _| {},
        || false,
    ) {
        crate::engine::instance::discard_duplicate(&host.layout, &instance.id);
        return Err(err);
    }
    let ready = store::load_instance(&host.layout, &instance.id)?;
    Ok(CreationDto {
        instance: instance_dto(&host.layout, &ready)?,
        task: None,
    })
}

/// 命令路径：登记副本后交给任务中心铺文件（几十秒的活不该占着 IPC）。
fn duplicate_instance_task(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    name: Option<String>,
) -> LauncherResult<CreationDto> {
    host.layout.ensure_root()?;
    let source = store::load_instance(&host.layout, instance_id)?;
    let target_name = match name {
        Some(raw) => clamp_name(&raw)?,
        None => clamp_name(&format!("{} 副本", source.name))?,
    };
    if source.isolation != "overlay" {
        // copy / shared 的复制本来就是一次文件拷贝任务，维持原路径。
        return duplicate_instance(host, instance_id, Some(target_name));
    }
    let (instance, spec) = crate::engine::instance::register_duplicate(host, &source, target_name)?;
    let task = tasks::enqueue_duplicate(host, &instance.id, spec);
    Ok(CreationDto {
        instance: instance_dto(&host.layout, &instance)?,
        task: Some(task),
    })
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

/// 重新准备一个 `incomplete` 实例（上次创建/复制被打断后的唯一出路）。
#[tauri::command]
pub async fn launcher_instance_repair(
    state: HostState<'_>,
    instance_id: String,
) -> LauncherResult<tasks::TaskDto> {
    let host = state.inner().clone();
    block("launcher_instance_repair", move || {
        let instance = store::load_instance(&host.layout, &instance_id)?;
        if instance.state != "incomplete" || instance.isolation != "overlay" {
            return Err(LauncherErrorDto::new(
                ErrorCode::InstanceNotReady,
                "这个实例没有待修复的准备过程",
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

#[tauri::command]
pub async fn launcher_instance_open_folder(
    app: tauri::AppHandle,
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
            .map_err(|e| crate::engine::error::io_failure("创建目录", &target, &e))?;
        let shown = target.display().to_string();
        if let Some(problem) = crate::platform::shell::unc_path_problem(&shown) {
            return Err(internal(problem));
        }
        app.opener()
            .reveal_item_in_dir(&target)
            .map_err(|e| internal("无法打开系统资源管理器").detail(e.to_string()))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::parse_hex_rgb;

    /// 风险：畸形输入被当成颜色接受，窗口底色变成任意值（或解析时 panic）。
    #[test]
    fn hex_color_accepts_only_six_digit_rgb() {
        assert_eq!(parse_hex_rgb("#0e1015"), Some([14, 16, 21, 255]));
        assert_eq!(parse_hex_rgb("#FFFFFF"), Some([255, 255, 255, 255]));

        for bad in [
            "",
            "#",
            "#0e101",
            "#0e1015ff",
            "0e1015",
            "#gggggg",
            "#0e101g",
        ] {
            assert_eq!(parse_hex_rgb(bad), None, "{bad:?} 不该被接受");
        }
    }
}
