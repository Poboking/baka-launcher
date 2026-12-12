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
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, ShowWindow, SW_HIDE, SW_MINIMIZE,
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
}

pub use imp::*;
