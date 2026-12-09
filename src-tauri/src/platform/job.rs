//! 进程容器适配器（**应用退出即收尸**的唯一手段，§8.2 铁律 2/7）。
//!
//! 实现的是 `core::ports::process::ProcessContainment`；Engine 只认 Trait，
//! 不知道 Job Object 的存在。
//!
//! 口径（探针实测，见 `launcher_probe.rs` 文件头）：
//! - `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`：**句柄计数归零**时整棵树被杀 ⇒ 宿主退出（含被强杀）
//!   时 OS 关掉它名下所有句柄，子进程与孙进程一起消失，不依赖游戏自己退出；
//! - **禁 breakaway**：不设 `JOB_OBJECT_LIMIT_BREAKAWAY_OK` 也不设 `SILENT_BREAKAWAY_OK`
//!   （默认即禁止），子进程不能自己跳出 Job；
//! - `CreateProcessW` 返回后**先 assign 再 resume**（挂起态窗口 ≤10 ms 就够，见 PITFALLS 221）。
//!
//! 非 Windows 一律明确不支持（`LAUNCHER_PLATFORM_UNSUPPORTED`），不做 shell 兜底。

use std::sync::Arc;

use crate::core::ports::process::ContainmentFactory;

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::sync::Arc;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    use crate::core::error::{internal, LauncherResult};
    use crate::core::ports::process::{ContainmentFactory, NativeProcess, ProcessContainment};

    /// Job 句柄的 RAII 壳。
    ///
    /// `Send + Sync`：句柄本身是内核对象引用（不是线程亲和资源），`stop` 线程与监视线程
    /// 都会用它；**并发 `TerminateJobObject` 是安全的**（幂等，Windows 允许重复终止）。
    pub struct JobHandle(HANDLE);

    unsafe impl Send for JobHandle {}
    unsafe impl Sync for JobHandle {}

    impl JobHandle {
        /// 建 Job 并设 `KILL_ON_JOB_CLOSE`；**不设**两个 breakaway 标志（默认禁逃逸）。
        pub fn create_kill_on_close() -> LauncherResult<Arc<Self>> {
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return Err(internal("创建 Job Object 失败")
                        .detail(format!("CreateJobObjectW err={}", GetLastError())));
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    let err = GetLastError();
                    CloseHandle(handle);
                    return Err(internal("配置 Job Object 失败")
                        .detail(format!("SetInformationJobObject err={err}")));
                }
                Ok(Arc::new(Self(handle)))
            }
        }
    }

    impl ProcessContainment for JobHandle {
        fn assign(&self, process: NativeProcess) -> LauncherResult<()> {
            let handle = process.0 as HANDLE;
            let ok = unsafe { AssignProcessToJobObject(self.0, handle) };
            if ok == 0 {
                return Err(internal("把进程挂进 Job 失败")
                    .detail(format!("AssignProcessToJobObject err={}", unsafe {
                        GetLastError()
                    })));
            }
            Ok(())
        }

        fn terminate(&self, code: u32) -> LauncherResult<()> {
            let ok = unsafe { TerminateJobObject(self.0, code) };
            if ok == 0 {
                return Err(internal("结束进程树失败")
                    .detail(format!("TerminateJobObject err={}", unsafe {
                        GetLastError()
                    })));
            }
            Ok(())
        }

        fn process_count(&self) -> Option<u32> {
            #[repr(C)]
            struct IdList {
                number_of_assigned: u32,
                number_in_list: u32,
                pids: [usize; 64],
            }
            let mut list = IdList {
                number_of_assigned: 0,
                number_in_list: 0,
                pids: [0; 64],
            };
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    windows_sys::Win32::System::JobObjects::JobObjectBasicProcessIdList,
                    &mut list as *mut _ as *mut c_void,
                    std::mem::size_of::<IdList>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                None
            } else {
                Some(list.number_of_assigned)
            }
        }
    }

    impl Drop for JobHandle {
        fn drop(&mut self) {
            // 关最后一个句柄 = 整棵树被杀（本模块唯一的"忘记停"兜底）
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Windows 的容器工厂。
    pub struct SystemContainmentFactory;

    impl ContainmentFactory for SystemContainmentFactory {
        fn create(&self) -> LauncherResult<Arc<dyn ProcessContainment>> {
            Ok(JobHandle::create_kill_on_close()?)
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::Arc;

    use crate::core::error::{platform_unsupported, LauncherResult};
    use crate::core::ports::process::{ContainmentFactory, NativeProcess, ProcessContainment};

    pub struct JobHandle;

    impl ProcessContainment for JobHandle {
        fn assign(&self, _process: NativeProcess) -> LauncherResult<()> {
            Err(platform_unsupported("进程托管"))
        }

        fn terminate(&self, _code: u32) -> LauncherResult<()> {
            Err(platform_unsupported("进程托管"))
        }

        fn process_count(&self) -> Option<u32> {
            None
        }
    }

    /// 非 Windows 没有可用的容器实现：创建即失败，由命令层转成契约错误。
    pub struct SystemContainmentFactory;

    impl ContainmentFactory for SystemContainmentFactory {
        fn create(&self) -> LauncherResult<Arc<dyn ProcessContainment>> {
            Err(platform_unsupported("进程托管"))
        }
    }
}

pub use imp::SystemContainmentFactory;

/// 组合根注入用：当前平台唯一的容器工厂。
pub fn containment() -> Arc<dyn ContainmentFactory> {
    Arc::new(SystemContainmentFactory)
}
