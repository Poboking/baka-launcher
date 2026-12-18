//! 最小化动画要问系统的那几件事：窗口在屏幕上的物理矩形、任务栏矩形、窗口位图。
//!
//! 全走 Win32（GDI + user32），不引第三方截图 crate —— 那类 crate 会捆绑屏幕捕获
//! 相关的行为特征，装到玩家机器上先挨一轮杀软。这里只抓**自己**的窗口，一次
//! `PrintWindow`，不开任何后台钩子。

/// 一帧窗口位图：`0xAARRGGBB` 打包像素，行序自上而下。
///
/// 直接给打包像素、不给 `Vec<u8>`：绘制那一侧每帧要搬几百万个像素，用 u32 一次搬完；
/// 先交字节再让调用方转一遍，等于每次最小化白跑一趟 15 MB 的循环（真机上 debug
/// 版这一趟要 290 ms，正好把"按下→松开"那段预算吃干净）。
pub struct WindowBitmap {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

/// 物理像素矩形（左上原点，屏幕坐标）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
    use windows_sys::Win32::Storage::Xps::PrintWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect};

    /// DWM 记录的**可见**边界（物理像素）。
    ///
    /// 为什么不能用 `GetWindowRect`：Win10/11 给每个可缩放窗口留了一圈约 7–8 px 的
    /// 不可见边框（鼠标落在上面能拖拽改变大小），`GetWindowRect` 把这些算在内，
    /// 而 `PrintWindow` 在这圈里什么都不画 —— 抓出来就是左右各一条黑边，最小化
    /// 动画一展开，玩家看到的就是窗口两侧嵌着黑杠。
    ///
    /// `DWMWA_EXTENDED_FRAME_BOUNDS` 返回的就是 DWM 真正合成到屏幕上的那块矩形
    /// （不含阴影、不含不可见边框），坐标同样是物理像素，可以直接和截图对齐。
    fn dwm_frame_bounds(hwnd: isize) -> Option<PhysRect> {
        let mut rect = RECT::default();
        let size = std::mem::size_of::<RECT>() as u32;
        // SAFETY: rect 是本栈上的可写结构，size 与 DWMWA_EXTENDED_FRAME_BOUNDS 要求的
        // RECT 大小一致；失败只返回负 HRESULT，不写越界。
        let hr = unsafe {
            DwmGetWindowAttribute(
                hwnd as HWND,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&mut rect as *mut RECT).cast(),
                size,
            )
        };
        if hr < 0 {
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

    /// `GetWindowRect` 的原始矩形：**含** Win10/11 那圈不可见边框。
    ///
    /// 只有 `capture` 需要它 —— `PrintWindow` 按这圈尺寸重画整个窗口，
    /// 要裁出可见区域就得知道两者差多少。
    fn raw_window_rect(hwnd: isize) -> Option<PhysRect> {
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

    /// 顶层窗口的屏幕矩形（物理像素），优先取 DWM 可见边界。
    ///
    /// 回退到 `GetWindowRect` 只为兜住"窗口还没被 DWM 接管"的瞬间（刚创建、
    /// 或 DWM 被关掉的极端环境）：那时多出来的不可见边框也还没被画黑，
    /// 退化行为与旧实现一致。
    pub fn window_rect(hwnd: isize) -> Option<PhysRect> {
        dwm_frame_bounds(hwnd).or_else(|| raw_window_rect(hwnd))
    }

    /// 主显示器的工作区（物理像素，已扣掉任务栏与吸附的工具栏）。
    ///
    /// 游戏窗口默认尺寸按**逻辑**像素写在 `emuera.config` 里，玩家换到小块屏或
    /// 高缩放比之后窗口会有一部分落在屏幕外，底部操作条永远看不见。夹窗口要用这一块。
    pub fn work_area() -> Option<PhysRect> {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWORKAREA};
        let mut rect = RECT::default();
        // SAFETY: rect 是本栈上的可写结构；SPI_GETWORKAREA 只写这一个出参。
        let ok = unsafe {
            SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut rect as *mut RECT).cast(), 0)
        };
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

    /// 主屏缩放比（100% = 1.0）。`emuera.config` 里的宽高是逻辑像素，
    /// 夹窗口之前必须把它折成物理像素，否则 150% 缩放下会夹得过狠。
    pub fn system_scale() -> f32 {
        use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetDesktopWindow;
        // 优先问桌面窗口的 DPI：`GetDpiForSystem` 拿的是"系统 DPI"，
        // 每显示器缩放（PerMonitorV2）下它不等于玩家眼前那块屏。
        // SAFETY: 两个调用都只读，句柄由系统给。
        let dpi = unsafe {
            let dpi = GetDpiForWindow(GetDesktopWindow());
            if dpi == 0 {
                GetDpiForSystem()
            } else {
                dpi
            }
        };
        if dpi == 0 {
            1.0
        } else {
            dpi as f32 / 96.0
        }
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

    /// 窗口所在显示器的物理矩形。
    ///
    /// 最小化动画的落点是"dock 中心"，所以必须知道**这块屏**的边界：多屏下不能拿主屏
    /// 或者虚拟桌面去算，否则漏斗会朝屏幕外飞。
    pub fn monitor_rect(hwnd: isize) -> Option<PhysRect> {
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        // SAFETY: hwnd 由调用方保证活着；MONITORINFO 要事先写好 cbSize。
        let monitor = unsafe { MonitorFromWindow(hwnd as HWND, MONITOR_DEFAULTTONEAREST) };
        if monitor.is_null() {
            return None;
        }
        let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        // SAFETY: info 的 cbSize 已经填好，写的是本栈上的结构。
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return None;
        }
        let rect = info.rcMonitor;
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

    /// 抓一张窗口位图。失败（被遮挡 / 最小化 / DWM 拒绝 / 抓到的是空帧）返回 `None`，
    /// 调用方走降级。
    ///
    /// **顺序按代价排**：`BitBlt` 是显存/内存之间的块拷贝，1159×789 大概 1–3 ms；
    /// `PrintWindow` 会强制 WebView2 把整张界面重画一遍，同一个窗口要 29 ms，
    /// 2560×1456 要 84 ms —— 点击最小化之后那一段"没反应"几乎全是它。
    ///
    /// 快路径只在窗口是**前台**时走：那时屏幕上这一块确实是我们，抄屏幕就等于抄自己。
    /// 不是前台（被别的窗口压住、被 Alt-Tab 盖住）就退回 `PrintWindow`，宁可慢也要对。
    ///
    /// 每条路都必须过"空帧检测"：WebView2 的渲染进程和宿主窗口是两个 DWM 表面，
    /// `PrintWindow` 有时返回 `TRUE` 但整张图是纯白（合成器还没把内容贴上来），
    /// 而 `BitBlt` 在窗口被完全盖住时会抄到盖住它的那张脸。这两种情况如果直接拿去播动画，
    /// 玩家会看到一个白块飞进任务栏 —— 比没有动画糟得多。
    pub fn capture(hwnd: isize, rect: PhysRect) -> Option<WindowBitmap> {
        let width = rect.width as i32;
        let height = rect.height as i32;
        if width <= 0 || height <= 0 {
            return None;
        }

        // `PrintWindow` 画的是**整个窗口**，含 `GetWindowRect` 那圈不可见边框；
        // 而 `rect` 是 DWM 可见边界，两者差 7 px 左右。所以按完整尺寸建 DC、
        // 抓完再裁出可见那块 —— 直接按可见尺寸抓会得到"左边一条黑边 + 右边缺一截"
        // 的错位图，最小化动画一展开就是窗口两侧嵌黑杠。
        let full = raw_window_rect(hwnd).unwrap_or(rect);
        let full_w = full.width.max(rect.width) as i32;
        let full_h = full.height.max(rect.height) as i32;
        let inset_x = (rect.x - full.x).max(0) as usize;
        let inset_y = (rect.y - full.y).max(0) as usize;
        let crop_to = (rect.width as usize, rect.height as usize);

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
            let bitmap = CreateCompatibleBitmap(screen, full_w, full_h);
            if bitmap.is_null() {
                DeleteDC(memory);
                ReleaseDC(std::ptr::null_mut(), screen);
                return None;
            }
            let previous = SelectObject(memory, bitmap as HGDIOBJ);

            let mut pixels = None;
            let started = std::time::Instant::now();
            let mut spans = [0_u128; 2];

            // 首选：让窗口自己重画一遍（不受遮挡影响）。
            //
            // 试过把它换成"前台就直接 BitBlt 屏幕"（只读屏幕那块像素，理论上更快），
            // 实测反而更慢：窗口化 36+2 ms vs 29 ms，最大化 83+9 ms vs 84 ms ——
            // Win10/11 从 DWM 合成面抄像素并不便宜，而且还得先判前台。所以回到
            // 这条，BitBlt 只当兜底。
            if PrintWindow(hwnd as HWND, memory, PW_RENDERFULLCONTENT) != 0 {
                spans[0] = started.elapsed().as_millis();
                pixels = read_pixels(memory, bitmap, full_w, full_h)
                    .and_then(|px| {
                        crop_visible(
                            &px,
                            full_w as usize,
                            full_h as usize,
                            inset_x,
                            inset_y,
                            crop_to,
                        )
                    })
                    .filter(|px| !is_blank(px));
                spans[1] = started.elapsed().as_millis() - spans[0];
            }

            // 兜底：窗口不是前台 / PrintWindow 被系统拒了，就抄屏幕上那一块。
            // 屏幕坐标本来就是可见区域，不需要再裁。
            if pixels.is_none() {
                BitBlt(memory, 0, 0, width, height, screen, rect.x, rect.y, SRCCOPY);
                spans[0] = started.elapsed().as_millis();
                pixels = read_pixels(memory, bitmap, width, height).filter(|px| !is_blank(px));
            }

            SelectObject(memory, previous);
            DeleteObject(bitmap as HGDIOBJ);
            DeleteDC(memory);
            ReleaseDC(std::ptr::null_mut(), screen);

            // 窗口越大这一步越慢，是整条链路里唯一耗时不确定的一步：
            // 真机上"动画偶尔晚半拍"先看这行。抄屏幕 / 读回换序 拆开是为了分清
            // 是 GDI 抄得慢，还是像素转换慢。
            crate::blog!(
                "[launcher] 最小化动画：抓图 {}×{} 用时 {} ms（抄 {} / 读回 {}）",
                rect.width,
                rect.height,
                started.elapsed().as_millis(),
                spans[0],
                spans[1]
            );

            Some(WindowBitmap {
                width: rect.width,
                height: rect.height,
                pixels: pixels?,
            })
        }
    }

    /// 从"整个窗口"位图里裁出 DWM 可见区域。
    ///
    /// 越界直接回 `None`（而不是夹到边界）：那说明窗口刚被改变尺寸、两次查询之间
    /// 尺寸漂了，这一帧本来就不可信，让调用方走降级比给一张错位图好。
    fn crop_visible(
        px: &[u32],
        src_w: usize,
        src_h: usize,
        ix: usize,
        iy: usize,
        to: (usize, usize),
    ) -> Option<Vec<u32>> {
        let (w, h) = to;
        if w == 0 || h == 0 || ix + w > src_w || iy + h > src_h || px.len() < src_w * src_h {
            return None;
        }
        let mut out = Vec::with_capacity(w * h);
        for row in iy..iy + h {
            let start = row * src_w + ix;
            out.extend_from_slice(&px[start..start + w]);
        }
        Some(out)
    }

    /// 把 GDI 位图读成打包像素。
    ///
    /// GDI 给的是 BGRA，而且 alpha 位通常是 0（不是"全透明"，是"没填"）：
    /// 统一改成不透明，合成器才不会把整窗当成透明的。
    unsafe fn read_pixels(
        memory: windows_sys::Win32::Graphics::Gdi::HDC,
        bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
        width: i32,
        height: i32,
    ) -> Option<Vec<u32>> {
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        // 负高度 = 自上而下的行序，省掉一次自下而上的翻转。
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;

        let count = (width as usize).saturating_mul(height as usize);
        // 直接按 u32 收：GDI 给的就是 BGRA 四个字节一个像素，读回来之后一次 swizzle
        // 成 `0xAARRGGBB`，下游拿到的就是能直接往分层窗口里搬的像素。
        let mut pixels = vec![0_u32; count];
        let rows = GetDIBits(
            memory,
            bitmap,
            0,
            height as u32,
            pixels.as_mut_ptr().cast(),
            &mut info,
            DIB_RGB_COLORS,
        );
        if rows == 0 {
            return None;
        }
        for word in pixels.iter_mut() {
            *word = opaque(*word);
        }
        Some(pixels)
    }

    /// GDI 的 32bpp DIB 在内存里是一个像素 `B,G,R,X` 四个字节，按小端读成 u32 就是
    /// `X<<24 | R<<16 | G<<8 | B` —— 这**正好**就是分层窗口 DIB 要的 `0xAARRGGBB`。
    /// 所以一个字节都不许挪，只把最高字节填成不透明（GDI 给的 alpha 恒为 0，
    /// 那是"没填"而不是"透明"）。
    ///
    /// 这里曾经把 R 和 B 对调过一次：整条绘制链路因为对称而自洽、静态截图看不出问题，
    /// 直到最小化动画上真机才暴露成"漏斗从幽蓝变砖红"。
    fn opaque(value: u32) -> u32 {
        value | 0xFF00_0000
    }

    /// 空帧判断：按 8 px 网格采样，所有采样点 RGB 完全一致就认为没抓到内容。
    ///
    /// 真实界面不可能整块同色（有标题、有列表、有描边）；而这张图正是玩家眼前的窗口，
    /// 所以只在"合成器没交内容"时才会命中。采样密度足够高，纯色面板漏掉文字的概率可以忽略。
    fn is_blank(pixels: &[u32]) -> bool {
        const STEP: usize = 8;
        let Some(first) = pixels.first().map(|px| px & 0x00FF_FFFF) else {
            return true;
        };
        pixels
            .iter()
            .step_by(STEP)
            .all(|px| (px & 0x00FF_FFFF) == first)
    }

    #[cfg(test)]
    mod tests {
        use super::{crop_visible, opaque};

        /// 风险：裁错偏移或裁错尺寸都不会 panic —— 只会让最小化动画的起点是一张
        /// 左右各带 7 px 黑边、右/下还缺一截的错位图（真机上玩家看到的就是黑杠）。
        #[test]
        fn crop_visible_takes_the_dwm_inset_out_of_the_full_window() {
            // 4×4 的"完整窗口"，每个像素低 16 位就是行号*10+列号，方便定位。
            let mut full = Vec::new();
            for row in 0..4_u32 {
                for col in 0..4_u32 {
                    full.push(0xFF00_0000 | (row * 10 + col));
                }
            }
            // 模拟 1 px 的不可见边框：裁出中间 2×2。
            let cut = crop_visible(&full, 4, 4, 1, 1, (2, 2)).expect("应当裁得出 2×2");
            assert_eq!(cut.len(), 4);
            assert_eq!(cut[0] & 0xFF, 11, "左上角应是 (1,1)");
            assert_eq!(cut[1] & 0xFF, 12, "右上角应是 (1,2)");
            assert_eq!(cut[2] & 0xFF, 21, "左下角应是 (2,1)");
            assert_eq!(cut[3] & 0xFF, 22, "右下角应是 (2,2)");
        }

        /// 风险：窗口在两次查询之间被改了尺寸，越界裁剪会读出别处的像素或者 panic。
        /// 这里要求它直接放弃这一帧，交给调用方降级。
        #[test]
        fn crop_visible_rejects_out_of_bounds_instead_of_clamping() {
            let full = vec![0xFF00_0000; 4 * 4];
            assert!(
                crop_visible(&full, 4, 4, 3, 0, (2, 2)).is_none(),
                "右边越界"
            );
            assert!(
                crop_visible(&full, 4, 4, 0, 3, (2, 2)).is_none(),
                "下边越界"
            );
            assert!(crop_visible(&full, 4, 4, 0, 0, (0, 2)).is_none(), "零宽");
            assert!(
                crop_visible(&full[..3], 4, 4, 0, 0, (2, 2)).is_none(),
                "像素数不足"
            );
        }

        /// 风险：通道顺序弄反不会 panic、也不会让任何断言失败 —— 只会让整段
        /// 最小化动画从幽蓝变砖红（真机上就是这么翻车的）。
        #[test]
        fn gdi_pixels_keep_channel_order_and_become_opaque() {
            // 屏幕上的 `#10141F`（暗蓝）在 GDI 内存里是 B=1F, G=14, R=10，
            // 按小端读成 u32 就是 0x0010141F。
            let px = opaque(0x0010_141F);
            assert_eq!(px, 0xFF10_141F, "只许把 alpha 填满");
            assert_eq!((px >> 16) & 0xFF, 0x10, "bit16 必须是红");
            assert_eq!((px >> 8) & 0xFF, 0x14, "bit8 必须是绿");
            assert_eq!(px & 0xFF, 0x1F, "低字节必须是蓝");
            // 纯红必须留在红的位置：对调 R/B 的老 bug 会把它扔到最低字节去。
            assert_eq!(opaque(0x00FF_0000), 0xFFFF_0000);
        }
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

    pub fn work_area() -> Option<PhysRect> {
        None
    }

    pub fn system_scale() -> f32 {
        1.0
    }

    pub fn monitor_rect(_hwnd: isize) -> Option<PhysRect> {
        None
    }

    pub fn capture(_hwnd: isize, _rect: PhysRect) -> Option<WindowBitmap> {
        None
    }
}

pub use imp::{capture, monitor_rect, system_scale, taskbar_rect, window_rect, work_area};
