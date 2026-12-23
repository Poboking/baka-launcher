//! 进程原语：**Windows 是唯一实现**，其它平台只保留同形签名。
//!
//! 为什么单独一个文件：这些函数是"平台事实"（Job Object、挂起线程、窗口枚举、
//! 创建时间），`engine` 只该描述状态机，不该认识 `windows-sys`。
//! `engine::process` 通过 `use crate::platform::process as sys;` 消费它，
//! 调用点一行没改——形态换了，语义没换。
//!
//! 非 Windows 一律**明确不支持**（命令层在 `platform_gate` 就返回
//! `LAUNCHER_PLATFORM_UNSUPPORTED`），这里不做 shell 兜底、不假装成功。

#[cfg(windows)]
mod imp {
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, Thread32First, Thread32Next,
        PROCESSENTRY32W, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, OpenThread, QueryFullProcessImageNameW, ResumeThread,
        TerminateProcess, WaitForSingleObject,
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

    /// 系统进程快照里的一条：pid + 可执行文件全路径。
    ///
    /// 为什么必须是全路径而不是 `szExeFile` 进程名：游戏 exe 可以被复制成任意名字，
    /// 闸门要认的是"这个进程的镜像是不是某个已登记实例的 exe 副本"。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RunningProcess {
        pub pid: u32,
        pub image_path: PathBuf,
    }

    /// 枚举系统中所有能读到全路径的进程。
    ///
    /// 读不到路径的进程（权限不足 / 系统空闲进程 / 受保护进程）逐条跳过，不 panic、
    /// 不阻塞；只有快照本身创建失败才返回 `Err`，调用方按 fail-open 记日志后当空列表。
    pub fn list_running_processes() -> Result<Vec<RunningProcess>, String> {
        let mut out = Vec::new();
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
                return Err(format!("CreateToolhelp32Snapshot err={}", GetLastError()));
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry);
            while more != 0 {
                if let Some(process) = query_process_image(entry.th32ProcessID) {
                    out.push(process);
                }
                more = Process32NextW(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
        }
        Ok(out)
    }

    /// 打开进程并取镜像全路径；任何一步失败都返回 `None`（调用方跳过该进程）。
    fn query_process_image(pid: u32) -> Option<RunningProcess> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut buffer = [0u16; 1024];
            let mut size = buffer.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size);
            CloseHandle(handle);
            if ok == 0 || size == 0 {
                return None;
            }
            let image = String::from_utf16_lossy(&buffer[..size as usize]);
            if image.is_empty() {
                return None;
            }
            Some(RunningProcess {
                pid,
                image_path: PathBuf::from(image),
            })
        }
    }

    /// 两个 exe 路径是否指向同一文件：Windows 下做大小写不敏感、`\\?\` 前缀与
    /// 正斜杠归一。路径语义是平台事实，只允许落在 `platform/`。
    pub fn same_image_path(a: &Path, b: &Path) -> bool {
        normalize_image_path(a) == normalize_image_path(b)
    }

    fn normalize_image_path(path: &Path) -> String {
        let raw = path.to_string_lossy();
        // `\\?\UNC\server\share` → `\\server\share`；`\\?\C:\...` → `C:\...`。
        let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            raw.into_owned()
        };
        stripped.replace('/', "\\").to_ascii_lowercase()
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

    /// 给 `Command` 加受控启动参数。
    ///
    /// `CREATE_SUSPENDED` 不是优化，是**正确性**：进程要先挂进 Job 才能恢复，
    /// 否则在这十几毫秒的窗口里它自己 `spawn` 出来的孙进程不会被 Job 收走。
    pub fn configure_spawn(command: &mut std::process::Command, window_mode: &str) {
        use std::os::windows::process::CommandExt;
        const CREATE_SUSPENDED: u32 = 0x0000_0004;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut flags = CREATE_SUSPENDED;
        if window_mode == "hidden" {
            flags |= CREATE_NO_WINDOW;
        }
        command.creation_flags(flags);
    }

    /// 挂进 Job 并恢复线程；失败就把刚起的进程收干净，不留半启动态。
    pub fn adopt(
        job: &dyn crate::core::ports::process::ProcessContainment,
        child: &mut std::process::Child,
        pid: u32,
    ) -> crate::core::error::LauncherResult<()> {
        use crate::core::ports::process::NativeProcess;
        if let Err(err) = job.assign(NativeProcess(raw_handle(child) as usize)) {
            terminate_pid(pid);
            let _ = child.wait();
            return Err(err.detail(format!("pid={pid} 已被收回")));
        }
        if let Err(detail) = resume_process_threads(pid) {
            terminate_pid(pid);
            let _ = child.wait();
            return Err(crate::core::error::internal("恢复挂起进程失败").detail(detail));
        }
        Ok(())
    }

    /// 安装器命令行：静默替换 + 装完把新版本拉起来。
    ///
    /// `/R` 不是可省参数：Tauri 的 NSIS 模板只在 `.onInstSuccess` 读到 `/R` 时才
    /// `RunAsUser` 重启应用；缺了它，安装器装完直接退出，玩家看到的是
    /// 「启动器关了，再也没起来」。`/UPDATE` 与官方 updater 同口径：升级走覆盖，
    /// 不触发旧版卸载那套快捷方式/自启清理。
    fn installer_command(path: &std::path::Path) -> std::process::Command {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        let mut command = std::process::Command::new(path);
        command.args(["/S", "/UPDATE", "/R"]);
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        command
    }

    /// 拉起更新安装器（NSIS 静默参数），**不挂 Job、不等待**：
    /// 启动器随后退出，安装器作为独立进程完成文件替换并重启新版本。
    /// 调用方必须已通过 live 实例闸门——这里绝不替调用方杀游戏进程。
    pub fn spawn_installer(path: &std::path::Path) -> crate::core::error::LauncherResult<()> {
        installer_command(path)
            .spawn()
            .map(|_| ())
            .map_err(|err| crate::core::error::io_failure("启动更新安装器", path, &err))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// 风险：安装器参数漏掉 `/R`，NSIS 装完只退出不重启——「更新后启动器消失」的静默回归。
        #[test]
        fn installer_command_requests_silent_update_and_restart() {
            let command = installer_command(Path::new(r"C:\Temp\baka-setup.exe"));
            let args: Vec<String> = command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            assert_eq!(args, ["/S", "/UPDATE", "/R"]);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::{Path, PathBuf};

    /// 非 Windows 没有窗口概念（命令层在 `platform_gate` 就返回了，这里只为编译同形）。
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    #[allow(dead_code)]
    pub struct CloseReport {
        pub windows: u32,
        pub posted: u32,
    }

    /// 平台无关的进程快照形状；非 Windows 不枚举，恒为空列表。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RunningProcess {
        pub pid: u32,
        pub image_path: PathBuf,
    }

    /// 非 Windows 暂无进程枚举实现：返回空列表，引擎侧 fail-open 到原有行为。
    pub fn list_running_processes() -> Result<Vec<RunningProcess>, String> {
        Ok(Vec::new())
    }

    /// 非 Windows 路径大小写敏感，按原样比较（枚举恒空，生产路径不会真正命中）。
    pub fn same_image_path(a: &Path, b: &Path) -> bool {
        a == b
    }

    #[allow(dead_code)]
    pub fn pid_alive(_pid: u32) -> bool {
        false
    }
    pub fn process_start_ticks(_pid: u32) -> Option<u64> {
        None
    }
    #[allow(dead_code)]
    pub fn terminate_pid(_pid: u32) {}
    #[allow(dead_code)]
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

    /// 非 Windows 没有 Job Object，也没有"挂起创建"这回事（命令层已拒绝到这里）。
    #[allow(dead_code)]
    pub fn configure_spawn(_command: &mut std::process::Command, _window_mode: &str) {}

    #[allow(dead_code)]
    pub fn adopt(
        _job: &dyn crate::core::ports::process::ProcessContainment,
        _child: &mut std::process::Child,
        _pid: u32,
    ) -> crate::core::error::LauncherResult<()> {
        Err(crate::core::error::platform_unsupported("进程托管"))
    }

    #[allow(dead_code)]
    pub fn spawn_installer(_path: &std::path::Path) -> crate::core::error::LauncherResult<()> {
        Err(crate::core::error::platform_unsupported("更新安装"))
    }
}

pub use imp::*;

#[cfg(all(test, windows))]
mod tests {
    use std::path::Path;

    use super::*;

    /// 风险：Windows 路径大小写、`\\?\` 前缀、正斜杠差异会让同一个 exe 被当成两个路径，
    /// 外部进程闸门因此漏拦。
    #[test]
    fn image_path_compare_normalizes_windows_forms() {
        let canonical = Path::new(r"D:\Games\eraTW\Overlay\eraTW.exe");
        assert!(same_image_path(
            canonical,
            Path::new(r"d:/games/eratw/overlay/eratw.exe")
        ));
        assert!(same_image_path(
            canonical,
            Path::new(r"\\?\D:\Games\eraTW\Overlay\eraTW.exe")
        ));
        assert!(!same_image_path(
            canonical,
            Path::new(r"D:\Games\eraTW\Overlay\other.exe")
        ));
    }
}
