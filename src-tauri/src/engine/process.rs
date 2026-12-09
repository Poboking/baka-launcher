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
use crate::core::ports::process::{NativeProcess, ProcessContainment, STOP_EXIT_CODE};
use crate::core::runtime::{LaunchSpec, PrepareContext};

/// 优雅期缺省值（契约常量 5 s）：`WM_CLOSE` 之后等游戏自己退出的上限。
pub const DEFAULT_STOP_TIMEOUT_MS: u64 = 5_000;
/// 优雅期的硬上限（再久就是"UI 永久转圈"，不允许）。
pub const MAX_STOP_TIMEOUT_MS: u64 = 30_000;
/// 强杀之后等 Job 进程计数归零的上限（杀是即时的，这里只防"某进程死不透"挂住命令）。
const KILL_SETTLE_TIMEOUT_MS: u64 = 3_000;
/// 等监视线程落退出记录 / 清锁的上限（收尾，不属于优雅期）。
const MONITOR_SETTLE_TIMEOUT_MS: u64 = 3_000;

/// 进程读数（`ProcessStatus` 同形）。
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

/// 内存里的"正在运行"记录。
pub struct RunningProc {
    pub pid: u32,
    pub session_id: String,
    pub started_at: String,
    pub started: Instant,
    pub job: Arc<dyn ProcessContainment>,
    pub stop: Arc<StopFlag>,
}

/* ------------------------- 平台原语（Windows 真实现） ------------------------- */

#[cfg(windows)]
mod sys {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, OpenThread, ResumeThread, TerminateProcess,
        WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    };

    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const THREAD_SUSPEND_RESUME: u32 = 0x0002;

    /// 进程是否还活着（`WaitForSingleObject(0)` = 未 signaled）。
    ///
    /// 生产路径用的是 `process_start_ticks`（存活 + 身份一起答）；本函数留给测试直读。
    ///
    /// 判据为什么必须是 signaled 态而不是"能不能 OpenProcess"：进程**终止后**只要还有
    /// 别人持有它的句柄（测试自己留下的 `Child`、监视线程的句柄……），进程内核对象就还
    /// 活着，`OpenProcess` + `GetProcessTimes` 照样成功 ⇒ "已死但被引用"会被报成"还活着"。
    /// 终止的进程对象是 signaled，`WaitForSingleObject(handle, 0)` 立刻返回
    /// `WAIT_OBJECT_0`，才是真的退出。
    #[allow(dead_code)] // 只被 `#[cfg(all(windows, test))]` 的再导出消费：非 test 构建里它就是死的
    pub fn pid_alive(pid: u32) -> bool {
        unsafe {
            let handle = OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let wait = WaitForSingleObject(handle, 0);
            CloseHandle(handle);
            wait == WAIT_TIMEOUT
        }
    }

    /// 进程创建时间（FILETIME ticks）：用来识别 pid 复用，陈旧锁的判据之一。
    pub fn process_start_ticks(pid: u32) -> Option<u64> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut creation: FILETIME = std::mem::zeroed();
            let mut exit: FILETIME = std::mem::zeroed();
            let mut kernel: FILETIME = std::mem::zeroed();
            let mut user: FILETIME = std::mem::zeroed();
            let ok = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user);
            CloseHandle(handle);
            if ok == 0 {
                return None;
            }
            Some(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
        }
    }

    /// 强制结束单个进程（只给"挂进 Job 之前失败"的兜底用）。
    pub fn terminate_pid(pid: u32) {
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                return;
            }
            TerminateProcess(handle, 0xDEAD_10CC);
            CloseHandle(handle);
        }
    }

    /// 枚举该进程的线程并逐个 `ResumeThread`（全文档化路线）。
    ///
    /// 探针实测 ≈150 ms（Toolhelp 快照扫全系统）——只在启动时付一次，换取不吃
    /// ntdll 的未文档化 `NtResumeProcess`。
    pub fn resume_process_threads(pid: u32) -> Result<u32, String> {
        let mut found = 0u32;
        let mut resumed = 0u32;
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
                return Err(format!("CreateToolhelp32Snapshot err={}", GetLastError()));
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(snapshot, &mut entry);
            while more != 0 {
                if entry.th32OwnerProcessID == pid {
                    found += 1;
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() && thread != INVALID_HANDLE_VALUE {
                        if ResumeThread(thread) != u32::MAX {
                            resumed += 1;
                        }
                        CloseHandle(thread);
                    }
                }
                more = Thread32Next(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
        }
        if found == 0 {
            return Err("挂起进程没有任何线程（枚举失败）".to_string());
        }
        if resumed != found {
            return Err(format!("只恢复 {resumed}/{found} 个线程"));
        }
        Ok(resumed)
    }

    /// 一次 `WM_CLOSE` 投递的读数（`posted == 0` ⇒ 没有可投递的目标）。
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct CloseReport {
        /// 属于该 pid 的可见顶层窗口数。
        pub windows: u32,
        /// 成功投递 `WM_CLOSE` 的窗口数。
        pub posted: u32,
    }

    struct CloseVisit {
        pid: u32,
        report: CloseReport,
    }

    /// 优雅停止的第一步：给该 pid 的每个**可见顶层窗口**投一枚 `WM_CLOSE`。
    ///
    /// 只看可见顶层窗口：游戏主窗口必然在其中；隐藏的辅助窗口（托盘 / 覆盖层）收到
    /// `WM_CLOSE` 可能弹出"是否保存"的确认框，反而把对话框交给了看不见的窗口。
    /// 返回读数而不是 bool：调用方必须把"零窗口"与"投递全被拒"都当成**立刻强杀**的
    /// 信号——这两种局面在优雅期里不会有任何变化，白等 5 s 只会让用户以为卡死。
    pub fn post_close_to_pid(pid: u32) -> CloseReport {
        unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam as *mut CloseVisit);
            let mut owner = 0u32;
            GetWindowThreadProcessId(hwnd, &mut owner);
            if owner == ctx.pid && IsWindowVisible(hwnd) != 0 {
                ctx.report.windows += 1;
                if PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0 {
                    ctx.report.posted += 1;
                }
            }
            1 // 非 0 = 继续枚举
        }
        let mut ctx = CloseVisit {
            pid,
            report: CloseReport::default(),
        };
        unsafe {
            EnumWindows(Some(visit), &mut ctx as *mut CloseVisit as LPARAM);
        }
        ctx.report
    }

    /// 等进程退出（`true` = 等到了，或者打开句柄时它就已经不在）。
    ///
    /// `OpenProcess` 拿不到句柄时用 `process_start_ticks` 复核：区分"进程真的没了"
    /// （别再等）与"权限不足"（继续等优雅期），别把打开失败当成"已退出"。
    pub fn wait_process_exit(pid: u32, timeout_ms: u64) -> bool {
        unsafe {
            let handle = OpenProcess(SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                return process_start_ticks(pid).is_none();
            }
            let wait = WaitForSingleObject(handle, timeout_ms.min(u32::MAX as u64 - 1) as u32);
            CloseHandle(handle);
            wait == WAIT_OBJECT_0
        }
    }

    /// 让 `Child` 的句柄对 `windows-sys` 可见。
    pub fn raw_handle(child: &std::process::Child) -> HANDLE {
        child.as_raw_handle() as HANDLE
    }
}

#[cfg(not(windows))]
mod sys {
    /// 非 Windows 没有窗口概念（命令层在 `platform_gate` 就返回了，这里只为编译同形）。
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    #[allow(dead_code)]
    pub struct CloseReport {
        pub windows: u32,
        pub posted: u32,
    }

    pub fn pid_alive(_pid: u32) -> bool {
        false
    }
    pub fn process_start_ticks(_pid: u32) -> Option<u64> {
        None
    }
    pub fn terminate_pid(_pid: u32) {}
    pub fn resume_process_threads(_pid: u32) -> Result<u32, String> {
        Err("unsupported".to_string())
    }
    #[allow(dead_code)]
    pub fn post_close_to_pid(_pid: u32) -> CloseReport {
        CloseReport::default()
    }
    #[allow(dead_code)]
    pub fn wait_process_exit(_pid: u32, _timeout_ms: u64) -> bool {
        false
    }
}

/// 测试专用的"残留进程"探针（只认 signaled 态，见 `sys::pid_alive` 的注释）。
///
/// 为什么门控在 `all(windows, test)`：非 test 构建里没人用它（生产判据是
/// `process_start_ticks`），无门控的 `pub(crate) use` 会凭空招来一枚
/// `unused_imports`；非 Windows 目标上 `launcher::tests` 整个文件是
/// `#![cfg(windows)]` 的，也不该看到这个再导出。
#[cfg(all(windows, test))]
pub(crate) use sys::pid_alive;
pub(crate) use sys::process_start_ticks;

fn platform_gate() -> LauncherResult<()> {
    if cfg!(windows) {
        Ok(())
    } else {
        Err(platform_unsupported("进程托管"))
    }
}

/* ------------------------------- 启动参数 ------------------------------- */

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

/* ------------------------------- 启动 ------------------------------- */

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
fn prepare_and_spawn(host: &LauncherHost, instance: &StoredInstance) -> LauncherResult<Spawned> {
    let game_root = instance.game_root(&host.layout)?;
    let exe = resolve_executable(instance, &game_root)?;
    let digest = super::trust::sha256_file(&exe)?;
    // 玩家不做信任裁决：缺失或变化时由宿主就地重登记，变更痕迹留在清单的 updatedAt。
    let matches = instance
        .executable_trust
        .as_ref()
        .map(|trust| trust.sha256 == digest.sha256)
        .unwrap_or(false);
    if !matches {
        let mut updated = instance.clone();
        updated.executable.sha256 = Some(digest.sha256.clone());
        updated.executable_trust = Some(super::trust::make_auto_trust(&digest, &super::iso_now()));
        updated.updated_at = super::iso_now();
        {
            let _guard = host.manifest_io.lock().unwrap_or_else(|e| e.into_inner());
            super::store::save_instance(&host.layout, &updated)?;
            let mut registry = super::store::load_registry(&host.layout)?;
            registry.upsert(updated.registry_entry());
            super::store::save_registry(&host.layout, &mut registry)?;
        }
        host.emit_instance_change("updated", &instance.id);
    }
    // 已按当前哈希登记，无需再向玩家要一次确认。
    let driver = super::runtime::driver_for(instance.runtime.as_ref())?;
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
    let spec = driver.prepare(&ctx).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ExecutableInvalid, err.message).detail(
            err.detail
                .unwrap_or_else(|| format!("runtime={} instance={}", driver.id(), ctx.instance_id)),
        )
    })?;
    spawn(host, &spec, new_session_id(host.next_seq()))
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
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(&spec.cwd)
        // 环境变量**只**留白名单 + 实例显式项（§13.1「环境变量泄露令牌」）
        .env_clear()
        .envs(&spec.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_SUSPENDED: u32 = 0x0000_0004;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut flags = CREATE_SUSPENDED;
        if spec.window_mode == "hidden" {
            flags |= CREATE_NO_WINDOW;
        }
        command.creation_flags(flags);
    }

    let job = host.containment.create()?;
    let mut child = command.spawn().map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ExecutableInvalid, "启动进程失败")
            .detail(format!("{}：{err}", spec.program.display()))
    })?;
    let pid = child.id();

    #[cfg(windows)]
    {
        if let Err(err) = job.assign(NativeProcess(sys::raw_handle(&child) as usize)) {
            sys::terminate_pid(pid);
            let _ = child.wait();
            return Err(err.detail(format!("pid={pid} 已被收回")));
        }
        if let Err(detail) = sys::resume_process_threads(pid) {
            sys::terminate_pid(pid);
            let _ = child.wait();
            return Err(crate::core::error::internal("恢复挂起进程失败").detail(detail));
        }
    }

    Ok(Spawned {
        child,
        job,
        pid,
        session_id,
    })
}

/// `start` 的同步实现（命令层用 `spawn_blocking` 包起来）。
pub fn start_blocking(
    host: &Arc<LauncherHost>,
    instance_id: &str,
) -> LauncherResult<ProcessStatusDto> {
    platform_gate()?;
    let instance = store::load_instance(&host.layout, instance_id)?;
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
    if let Some(lock) = store::read_lock(&host.layout, instance_id)? {
        if !store::lock_is_stale(&lock) {
            return Err(busy_error(
                instance_id,
                &format!("另一个宿主进程正在运行它（pid={}）", lock.pid),
            ));
        }
        // 陈旧锁：pid 不存在 / 创建时间不符 ⇒ 上次异常退出，就地清理
        let _ = std::fs::remove_file(host.layout.lock_file(instance_id)?);
    }

    let mut starting = ProcessStatusDto::idle(instance_id);
    starting.state = "starting".to_string();
    host.set_status(starting.clone());
    host.emit_event(
        EVENT_PROCESS,
        json!({ "instanceId": instance_id, "status": starting }),
    );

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

    attach(host, &instance, spawned)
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
        let _ = host.with_manifest(|layout| {
            let mut latest = store::load_instance(layout, &instance_id)?;
            latest.launch_count = latest.launch_count.saturating_add(1);
            latest.last_launched_at = Some(started_at);
            latest.updated_at = iso_now();
            store::save_instance(layout, &latest)
        });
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
}

/// Windows 退出码的中文解释（`0xC0000005` 这类 NTSTATUS 直接说人话，§8.2 铁律 4）。
pub fn describe_exit_code(code: Option<i64>) -> String {
    let Some(code) = code else {
        return "进程没有给出退出码".to_string();
    };
    let as_u32 = code as u32;
    match as_u32 {
        0xC000_0005 => "进程因访问冲突（0xC0000005）退出".to_string(),
        0xC000_0135 => "进程因找不到依赖库（0xC0000135）退出".to_string(),
        0xC000_013A => "进程因入口点缺失（0xC000013A）退出".to_string(),
        0xC000_0142 => "进程因未处理的异常（0xC0000142）退出".to_string(),
        0xC000_0409 => "进程因快速失败（0xC0000409）退出".to_string(),
        0xC000_001D => "进程因非法指令（0xC000001D）退出".to_string(),
        _ if code == 0 => "进程正常退出".to_string(),
        _ => format!("进程异常退出，退出码 {code}（0x{as_u32:08X}）"),
    }
}

/* ------------------------------- 停止 / 查询 ------------------------------- */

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
        // 没在跑：按"当前读数"回答（幂等，不报错）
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
    Ok(finishing_status(
        host,
        instance_id,
        pid,
        &session_id,
        &started_at,
    ))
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
