//! 本机字体族清单（只读）：回答「这台机器上到底有没有这个字体」。
//!
//! 为什么需要问：Emuera 指定了一个本机没有的字体时**不报错**，静默回退
//! Microsoft Sans Serif —— 那个是比例字体，等宽制表立刻对不齐，字符画（AA）也跟着糊掉。
//! 玩家看到的是「字乱成一团」，我们的日志里什么都没有。
//!
//! 名字口径按系统语言报：中文系统里 `SimHei` 报成「黑体」，英文系统里报 `SimHei`。
//! 所以调用方比对要带别名表（`engine::font_fallback`），不能只认一个拼法。

/// 已装字体族，去重后原样返回系统报出的名字。
///
/// 详情页每次状态刷新、启动前字体自检都会问一遍；`EnumFontFamiliesExW` 枚举
/// 全机字体族并不便宜，短 TTL 缓存既吸收连续调用，又允许用户刚装完字体后
/// 很快重新判定（修复按钮不会一直读到旧表）。
///
/// 非 Windows 返回空：调用方据此**放弃判定**，不能把「查不到」当成「没有」。
pub fn families() -> Vec<String> {
    #[cfg(windows)]
    {
        use std::sync::{Mutex, OnceLock};
        use std::time::{Duration, Instant};
        const TTL: Duration = Duration::from_secs(3);
        static CACHE: OnceLock<Mutex<Option<(Instant, Vec<String>)>>> = OnceLock::new();
        if let Some(guard) = CACHE.get().and_then(|cache| cache.lock().ok()) {
            if let Some((at, cached)) = guard.as_ref() {
                if at.elapsed() < TTL {
                    return cached.clone();
                }
            }
        }
        let fresh = windows_families();
        if let Ok(mut guard) = CACHE.get_or_init(|| Mutex::new(None)).lock() {
            *guard = Some((Instant::now(), fresh.clone()));
        }
        fresh
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn windows_families() -> Vec<String> {
    use windows_sys::Win32::Foundation::LPARAM;
    use windows_sys::Win32::Graphics::Gdi::{
        EnumFontFamiliesExW, GetDC, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, TEXTMETRICW,
    };

    unsafe extern "system" fn collect(
        logfont: *const LOGFONTW,
        _metric: *const TEXTMETRICW,
        _kind: u32,
        param: LPARAM,
    ) -> i32 {
        if logfont.is_null() || param == 0 {
            return 0;
        }
        let face = &(*logfont).lfFaceName;
        let end = face.iter().position(|c| *c == 0).unwrap_or(face.len());
        let text = String::from_utf16_lossy(&face[..end]).trim().to_string();
        // `@` 开头的是竖排变体（@黑体），不是独立族，收进来只会把别名表搅浑。
        if !text.is_empty() && !text.starts_with('@') {
            let out = &mut *(param as *mut Vec<String>);
            if !out.contains(&text) {
                out.push(text);
            }
        }
        // 1 = 继续枚举；0 会提前终止。
        1
    }

    let mut out: Vec<String> = Vec::new();
    unsafe {
        let dc = GetDC(std::ptr::null_mut());
        if dc.is_null() {
            return out;
        }
        let spec = LOGFONTW {
            lfCharSet: DEFAULT_CHARSET,
            ..Default::default()
        };
        // lfFaceName 留空 = 枚举全部族，每族只报一次。
        EnumFontFamiliesExW(
            dc,
            &spec,
            Some(collect),
            &mut out as *mut Vec<String> as LPARAM,
            0,
        );
        ReleaseDC(std::ptr::null_mut(), dc);
    }
    out
}
