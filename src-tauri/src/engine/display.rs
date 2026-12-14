//! `emuera.config` 里的显示面：字体、字号、行高、窗口尺寸。
//!
//! 这些值是玩家能直观感知、也能一句话说坏的四个数：字体名写错 → 静默退回比例字体
//! （制表错位、字符画糊掉）；字号行高不配 → 行距重叠；窗口尺寸写死 1800×973 →
//! 在 1366×768 或 150% 缩放的机器上，游戏底部永远在屏幕外，存档菜单点不到。
//!
//! 本模块只做「读 / 改这几个键 / 判断本机能不能满足」，不启动进程、不认识游戏。
//! 写域由调用方保证（overlay 或 copy 的游戏根），这里不判断隔离模式。

use std::path::Path;

use serde::{Deserialize, Serialize};

const CONFIG: &str = "emuera.config";
const FONT_KEY: &str = "FONT NAME:";
const FONT_SIZE_KEY: &str = "FONT SIZE:";
const LINE_HEIGHT_KEY: &str = "LINE HEIGHT:";
const WINDOW_WIDTH_KEY: &str = "WINDOW WIDTH:";
const WINDOW_HEIGHT_KEY: &str = "WINDOW HEIGHT:";

/// 窗口四周留出的空隙（逻辑像素）：贴着工作区边缘的窗口拖不动，也容易被任务栏压住。
const WINDOW_MARGIN: u32 = 48;
/// 再小就没法玩了：Emuera 的状态栏加文本框本来就要这么宽。
const MIN_WINDOW_WIDTH: u32 = 800;
const MIN_WINDOW_HEIGHT: u32 = 600;

/// 字符画字体：蛇版大量口上靠它排版，丢了就是一堆错位的方块。
pub const AA_FONT: &str = "Saitamaar.ttf";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayDto {
    /// 配置文件在不在。不在时下面全是 `None`，界面只能说「这个游戏没有配置文件」。
    pub config_present: bool,
    pub font: Option<String>,
    pub font_size: Option<u32>,
    pub line_height: Option<u32>,
    pub window: Option<WindowSize>,
    /// 配置里的字体本机在不在。`None` = 拿不到字体表，放弃判定。
    pub font_installed: Option<bool>,
    /// 缺字体时会被换成的那个（本机可用的等宽字体里排第一档的）。
    pub font_fallback: Option<String>,
    /// `font/Saitamaar.ttf` 在不在。
    pub aa_font: bool,
    /// 窗口超出本机工作区时会被夹到的尺寸；不越界就是 `None`。
    pub fitted_window: Option<WindowSize>,
}

/// 读到的四个值（写回时只碰有变化的键）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub font: Option<String>,
    pub font_size: Option<u32>,
    pub line_height: Option<u32>,
    pub window: Option<WindowSize>,
}

pub fn config_path(root: &Path) -> std::path::PathBuf {
    root.join(CONFIG)
}

/// 配置文本（保留 BOM：Emuera 自己写出来带 BOM，别我们一改就换了个编码）。
pub fn read_text(root: &Path) -> Option<String> {
    std::fs::read_to_string(config_path(root)).ok()
}

pub fn settings_of(text: &str) -> Settings {
    Settings {
        font: value_of(text, FONT_KEY).filter(|value| !value.is_empty()),
        font_size: number_of(text, FONT_SIZE_KEY),
        line_height: number_of(text, LINE_HEIGHT_KEY),
        window: match (
            number_of(text, WINDOW_WIDTH_KEY),
            number_of(text, WINDOW_HEIGHT_KEY),
        ) {
            (Some(width), Some(height)) if width > 0 && height > 0 => Some(WindowSize {
                width,
                height,
            }),
            _ => None,
        },
    }
}

fn value_of(text: &str, key: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    text.lines()
        .map(|line| line.trim_end_matches('\r'))
        .find_map(|line| line.strip_prefix(key).map(|value| value.trim().to_string()))
}

fn number_of(text: &str, key: &str) -> Option<u32> {
    value_of(text, key)?.parse().ok()
}

/// 按 `patch` 改键：只动给定且确实不同的键，行尾、BOM、注释与别的键逐字保留。
///
/// 返回 `None` 表示一个键都不需要改（调用方据此跳过写盘）。
pub fn rewrite(text: &str, patch: &[(&str, String)]) -> Option<String> {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let mut pending: Vec<(&str, &String)> = patch
        .iter()
        .filter(|(key, want)| {
            value_of(body, key).as_deref().map(str::trim) != Some(want.trim())
        })
        .map(|(key, want)| (*key, want))
        .collect();
    if pending.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(body.len() + 64);
    for segment in body.split_inclusive('\n') {
        let (line, ending) = match segment.strip_suffix("\r\n") {
            Some(line) => (line, "\r\n"),
            None => match segment.strip_suffix('\n') {
                Some(line) => (line, "\n"),
                None => (segment, ""),
            },
        };
        let hit = pending
            .iter()
            .position(|(key, _)| line.strip_prefix(*key).is_some());
        match hit {
            Some(index) => {
                let (key, value) = pending.remove(index);
                out.push_str(key);
                out.push_str(value);
                out.push_str(ending);
            }
            None => out.push_str(segment),
        }
    }
    // 键写着但从没出现在文件里（老配置缺 `LINE HEIGHT:`）：补到最后，
    // 不能因为「没找到这一行」就悄悄不写。
    for (key, value) in pending {
        if !out.ends_with('\n') && !out.is_empty() {
            out.push_str("\r\n");
        }
        out.push_str(key);
        out.push_str(value);
        out.push('\n');
    }
    Some(format!("{bom}{out}"))
}

/// 本机读数：配置值 + 字体可用性 + 字符画字体 + 窗口是否越界。
///
/// `installed` 是系统字体族清单；空表示这个平台拿不到，字体判定一律给 `None`。
pub fn report(root: &Path, installed: &[String], work_area: Option<WindowSize>, scale: f32) -> DisplayDto {
    let Some(text) = read_text(root) else {
        return DisplayDto::default();
    };
    let settings = settings_of(&text);
    let font_installed = settings.font.as_ref().map(|font| {
        if installed.is_empty() {
            None
        } else {
            Some(super::font_fallback::available(font, installed))
        }
    });
    let font_fallback = settings
        .font
        .as_ref()
        .filter(|_| font_installed.flatten() == Some(false))
        .and_then(|font| super::font_fallback::pick_font(font, installed));
    DisplayDto {
        config_present: true,
        font: settings.font,
        font_size: settings.font_size,
        line_height: settings.line_height,
        window: settings.window,
        font_installed: font_installed.flatten(),
        font_fallback,
        aa_font: root.join("font").join(AA_FONT).is_file(),
        fitted_window: fit_window(settings.window, work_area, scale),
    }
}

/// 窗口超出工作区时该夹成多大。逻辑像素进、逻辑像素出。
///
/// 参照是**工作区**而不是整块屏：任务栏那一条永远不能算进可用高度，否则
/// 底部状态栏正好被压在任务栏下面，玩家以为游戏坏了。
pub fn fit_window(
    window: Option<WindowSize>,
    work_area: Option<WindowSize>,
    scale: f32,
) -> Option<WindowSize> {
    let window = window?;
    let work = work_area?;
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    // 工作区是物理像素，配置是逻辑像素：折成同一把尺子再比。
    let usable_w = ((work.width as f32 / scale).floor() as u32).saturating_sub(WINDOW_MARGIN);
    let usable_h = ((work.height as f32 / scale).floor() as u32).saturating_sub(WINDOW_MARGIN);
    let width = window.width.min(usable_w.max(MIN_WINDOW_WIDTH));
    let height = window.height.min(usable_h.max(MIN_WINDOW_HEIGHT));
    if width == window.width && height == window.height {
        return None;
    }
    Some(WindowSize { width, height })
}

/// 一键修复的结果：修完的读数 + 实际动了哪几处（`font` / `aaFont` / `window`）。
///
/// 界面按 `fixed` 播报，不按「点了按钮」播报：什么都没改却说"已修复"，
/// 玩家下次看到同样的问题就不再相信这个按钮了。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayFixDto {
    pub display: DisplayDto,
    pub fixed: Vec<String>,
}

/// 按本机工作区把窗口夹一次，返回夹到的新尺寸（不需要动或拿不到工作区时 `None`）。
///
/// 只写调用方给的根（overlay 或 copy 的游戏根）：基座的配置一个字都不动。
pub fn fit_root(root: &Path) -> Option<WindowSize> {
    let text = read_text(root)?;
    let settings = settings_of(&text);
    let work = crate::platform::screen::work_area().map(|rect| WindowSize {
        width: rect.width,
        height: rect.height,
    });
    let fitted = fit_window(settings.window, work, crate::platform::screen::system_scale())?;
    let next = rewrite(
        &text,
        &[
            (WINDOW_WIDTH_KEY, fitted.width.to_string()),
            (WINDOW_HEIGHT_KEY, fitted.height.to_string()),
        ],
    )?;
    super::store::atomic_write(&config_path(root), next.as_bytes()).ok()?;
    Some(fitted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_text() -> String {
        "\u{feff}IGNORE CASE:YES\r\nFONT NAME:黑体\r\nFONT SIZE:18\r\nLINE HEIGHT:18\r\nWINDOW WIDTH:1800\r\nWINDOW HEIGHT:973\r\n".to_string()
    }

    // 风险：改字体那一行时把 BOM / CRLF / 别的键一起重写，Emuera 下次读到的是另一份文件，
    // 玩家手改过的配置被我们悄悄"规范化"，他还以为是自己弄坏的。
    #[test]
    fn rewrite_touches_only_named_keys() {
        let text = settings_text();
        let out = rewrite(&text, &[(FONT_KEY, "宋体".into())]).expect("应当改写");
        assert_eq!(out, text.replace("黑体", "宋体"));
        assert!(rewrite(&text, &[(FONT_KEY, "黑体".into())]).is_none(), "值相同就不写盘");
    }

    // 风险：老配置里没有 `LINE HEIGHT:` 这一行，改写走了「找不到就跳过」，
    // 于是玩家在界面上改了行高、游戏里什么都没变。
    #[test]
    fn missing_key_is_appended() {
        let text = "FONT NAME:黑体\r\nFONT SIZE:18\r\n";
        let out = rewrite(text, &[(LINE_HEIGHT_KEY, "20".into())]).expect("应当追加");
        assert!(out.contains("LINE HEIGHT:20"), "缺的键要补上：{out:?}");
        assert!(out.starts_with("FONT NAME:黑体"));
    }

    // 风险：把物理像素当逻辑像素判越界 → 150% 缩放的机器上窗口被夹成一半大，
    // 玩家看到的是「这个启动器把我的游戏压扁了」。
    #[test]
    fn fit_window_respects_scale_and_taskbar() {
        let window = Some(WindowSize {
            width: 1800,
            height: 973,
        });
        // 1920×1000 屏（已扣任务栏）、100% 缩放：宽够、高不够（973 + 48 > 1000）。
        let work = Some(WindowSize {
            width: 1920,
            height: 1000,
        });
        let fitted = fit_window(window, work, 1.0).expect("高度越界要夹");
        assert_eq!(fitted.width, 1800);
        assert_eq!(fitted.height, 1000 - WINDOW_MARGIN);

        // 同一块屏、150% 缩放：逻辑可用区域缩到 1280×666，宽高都得夹。
        let fitted = fit_window(window, work, 1.5).expect("缩放后要夹");
        assert_eq!(fitted.width, 1280 - WINDOW_MARGIN);
        assert_eq!(fitted.height, 666 - WINDOW_MARGIN);

        // 小机器上也别夹成不能玩：下限兜住。
        let tiny = Some(WindowSize {
            width: 640,
            height: 480,
        });
        let fitted = fit_window(window, tiny, 1.0).expect("要夹");
        assert_eq!(fitted.width, MIN_WINDOW_WIDTH);
        assert_eq!(fitted.height, MIN_WINDOW_HEIGHT);

        assert!(fit_window(window, Some(WindowSize { width: 3840, height: 2160 }), 1.0).is_none());
        assert!(fit_window(window, None, 1.0).is_none(), "拿不到工作区就不猜");
    }

    // 风险：字体名带空格或大小写不同（`MS Gothic` vs `ms gothic`）被判成缺失，
    // 每次打开详情页都提示玩家"字体没装"，点修复又什么都没变。
    #[test]
    fn report_reads_settings_and_flags_missing_font() {
        let dir = std::env::temp_dir().join(format!("baka-display-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("font")).unwrap();
        std::fs::write(config_path(&dir), settings_text()).unwrap();

        let installed = vec!["黑体".to_string(), "MS Gothic".to_string()];
        let dto = report(&dir, &installed, None, 1.0);
        assert!(dto.config_present);
        assert_eq!(dto.font.as_deref(), Some("黑体"));
        assert_eq!(dto.font_size, Some(18));
        assert_eq!(
            dto.window,
            Some(WindowSize {
                width: 1800,
                height: 973
            })
        );
        assert_eq!(dto.font_installed, Some(true));
        assert!(!dto.aa_font, "font/ 里没有字符画字体");

        std::fs::write(config_path(&dir), settings_text().replace("黑体", "不存在的字体")).unwrap();
        let dto = report(&dir, &installed, None, 1.0);
        assert_eq!(dto.font_installed, Some(false));
        assert_eq!(dto.font_fallback.as_deref(), Some("黑体"));

        // 空字体表：放弃判定，不能报「没装」。
        let dto = report(&dir, &[], None, 1.0);
        assert_eq!(dto.font_installed, None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}