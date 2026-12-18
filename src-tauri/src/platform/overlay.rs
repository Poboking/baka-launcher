//! 一块**宿主自己画**的分层窗口：`WS_EX_LAYERED` + `UpdateLayeredWindow`。
//!
//! 为什么不用 WebView 当遮罩：0.1.x 的三条路都在真机上死过 —— 透明 WebView 窗口里
//! 的合成内容不上屏（`IsWindowVisible` 真、`readPixels` 对、屏幕上一个像素都没有），
//! 不透明遮罩里的 canvas 也不渲染，新建遮罩还要 200–400 ms 预热。
//!
//! 这里**完全不碰 WebView**：一块 32 位 DIB、每帧一次 `UpdateLayeredWindow`，
//! DWM 直接合成。真机探针（预乘 ARGB 圆盘压在桌面上）已验证：alpha 正确、边缘真透明、
//! 窗口不需要消息泵。
//!
//! 生命周期：`Surface::create` 建窗口与 DIB，`commit` 每帧交给 DWM，`Drop` 收拾。
//! 一个 `Surface` 只能在创建它的那个线程里用（窗口属于创建线程），所以它不实现 `Send`。

#[cfg(not(windows))]
pub struct Surface;

#[cfg(not(windows))]
impl Surface {
    /// 非 Windows：没有这条路，调用方退回普通最小化。
    pub fn create(_rect: crate::platform::screen::PhysRect) -> Option<Self> {
        None
    }

    pub fn pixels(&mut self) -> &mut [u32] {
        &mut []
    }

    pub fn commit(&mut self, _alpha: u8) {}

    /// 非 Windows 没有这条路；调用方会因此退回全块提交（也就是什么都不做）。
    pub fn commit_rows(&mut self, _band: (usize, usize)) -> bool {
        false
    }
}

#[cfg(windows)]
pub use imp::Surface;

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{HWND, POINT, RECT, SIZE};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
        HDC, HGDIOBJ,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, UpdateLayeredWindow, UpdateLayeredWindowIndirect,
        UPDATELAYEREDWINDOWINFO, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };

    /// `AC_SRC_OVER` / `AC_SRC_ALPHA` / `ULW_ALPHA`：windows-sys 里散在 Graphics 模块，
    /// 这里只要三个常量，直接写字面量并注明含义，比为一颗常量多开一个 feature 便宜。
    const AC_SRC_OVER: u8 = 0x00;
    const AC_SRC_ALPHA: u8 = 0x01;
    const ULW_ALPHA: u32 = 0x0000_0002;
    /// `WS_VISIBLE`：`CreateWindowExW` 不带这一位窗口就没上屏（探针踩过）。
    const WS_VISIBLE: u32 = 0x1000_0000;

    pub struct Surface {
        hwnd: HWND,
        memory: HDC,
        bitmap: HBITMAP,
        previous: HGDIOBJ,
        bits: *mut u32,
        width: i32,
        height: i32,
        origin: POINT,
        blend: BLENDFUNCTION,
    }

    impl Surface {
        /// 在 `rect`（物理像素）上开一块分层窗口。
        ///
        /// `STATIC` 类名够用：内容全靠 `UpdateLayeredWindow` 贴，不需要自己注册窗口类，
        /// 也不需要处理任何消息。
        pub fn create(rect: crate::platform::screen::PhysRect) -> Option<Self> {
            let width = i32::try_from(rect.width).ok().filter(|w| *w > 0)?;
            let height = i32::try_from(rect.height).ok().filter(|h| *h > 0)?;

            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let title: Vec<u16> = "baka-genie\0".encode_utf16().collect();
            // SAFETY: 类名与标题都是活到调用结束的 UTF-16 缓冲；没有父窗口、没有菜单、
            // 没有实例句柄（`STATIC` 是系统预先注册的类）。
            // `WS_EX_TRANSPARENT` 让点击穿透：普通窗口时覆盖层可能盖住任务栏，
            // 那 500 ms 里鼠标不能被我这一层吃掉。
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE
                        | WS_EX_TRANSPARENT,
                    class.as_ptr(),
                    title.as_ptr(),
                    WS_POPUP | WS_VISIBLE,
                    rect.x,
                    rect.y,
                    width,
                    height,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if hwnd.is_null() {
                return None;
            }

            // SAFETY: 成对的 GDI 取/还；任何一步失败都把已经拿到的还回去。
            unsafe {
                let screen = GetDC(std::ptr::null_mut());
                if screen.is_null() {
                    DestroyWindow(hwnd);
                    return None;
                }
                let memory = CreateCompatibleDC(screen);
                if memory.is_null() {
                    ReleaseDC(std::ptr::null_mut(), screen);
                    DestroyWindow(hwnd);
                    return None;
                }

                let mut info: BITMAPINFO = std::mem::zeroed();
                info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                info.bmiHeader.biWidth = width;
                // 负高度 = 自上而下的行序，和 `screen::capture` 的行序一致，省掉翻转。
                info.bmiHeader.biHeight = -height;
                info.bmiHeader.biPlanes = 1;
                info.bmiHeader.biBitCount = 32;
                info.bmiHeader.biCompression = BI_RGB;

                let mut bits: *mut c_void = std::ptr::null_mut();
                let bitmap = CreateDIBSection(
                    memory,
                    &info,
                    DIB_RGB_COLORS,
                    &mut bits,
                    std::ptr::null_mut(),
                    0,
                );
                if bitmap.is_null() || bits.is_null() {
                    DeleteDC(memory);
                    ReleaseDC(std::ptr::null_mut(), screen);
                    DestroyWindow(hwnd);
                    return None;
                }
                let previous = SelectObject(memory, bitmap as HGDIOBJ);
                ReleaseDC(std::ptr::null_mut(), screen);

                Some(Self {
                    hwnd,
                    memory,
                    bitmap,
                    previous,
                    bits: bits.cast::<u32>(),
                    width,
                    height,
                    origin: POINT {
                        x: rect.x,
                        y: rect.y,
                    },
                    blend: BLENDFUNCTION {
                        BlendOp: AC_SRC_OVER,
                        BlendFlags: 0,
                        SourceConstantAlpha: 255,
                        AlphaFormat: AC_SRC_ALPHA,
                    },
                })
            }
        }

        /// DIB 本体：`width * height` 个 0xAARRGGBB，行序自上而下。
        pub fn pixels(&mut self) -> &mut [u32] {
            let len = (self.width as usize).saturating_mul(self.height as usize);
            // SAFETY: `bits` 指向我们自己按 `width × height` 建的 DIB，长度由系统保证，
            // 在 `Drop` 之前一直有效；`&mut self` 保证同一时刻只有一个借用者。
            unsafe { std::slice::from_raw_parts_mut(self.bits, len) }
        }

        /// 只把 `band`（行区间，含两端）交给 DWM：其余像素保留窗口里**上一次合成**的版本。
        ///
        /// 为什么值得：整块提交意味着每帧把 `width × height` 的 DIB 再拷一遍（1080p 的覆盖层
        /// ≈ 8–15 MB，60 帧就是 0.5–1 GB/s 的纯拷贝）。漏斗飞行那段每帧真正变的只有
        /// 上一帧与这一帧的并集那几百行，剩下的行上一个像素都没动。
        ///
        /// 纪律：**只有整层 alpha 恒为 255 时才能用**。`SourceConstantAlpha` 是整层的属性，
        /// 改它必须整块重交（淡出阶段照旧走 `commit`），否则未更新的部分会停在上一个不透明度。
        ///
        /// 返回 `false` 表示系统拒了这次局部更新（或区间退化），调用方应当退回全块提交——
        /// 宁可多拷一次，也不能让某一帧整帧不上屏。
        pub fn commit_rows(&mut self, band: (usize, usize)) -> bool {
            // 闭区间夹到 [0, height)：`plan` 在极端几何下可能算出越界的行号。
            let top = band.0.min(self.height as usize - 1);
            let bottom = band.1.min(self.height as usize - 1);
            if top > bottom {
                return false;
            }
            let dirty = RECT {
                left: 0,
                top: top as i32,
                right: self.width,
                bottom: bottom as i32 + 1,
            };
            let size = SIZE {
                cx: self.width,
                cy: self.height,
            };
            let source = POINT { x: 0, y: 0 };
            self.blend.SourceConstantAlpha = 255;
            let info = UPDATELAYEREDWINDOWINFO {
                cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                hdcDst: std::ptr::null_mut(),
                pptDst: &self.origin,
                psize: &size,
                hdcSrc: self.memory,
                pptSrc: &source,
                crKey: 0,
                pblend: &self.blend,
                dwFlags: ULW_ALPHA,
                prcDirty: &dirty,
            };
            // SAFETY: 窗口与 DIB 都活到 `Drop`；上面几个指针都指向本帧仍有效的局部量。
            let ok = unsafe { UpdateLayeredWindowIndirect(self.hwnd, &info) };
            ok != 0
        }

        /// 交给 DWM。`alpha` 是整层的常量透明度（0 = 全透明，255 = 照 DIB 的 alpha）。
        pub fn commit(&mut self, alpha: u8) {
            self.blend.SourceConstantAlpha = alpha;
            let size = SIZE {
                cx: self.width,
                cy: self.height,
            };
            let source = POINT { x: 0, y: 0 };
            // SAFETY: 句柄都还活着（`Drop` 之前不会释放）；`pixels()` 写的就是这块 DIB。
            unsafe {
                UpdateLayeredWindow(
                    self.hwnd,
                    std::ptr::null_mut(),
                    &self.origin,
                    &size,
                    self.memory,
                    &source,
                    0,
                    &self.blend,
                    ULW_ALPHA,
                );
            }
        }
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            // SAFETY: 全是成对的还；顺序是先解绑再删对象，最后销毁窗口。
            unsafe {
                SelectObject(self.memory, self.previous);
                DeleteObject(self.bitmap as HGDIOBJ);
                DeleteDC(self.memory);
                DestroyWindow(self.hwnd);
            }
        }
    }
}
