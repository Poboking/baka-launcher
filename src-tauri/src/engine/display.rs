//! `emuera.config` 里的显示面：字体、字号、行高、窗口尺寸。
//!
//! 这些值是玩家能直观感知、也能一句话说坏的四个数：字体名写错 → 静默退回比例字体
//! （制表错位、字符画糊掉）；字号行高不配 → 行距重叠；窗口尺寸写死 1800×973 →
//! 在 1366×768 或 150% 缩放的机器上，游戏底部永远在屏幕外，存档菜单点不到。
//!
//! 本模块只做「读 / 改这几个键 / 判断本机能不能满足」，不启动进程、不认识游戏。
//! 写域由调用方保证（overlay 或 copy 的游戏根），这里不判断隔离模式。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

const CONFIG: &str = "emuera.config";
const FONT_KEY: &str = "FONT NAME:";
const FONT_SIZE_KEY: &str = "FONT SIZE:";
const LINE_HEIGHT_KEY: &str = "LINE HEIGHT:";
const WINDOW_WIDTH_KEY: &str = "WINDOW WIDTH:";
const WINDOW_HEIGHT_KEY: &str = "WINDOW HEIGHT:";
const MAXIMIZE_KEY: &str = "MAXIMIZE WINDOW ON STARTUP:";

/// Emuera 同时认日语与英语配置键（老游戏多半是日语键）；匹配时两套都要认，
/// 改写时保留原行的键名，不能把玩家的日语配置悄悄换成英文或追加一份重复键。
fn key_aliases(key: &str) -> Option<&'static [&'static str]> {
    match key {
        FONT_KEY => Some(&[FONT_KEY, "フォント名:"]),
        FONT_SIZE_KEY => Some(&[FONT_SIZE_KEY, "フォントサイズ:"]),
        LINE_HEIGHT_KEY => Some(&[LINE_HEIGHT_KEY, "一行の高さ:"]),
        WINDOW_WIDTH_KEY => Some(&[WINDOW_WIDTH_KEY, "ウィンドウ幅:"]),
        WINDOW_HEIGHT_KEY => Some(&[WINDOW_HEIGHT_KEY, "ウィンドウ高さ:"]),
        MAXIMIZE_KEY => Some(&[MAXIMIZE_KEY, "起動時にウィンドウを最大化する:"]),
        _ => None,
    }
}

fn key_prefix_len(line: &str, key: &str) -> Option<usize> {
    if let Some(aliases) = key_aliases(key) {
        for alias in aliases {
            if let Some(head) = line.get(..alias.len()) {
                if head.eq_ignore_ascii_case(alias) {
                    return Some(alias.len());
                }
            }
        }
        return None;
    }
    line.starts_with(key).then_some(key.len())
}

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

/// 窗口配置属于哪一类引擎：Emuera 写 `emuera.config` 文本，EraElectron 写 `ere.config.json`，
/// 两者字段与「全屏」语义完全不同，界面与写入都必须先分开。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DisplayEngine {
    Emuera,
    EraElectron,
    Unsupported,
}

impl Default for DisplayEngine {
    fn default() -> Self {
        Self::Unsupported
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowMode {
    Custom,
    Adaptive,
    Fullscreen,
}

impl Default for WindowMode {
    fn default() -> Self {
        Self::Custom
    }
}

/// 游戏自带的强制配置（`csv/_fixed.config`）锁住了哪些窗口键；锁定后改 `emuera.config` 不生效。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowLocks {
    pub width: bool,
    pub height: bool,
    pub maximize: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayDto {
    pub engine: DisplayEngine,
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
    /// 配置里是否启用了启动全屏（Emuera 最大化 / EraElectron autoMax）。
    pub maximized: bool,
    /// 按当前屏幕工作区算出的自适应窗口尺寸；拿不到屏幕时 `None`。
    pub adaptive_window: Option<WindowSize>,
    /// 当前配置对应的模式：自适应 / 全屏 / 自定义。
    pub window_mode: WindowMode,
    pub window_locks: WindowLocks,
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
            (Some(width), Some(height)) if width > 0 && height > 0 => {
                Some(WindowSize { width, height })
            }
            _ => None,
        },
    }
}

fn value_of(text: &str, key: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    text.lines()
        .map(|line| line.trim_end_matches('\r'))
        .find_map(|line| key_prefix_len(line, key).map(|len| line[len..].trim().to_string()))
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
        .filter(|(key, want)| value_of(body, key).as_deref().map(str::trim) != Some(want.trim()))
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
            .enumerate()
            .find_map(|(index, (key, _))| key_prefix_len(line, key).map(|len| (index, len)));
        match hit {
            Some((index, prefix_len)) => {
                let (_, value) = pending.remove(index);
                // 保留原行语言（日语键仍写日语键）；只有缺失键才追加规范键名。
                out.push_str(&line[..prefix_len]);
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

/// 在目录里找名字（忽略大小写，兼容 Linux 测试与 Windows 的 `CSV` 目录）。
fn child_ci(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.exists() {
        return Some(direct);
    }
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
        })
        .map(|entry| entry.path())
}

/// Emuera 的强制配置 `csv/_fixed.config`：它排在 `emuera.config` 之后读取，
/// 会压掉玩家侧（以及我们）写进 `emuera.config` 的窗口键。
fn fixed_config_text(root: &Path) -> Option<String> {
    let csv = child_ci(root, "csv")?;
    let path = child_ci(&csv, "_fixed.config")?;
    std::fs::read_to_string(path).ok()
}

fn flag_of(text: &str, key: &str) -> Option<bool> {
    value_of(text, key).map(|value| value.eq_ignore_ascii_case("YES") || value == "1")
}

fn window_locks_of(fixed: Option<&str>) -> WindowLocks {
    let Some(fixed) = fixed else {
        return WindowLocks::default();
    };
    WindowLocks {
        width: value_of(fixed, WINDOW_WIDTH_KEY).is_some(),
        height: value_of(fixed, WINDOW_HEIGHT_KEY).is_some(),
        maximize: value_of(fixed, MAXIMIZE_KEY).is_some(),
    }
}

/// 配置 + 强制配置合并后的有效窗口读数（游戏实际会用的那份）。
fn effective_window(root: &Path, text: &str) -> (Option<WindowSize>, bool, WindowLocks) {
    let fixed = fixed_config_text(root);
    let fixed_text = fixed.as_deref().unwrap_or("");
    let locks = window_locks_of(fixed.as_deref());
    let width = number_of(fixed_text, WINDOW_WIDTH_KEY)
        .filter(|value| *value > 0)
        .or_else(|| number_of(text, WINDOW_WIDTH_KEY).filter(|value| *value > 0));
    let height = number_of(fixed_text, WINDOW_HEIGHT_KEY)
        .filter(|value| *value > 0)
        .or_else(|| number_of(text, WINDOW_HEIGHT_KEY).filter(|value| *value > 0));
    let window = match (width, height) {
        (Some(width), Some(height)) => Some(WindowSize { width, height }),
        _ => None,
    };
    let maximized = flag_of(fixed_text, MAXIMIZE_KEY)
        .or_else(|| flag_of(text, MAXIMIZE_KEY))
        .unwrap_or(false);
    (window, maximized, locks)
}

/// 本机读数：配置值 + 字体可用性 + 字符画字体 + 窗口是否越界。
///
/// `installed` 是系统字体族清单；空表示这个平台拿不到，字体判定一律给 `None`。
pub fn report(
    root: &Path,
    installed: &[String],
    work_area: Option<WindowSize>,
    scale: f32,
) -> DisplayDto {
    let Some(text) = read_text(root) else {
        return DisplayDto {
            engine: DisplayEngine::Emuera,
            ..DisplayDto::default()
        };
    };
    let settings = settings_of(&text);
    let (window, maximized, window_locks) = effective_window(root, &text);
    let adaptive_window = adaptive_window(work_area, scale, MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT);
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
        engine: DisplayEngine::Emuera,
        config_present: true,
        font: settings.font,
        font_size: settings.font_size,
        line_height: settings.line_height,
        window,
        font_installed: font_installed.flatten(),
        font_fallback,
        aa_font: root.join("font").join(AA_FONT).is_file(),
        fitted_window: fit_window(window, work_area, scale),
        maximized,
        adaptive_window,
        window_mode: window_mode(window, maximized, adaptive_window),
        window_locks,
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

/// 按当前屏幕工作区算出「自适应窗口」的目标尺寸（逻辑像素）。
///
/// 配置里的宽高是内容区逻辑像素，和 `fit_window` 一样先把物理工作区折成逻辑像素，
/// 再四周留 `WINDOW_MARGIN`；最小尺寸兜底，避免宽屏笔记本上被压得没法玩。
pub fn adaptive_window(
    work_area: Option<WindowSize>,
    scale: f32,
    min_width: u32,
    min_height: u32,
) -> Option<WindowSize> {
    let work = work_area?;
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let usable_w = ((work.width as f32 / scale).floor() as u32).saturating_sub(WINDOW_MARGIN);
    let usable_h = ((work.height as f32 / scale).floor() as u32).saturating_sub(WINDOW_MARGIN);
    if usable_w == 0 || usable_h == 0 {
        return None;
    }
    Some(WindowSize {
        width: usable_w.max(min_width),
        height: usable_h.max(min_height),
    })
}

/// 当前生效的窗口模式：全屏优先；否则尺寸刚好等于自适应目标才算自适应。
pub fn window_mode(
    window: Option<WindowSize>,
    maximized: bool,
    adaptive: Option<WindowSize>,
) -> WindowMode {
    if maximized {
        WindowMode::Fullscreen
    } else if window.is_some() && window == adaptive {
        WindowMode::Adaptive
    } else {
        WindowMode::Custom
    }
}

/// 修改 Emuera 的 `emuera.config` 来设置窗口模式。
///
/// - `Adaptive`：写入当前屏幕适配出的宽高，并关闭启动最大化；
/// - `Fullscreen`：只打开启动最大化（Emuera 没有无边框全屏开关，这就是它的全屏语义），
///   保留原来的窗口宽高，退出全屏/改回窗口时还有尺寸可用。
///
/// 强制配置 `csv/_fixed.config` 锁住的键一律拒绝，避免写了一份永远不会生效的配置
/// 还告诉玩家「已保存」。
pub fn apply_window(
    root: &Path,
    mode: WindowMode,
    work_area: Option<WindowSize>,
    scale: f32,
) -> LauncherResult<()> {
    let Some(text) = read_text(root) else {
        return Err(LauncherErrorDto::new(
            ErrorCode::InstanceNotReady,
            "先启动一次游戏，生成配置文件后再调整窗口设置",
        )
        .detail(config_path(root).display().to_string()));
    };
    let fixed = fixed_config_text(root);
    let fixed_text = fixed.as_deref().unwrap_or("");
    let locks = window_locks_of(fixed.as_deref());
    let fixed_maximize = flag_of(fixed_text, MAXIMIZE_KEY);
    let next = match mode {
        WindowMode::Adaptive => {
            if locks.width || locks.height {
                return Err(LauncherErrorDto::new(
                    ErrorCode::PlatformUnsupported,
                    "游戏已锁定窗口大小，无法使用自适应窗口",
                ));
            }
            if fixed_maximize == Some(true) {
                return Err(LauncherErrorDto::new(
                    ErrorCode::PlatformUnsupported,
                    "游戏已锁定为全屏启动，无法切换到自适应窗口",
                ));
            }
            let target = adaptive_window(work_area, scale, MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
                .ok_or_else(|| {
                    LauncherErrorDto::new(
                        ErrorCode::PlatformUnsupported,
                        "无法读取屏幕可用尺寸，无法使用自适应窗口",
                    )
                })?;
            let mut patch: Vec<(&str, String)> = vec![
                (WINDOW_WIDTH_KEY, target.width.to_string()),
                (WINDOW_HEIGHT_KEY, target.height.to_string()),
            ];
            if !locks.maximize {
                patch.push((MAXIMIZE_KEY, "NO".to_string()));
            }
            patch
        }
        WindowMode::Fullscreen => {
            if locks.maximize {
                return Err(LauncherErrorDto::new(
                    ErrorCode::PlatformUnsupported,
                    "游戏已锁定窗口模式，无法切换到全屏",
                ));
            }
            vec![(MAXIMIZE_KEY, "YES".to_string())]
        }
        WindowMode::Custom => {
            return Err(LauncherErrorDto::new(ErrorCode::Internal, "未知的窗口模式"));
        }
    };
    if let Some(next) = rewrite(&text, &next) {
        super::store::atomic_write(&config_path(root), next.as_bytes())?;
    }
    Ok(())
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
    let work = crate::platform::screen::work_area().map(|rect| WindowSize {
        width: rect.width,
        height: rect.height,
    });
    // 用合并强制配置后的有效窗口来夹；被 `csv/_fixed.config` 锁住的键写不进、
    // 也不能谎报「已修复」。
    let (window, _, locks) = effective_window(root, &text);
    let fitted = fit_window(window, work, crate::platform::screen::system_scale())?;
    let mut patch: Vec<(&str, String)> = Vec::new();
    if !locks.width {
        patch.push((WINDOW_WIDTH_KEY, fitted.width.to_string()));
    }
    if !locks.height {
        patch.push((WINDOW_HEIGHT_KEY, fitted.height.to_string()));
    }
    let next = rewrite(&text, &patch)?;
    super::store::atomic_write(&config_path(root), next.as_bytes()).ok()?;
    let window = window?;
    Some(WindowSize {
        width: if locks.width {
            window.width
        } else {
            fitted.width
        },
        height: if locks.height {
            window.height
        } else {
            fitted.height
        },
    })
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
        assert!(
            rewrite(&text, &[(FONT_KEY, "黑体".into())]).is_none(),
            "值相同就不写盘"
        );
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

        assert!(fit_window(
            window,
            Some(WindowSize {
                width: 3840,
                height: 2160
            }),
            1.0
        )
        .is_none());
        assert!(
            fit_window(window, None, 1.0).is_none(),
            "拿不到工作区就不猜"
        );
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

        std::fs::write(
            config_path(&dir),
            settings_text().replace("黑体", "不存在的字体"),
        )
        .unwrap();
        let dto = report(&dir, &installed, None, 1.0);
        assert_eq!(dto.font_installed, Some(false));
        assert_eq!(dto.font_fallback.as_deref(), Some("黑体"));

        // 空字体表：放弃判定，不能报「没装」。
        let dto = report(&dir, &[], None, 1.0);
        assert_eq!(dto.font_installed, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：老游戏配置是日语键（フォント名 / ウィンドウ幅 / 起動時にウィンドウを最大化する），
    // 只认英文键会把玩家现有设置当成「缺失」，再追加一套英文键；日语原行还被改坏。
    #[test]
    fn japanese_config_keys_are_read_and_preserved_on_write() {
        let dir = std::env::temp_dir().join(format!("baka-display-ja-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            config_path(&dir),
            "\u{feff}フォント名:黑体\r\nフォントサイズ:16\r\n一行の高さ:18\r\nウィンドウ幅:1400\r\nウィンドウ高さ:1319\r\n起動時にウィンドウを最大化する:NO\r\n",
        )
        .unwrap();
        let work = Some(WindowSize {
            width: 1920,
            height: 1040,
        });

        let dto = report(&dir, &[], work, 1.0);
        assert_eq!(dto.engine, DisplayEngine::Emuera);
        assert_eq!(dto.font.as_deref(), Some("黑体"));
        assert_eq!(dto.font_size, Some(16));
        assert_eq!(dto.line_height, Some(18));
        assert_eq!(
            dto.window,
            Some(WindowSize {
                width: 1400,
                height: 1319
            })
        );
        assert_eq!(dto.window_mode, WindowMode::Custom);
        assert_eq!(
            dto.adaptive_window,
            Some(WindowSize {
                width: 1872,
                height: 992
            })
        );

        apply_window(&dir, WindowMode::Adaptive, work, 1.0).unwrap();
        let written = read_text(&dir).unwrap();
        assert!(written.contains("ウィンドウ幅:1872"), "{written}");
        assert!(written.contains("ウィンドウ高さ:992"), "{written}");
        assert!(
            written.contains("起動時にウィンドウを最大化する:NO"),
            "{written}"
        );
        assert!(
            !written.contains("WINDOW WIDTH:"),
            "不能追加重复英文键：{written}"
        );
        assert!(
            written.contains("フォント名:黑体"),
            "其他日语键要原样保留：{written}"
        );
        let dto = report(&dir, &[], work, 1.0);
        assert_eq!(dto.window_mode, WindowMode::Adaptive);
        assert_eq!(dto.window, dto.adaptive_window);

        apply_window(&dir, WindowMode::Fullscreen, work, 1.0).unwrap();
        let written = read_text(&dir).unwrap();
        assert!(
            written.contains("起動時にウィンドウを最大化する:YES"),
            "{written}"
        );
        let dto = report(&dir, &[], work, 1.0);
        assert_eq!(dto.window_mode, WindowMode::Fullscreen);
        assert_eq!(
            dto.window,
            Some(WindowSize {
                width: 1872,
                height: 992
            })
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：游戏在 `csv/_fixed.config` 里锁了窗口高/最大化，我们只改 `emuera.config`
    // 却回报「已保存」——实际启动完全没变化，玩家以为启动器坏了。
    #[test]
    fn fixed_config_locks_window_keys_against_writes() {
        let dir = std::env::temp_dir().join(format!("baka-display-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("CSV")).unwrap();
        std::fs::write(
            dir.join("CSV").join("_fixed.config"),
            "ウィンドウ高さ:700\r\n起動時にウィンドウを最大化する:NO\r\n",
        )
        .unwrap();
        let main =
            "ウィンドウ幅:1400\r\nウィンドウ高さ:1319\r\n起動時にウィンドウを最大化する:NO\r\n";
        std::fs::write(config_path(&dir), main).unwrap();
        let work = Some(WindowSize {
            width: 1920,
            height: 1040,
        });

        let dto = report(&dir, &[], work, 1.0);
        assert_eq!(
            dto.window,
            Some(WindowSize {
                width: 1400,
                height: 700
            })
        );
        assert!(!dto.maximized);
        assert!(dto.window_locks.height);
        assert!(!dto.window_locks.width);
        assert!(dto.window_locks.maximize);

        let err =
            apply_window(&dir, WindowMode::Adaptive, work, 1.0).expect_err("锁了高度不能自适应");
        assert!(err.message.contains("锁定"), "{}", err.message);
        let err =
            apply_window(&dir, WindowMode::Fullscreen, work, 1.0).expect_err("锁了最大化不能全屏");
        assert!(err.message.contains("锁定"), "{}", err.message);
        assert_eq!(read_text(&dir).as_deref(), Some(main), "拒绝时不能动文件");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
