//! 最小化动画要问系统的那几件事：窗口在屏幕上的物理矩形、任务栏矩形、窗口位图。
//!
//! 全走 Win32（GDI + user32），不引第三方截图 crate —— 那类 crate 会捆绑屏幕捕获
//! 相关的行为特征，装到玩家机器上先挨一轮杀软。这里只抓**自己**的窗口，一次
//! `PrintWindow`，不开任何后台钩子。

/// 一帧窗口位图：RGBA8，行序自上而下，前端的 `ImageData` 可以整块塞进去，不用翻转。
pub struct WindowBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// 物理像素矩形（左上原点，屏幕坐标）。
#[derive(Debug, Clone, Copy, Default)]
pub struct PhysRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// `PW_RENDERFULLCONTENT`：不传这一位，PrintWindow 抓到的是被 DWM 裁掉内容的旧帧
/// （WebView2 这种自绘子窗口会整块变黑）。
const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;

#[cfg(windows)]
mod imp {
    use super::{PhysRect, WindowBitmap, PW_RENDERFULLCONTENT};
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        HGDIOBJ, SRCCOPY,
    };
    // `PrintWindow` 在 windows-sys 里被归到 Storage::Xps（它原本是 XPS 打印路径的 API）。
    use windows_sys::Win32::Storage::Xps::PrintWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect};

    /// 顶层窗口的屏幕矩形（物理像素）。
    pub fn window_rect(hwnd: isize) -> Option<PhysRect> {
        let mut rect = RECT::default();
        // SAFETY: rect 是本栈上的可写结构；hwnd 由调用方保证是活着的顶层窗口。
        let ok = unsafe { GetWindowRect(hwnd as HWND, &mut rect) };
        if ok == 0 {
            return None;
        }
        let width = (rect.right - rect.left).max(0) as u32;
        let height = (rect.bottom - rect.top).max(0) as u32;
        if width == 0 || height == 0 {
            return None;
        }
        Some(PhysRect {
            x: rect.left,
            y: rect.top,
            width,
            height,
        })
    }

    /// 主任务栏矩形。自动隐藏 / 第二任务栏都拿不到时返回 `None`，调用方回落到屏幕底边。
    pub fn taskbar_rect() -> Option<PhysRect> {
        let class: Vec<u16> = "Shell_TrayWnd\0".encode_utf16().collect();
        // SAFETY: class 是以 NUL 结尾的 UTF-16 串；第二个参数为 null 表示"不限定窗口名"。
        let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
        if hwnd.is_null() {
            return None;
        }
        window_rect(hwnd as isize)
    }

    /// 抓一张窗口位图。失败（被遮挡 / 最小化 / DWM 拒绝 / 抓到的是空帧）返回 `None`，
    /// 调用方走降级。
    ///
    /// 两条路都必须过"空帧检测"：WebView2 的渲染进程和宿主窗口是两个 DWM 表面，
    /// `PrintWindow` 有时返回 `TRUE` 但整张图是纯白（合成器还没把内容贴上来），
    /// 而 `BitBlt` 在窗口被完全盖住时会抄到盖住它的那张脸。这两种情况如果直接拿去播动画，
    /// 玩家会看到一个白块飞进任务栏 —— 比没有动画糟得多。
    pub fn capture(hwnd: isize, rect: PhysRect) -> Option<WindowBitmap> {
        let width = rect.width as i32;
        let height = rect.height as i32;
        if width <= 0 || height <= 0 {
            return None;
        }

        // SAFETY: 下面全是成对的 GDI 取/还；每一步失败都提前 return，不留下泄漏的 DC。
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            if screen.is_null() {
                return None;
            }
            let memory = CreateCompatibleDC(screen);
            if memory.is_null() {
                ReleaseDC(std::ptr::null_mut(), screen);
                return None;
            }
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            if bitmap.is_null() {
                DeleteDC(memory);
                ReleaseDC(std::ptr::null_mut(), screen);
                return None;
            }
            let previous = SelectObject(memory, bitmap as HGDIOBJ);

            let mut rgba = None;

            // 首选：让窗口自己重画一遍（不受遮挡影响）。
            if PrintWindow(hwnd as HWND, memory, PW_RENDERFULLCONTENT) != 0 {
                rgba = read_pixels(memory, bitmap, width, height).filter(|bytes| !is_blank(bytes));
            }

            // 次选：从屏幕 DC 抄这一块。窗口被别的窗口压住时抄到的可能是别人的脸，
            // 但空帧检测会把它挡掉。
            if rgba.is_none() {
                BitBlt(memory, 0, 0, width, height, screen, rect.x, rect.y, SRCCOPY);
                rgba = read_pixels(memory, bitmap, width, height).filter(|bytes| !is_blank(bytes));
            }

            SelectObject(memory, previous);
            DeleteObject(bitmap as HGDIOBJ);
            DeleteDC(memory);
            ReleaseDC(std::ptr::null_mut(), screen);

            Some(WindowBitmap {
                width: rect.width,
                height: rect.height,
                rgba: rgba?,
            })
        }
    }

    /// 把 GDI 位图读成 RGBA。
    ///
    /// GDI 给的是 BGRA，而且 alpha 位通常是 0（不是"全透明"，是"没填"）：
    /// 统一改成不透明，纹理才不会被当成全透明上屏。
    unsafe fn read_pixels(
        memory: windows_sys::Win32::Graphics::Gdi::HDC,
        bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
        width: i32,
        height: i32,
    ) -> Option<Vec<u8>> {
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        // 负高度 = 自上而下的行序，省掉一次自下而上的翻转。
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;

        let mut bgra = vec![0_u8; (width as usize) * (height as usize) * 4];
        let rows = GetDIBits(
            memory,
            bitmap,
            0,
            height as u32,
            bgra.as_mut_ptr().cast(),
            &mut info,
            DIB_RGB_COLORS,
        );
        if rows == 0 {
            return None;
        }
        for pixel in bgra.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        Some(bgra)
    }

    /// 空帧判断：按 8 px 网格采样，所有采样点 RGB 完全一致就认为没抓到内容。
    ///
    /// 真实界面不可能整块同色（有标题、有列表、有描边）；而这张图正是玩家眼前的窗口，
    /// 所以只在"合成器没交内容"时才会命中。采样密度足够高，纯色面板漏掉文字的概率可以忽略。
    fn is_blank(rgba: &[u8]) -> bool {
        const STEP: usize = 8;
        let Some(first) = rgba.get(..3) else {
            return true;
        };
        let pixel_count = rgba.len() / 4;
        let mut index = 0;
        while index < pixel_count {
            let offset = index * 4;
            if rgba[offset..offset + 3] != *first {
                return false;
            }
            index += STEP;
        }
        true
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{PhysRect, WindowBitmap};

    pub fn window_rect(_hwnd: isize) -> Option<PhysRect> {
        None
    }

    pub fn taskbar_rect() -> Option<PhysRect> {
        None
    }

    pub fn capture(_hwnd: isize, _rect: PhysRect) -> Option<WindowBitmap> {
        None
    }
}

pub use imp::{capture, taskbar_rect, window_rect};
