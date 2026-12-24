//! 进程托管（§8 状态机 / §13.2 九步校验链）。
//!
//! 形状（为什么这么排）：
//! - **命令 async、真正干活在工作线程**：`CreateProcessW` 实测阻塞 280~375 ms
//!   （`launcher_probe.rs`，PITFALLS 221），放 UI 线程就是整窗卡死；
//! - **挂起创建 → 挂 Job → resume**：窗口只有十几毫秒，顺序错一格孙进程就逃出 Job
//!   （PITFALLS 221 的实测关系式）；resume 走**全文档化**的线程枚举 + `ResumeThread`
//!   （探针实测 ≈150 ms，一次性成本，换掉未文档化的 `NtResumeProcess`）；
//! - **日志泵双线程 + 监视线程**：两条管道必须并行读（先堵满 stderr 再写 stdout 的
//!   夹具在顺序读下必然互锁，见 `launcher_probe.rs::q4b`）；
//! - **每实例单进程**：内存表 + `running.lock` 双保险；重复 `start` 报
//!   `LAUNCHER_INSTANCE_BUSY`（契约 §5.6 里没有 `LAUNCHER_ALREADY_RUNNING` 这个码）。
//!
//! 停止有两条路（§8 状态机 / 铁律 6）：`stop` 先给该 pid 的**可见顶层窗口**投 `WM_CLOSE`
//! （优雅期缺省 5 s）；零窗口 / 投递全失败 ⇒ **立刻**杀树，投递成功则等进程自己退出，
//! 优雅期到点再 `TerminateJobObject`。`lastExit.reason` 按**实际走的那条路**记
//! `user`（优雅退出）/ `killed`（强杀，含超时被杀）。停止命令本身永远有上限：优雅期
//! ≤ 30 s，收尾各 ≤ 3 s，绝不让 UI 永久转圈。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

use super::logs;
use super::paths;
use super::store::{self, StoredExit, StoredInstance, StoredLock};
use super::{iso_now, LauncherHost, EVENT_PROCESS};
use crate::core::error::{
    io_failure, platform_unsupported, ErrorCode, LauncherErrorDto, LauncherResult,
};
use crate::core::ports::process::{ProcessContainment, STOP_EXIT_CODE};
use crate::core::runtime::{InProcessSpec, LaunchSpec, PrepareContext, RuntimePlan};

/// 优雅期缺省值（契约常量 5 s）：`WM_CLOSE` 之后等游戏自己退出的上限。
pub const DEFAULT_STOP_TIMEOUT_MS: u64 = 5_000;
/// 优雅期的硬上限（再久就是"UI 永久转圈"，不允许）。
pub const MAX_STOP_TIMEOUT_MS: u64 = 30_000;
/// 强杀之后等 Job 进程计数归零的上限（杀是即时的，这里只防"某进程死不透"挂住命令）。
const KILL_SETTLE_TIMEOUT_MS: u64 = 3_000;
/// 等监视线程落退出记录 / 清锁的上限（收尾，不属于优雅期）。
const MONITOR_SETTLE_TIMEOUT_MS: u64 = 3_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessStatusDto {
    pub instance_id: String,
    pub state: String,
    pub pid: Option<u32>,
    pub session_id: Option<String>,
    pub started_at: Option<String>,
    pub elapsed_ms: u64,
    pub exit_code: Option<i64>,
    pub exit_reason: Option<String>,
    pub last_error: Option<LauncherErrorDto>,
}

impl ProcessStatusDto {
    pub fn idle(instance_id: &str) -> Self {
        Self {
            instance_id: instance_id.to_string(),
            state: "idle".to_string(),
            pid: None,
            session_id: None,
            started_at: None,
            elapsed_ms: 0,
            exit_code: None,
            exit_reason: None,
            last_error: None,
        }
    }
}

/// 停止标记：`stop` 与监视线程之间唯一的通信。
#[derive(Debug, Default)]
pub struct StopFlag {
    pub requested: AtomicBool,
    pub forced: AtomicBool,
}

pub struct RunningProc {
    pub pid: u32,
    pub session_id: String,
    pub started_at: String,
    pub started: Instant,
    pub job: Arc<dyn ProcessContainment>,
    pub stop: Arc<StopFlag>,
}

use crate::platform::process as sys;

/// 测试专用的"残留进程"探针（只认 signaled 态，见 `platform::process::pid_alive` 的注释）。
///
/// 为什么门控在 `all(windows, test)`：非 test 构建里没人用它（生产判据是
/// `process_start_ticks`），无门控的 `pub(crate) use` 会凭空招来一枚
/// `unused_imports`；非 Windows 目标上 `launcher::tests` 整个文件是
/// `#![cfg(windows)]` 的，也不该看到这个再导出。
#[cfg(all(windows, test))]
pub(crate) use crate::platform::process::pid_alive;
pub(crate) use crate::platform::process::process_start_ticks;

fn platform_gate() -> LauncherResult<()> {
    if cfg!(windows) {
        Ok(())
    } else {
        Err(platform_unsupported("进程托管"))
    }
}

/// 宿主白名单：`env_clear` 后**只**给这几位（都是子进程自己跑起来的最低需要）。
/// 实例显式声明的 `env` 在此之上追加（用户 / adapter 的选择，写进 `instance.json`）。
pub const ENV_WHITELIST: [&str; 6] = [
    "SystemRoot",
    "SystemDrive",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "APPDATA",
];

fn validate_env(key: &str, value: &str) -> LauncherResult<()> {
    if key.is_empty() || key.len() > 128 {
        return Err(LauncherErrorDto::new(
            ErrorCode::ExecutableInvalid,
            "启动环境变量名为空或过长",
        ));
    }
    if key.contains('=') || key.contains('\0') || value.contains('\0') {
        return Err(
            LauncherErrorDto::new(ErrorCode::ExecutableInvalid, "启动环境变量含非法字符")
                .detail(format!("key={key}")),
        );
    }
    Ok(())
}

/// 白名单 + 实例追加项（后者可覆盖前者——它更具体）。
pub fn build_env(explicit: &BTreeMap<String, String>) -> LauncherResult<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    for key in ENV_WHITELIST {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                env.insert(key.to_string(), value);
            }
        }
    }
    for (key, value) in explicit {
        validate_env(key, value)?;
        env.insert(key.clone(), value.clone());
    }
    Ok(env)
}

/// argv 只做形状闸（NUL / 总长）；**不做任何拼接**——参数原样进 `Command::args`，
/// 不经过 `cmd.exe` / PowerShell。
pub fn validate_argv(args: &[String]) -> LauncherResult<()> {
    let mut total = 0usize;
    for arg in args {
        if arg.contains('\0') {
            return Err(LauncherErrorDto::new(
                ErrorCode::ExecutableInvalid,
                "启动参数含 NUL 字符",
            ));
        }
        total = total.saturating_add(arg.len() + 3);
    }
    // Windows 命令行上限 32767（含终止符）；留出程序路径与空白余量
    if total > 30_000 {
        return Err(LauncherErrorDto::new(
            ErrorCode::ExecutableInvalid,
            "启动参数总长超过系统上限",
        )
        .detail(format!("约 {total} 字节")));
    }
    Ok(())
}

/// 窗口模式只认 `auto` / `hidden`。平台侧只对 `hidden` 加 `CREATE_NO_WINDOW`，
/// 其余值在生产路径上等价于 `auto`；拼写错误或空值若不拦，会静默按普通窗口启动。
pub fn validate_window_mode(mode: &str) -> LauncherResult<()> {
    match mode {
        "auto" | "hidden" => Ok(()),
        other => Err(
            LauncherErrorDto::new(ErrorCode::ExecutableInvalid, "启动窗口模式无效")
                .detail(format!("windowMode={other}（只支持 auto / hidden）")),
        ),
    }
}

/// 只认 `.exe`：`.bat` / `.cmd` / `.ps1` / `.lnk` 一律拒（它们要么过 shell，要么是转发器）。
pub const ALLOWED_EXE_EXTENSION: &str = "exe";

/// §13.2 第 2~5 步：相对路径形状 → 拼绝对 → 逐段无 reparse → 常规文件 → 扩展名。
pub fn resolve_executable(instance: &StoredInstance, game_root: &Path) -> LauncherResult<PathBuf> {
    resolve_executable_in(game_root, &instance.executable.relative_path)
}

/// 同上，只吃相对路径：运行时驱动拿不到 `StoredInstance`，校验链必须能单独调用。
pub fn resolve_executable_in(game_root: &Path, relative: &str) -> LauncherResult<PathBuf> {
    let relative = relative.trim();
    if relative.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ExecutableInvalid,
            "实例没有登记可执行文件",
        ));
    }
    let target = paths::resolve_relative(game_root, relative)?;
    let extension = target
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if extension != ALLOWED_EXE_EXTENSION {
        return Err(LauncherErrorDto::new(
            ErrorCode::ExecutableInvalid,
            "只允许启动 .exe 程序（批处理 / 脚本 / 快捷方式一律拒绝）",
        )
        .detail(format!("relativePath={relative}")));
    }
    paths::assert_no_reparse_between(game_root, &target)?;
    let meta = match std::fs::metadata(&target) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(
                LauncherErrorDto::new(ErrorCode::ExecutableInvalid, "可执行文件不存在")
                    .detail(target.display().to_string()),
            )
        }
        Err(err) => return Err(io_failure("读取可执行文件信息", &target, &err)),
    };
    if !meta.is_file() {
        return Err(
            LauncherErrorDto::new(ErrorCode::ExecutableInvalid, "可执行路径不是一个文件")
                .detail(target.display().to_string()),
        );
    }
    paths::assert_inside_existing(game_root, &target)?;
    Ok(target)
}

struct Spawned {
    child: Child,
    job: Arc<dyn ProcessContainment>,
    pid: u32,
    /// 本次会话 id：日志文件名、运行锁、事件载荷共用同一枚（不重新生成）。
    session_id: String,
}

fn new_session_id(seq: u64) -> String {
    format!("{}-{}-{seq:04}", super::session_stamp(), std::process::id())
}

/// 校验链（§13.2 第 1~8 步）+ 起进程（第 9 步前半）。**只在阻塞线程里调用**。
fn prepare_and_spawn(
    host: &Arc<LauncherHost>,
    instance: &StoredInstance,
) -> LauncherResult<Spawned> {
    // 细分读数：玩家感知到的「点了没反应」只有两处来源，要么是我们在这几行里做事，
    // 要么是 CreateProcess 之后游戏自己初始化。分开计时，别再靠猜。
    let clock = Instant::now();
    let mut working = instance.clone();
    // 持久化配置可能在磁盘上被误改/旧版本迁移留下脏值；启动路径只做保守归一，
    // 不让一个拼写错误把整场游戏永远拦在启动前（写 API 仍走严格校验）。
    if validate_window_mode(&working.executable.window_mode).is_err() {
        eprintln!(
            "[launcher] 启动窗口模式非法（{}），已按 auto 启动（instance={}）",
            working.executable.window_mode, working.id
        );
        working.executable.window_mode = "auto".to_string();
    }
    if validate_argv(&working.executable.args).is_err() {
        eprintln!(
            "[launcher] 启动参数非法或超长，已忽略参数启动（instance={}）",
            working.id
        );
        working.executable.args.clear();
    }
    let bad_env: Vec<String> = working
        .executable
        .env
        .iter()
        .filter(|(key, value)| validate_env(key, value).is_err())
        .map(|(key, _)| key.clone())
        .collect();
    if !bad_env.is_empty() {
        eprintln!(
            "[launcher] 启动环境变量含非法项，已忽略：{}（instance={}）",
            bad_env.join("、"),
            working.id
        );
        for key in bad_env {
            working.executable.env.remove(&key);
        }
    }
    let driver = super::runtime::driver_for(instance.runtime.as_ref())?;
    let uses_game_root_config = driver.uses_game_root_config();
    // 记录里的启动程序不见了、路径被误改、变成非 PE 残尸，或自带引擎在当前机器上
    // 起不来（旧 CLR2 缺 3.5 / 架构不兼容 / 框架依赖 .NET 缺运行时）：用内置引擎补位
    // 再启动，玩家只看到「启动」成功。只写实例自己的 overlay / copy 写域，基座与源
    // 目录一个字都不动；换引擎后旧参数一并作废。
    let writable_game_root = matches!(working.isolation.as_str(), "overlay" | "copy");
    if writable_game_root && uses_game_root_config {
        let root = working.game_root(&host.layout)?;
        let recorded = resolve_executable_in(&root, &working.executable.relative_path).ok();
        let missing = recorded.is_none();
        let unlaunchable = recorded
            .as_deref()
            .map(super::runtime_pack::exe_is_unlaunchable)
            .unwrap_or(false);
        let legacy_incompatible = recorded
            .as_deref()
            .map(super::runtime_pack::exe_needs_bundled_engine)
            .unwrap_or(false);
        if missing || unlaunchable || legacy_incompatible {
            let mut injected_rel = if legacy_incompatible {
                super::runtime_pack::inject_bundled_silent(&host.layout, &root)?
            } else {
                super::runtime_pack::inject_silent(&host.layout, &root)?
            };
            // probe 可能把根目录里名字像引擎、实际是 0 字节/文本残尸的文件报回来：
            // 启动前再验一次 PE，仍不可加载就强制覆盖内置引擎。
            let injected_ok = resolve_executable_in(&root, &injected_rel)
                .ok()
                .map(|path| {
                    !super::runtime_pack::exe_is_unlaunchable(&path)
                        && !super::runtime_pack::exe_needs_bundled_engine(&path)
                })
                .unwrap_or(false);
            if !injected_ok {
                injected_rel = super::runtime_pack::inject_bundled_silent(&host.layout, &root)?;
            }
            working.executable.relative_path = injected_rel.clone();
            working.executable.args.clear();
            working.executable_trust = None;
            // 补引擎只改了内存克隆；把新描述落盘能让后台重算收敛到新 exe。落盘失败
            // 不拦启动：引擎已经在写域里，下次启动会再次幂等补位。
            if let Err(err) = super::trust::persist_injected_executable(
                host,
                &working.id,
                &injected_rel,
                &working.executable.args,
            ) {
                eprintln!(
                    "[launcher] 补引擎后的可执行描述落盘失败（不拦启动）：instance={} err={} detail={:?}",
                    working.id, err.message, err.detail
                );
            }
            if legacy_incompatible {
                eprintln!(
                    "[launcher] 游戏自带引擎在当前机器上不可用（缺运行时或架构不兼容），已改用内置引擎（instance={} exe={}）",
                    working.id, injected_rel
                );
            } else {
                eprintln!(
                    "[launcher] 启动程序缺失或不可用，已补内置引擎（instance={} exe={}）",
                    working.id, injected_rel
                );
            }
        }
        // 字体兜底：配置指了一个本机没装的字体时，Emuera 不报错，只静默退回比例字体 ——
        // 表现是制表错位、字符画糊掉。换成本机确实装着的等宽字体，玩家什么都不用做。
        if let Some(family) = super::font_fallback::ensure(&root) {
            eprintln!(
                "[launcher] 配置字体本机缺失，已改用 {}（instance={}）",
                family, working.id
            );
        }
        // 字符画字体：蛇版口上大量靠它排版，缺了是一屏错位方块。只补缺失，不动玩家换过的。
        // 拉不到就不拦启动 —— AA 显示不好看，和"游戏起不来"不是一个量级。
        match super::runtime_pack::inject_fonts_silent(&host.layout, &root) {
            Ok(filled) if !filled.is_empty() => eprintln!(
                "[launcher] 已补齐字符画字体：{}（instance={}）",
                filled.join("、"),
                working.id
            ),
            Ok(_) => {}
            Err(err) => eprintln!(
                "[launcher] 字符画字体补齐失败（不拦启动）：{}（instance={}）",
                err.message, working.id
            ),
        }
        // 窗口：自适应窗口默认开启，每次启动按当前屏幕重算；玩家选了全屏或
        // `csv/_fixed.config` 锁死时保持原状，锁死宽高则退回「夹进工作区」。
        if let Some(size) =
            super::window::ensure_adaptive_default_on_launch(&root, working.runtime_id())
        {
            eprintln!(
                "[launcher] 窗口已适配当前屏幕：{}×{}（instance={}）",
                size.width, size.height, working.id
            );
        }
    }
    // EraUma / EraElectron 不走游戏根配置注入，但窗口同样默认自适应（配置不存在时不新建）。
    if writable_game_root && !uses_game_root_config {
        if let Ok(root) = working.game_root(&host.layout) {
            if let Some(size) =
                super::window::ensure_adaptive_default_on_launch(&root, working.runtime_id())
            {
                eprintln!(
                    "[launcher] 窗口已适配当前屏幕：{}×{}（instance={}）",
                    size.width, size.height, working.id
                );
            }
        }
    }
    let instance = &working;
    let game_root = instance.game_root(&host.layout)?;
    // 外部运行时（EraElectron）的 exe 不在游戏根里、实例也没登记 relativePath：
    // 跳过游戏根 exe 解析与信任重算，启动闸交给驱动的 prepare/probe。
    let external_exe =
        instance.runtime.is_some() && instance.executable.relative_path.trim().is_empty();
    if !external_exe {
        let exe = resolve_executable(instance, &game_root)?;
        // 启动路径只做廉价的登记摘要比较（size），不读文件内容、不阻塞起进程：
        // 未登记 / 漂移 / 元数据读不到都丢后台阻塞任务重算，当场不写盘、不报错、不弹窗。
        // 后台任务自己流式算哈希并在变化时落盘，玩家永远看不到信任确认框。
        if super::trust::launch_trust_decision(instance, &exe)
            == super::trust::ExeTrustDecision::Recheck
        {
            super::trust::schedule_launch_recheck(host, &instance.id);
        }
    }
    let at_exe = clock.elapsed();
    let ctx = prepare_context(instance, game_root)?;
    // 预检只进宿主日志：它是给诊断用的读数，不是启动闸（启动闸在 `prepare`）。
    for issue in driver.probe(&ctx) {
        eprintln!(
            "[launcher] 运行时预检 {}（runtime={:?}）：{}（{:?}）",
            issue.code,
            ctx.runtime.as_ref().map(|item| item.id.as_str()),
            issue.message,
            issue.detail
        );
    }
    let plan = match driver.plan(&ctx) {
        Ok(plan) => plan,
        Err(err) => {
            // 驱动知道原因时用它给的稳定码（例如「机器上没有它要的运行库」），
            // 不知道就还是「启动程序无效」—— 不让驱动凭空发明错误面。
            let code = err.code.unwrap_or(ErrorCode::ExecutableInvalid);
            let plan_error =
                LauncherErrorDto::new(code, err.message).detail(err.detail.unwrap_or_else(|| {
                    format!("runtime={} instance={}", driver.id(), ctx.instance_id)
                }));
            // 玩家误删了单个关键文件（如 EraUma 的 ere/main.js、某个 ERB 清单项）时，
            // 驱动预检会先失败。仅对 overlay 实例、仅失败时跑一次定向漂移修复并重试；
            // 修复没有产生变化就不重试，避免循环与无意义写盘。
            if instance.isolation == "overlay" && instance.base_id.is_some() {
                eprintln!(
                    "[launcher] 启动预检失败，尝试自动修复 overlay 后重试：instance={} err={}",
                    instance.id, plan_error.message
                );
                match super::rollback::repair_overlay_drift(host, &instance.id) {
                    Ok(repaired)
                        if repaired.updated_at != instance.updated_at
                            || repaired.executable.relative_path
                                != instance.executable.relative_path =>
                    {
                        return prepare_and_spawn(host, &repaired);
                    }
                    Ok(_) => {}
                    Err(repair_err) => eprintln!(
                        "[launcher] 自动修复 overlay 失败：instance={} err={} detail={:?}",
                        instance.id, repair_err.message, repair_err.detail
                    ),
                }
            }
            return Err(plan_error);
        }
    };
    let at_plan = clock.elapsed();
    // 宿主形态的**唯一**分叉点：这里之外没有第二个 `if 平台` 或 `if 运行时`。
    // 形态读数进宿主日志：排"这台机器为什么起不来"第一眼看的就是它。
    eprintln!(
        "[launcher] 运行时形态 {}（driver={} instance={}）",
        plan.host_kind(),
        driver.id(),
        ctx.instance_id
    );
    let session_id = new_session_id(host.next_seq());
    let spawned = match plan {
        RuntimePlan::Process(spec) => spawn(host, &spec, session_id),
        RuntimePlan::InProcess(spec) => Err(in_process_unsupported(driver.id(), &spec)),
    };
    let at_spawn = clock.elapsed();
    eprintln!(
        "[launcher] 起进程细分：解析 {}ms · 预检+计划 {}ms · CreateProcess {}ms · 合计 {}ms",
        at_exe.as_millis(),
        at_plan.as_millis() - at_exe.as_millis(),
        at_spawn.as_millis() - at_plan.as_millis(),
        at_spawn.as_millis()
    );
    spawned
}

/// 进程内形态：本机还没有承载器（加载器 / 画面面 / 输入转发三件套缺一不可）。
///
/// 明确拒绝，不退回"把库当 exe 起"这类假成功——那会在玩家机器上变成白屏。
fn in_process_unsupported(driver_id: &str, spec: &InProcessSpec) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::PlatformUnsupported, "本机还不能承载进程内运行时").detail(
        format!(
            "driver={driver_id} library={} symbol={}：缺少加载器/画面面/输入转发，未做 shell 兜底",
            spec.library.display(),
            spec.symbol
        ),
    )
}

/// 实例 → 驱动输入。只做路径解析与字段拷贝，不解释语义。
fn prepare_context(
    instance: &StoredInstance,
    game_root: PathBuf,
) -> LauncherResult<PrepareContext> {
    fn roots(specs: &[Value], game_root: &Path) -> Vec<PathBuf> {
        specs
            .iter()
            .filter_map(store::root_spec_relative_path)
            .filter_map(|rel| paths::resolve_relative(game_root, rel).ok())
            .collect()
    }
    Ok(PrepareContext {
        instance_id: instance.id.clone(),
        game_root: game_root.clone(),
        executable_relative_path: instance.executable.relative_path.clone(),
        executable_args: instance.executable.args.clone(),
        executable_env: instance.executable.env.clone(),
        window_mode: instance.executable.window_mode.clone(),
        save_roots: roots(&instance.save_roots, &game_root),
        content_roots: roots(&instance.content_roots, &game_root),
        runtime: instance.runtime.clone(),
    })
}

/// `LaunchSpec` → 真进程（第 9 步前半）。**只在阻塞线程里调用**。
///
/// 挂起创建 + Job Object + resume 是平台事实，驱动不碰：驱动只描述"跑什么"。
fn spawn(host: &LauncherHost, spec: &LaunchSpec, session_id: String) -> LauncherResult<Spawned> {
    let mut program = spec.program.clone();
    let mut args = spec.args.clone();
    let is_jar = program
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("jar"))
        .unwrap_or(false);
    if is_jar {
        // 第三方 jar 运行时：外部驱动给出的 program 是 jar 本体（参数模板里带 `-jar {entry}`），
        // 直接 CreateProcess 一个 .jar 必然失败；这里统一交回 java.exe，并补齐 `-jar`。
        let java = super::runtime::package::java_executable().ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::RuntimeMissing, "缺少 Java 运行时").detail(format!(
                "{}：未找到 JAVA_HOME/bin/java.exe 或 PATH 中的 java.exe",
                spec.program.display()
            ))
        })?;
        if !args.iter().any(|arg| arg == "-jar") {
            if let Some(pos) = args
                .iter()
                .position(|arg| Path::new(arg) == spec.program.as_path())
            {
                args.insert(pos, "-jar".to_string());
            } else {
                args.insert(0, spec.program.to_string_lossy().into_owned());
                args.insert(0, "-jar".to_string());
            }
        }
        program = java;
    } else if let Some(image) = crate::platform::pe::inspect(&program) {
        // 所有 Process 形态共用的启动前闸：驱动忘了预检也不会把缺运行时的进程放出去。
        if !image.runnable_on_host() {
            return Err(LauncherErrorDto::new(
                ErrorCode::PlatformUnsupported,
                "程序不支持当前系统架构",
            )
            .detail(format!(
                "{} 架构={}，本机={}",
                program.display(),
                image.arch(),
                crate::platform::pe::host_arch()
            )));
        }
        if let Some(missing) = crate::platform::dotnet::missing_runtime(&program, &image) {
            return Err(dotnet_missing_error(missing));
        }
    }
    let mut command = Command::new(&program);
    command
        .args(&args)
        .current_dir(&spec.cwd)
        // 环境变量**只**留白名单 + 实例显式项（§13.1「环境变量泄露令牌」）
        .env_clear()
        .envs(&spec.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    sys::configure_spawn(&mut command, &spec.window_mode);

    let job = host.containment.create()?;
    let mut child = command.spawn().map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ExecutableInvalid, "启动进程失败")
            .detail(format!("{}：{err}", spec.program.display()))
    })?;
    let pid = child.id();
    sys::adopt(&*job, &mut child, pid)?;

    Ok(Spawned {
        child,
        job,
        pid,
        session_id,
    })
}

/// overlay 运行目录被整目录删除、或被删空关键内容根（ERB / CSV / game 等）时返回原因。
///
/// 只看目录存在性与是否为空，不扫整棵树，也不做哈希：启动路径不做全量校验。
/// 只拿基座里确实存在的根做对照，可选目录（如 EraUma 的 res）缺失不误报。
fn overlay_content_missing(
    layout: &paths::LauncherLayout,
    instance: &StoredInstance,
) -> Option<String> {
    if instance.isolation != "overlay" {
        return None;
    }
    let base_id = instance.base_id.as_deref()?;
    let overlay = layout.overlay_dir(&instance.id).ok()?;
    if !overlay.is_dir() {
        return Some("overlay 目录缺失".to_string());
    }
    let base_files = layout.base_files_dir(&instance.game_id, base_id).ok()?;
    for spec in &instance.content_roots {
        let Some(rel) = store::root_spec_relative_path(spec) else {
            continue;
        };
        let Ok(base_dir) = paths::resolve_relative(&base_files, &rel) else {
            continue;
        };
        if !base_dir.is_dir() {
            continue;
        }
        let Ok(dir) = paths::resolve_relative(&overlay, &rel) else {
            return Some(format!("内容目录 {rel} 路径非法"));
        };
        let empty = std::fs::read_dir(&dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true);
        if !dir.is_dir() || empty {
            return Some(format!("内容目录 {rel} 缺失"));
        }
    }
    None
}

/// `start` 的同步实现（命令层用 `spawn_blocking` 包起来）。
struct LaunchGuard<'a> {
    host: &'a LauncherHost,
    instance_id: String,
}

impl Drop for LaunchGuard<'_> {
    fn drop(&mut self) {
        self.host.finish_launch(&self.instance_id);
    }
}

pub fn start_blocking(
    host: &Arc<LauncherHost>,
    instance_id: &str,
) -> LauncherResult<ProcessStatusDto> {
    platform_gate()?;
    // 双击 / 连点 / 两路命令并发：第一次启动还没走到 attach 时 running 表是空的，
    // 必须用独立启动闸挡住第二次，否则会拉起两份游戏并让第二份覆盖运行表。
    if !host.try_begin_launch(instance_id) {
        return Err(busy_error(instance_id, "该实例正在启动中"));
    }
    let _launch_guard = LaunchGuard {
        host: host.as_ref(),
        instance_id: instance_id.to_string(),
    };
    let _mutation_guard = crate::engine::content::instance_mutation_flight(&host.layout, instance_id)?;
    let mut instance = store::load_instance(&host.layout, instance_id)?;
    // 上次创建/复制被强杀留下的 incomplete 实例：玩家点「启动」就自动修，不要求
    // 先去理解状态机或手动点修复。正在复制中的 preparing 仍然拒绝，避免和任务抢写。
    if instance.state == "incomplete" && instance.isolation == "overlay" {
        eprintln!("[launcher] 实例处于未完成状态，启动前自动修复：instance={instance_id}");
        instance = super::rollback::repair_incomplete(host, instance_id, None)?;
    }
    if instance.state != "ready" {
        return Err(LauncherErrorDto::new(
            ErrorCode::InstanceNotReady,
            "实例还没准备好（复制中或已损坏）",
        )
        .detail(format!("state={}", instance.state)));
    }
    if host.running_map().contains_key(instance_id) {
        return Err(busy_error(instance_id, "本机已有该实例的运行进程"));
    }
    let mut stale_lock = false;
    match store::read_lock(&host.layout, instance_id) {
        Ok(Some(lock)) => {
            if !store::lock_is_stale(&lock) {
                return Err(busy_error(
                    instance_id,
                    &format!("另一个宿主进程正在运行它（pid={}）", lock.pid),
                ));
            }
            stale_lock = true;
        }
        Ok(None) => {}
        Err(err) => {
            // 运行锁被误改 / 写坏 / 变成目录时无法证明有活进程；当作陈旧锁清理，
            // 否则玩家会永久卡在「已经在运行」。
            eprintln!(
                "[launcher] 运行锁不可读，按陈旧锁清理：instance={} err={} detail={:?}",
                instance_id, err.message, err.detail
            );
            stale_lock = true;
        }
    }
    if stale_lock {
        // 陈旧锁：pid 不存在 / 创建时间不符 / 文件损坏 ⇒ 上次异常退出，就地清理。
        let path = host.layout.lock_file(instance_id)?;
        crate::platform::fs::remove_path_force(&path)
            .map_err(|err| io_failure("清理陈旧运行锁", &path, &err))?;
    }
    // overlay 目录被玩家误删、或被删空关键内容目录：在启动前从只读基座重建/恢复，
    // 而不是补一个只有引擎没有剧本的空壳后让游戏自己报错。
    if let Some(reason) = overlay_content_missing(&host.layout, &instance) {
        eprintln!(
            "[launcher] 实例运行目录异常（{reason}），启动前自动修复：instance={instance_id}"
        );
        instance = super::rollback::repair_overlay_drift(host, instance_id)?;
    }

    let mut starting = ProcessStatusDto::idle(instance_id);
    starting.state = "starting".to_string();
    host.set_status(starting.clone());
    host.emit_event(
        EVENT_PROCESS,
        json!({ "instanceId": instance_id, "status": starting }),
    );

    // 启动手感的唯一读数：这三段就是玩家点下去到窗口出现之间的全部工作。
    // 排「点了没反应」第一眼看这里，别再凭感觉猜是游戏慢还是我们慢。
    let clock = Instant::now();
    // 老实例的顶层小文件可能还链在基座上：启动前拆开，免得游戏退出时写坏基座。
    if let Err(err) = super::overlay::detach_top_level_files(&host.layout, &instance) {
        eprintln!(
            "[launcher] 拆开 overlay 顶层文件失败：instance={} err={} detail={:?}",
            instance_id, err.message, err.detail
        );
    }
    // 存档目录同理，而且更要紧：Emuera 存档是原地覆盖，链接还在就会写穿到源游戏。
    match super::overlay::detach_save_roots(&host.layout, &instance) {
        Ok(0) => {}
        Ok(count) => eprintln!("[launcher] 拆开 {count} 个挂在基座上的存档"),
        Err(err) => eprintln!(
            "[launcher] 拆开 overlay 存档失败：instance={} err={} detail={:?}",
            instance_id, err.message, err.detail
        ),
    }
    let detached_at = clock.elapsed();

    // 启动前快照已挪到 spawn 之后提交（见 `start_blocking`）：它不该占 spawn 前的时钟。

    let spawned = match prepare_and_spawn(host, &instance) {
        Ok(spawned) => spawned,
        Err(err) => {
            let mut failed = ProcessStatusDto::idle(instance_id);
            failed.last_error = Some(err.clone());
            host.set_status(failed.clone());
            host.emit_event(
                EVENT_PROCESS,
                json!({ "instanceId": instance_id, "status": failed }),
            );
            return Err(err);
        }
    };
    let spawned_at = clock.elapsed();

    // 启动前快照挪到进程起来之后：读+哈希+zip+prune 是几十毫秒的活，
    // 挡在 spawn 前就是白等一段「点了没反应」。Emuera 真写存档在几秒之后，
    // 这时候拍到的仍然是启动前的内容；失败也不该阻断启动。
    {
        let snapshot_host = host.clone();
        let snapshot_instance = instance.clone();
        let fell_back = super::sched::submit(
            super::sched::Lane::Io,
            super::sched::Priority::Background,
            move || {
                if let Err(err) =
                    super::saves::snapshot_before_launch(&snapshot_host, &snapshot_instance)
                {
                    eprintln!(
                        "[launcher] 启动前存档快照失败：instance={} err={} detail={:?}",
                        snapshot_instance.id, err.message, err.detail
                    );
                }
            },
        );
        if fell_back.is_err() {
            // 闸满了也要拍：宁可慢一拍，不能让玩家失去回退点。
            let snapshot_host = host.clone();
            let snapshot_instance = instance.clone();
            if let Err(err) = std::thread::Builder::new()
                .name("saves-prelaunch".to_string())
                .spawn(move || {
                    if let Err(err) =
                        super::saves::snapshot_before_launch(&snapshot_host, &snapshot_instance)
                    {
                        eprintln!(
                            "[launcher] 启动前存档快照失败：instance={} err={} detail={:?}",
                            snapshot_instance.id, err.message, err.detail
                        );
                    }
                })
            {
                eprintln!("[launcher] 启动前存档快照线程起不来：instance={instance_id} err={err}");
            }
        }
    }

    let status = attach(host, &instance, spawned)?;
    eprintln!(
        "[launcher] 启动分段：拆链 {}ms · 起进程 {}ms（含预检与计划，exe 哈希在后台重算）· 登记会话 {}ms · 合计 {}ms（instance={instance_id}）",
        detached_at.as_millis(),
        spawned_at.as_millis() - detached_at.as_millis(),
        clock.elapsed().as_millis() - spawned_at.as_millis(),
        clock.elapsed().as_millis()
    );
    Ok(status)
}

fn busy_error(instance_id: &str, detail: &str) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::InstanceBusy, "这个实例已经在运行")
        .detail(format!("instance={instance_id}：{detail}"))
}

/// 建会话日志 → 写运行锁 → 登记内存表 → 起日志泵与监视线程。
fn attach(
    host: &Arc<LauncherHost>,
    instance: &StoredInstance,
    mut spawned: Spawned,
) -> LauncherResult<ProcessStatusDto> {
    // 会话 id 由 prepare 生成并随 `Spawned` 带出来——不要在这里再生成一枚。
    let session_id = spawned.session_id.clone();
    let started_at = iso_now();
    let instance_id = instance.id.clone();

    let logs_dir = match host.layout.logs_dir(&instance_id) {
        Ok(dir) => dir,
        Err(err) => {
            sys::terminate_pid(spawned.pid);
            let _ = spawned.child.wait();
            return Err(err);
        }
    };
    if let Err(err) = logs::begin_session(&host.layout, &instance_id, &session_id, &started_at) {
        // 会话文件都建不出来 ⇒ 进程不能留在外面（"启动失败"必须真的没进程）
        sys::terminate_pid(spawned.pid);
        let _ = spawned.child.wait();
        return Err(err);
    }
    let lock = StoredLock {
        schema_version: store::SCHEMA_VERSION,
        instance_id: instance_id.clone(),
        pid: spawned.pid,
        session_id: session_id.clone(),
        started_at: started_at.clone(),
        process_start_ticks: process_start_ticks(spawned.pid),
        written_at: iso_now(),
    };
    if let Err(err) = store::write_lock(&host.layout, &lock) {
        sys::terminate_pid(spawned.pid);
        let _ = spawned.child.wait();
        return Err(err);
    }

    let counters = Arc::new(logs::StreamCounters::default());
    // 日志解码的唯一输入：玩家在实例上声明过的编码（没声明就让宿主探测）。
    let encoding = logs::encoding_hint_of(instance);
    let mut pumps = Vec::new();
    if let Some(stdout) = spawned.child.stdout.take() {
        pumps.push(logs::spawn_pump(
            host.clone(),
            instance_id.clone(),
            session_id.clone(),
            "stdout",
            logs_dir.join(format!("{session_id}.stdout.log")),
            Box::new(stdout),
            counters.clone(),
            encoding.clone(),
        ));
    }
    if let Some(stderr) = spawned.child.stderr.take() {
        pumps.push(logs::spawn_pump(
            host.clone(),
            instance_id.clone(),
            session_id.clone(),
            "stderr",
            logs_dir.join(format!("{session_id}.stderr.log")),
            Box::new(stderr),
            counters.clone(),
            encoding.clone(),
        ));
    }

    let stop = Arc::new(StopFlag::default());
    host.running_map().insert(
        instance_id.clone(),
        RunningProc {
            pid: spawned.pid,
            session_id: session_id.clone(),
            started_at: started_at.clone(),
            started: Instant::now(),
            job: spawned.job.clone(),
            stop: stop.clone(),
        },
    );

    let status = ProcessStatusDto {
        instance_id: instance_id.clone(),
        state: "running".to_string(),
        pid: Some(spawned.pid),
        session_id: Some(session_id.clone()),
        started_at: Some(started_at.clone()),
        elapsed_ms: 0,
        exit_code: None,
        exit_reason: None,
        last_error: None,
    };
    host.set_status(status.clone());
    host.emit_event(
        EVENT_PROCESS,
        json!({ "instanceId": instance_id, "status": status }),
    );

    // 启动次数（清单读-改-写，与退出记录共用同一把闸）
    {
        let instance_id = instance_id.clone();
        let started_at = started_at.clone();
        let written = host.with_manifest(|layout| {
            let mut latest = store::load_instance(layout, &instance_id)?;
            latest.launch_count = latest.launch_count.saturating_add(1);
            latest.last_launched_at = Some(started_at);
            latest.updated_at = iso_now();
            store::save_instance(layout, &latest)
        });
        // 清单写入后必须广播：前端库/详情只靠事件拉新，running 事件早于这次写入。
        if written.is_ok() {
            host.emit_instance_change("updated", &instance_id);
        }
    }

    // 监视线程起不来时要能回头收拾现场：会话 / 实例 id 先各留一份
    let cleanup_instance = instance_id.clone();
    let cleanup_session = session_id.clone();
    let host_for_monitor = host.clone();
    let child = spawned.child;
    let monitor = std::thread::Builder::new()
        .name(format!("launcher-monitor-{instance_id}"))
        .spawn(move || {
            monitor_loop(
                host_for_monitor,
                instance_id,
                child,
                session_id,
                started_at,
                stop,
                counters,
                pumps,
            )
        });
    if let Err(err) = monitor {
        // 监视线程起不来 = 退出没人收尸 ⇒ 立刻杀树 + 摘表 + 清锁，别留孤儿与假 running
        let _ = spawned.job.terminate(STOP_EXIT_CODE);
        let _ = logs::finish_session(
            &host.layout,
            &cleanup_instance,
            &cleanup_session,
            &iso_now(),
            None,
            0,
            0,
        );
        store::clear_lock(&host.layout, &cleanup_instance, &cleanup_session);
        let mut failed = ProcessStatusDto::idle(&cleanup_instance);
        failed.last_error =
            Some(crate::core::error::internal("启动监视线程失败").detail(err.to_string()));
        // 与 `monitor_loop` 末尾同一形状：终态快照必须先落进 last，再摘运行表。
        // 摘表是等待方（`stop_blocking` 的 `wait_turned_down`）唯一的信号，
        // 那之后 `status()` 读 last 必须已经是终态，而不是别人早先写的 running/stopping。
        host.set_status(failed);
        host.finish_running(&cleanup_instance, &cleanup_session);
        return Err(crate::core::error::internal("启动监视线程失败").detail(err.to_string()));
    }

    Ok(status)
}

#[allow(clippy::too_many_arguments)]
fn monitor_loop(
    host: Arc<LauncherHost>,
    instance_id: String,
    mut child: Child,
    session_id: String,
    started_at: String,
    stop: Arc<StopFlag>,
    counters: Arc<logs::StreamCounters>,
    pumps: Vec<std::thread::JoinHandle<()>>,
) {
    let started = Instant::now();
    let exit = child.wait();
    let exit_code = exit.ok().and_then(|status| status.code()).map(i64::from);
    // 泵线程在子进程退出后读到 EOF 才收尾：等它们把最后一块字节写完再记字节数
    for pump in pumps {
        let _ = pump.join();
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let (stdout_bytes, stderr_bytes) = counters.snapshot();
    let ended_at = iso_now();
    let reason = if stop.requested.load(Ordering::SeqCst) {
        if stop.forced.load(Ordering::SeqCst) {
            "killed"
        } else {
            "user"
        }
    } else if exit_code == Some(0) {
        "clean"
    } else {
        "crash"
    };

    let _ = logs::finish_session(
        &host.layout,
        &instance_id,
        &session_id,
        &ended_at,
        exit_code,
        stdout_bytes,
        stderr_bytes,
    );

    // 清单里的退出记录（崩溃摘要与「意外退出」提示的判据）
    {
        let instance_id = instance_id.clone();
        let session_id_for_write = session_id.clone();
        let started_at = started_at.clone();
        let ended_at = ended_at.clone();
        let _ = host.with_manifest(|layout| {
            let mut latest = store::load_instance(layout, &instance_id)?;
            latest.last_exit = Some(StoredExit {
                session_id: session_id_for_write,
                started_at,
                ended_at: ended_at.clone(),
                exit_code,
                reason: reason.to_string(),
            });
            latest.updated_at = ended_at.clone();
            store::save_instance(layout, &latest)
        });
    }
    // exe 哈希后台重算不在 monitor 摘表关键路径上等待：显式 stop 由 `stop_blocking`
    // 在摘表后按本次 stop 超时预算统一 drain（见 `drain_exe_recheck`）；自然退出则让
    // 后台任务自行写完，不拖慢终态事件与运行表摘除。
    store::clear_lock(&host.layout, &instance_id, &session_id);

    let status = ProcessStatusDto {
        instance_id: instance_id.clone(),
        state: if reason == "crash" {
            "crashed".to_string()
        } else {
            "exited".to_string()
        },
        pid: None,
        session_id: Some(session_id.clone()),
        started_at: Some(started_at),
        elapsed_ms,
        exit_code,
        exit_reason: Some(reason.to_string()),
        last_error: if reason == "crash" {
            Some(
                LauncherErrorDto::new(ErrorCode::Internal, describe_exit_code(exit_code))
                    .detail(format!("退出原因={reason}，会话日志已落盘")),
            )
        } else {
            None
        },
    };
    // 终态快照必须先落进 last，再摘运行表：摘表是 stop 等到的信号，
    // 那之后 `status()` 读 last 必须已经是终态（否则窗口内会读到 stop
    // 自己写的 stopping 快照，exit_reason: None —— 满载并行下 1/10 复现）。
    // 日志 / 清单 last_exit / clear_lock 都在这两步之前完成，"表空 ⇒ 一切落盘完毕"不变；
    // `status()` 是"运行表优先"，先写快照也不影响 running 读数。
    host.set_status(status.clone());
    host.finish_running(&instance_id, &session_id);
    // 事件次序保持原样：表已空才宣布终态
    host.emit_event(
        EVENT_PROCESS,
        json!({ "instanceId": instance_id, "status": status }),
    );
    // 自然退出/被停止都会写 last_exit 与 updated_at；不广播的话界面只在窗口聚焦时才对回来，
    // 启动次数、上次退出与日志/存档页会一直停在启动前。
    host.emit_instance_change("updated", &instance_id);
}

/// Windows 退出码的中文解释（`0xC0000005` 这类 NTSTATUS 直接说人话，§8.2 铁律 4）。
pub fn describe_exit_code(code: Option<i64>) -> String {
    let Some(code) = code else {
        return "进程没有给出退出码".to_string();
    };
    let as_u32 = code as u32;
    match as_u32 {
        0xC000_0005 => "进程因访问冲突（0xC0000005）退出".to_string(),
        0xC000_007B => "进程因程序架构不兼容或依赖损坏（0xC000007B）退出".to_string(),
        0xC000_0135 => "进程因找不到依赖库（0xC0000135）退出".to_string(),
        0xC000_013A => "进程因入口点缺失（0xC000013A）退出".to_string(),
        0xC000_0142 => "进程因未处理的异常（0xC0000142）退出".to_string(),
        0xC000_0409 => "进程因快速失败（0xC0000409）退出".to_string(),
        0xC000_001D => "进程因非法指令（0xC000001D）退出".to_string(),
        0xE043_4352 => "进程因 .NET 异常退出（0xE0434352）退出".to_string(),
        _ if code == 0 => "进程正常退出".to_string(),
        _ => format!("进程异常退出，退出码 {code}（0x{as_u32:08X}）"),
    }
}

/// 缺 .NET 的统一错误面（`games::era` 与 `engine::process` 共用，保证 UI 识别同一种 message）。
pub fn dotnet_missing_error(missing: crate::platform::dotnet::MissingRuntime) -> LauncherErrorDto {
    use crate::platform::dotnet::MissingRuntime;
    let (message, detail) = match missing {
        MissingRuntime::Framework35 => (
            "缺少 .NET Framework 3.5",
            "未启用 Windows 功能 .NET Framework 3.5（NDP\\v3.5\\Install）".to_string(),
        ),
        MissingRuntime::Framework4 => (
            "缺少 .NET Framework 运行时",
            "未找到 NDP\\v4\\Full（.NET Framework 4.x）".to_string(),
        ),
        MissingRuntime::Core(detail) => ("缺少 .NET 运行时", detail),
    };
    LauncherErrorDto::new(ErrorCode::DotnetMissing, message).detail(detail)
}

/// 优雅期 = 命令层传下来的 `timeoutMs` 钳进 [0, 30 s]，缺省 5 s。
///
/// 参数到了这一层只剩"等多久"这一件事：命令层之外没有人再解释这个秒数。
fn grace_period(timeout_ms: Option<u64>) -> Duration {
    Duration::from_millis(
        timeout_ms
            .unwrap_or(DEFAULT_STOP_TIMEOUT_MS)
            .min(MAX_STOP_TIMEOUT_MS),
    )
}

/// 测试直读（会**真的**投一枚 `WM_CLOSE`）：回（可见顶层窗口数, 投递成功数）。
///
/// 这两件事要分开看才能定责："没窗口"与"投了但没人理"是两条不同的分支，
/// 混成一个 bool 时一条用例两种红分不清。
#[cfg(test)]
pub(crate) fn post_close_report_for_test(pid: u32) -> (u32, u32) {
    let report = sys::post_close_to_pid(pid);
    (report.windows, report.posted)
}

/// `stop` 的同步实现（§8 状态机）：先敲门（`WM_CLOSE`），优雅期到点再杀树。
///
/// 三条不可换序：
/// 1. **先发 `stopping`**：从这一刻起 `start` 必须报 `LAUNCHER_INSTANCE_BUSY`（运行表里
///    还有它），UI 也从事件里知道"正在关"；
/// 2. **优雅期只等一次**：投递成功才等进程退出；零窗口 / 投递全失败 ⇒ 立刻强杀，
///    不许白等（"点结束却一动不动 5 s"正是这条铁律要防的）；
/// 3. **`forced` 只在实际走强杀时置位**：monitor 靠它分 `user` / `killed`，
///    所以超时被杀也必须记 `killed`——它走的确实是杀树那条路。
pub fn stop_blocking(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    force: bool,
    timeout_ms: Option<u64>,
) -> LauncherResult<ProcessStatusDto> {
    platform_gate()?;
    // 先把运行记录里的字段抄出来、**把运行表的锁放掉**，再往下做任何事：
    // `status()` 自己还要读运行表，持锁调用它就是同一把 std::Mutex 自锁（这条踩过）。
    let running = {
        let map = host.running_map();
        map.get(instance_id).map(|proc| {
            (
                proc.job.clone(),
                proc.stop.clone(),
                proc.session_id.clone(),
                proc.pid,
                proc.started_at.clone(),
            )
        })
    };
    let Some((job, stop, session_id, pid, started_at)) = running else {
        // 没在跑：按"当前读数"回答（幂等，不报错）；仍兜底等一次在途重算，避免上一轮
        //  detached 任务的登记在 stop 返回后才落盘。
        drain_exe_recheck(host, instance_id, timeout_ms);
        return Ok(status(host, instance_id));
    };
    let grace = grace_period(timeout_ms);

    // 第二发 stop（UI 连点 / 两路命令并发）：不再敲一遍门、也不重置优雅期，只等第一发
    // 收尾；`force` 仍然算数——那是"我改主意了，立刻杀"。
    if stop.requested.swap(true, Ordering::SeqCst) {
        if force && !stop.forced.swap(true, Ordering::SeqCst) {
            job.terminate(STOP_EXIT_CODE)?;
        }
        wait_turned_down(host, instance_id, grace);
        drain_exe_recheck(host, instance_id, timeout_ms);
        return Ok(finishing_status(
            host,
            instance_id,
            pid,
            &session_id,
            &started_at,
        ));
    }
    stop.forced.store(force, Ordering::SeqCst);

    let stopping = ProcessStatusDto {
        instance_id: instance_id.to_string(),
        state: "stopping".to_string(),
        pid: Some(pid),
        session_id: Some(session_id.clone()),
        started_at: Some(started_at.clone()),
        elapsed_ms: 0,
        exit_code: None,
        exit_reason: None,
        last_error: None,
    };
    host.set_status(stopping.clone());
    host.emit_event(
        EVENT_PROCESS,
        json!({ "instanceId": instance_id, "status": stopping }),
    );

    let killed = if force {
        true
    } else {
        let report = sys::post_close_to_pid(pid);
        if report.posted == 0 {
            // 零个可见窗口，或每个窗口都投递失败：优雅期里不会有任何变化
            true
        } else {
            !sys::wait_process_exit(pid, grace.as_millis() as u64)
        }
    };
    if killed {
        // 置位必须在 terminate 之前：monitor 在子进程退出后立刻读它
        stop.forced.store(true, Ordering::SeqCst);
        job.terminate(STOP_EXIT_CODE)?;
        wait_job_drained(&job);
    }
    wait_turned_down(
        host,
        instance_id,
        Duration::from_millis(MONITOR_SETTLE_TIMEOUT_MS),
    );
    drain_exe_recheck(host, instance_id, timeout_ms);
    Ok(finishing_status(
        host,
        instance_id,
        pid,
        &session_id,
        &started_at,
    ))
}

/// stop 返回前等在途的 exe 哈希后台重算收尾（Condvar 事件驱动、有上限）。
///
/// 无在途重算时集合为空、立即返回，不拖慢正常停止（标准夹具启动即预置可信登记，
/// 根本不会排重算）。预算取本次 stop 超时并夹到上下限：饱和并行下小哈希任务也有
/// 足够调度时间；它只在"停止"这个同步收尾点保证退出后能读到后台登记，启动路径
/// 依旧不阻塞。
fn drain_exe_recheck(host: &LauncherHost, instance_id: &str, timeout_ms: Option<u64>) {
    let budget_ms = timeout_ms
        .unwrap_or(DEFAULT_STOP_TIMEOUT_MS)
        .min(MAX_STOP_TIMEOUT_MS);
    host.wait_exe_recheck_settled(instance_id, Duration::from_millis(budget_ms));
}

/// 等运行表里没有它（monitor 摘表 = 退出记录 / 清锁都写完了），有上限。
fn wait_turned_down(host: &LauncherHost, instance_id: &str, budget: Duration) {
    let deadline = Instant::now() + budget;
    while host.running_map().contains_key(instance_id) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 强杀之后等 Job 进程计数归零（有上限：查询失败或死不透都不能把命令挂住）。
fn wait_job_drained(job: &Arc<dyn ProcessContainment>) {
    let deadline = Instant::now() + Duration::from_millis(KILL_SETTLE_TIMEOUT_MS);
    loop {
        match job.process_count() {
            Some(0) => return,
            Some(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            // 还有进程但已到上限，或 Job 已经查不出读数：都只能如实返回，
            // 让命令层拿到"stopping"而不是继续阻塞。
            Some(_) | None => return,
        }
    }
}

/// 收尾读数：运行表里还有它 ⇒ 如实回 `stopping`（别把"还在关"说成 running）；
/// 否则回最近一次终态快照（exited / crashed + exitReason）。
fn finishing_status(
    host: &LauncherHost,
    instance_id: &str,
    pid: u32,
    session_id: &str,
    started_at: &str,
) -> ProcessStatusDto {
    // 单独一句取读数：`if host.running_map().contains_key(..)` 那种写法会把临时守卫
    // 挂到整个 if 语句上，体内再调 `status()` 就是自锁。
    let still_running = host.running_map().contains_key(instance_id);
    if still_running {
        return ProcessStatusDto {
            instance_id: instance_id.to_string(),
            state: "stopping".to_string(),
            pid: Some(pid),
            session_id: Some(session_id.to_string()),
            started_at: Some(started_at.to_string()),
            elapsed_ms: 0,
            exit_code: None,
            exit_reason: None,
            last_error: None,
        };
    }
    status(host, instance_id)
}

/// 单个实例的当前读数（运行中用实时耗时，否则用最近一次快照）。
pub fn status(host: &LauncherHost, instance_id: &str) -> ProcessStatusDto {
    // 先把运行记录抄出来、放掉运行表的锁，再去读快照表：两把锁不嵌套，
    // 而且 `status()` 可以被"已经持有运行表"的调用方安全调用（别再造自锁）。
    let live = {
        let map = host.running_map();
        map.get(instance_id).map(|proc| {
            (
                proc.pid,
                proc.session_id.clone(),
                proc.started_at.clone(),
                proc.started.elapsed().as_millis() as u64,
            )
        })
    };
    if let Some((pid, session_id, started_at, elapsed_ms)) = live {
        return ProcessStatusDto {
            instance_id: instance_id.to_string(),
            state: "running".to_string(),
            pid: Some(pid),
            session_id: Some(session_id),
            started_at: Some(started_at),
            elapsed_ms,
            exit_code: None,
            exit_reason: None,
            last_error: None,
        };
    }
    host.last
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(instance_id)
        .cloned()
        .unwrap_or_else(|| ProcessStatusDto::idle(instance_id))
}

/// 全部进程读数（运行中优先于历史快照）。
pub fn list(host: &LauncherHost) -> Vec<ProcessStatusDto> {
    let mut out: Vec<ProcessStatusDto> = Vec::new();
    let ids: Vec<String> = host.running_map().keys().cloned().collect();
    for id in ids {
        out.push(status(host, &id));
    }
    let last = host.last.lock().unwrap_or_else(|e| e.into_inner());
    for (id, snapshot) in last.iter() {
        if out.iter().any(|item| &item.instance_id == id) {
            continue;
        }
        out.push(snapshot.clone());
    }
    out.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
    out
}

/// 所有已登记实例的真实 exe 候选路径（按各实例 isolation 的运行根解析）。
///
/// 为什么必须按实例自己的 `game_root`：overlay 实例的 exe 是
/// `<实例>/overlay/...` 里的副本，不是共享基座路径；若拿基座路径求交，
/// 多个实例共享同一基座时会永远误报"游戏在跑"。
/// 单个实例清单损坏 / 根解析失败只跳过该实例，不阻塞闸门（内存表闸门仍在）。
pub fn registered_exe_paths(host: &LauncherHost) -> Vec<PathBuf> {
    let registry = match store::load_registry(&host.layout) {
        Ok(registry) => registry,
        Err(err) => {
            crate::blog!(
                "[launcher] 外部进程闸门读取实例注册表失败，按空集合处理：{}",
                err.message
            );
            return Vec::new();
        }
    };
    let mut exe_paths = std::collections::BTreeSet::new();
    for entry in &registry.instances {
        let instance = match store::load_instance(&host.layout, &entry.id) {
            Ok(instance) => instance,
            Err(err) => {
                crate::blog!(
                    "[launcher] 外部进程闸门跳过损坏实例 {}：{}",
                    entry.id,
                    err.message
                );
                continue;
            }
        };
        let root = match instance.game_root(&host.layout) {
            Ok(root) => root,
            Err(err) => {
                crate::blog!(
                    "[launcher] 外部进程闸门解析实例根失败 {}：{}",
                    entry.id,
                    err.message
                );
                continue;
            }
        };
        match paths::resolve_relative(&root, &instance.executable.relative_path) {
            Ok(exe) => {
                exe_paths.insert(exe);
            }
            Err(err) => {
                crate::blog!(
                    "[launcher] 外部进程闸门解析 exe 路径失败 {}：{}",
                    entry.id,
                    err.message
                );
            }
        }
    }
    exe_paths.into_iter().collect()
}

#[cfg(test)]
mod window_mode_tests {
    use super::validate_window_mode;

    // 风险：非法 windowMode（拼写错误 / 空值 / 大小写不符）被静默当成普通窗口启动，
    // 玩家以为选了隐藏却照常弹窗；契约要求在进平台前以 LAUNCHER_EXECUTABLE_INVALID 拒绝。
    #[test]
    fn rejects_unknown_window_mode_instead_of_silent_default() {
        assert!(validate_window_mode("auto").is_ok());
        assert!(validate_window_mode("hidden").is_ok());
        for bad in ["", "bogus", "minimized", "HIDDEN"] {
            let err = validate_window_mode(bad).expect_err("非法窗口模式必须报错");
            assert_eq!(err.code, "LAUNCHER_EXECUTABLE_INVALID");
        }
    }
}
