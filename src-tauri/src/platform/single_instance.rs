//! 启动器级单实例：命名互斥体判重 + 命名自动复位事件通知首实例激活。
//!
//! 平台事实只落在本模块（AGENTS §1.7）：`lib.rs` 只调 `acquire()` 与
//! `ActivationChannel::wait_for_activation`，不认识 windows-sys。
//!
//! 第二进程的全部行为：`SetEvent` 通知首实例 → 立刻退出。不建 Tauri 窗口、
//! 不解析数据根、不跑 setup、不写任何台账、不弹任何框。通知失败（首实例事件
//! 尚未建好等启动竞态）也照样静默退出——激活是锦上添花，不是退出前提。
//!
//! 为什么不用 Tauri 官方 single-instance 插件：现有 `windows-sys` 已带齐
//! 互斥体/事件/前台所需 feature，自建零新依赖、零包体增量，且第二进程的退出
//! 点可以放在 `tauri::Builder` 之前，保证不碰任何持久化。

#[cfg(windows)]
mod imp {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
        INFINITE,
    };

    /// 会话级命名（`Local\` 不需要管理员权限，也不跨用户会话）。
    const MUTEX_NAME: &str = "Local\\dev.poboking.baka.single-instance";
    const ACTIVATE_EVENT_NAME: &str = "Local\\dev.poboking.baka.activate";
    /// 事件/互斥体的标准访问权（windows-sys 未在 Threading 模块导出该常量）。
    const SYNCHRONIZE: u32 = 0x0010_0000;

    /// 首实例持有的内核对象：互斥体活到进程退出；事件句柄交给监听线程。
    pub struct ActivationChannel {
        mutex: HANDLE,
        event: HANDLE,
    }

    // 内核句柄可跨线程移动（事件句柄搬进监听线程）；裸指针默认 !Send，显式声明。
    unsafe impl Send for ActivationChannel {}

    /// 闭包按字段捕获时会直接抓到裸指针，用 Send 新类型把句柄整体送进监听线程。
    #[derive(Clone, Copy)]
    struct SendHandle(HANDLE);
    unsafe impl Send for SendHandle {}

    pub enum Decision {
        /// 本进程是首个实例；通道用于在窗口建好后挂激活监听。
        Primary(ActivationChannel),
        /// 已有实例在跑：已尽力通知，调用方必须立刻退出（返回码 0）。
        Secondary,
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 判重作用域后缀：同机需要跑多份彼此独立的数据根（并行验收、排障、自动化）时，
    /// 各自持有一份判重对象，互不驱逐。未设置时不改默认行为——玩家侧仍是全局单实例。
    /// 只保留 ASCII 字母数字与 `-`/`_`：内核对象名直接拼进名字，不能让任意字符进来。
    fn scope_suffix() -> String {
        match std::env::var("BAKA_SINGLE_INSTANCE_SCOPE") {
            Ok(value) => {
                let cleaned: String = value
                    .trim()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .take(32)
                    .collect();
                if cleaned.is_empty() {
                    String::new()
                } else {
                    format!(".{cleaned}")
                }
            }
            Err(_) => String::new(),
        }
    }

    /// 重启子进程标记：旧实例在 `app.restart()` 前设置，子进程继承。
    /// 与普通二次启动区分——后者必须立即 Secondary 退出并激活首实例。
    const RESTART_ENV: &str = "BAKA_RESTART";
    /// 重启子进程等待旧实例释放互斥体的上限；旧进程 WebView2 拆除通常 1~2s。
    const RESTART_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

    fn restart_wait_enabled() -> bool {
        std::env::var(RESTART_ENV)
            .map(|v| !v.trim().is_empty() && v.trim() != "0")
            .unwrap_or(false)
    }

    pub fn acquire() -> Decision {
        let suffix = scope_suffix();
        acquire_named_inner(
            &format!("{MUTEX_NAME}{suffix}"),
            &format!("{ACTIVATE_EVENT_NAME}{suffix}"),
            restart_wait_enabled(),
            RESTART_WAIT_TIMEOUT,
        )
    }

    /// 可注入名字的核心实现，供同进程测试锁定判重与唤醒契约（普通二次启动，不等待）。
    #[cfg(test)]
    fn acquire_named(mutex_name: &str, event_name: &str) -> Decision {
        acquire_named_inner(mutex_name, event_name, false, RESTART_WAIT_TIMEOUT)
    }

    /// `restart=true` 时，若互斥体仍被正在退出的旧实例持有，轮询等待其释放后成为 Primary；
    /// 超时仍被占用则回退 Secondary，避免重启子进程无限挂起在启动阶段。
    fn acquire_named_inner(
        mutex_name: &str,
        event_name: &str,
        restart: bool,
        wait_timeout: Duration,
    ) -> Decision {
        let mutex_wide = wide(mutex_name);
        // SAFETY: 名称是合法 NUL 结尾宽字符串；失败时 CreateMutexW 返回 null。
        let mut mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_wide.as_ptr()) };
        if mutex.is_null() {
            // 互斥体建不出来（极端权限/资源问题）：fail-open 按首实例启动，
            // 不能让单实例保护本身把启动器彻底堵死。
            crate::blog!("[single-instance] 创建互斥体失败，按首实例继续");
            return Decision::Primary(ActivationChannel {
                mutex: std::ptr::null_mut(),
                event: std::ptr::null_mut(),
            });
        }
        let mut already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;

        if already_exists && restart {
            let deadline = Instant::now() + wait_timeout;
            let mut acquired = false;
            while Instant::now() < deadline {
                // 关掉本次拿到的已存在句柄后重建，探测命名对象是否已随旧进程退出而销毁。
                unsafe {
                    let _ = CloseHandle(mutex);
                }
                std::thread::sleep(Duration::from_millis(100));
                mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_wide.as_ptr()) };
                if mutex.is_null() {
                    crate::blog!("[single-instance] 重启等待中创建互斥体失败，按首实例继续");
                    return Decision::Primary(ActivationChannel {
                        mutex: std::ptr::null_mut(),
                        event: std::ptr::null_mut(),
                    });
                }
                if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
                    acquired = true;
                    break;
                }
            }
            if !acquired {
                // 超时仍被占用：不无限挂起，按普通第二实例处理（通知首实例 + 退出）。
                unsafe {
                    let _ = CloseHandle(mutex);
                }
                notify_primary(event_name);
                return Decision::Secondary;
            }
            already_exists = false;
        }

        if already_exists {
            notify_primary(event_name);
            // 拿到的是已存在互斥体的句柄（未请求初始所有权），关掉自己的句柄即可；
            // 真正的互斥体由首实例持有。
            unsafe {
                let _ = CloseHandle(mutex);
            }
            return Decision::Secondary;
        }

        let event_wide = wide(event_name);
        // 自动复位（bManualReset=FALSE）、初始非信号：每次激活请求只唤醒一次。
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, event_wide.as_ptr()) };
        if event.is_null() {
            crate::blog!("[single-instance] 创建激活事件失败，第二实例将无法通知");
        }
        Decision::Primary(ActivationChannel { mutex, event })
    }

    fn notify_primary(event_name: &str) {
        let event_wide = wide(event_name);
        // 首实例可能还没建好事件（启动竞态）：OpenEvent 失败就静默放弃通知，
        // 第二进程仍立即退出，不卡住、不弹窗。
        let event = unsafe { OpenEventW(EVENT_MODIFY_STATE | SYNCHRONIZE, 0, event_wide.as_ptr()) };
        if event.is_null() {
            return;
        }
        unsafe {
            let _ = SetEvent(event);
            let _ = CloseHandle(event);
        }
    }

    impl ActivationChannel {
        /// 阻塞等待第二实例的激活请求；每次唤醒在监听线程上调用 `on_activate`。
        /// 线程随进程退出，互斥体句柄搬入线程持有到结束，不会提前释放。
        pub fn wait_for_activation<F>(self, on_activate: F)
        where
            F: Fn() + Send + 'static,
        {
            if self.event.is_null() {
                // 事件不可用：raw 句柄不 Close 即活到进程退出，互斥体仍被持有。
                return;
            }
            let event = SendHandle(self.event);
            let mutex = SendHandle(self.mutex);
            std::thread::spawn(move || Self::activation_loop(event, mutex, on_activate));
        }

        /// 监听线程主体：句柄在自由函数内解包，闭包只整体捕获 SendHandle。
        fn activation_loop<F>(event: SendHandle, mutex: SendHandle, on_activate: F)
        where
            F: Fn() + Send + 'static,
        {
            let _mutex = mutex.0;
            loop {
                // SAFETY: event 是本进程持有的有效事件句柄；INFINITE 等待。
                let wait = unsafe { WaitForSingleObject(event.0, INFINITE) };
                if wait != WAIT_OBJECT_0 {
                    break;
                }
                on_activate();
            }
            unsafe {
                let _ = CloseHandle(event.0);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        fn unique_names(tag: &str) -> (String, String) {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let base = format!("Local\\baka-w37-test-{tag}-{}-{nanos}", std::process::id());
            (format!("{base}.mutex"), format!("{base}.event"))
        }

        /// 风险：同机第二进程没被判成 Secondary，两个启动器同时写同一份台账（本路要修的静默竞争）。
        #[test]
        fn second_acquire_in_same_process_is_secondary() {
            let (mutex, event) = unique_names("decision");
            let first = acquire_named(&mutex, &event);
            assert!(
                matches!(first, Decision::Primary(_)),
                "首次获取必须是 Primary"
            );
            let second = acquire_named(&mutex, &event);
            assert!(
                matches!(second, Decision::Secondary),
                "重复获取必须是 Secondary"
            );
        }

        /// 风险：第二进程的激活通知丢失，首实例窗口不被唤起（通知契约静默失效）。
        #[test]
        fn activation_event_wakes_listener() {
            let (mutex, event) = unique_names("wake");
            let channel = match acquire_named(&mutex, &event) {
                Decision::Primary(channel) => channel,
                Decision::Secondary => panic!("首次获取必须是 Primary"),
            };
            let fired = std::sync::Arc::new(AtomicBool::new(false));
            let fired_clone = fired.clone();
            channel.wait_for_activation(move || {
                fired_clone.store(true, Ordering::SeqCst);
            });

            // 模拟第二进程：重复 acquire 走 Secondary 分支并 SetEvent。
            let second = acquire_named(&mutex, &event);
            assert!(matches!(second, Decision::Secondary));

            let deadline = Instant::now() + Duration::from_secs(2);
            while !fired.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(fired.load(Ordering::SeqCst), "激活事件必须唤醒监听回调");
        }

        /// 风险：迁移成功后 app.restart() 与旧进程退出抢互斥体，重启子进程被判 Secondary
        /// 静默退出，表现为“迁移完成但应用消失”。BAKA_RESTART 子进程必须等旧实例释放后成为 Primary。
        #[test]
        fn restart_child_waits_for_old_mutex_release() {
            let (mutex, event) = unique_names("restart-ok");
            let old = match acquire_named(&mutex, &event) {
                Decision::Primary(channel) => channel,
                Decision::Secondary => panic!("首次获取必须是 Primary"),
            };
            let old_mutex = SendHandle(old.mutex);
            // 模拟旧实例在 200ms 后随进程退出释放互斥体句柄。
            std::thread::spawn(move || {
                let handle = old_mutex;
                std::thread::sleep(Duration::from_millis(200));
                unsafe {
                    CloseHandle(handle.0);
                }
            });

            let decision = acquire_named_inner(&mutex, &event, true, Duration::from_secs(5));
            assert!(
                matches!(decision, Decision::Primary(_)),
                "重启子进程应在旧实例释放后成为 Primary，而非 Secondary"
            );
        }

        /// 风险：重启等待若在互斥体被长期占用时无限轮询，会把重启后的启动器卡死在启动阶段。
        #[test]
        fn restart_child_times_out_to_secondary() {
            let (mutex, event) = unique_names("restart-timeout");
            let _holder = match acquire_named(&mutex, &event) {
                Decision::Primary(channel) => channel,
                Decision::Secondary => panic!("首次获取必须是 Primary"),
            };
            // 持有者在测试期间不释放；restart 等待 300ms 后必须回退 Secondary，不挂起。
            let started = Instant::now();
            let decision = acquire_named_inner(&mutex, &event, true, Duration::from_millis(300));
            assert!(
                matches!(decision, Decision::Secondary),
                "超时后应回退 Secondary"
            );
            assert!(started.elapsed() < Duration::from_secs(2), "等待必须有上限");
        }
    }
}

#[cfg(not(windows))]
mod imp {
    /// 产品首发只面向 Windows；其它平台不做互斥，按首实例正常启动。
    pub struct ActivationChannel;

    pub enum Decision {
        Primary(ActivationChannel),
        Secondary,
    }

    pub fn acquire() -> Decision {
        Decision::Primary(ActivationChannel)
    }

    impl ActivationChannel {
        pub fn wait_for_activation<F>(self, _on_activate: F)
        where
            F: Fn() + Send + 'static,
        {
        }
    }
}

pub use imp::{acquire, ActivationChannel, Decision};
