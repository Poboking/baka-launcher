//! 原始 Win32 窗口动作：最小化动画要的那几个，全部是"不激活、不惊动"的版本。
//!
//! 为什么不用 Tauri 的 `minimize()` / `hide()`：
//! - 动画要在**窗口已经藏起来**的状态下收尾，那时 `SW_MINIMIZE` 干的其实是
//!   "把任务栏按钮放回来"（真机已验证：隐藏态 `SW_MINIMIZE` → `visible=1 iconic=1`
//!   且不抢前台），Tauri 那一层没有这个语义；
//! - 藏窗口必须是同步的：`SW_HIDE` 之后这一帧的覆盖层已经盖好了，中间不能有
//!   一个异步任务排队。

#[cfg(not(windows))]
mod imp {
    pub fn hide(_hwnd: isize) {}
    pub fn minimize(_hwnd: isize) {}
    pub fn is_minimized(_hwnd: isize) -> bool {
        false
    }
    pub fn bring_to_foreground(_hwnd: isize) {}
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
        SetForegroundWindow, ShowWindow, SW_HIDE, SW_MINIMIZE, SW_RESTORE,
    };

    /// 藏窗口：任务栏按钮会跟着消失，所以只能用在"覆盖层已经接管屏幕"的时刻。
    pub fn hide(hwnd: isize) {
        // SAFETY: hwnd 由调用方保证是活着的顶层窗口；`ShowWindow` 对失效句柄只是返回 0。
        unsafe {
            ShowWindow(hwnd as HWND, SW_HIDE);
        }
    }

    /// 不激活地最小化。对隐藏窗口调用 = 让任务栏按钮重新出现，没有 DWM 收窗动画。
    pub fn minimize(hwnd: isize) {
        // SAFETY: 同上。
        unsafe {
            ShowWindow(hwnd as HWND, SW_MINIMIZE);
        }
    }

    pub fn is_minimized(hwnd: isize) -> bool {
        // SAFETY: 同上，只读状态。
        unsafe { IsIconic(hwnd as HWND) != 0 }
    }

    /// 把主窗口还原并抢到前台（第二实例激活首实例时用）。
    ///
    /// Tauri 的 `set_focus` 走 `SetForegroundWindow`，但 Windows 前台锁会让
    /// 非前台进程的后台线程静默失败；这里把本线程挂到当前前台线程与目标 UI
    /// 线程的输入队列上再抢，是经典兜底。挂接必须在同一调用里摘掉，避免污染
    /// 输入队列。对失效句柄只是返回 0，不 panic。
    pub fn bring_to_foreground(hwnd: isize) {
        // SAFETY: hwnd 由 Tauri 主窗口提供，进程存活期间有效；失效句柄只是返回 0。
        unsafe {
            let target = hwnd as HWND;
            if target.is_null() {
                return;
            }
            let foreground = GetForegroundWindow();
            if foreground == target {
                ShowWindow(target, SW_RESTORE);
                return;
            }
            let current_thread = GetCurrentThreadId();
            let foreground_thread = GetWindowThreadProcessId(foreground, std::ptr::null_mut());
            let target_thread = GetWindowThreadProcessId(target, std::ptr::null_mut());
            let attached_foreground = foreground_thread != 0
                && foreground_thread != current_thread
                && AttachThreadInput(current_thread, foreground_thread, 1) != 0;
            let attached_target = target_thread != 0
                && target_thread != current_thread
                && target_thread != foreground_thread
                && AttachThreadInput(current_thread, target_thread, 1) != 0;

            ShowWindow(target, SW_RESTORE);
            SetForegroundWindow(target);
            BringWindowToTop(target);

            if attached_target {
                AttachThreadInput(current_thread, target_thread, 0);
            }
            if attached_foreground {
                AttachThreadInput(current_thread, foreground_thread, 0);
            }
        }
    }
}

pub use imp::*;
