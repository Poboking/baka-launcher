//! 实例应用服务：建、改、删、复制、校验。
//!
//! 这些是**业务流程**，不是宿主适配：来源授权、清单落盘、registry 更新、事件、任务入队
//! 都在这里完成。宿主命令只负责把参数搬进来、把阻塞活挪出 IPC 线程。
//!
//! 放引擎侧的直接收益：测试与将来的 CLI 宿主可以调用同一套服务，不必向上依赖 `host`。

use std::path::PathBuf;
use std::sync::Arc;

use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::manifest::{FindingKind, Manifest, VerifyCache};
use crate::engine::request::{CreateInstanceRequest, LaunchProfileDto};
use crate::engine::store::{self, StoredExecutable, StoredInstance};
use crate::engine::{base, iso_now, new_instance_id, paths, process, tasks, trust, LauncherHost};

use super::view::{
    clamp_name, instance_dto, save_root_paths, CreationDto, InstancePatch, VerifyDto,
};
use super::{discard_duplicate, finish_duplicate, register_duplicate, register_overlay_instance};

/// 建实例：shared / copy 走清单登记，overlay 交给 `register_overlay_instance`。
pub fn create_instance(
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

    // 启动形状落盘前统一过闸：argv / env / windowMode 非法直接拒绝，
    // 不让坏设置写进 instance.json 再拖到启动才暴露（windowMode 此前启动链无人校验）。
    process::validate_argv(&profile.executable.args)?;
    process::build_env(&profile.executable.env)?;
    process::validate_window_mode(&profile.executable.window_mode)?;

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
    let timestamp = iso_now();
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
    instance.executable_trust = Some(trust::make_auto_trust(&digest, &iso_now()));

    host.layout.ensure_instance_dirs(&id)?;
    if isolation == "copy" {
        // 空源目录也要有 `game/`：复制任务只按文件流抄，不会替实例建根。
        // 建目录放在**写清单之前**——否则建不出来时会留下一个已登记的"准备中"僵尸实例。
        let dest = host.layout.game_dir(&id)?;
        std::fs::create_dir_all(&dest)
            .map_err(|err| crate::core::error::io_failure("创建实例游戏目录", &dest, &err))?;
    }
    store::save_instance(&host.layout, &instance)?;
    {
        let _guard = host.manifest_io.lock().unwrap_or_else(|e| e.into_inner());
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

/// 新建 overlay 实例：由引擎落 `preparing` 清单；这里只负责起任务。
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
        None,
    );
    Ok(CreationDto {
        instance: instance_dto(&host.layout, &instance)?,
        task: Some(task),
    })
}

pub fn update_instance(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    patch: InstancePatch,
) -> LauncherResult<crate::engine::instance::InstanceDto> {
    let layout = host.layout.clone();
    let _guard = host.manifest_io.lock().unwrap_or_else(|e| e.into_inner());
    let mut instance = store::load_instance(&layout, instance_id)?;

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
    if let Some(mode) = patch.window_mode.as_deref() {
        process::validate_window_mode(mode)?;
        instance.executable.window_mode = mode.to_string();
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
                if runtime.id != id {
                    // 换运行时后旧版本号不再属于新运行时，置空让启动时解析最新版。
                    runtime.version.clear();
                }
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
    instance.updated_at = iso_now();
    store::save_instance(&layout, &instance)?;
    let mut registry = store::load_registry(&layout)?;
    registry.upsert(instance.registry_entry());
    store::save_registry(&layout, &mut registry)?;
    drop(_guard);
    host.emit_instance_change("updated", instance_id);
    instance_dto(&layout, &instance)
}

/// 三条硬顺序：先停进程 → 再删文件 → 最后摘索引。
#[cfg(test)]
pub fn remove_instance(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    delete_files: bool,
    keep_backups: bool,
) -> LauncherResult<()> {
    remove_instance_with_progress(host, instance_id, delete_files, keep_backups, None, None)
}

/// 带条目进度的移除。1.2 GB / 数千个文件在机械盘上能有十几秒，
/// 这段时间不报进度，玩家只会以为界面卡死。
///
/// 实参 `progress(done, total)` 的 `total` 是全树条目数（文件 + 目录）。
/// `stage(key, message)` 用于没有文件量纲的长阶段（如删完实例树后回收基座），
/// 由任务层转成阶段文案事件；它不参与取消语义。
pub fn remove_instance_with_progress(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    delete_files: bool,
    keep_backups: bool,
    progress: Option<&dyn Fn(u64, u64)>,
    stage: Option<&dyn Fn(&str, &str)>,
) -> LauncherResult<()> {
    let layout = host.layout.clone();
    let _mutate = crate::engine::content::instance_mutation_flight(&layout, instance_id)?;
    let _lease = crate::engine::lease::shared(&layout);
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
    let mut moved_backups: Option<(std::path::PathBuf, std::path::PathBuf)> = None;
    if delete_files {
        let root = layout.instance_root(instance_id)?;
        if keep_backups {
            let backups = layout.backups_dir(instance_id)?;
            if backups.exists() {
                // 同卷 rename 是毫秒级搬移，不是移除任务尾部的耗时来源；
                // 尾部几十秒花在删完实例树后回收基座（见下方 base::remove_dir）。
                let trash = layout
                    .trash_dir()
                    .join(crate::engine::session_stamp())
                    .join(instance_id);
                std::fs::create_dir_all(&trash)
                    .map_err(|e| crate::core::error::io_failure("创建回收目录", &trash, &e))?;
                let dest = trash.join("backups");
                std::fs::rename(&backups, &dest).map_err(|e| {
                    crate::core::error::io_failure("移动备份到回收目录", &backups, &e)
                })?;
                moved_backups = Some((dest, backups));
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
            // 全量枚举实例树（上万条目、逐条目 stat）在真机可达数十秒，枚举完成前
            // 没有任何文件进度回调；先给一条阶段文案，避免任务行停在 0/0。
            if let Some(stage) = stage {
                stage("removeScanning", "正在统计实例文件");
            }
            let blocked = remove_tree(&root, progress)?;
            // 有删不掉的东西（通常是游戏还开着占住了 exe）就**不摘索引**：
            // 摘了会留下一个目录还在、没人认领的幽灵，玩家只能手动去资源管理器刨。
            // 保留索引，重试一次就能接着删干净。
            if blocked > 0 {
                if let Some((from, to)) = moved_backups.take() {
                    // 实例保留、索引保留，被搬走的存档备份必须一并搬回，不能凭空消失。
                    if !to.exists() {
                        let _ = std::fs::rename(&from, &to);
                    }
                }
                return Err(LauncherErrorDto::new(
                    ErrorCode::InstanceBusy,
                    "有文件被占用，实例未删干净",
                )
                .detail(format!(
                    "{blocked} 个条目删不掉（可能被其它程序打开）；关掉占用后重试，剩下的部分会继续删。目录：{}",
                    root.display()
                )));
            }
        }
    }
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
            // 实例树删完后回收不再被引用的基座（上万文件 / 数百 MB），真机可达数十秒，
            // 且不在文件进度回调内——不发阶段事件时进度条会停在 99.9% 像卡死。
            if let Some(stage) = stage {
                stage("removeCleaning", "正在清理游戏文件");
            }
            base::remove_dir(&layout, &instance.game_id, base_id);
        }
    }
    host.emit_instance_change("removed", instance_id);
    if delete_files && keep_backups {
        // 回收目录只留最近 20 份，正常只有几次目录删除，不是尾部空档来源。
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

/// 删除整棵树，边删边报条目进度。返回**删不掉的条目数**。
///
/// 先收集再倒序删：`read_dir` 的顺序是父先子，倒过来就是子先父，父目录空了才删得掉。
/// 单项失败不中止——中止会留半截目录，比尽力删更难看；由调用方看残留决定摘不摘索引。
fn remove_tree(
    root: &std::path::Path,
    progress: Option<&dyn Fn(u64, u64)>,
) -> LauncherResult<usize> {
    let mut entries: Vec<PathBuf> = Vec::new();
    collect_entries(root, &mut entries);
    let total = entries.len() as u64;
    if let Some(report) = progress {
        report(0, total);
    }
    let mut blocked = 0usize;
    for (index, path) in entries.iter().enumerate().rev() {
        // remove_path_force 处理只读属性、目录重试与 reparse point，不让只读残留卡死移除。
        let outcome = crate::platform::fs::remove_path_force(path);
        if let Err(err) = outcome {
            blocked += 1;
            eprintln!("[launcher] 删除失败：{}（{err}）", path.display());
        }
        if let Some(report) = progress {
            report(total - index as u64, total);
        }
    }
    Ok(blocked)
}

fn collect_entries(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        out.push(dir.to_path_buf());
        return;
    };
    out.push(dir.to_path_buf());
    for entry in entries.flatten() {
        let path = entry.path();
        // 符号链接 / junction 按链接本身删，绝不跟进去（跟进去等于删到实例根外面）
        let followed = std::fs::symlink_metadata(&path)
            .map(|meta| meta.is_dir() && !crate::platform::fs::is_link_like(&meta))
            .unwrap_or(false);
        if followed {
            collect_entries(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// 回收目录只留最近 20 份：玩家要翻旧存档还翻得到，磁盘不会无限长。
///
/// 目录名是 `session_stamp`（字典序即时间序）。清理失败只记账——它不能挡住移除本身。
pub fn prune_trash(layout: &crate::engine::paths::LauncherLayout) {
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

pub fn duplicate_instance(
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
    let timestamp = iso_now();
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
            .map_err(|err| crate::core::error::io_failure("创建实例游戏目录", &dest, &err))?;
    }
    store::save_instance(&host.layout, &instance)?;
    {
        let _guard = host.manifest_io.lock().unwrap_or_else(|e| e.into_inner());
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
    let (instance, spec) = register_duplicate(host, source, name)?;
    if let Err(err) = finish_duplicate(host, &instance.id, &spec, |_, _| {}, || false) {
        discard_duplicate(&host.layout, &instance.id);
        return Err(err);
    }
    let ready = store::load_instance(&host.layout, &instance.id)?;
    Ok(CreationDto {
        instance: instance_dto(&host.layout, &ready)?,
        task: None,
    })
}

/// 命令路径：登记副本后交给任务中心铺文件（几十秒的活不该占着 IPC）。
pub fn duplicate_instance_task(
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
    let (instance, spec) = register_duplicate(host, &source, target_name)?;
    let task = tasks::enqueue_duplicate(host, &instance.id, spec);
    Ok(CreationDto {
        instance: instance_dto(&host.layout, &instance)?,
        task: Some(task),
    })
}

pub fn verify_instance(host: &LauncherHost, instance_id: &str) -> LauncherResult<VerifyDto> {
    verify_instance_mode(host, instance_id, false)
}

/// 全量 BLAKE3 校验：不读热缓存，能抓到同尺寸且保留 mtime 的篡改。
/// 603 MB / 16k 文件在 Defender 开启时约 16 s，只应由显式动作触发。
pub fn verify_instance_deep(host: &LauncherHost, instance_id: &str) -> LauncherResult<VerifyDto> {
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
    let (mut findings, next_cache) = if deep {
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

    // overlay 实例的实际运行根是 overlay/：替换式篡改（先删硬链再写独立文件）不会动只读
    // 基座，只扫基座会漏报。对 overlay 只校验清单内条目，合法的存档/日志/编译产物/Mod
    // 等清单外文件不报 Extra；与基座 findings 按 (kind,path) 去重（写穿篡改两边都报）。
    // 快速校验走 overlay 专属热缓存（按实例 id），深校验全量哈希。
    if instance.isolation == "overlay" {
        let overlay_root = layout.overlay_dir(&instance.id)?;
        if overlay_root.is_dir() {
            let overlay_findings = if deep {
                manifest.verify_expected(&overlay_root).map_err(|err| {
                    internal("校验实例运行目录失败")
                        .detail(format!("{}：{err}", overlay_root.display()))
                })?
            } else {
                let overlay_cache_path = layout.overlay_verify_cache_file(&instance.id)?;
                let overlay_cache = std::fs::read(&overlay_cache_path)
                    .ok()
                    .and_then(|bytes| VerifyCache::decode(&bytes).ok());
                let (overlay_findings, next_overlay_cache) = manifest
                    .verify_expected_with_cache(&overlay_root, overlay_cache.as_ref())
                    .map_err(|err| {
                        internal("校验实例运行目录失败")
                            .detail(format!("{}：{err}", overlay_root.display()))
                    })?;
                if let Ok(bytes) = next_overlay_cache.encode() {
                    if let Err(err) = store::atomic_write(&overlay_cache_path, &bytes) {
                        eprintln!(
                            "[launcher] 写 overlay 校验缓存失败：path={} err={}",
                            overlay_cache_path.display(),
                            err.message
                        );
                    }
                }
                overlay_findings
            };
            let mut seen: std::collections::HashSet<(FindingKind, String)> =
                findings.iter().map(|f| (f.kind, f.path.clone())).collect();
            for finding in overlay_findings {
                if seen.insert((finding.kind, finding.path.clone())) {
                    findings.push(finding);
                }
            }
            findings.sort_by(|a, b| a.path.cmp(&b.path));
        }
    }

    let identity = manifest.identity();
    let identity_matches = base.identity.is_empty() || base.identity == identity;
    Ok(VerifyDto {
        ok: findings.is_empty() && identity_matches,
        identity,
        recorded_identity: base.identity,
        identity_matches,
        checked_at: iso_now(),
        findings,
    })
}

fn is_unc(path: &std::path::Path) -> bool {
    // 先剥 `\\?\` 前缀再判：`canonicalize` 在 Windows 上一律返回 verbatim 形态，
    // 只看字符串开头等于把每个本机盘都判成网络盘。
    crate::engine::paths::is_network_path(path)
}
