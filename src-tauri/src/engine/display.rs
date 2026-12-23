//! `emuera.config` 里的显示面：字体、字号、行高、窗口尺寸。
//!
//! 这些值是玩家能直观感知、也能一句话说坏的四个数：字体名写错 → 静默退回比例字体
//! （制表错位、字符画糊掉）；字号行高不配 → 行距重叠；窗口尺寸写死 1800×973 →
//! 在 1366×768 或 150% 缩放的机器上，游戏底部永远在屏幕外，存档菜单点不到。
//!
//! 本模块只做「读 / 改这几个键 / 判断本机能不能满足」，不启动进程、不认识游戏。
//! 写域由调用方保证（overlay 或 copy 的游戏根），这里不判断隔离模式。

use std::path::{Path, PathBuf};

use encoding_rs::{Encoding, GB18030, SHIFT_JIS, UTF_16BE, UTF_16LE, UTF_8};
use serde::{Deserialize, Serialize};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

const CONFIG: &str = "emuera.config";
const FONT_KEY: &str = "FONT NAME:";
const FONT_SIZE_KEY: &str = "FONT SIZE:";
const LINE_HEIGHT_KEY: &str = "LINE HEIGHT:";
const WINDOW_WIDTH_KEY: &str = "WINDOW WIDTH:";
const WINDOW_HEIGHT_KEY: &str = "WINDOW HEIGHT:";
const WINDOW_X_KEY: &str = "WINDOW X POSITION:";
const WINDOW_Y_KEY: &str = "WINDOW Y POSITION:";
const FIXED_POSITION_KEY: &str = "FIXED WINDOW STARTING POSITION:";
const MAXIMIZE_KEY: &str = "MAXIMIZE WINDOW ON STARTUP:";

/// 解码后的配置文本与它原来的编码。
///
/// 老游戏的 `emuera.config` 不一定是 UTF-8：日文作品常见 Shift-JIS，中文老作可能是 GBK。
/// 直接 `read_to_string` 读到非法字节就返回 `None`，界面会把「文件明明在」误报成
/// 「没有配置文件」，自适应/全屏入口整个消失；强行按 UTF-8 写回还会把原文件改坏。
pub(super) struct ConfigText {
    pub text: String,
    pub encoding: &'static Encoding,
}

/// 用来在 Shift-JIS 与 GB18030 都能严格解码时判定谁才是真的编码。
const KNOWN_CONFIG_KEYS: &[&str] = &[
    "FONT NAME:",
    "FONT SIZE:",
    "LINE HEIGHT:",
    "WINDOW WIDTH:",
    "WINDOW HEIGHT:",
    "WINDOW X POSITION:",
    "WINDOW Y POSITION:",
    "FIXED WINDOW STARTING POSITION:",
    "MAXIMIZE WINDOW ON STARTUP:",
    "フォント名:",
    "フォントサイズ:",
    "一行の高さ:",
    "ウィンドウ幅:",
    "ウィンドウ高さ:",
    "ウィンドウ位置X:",
    "ウィンドウ位置Y:",
    "起動時のウィンドウ位置を指定する:",
    "起動時にウィンドウを最大化する:",
];

fn key_score(text: &str) -> usize {
    text.lines()
        .filter(|line| {
            KNOWN_CONFIG_KEYS.iter().any(|key| {
                line.get(..key.len())
                    .map(|head| head.eq_ignore_ascii_case(key))
                    .unwrap_or(false)
            })
        })
        .count()
}

fn kana_count(text: &str) -> usize {
    text.chars()
        .filter(|ch| ('\u{3040}'..='\u{30ff}').contains(ch))
        .count()
}

pub(super) fn decode_config(bytes: &[u8]) -> Option<ConfigText> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let text = std::str::from_utf8(rest).ok()?;
        return Some(ConfigText {
            text: format!("\u{feff}{text}"),
            encoding: UTF_8,
        });
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (text, _) = UTF_16LE.decode_without_bom_handling(rest);
        return Some(ConfigText {
            text: format!("\u{feff}{text}"),
            encoding: UTF_16LE,
        });
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (text, _) = UTF_16BE.decode_without_bom_handling(rest);
        return Some(ConfigText {
            text: format!("\u{feff}{text}"),
            encoding: UTF_16BE,
        });
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some(ConfigText {
            text: text.to_string(),
            encoding: UTF_8,
        });
    }
    let sjis = SHIFT_JIS.decode_without_bom_handling_and_without_replacement(bytes);
    let gbk = GB18030.decode_without_bom_handling_and_without_replacement(bytes);
    match (sjis, gbk) {
        (Some(sjis), Some(gbk)) => {
            let sjis_score = key_score(&sjis);
            let gbk_score = key_score(&gbk);
            let pick_sjis = sjis_score > gbk_score
                || (sjis_score == gbk_score && kana_count(&sjis) > kana_count(&gbk));
            if pick_sjis {
                Some(ConfigText {
                    text: sjis.into_owned(),
                    encoding: SHIFT_JIS,
                })
            } else {
                Some(ConfigText {
                    text: gbk.into_owned(),
                    encoding: GB18030,
                })
            }
        }
        (Some(sjis), None) => Some(ConfigText {
            text: sjis.into_owned(),
            encoding: SHIFT_JIS,
        }),
        (None, Some(gbk)) => Some(ConfigText {
            text: gbk.into_owned(),
            encoding: GB18030,
        }),
        (None, None) => {
            // 混合或损坏字节：仍然认这个文件存在，有损解码让界面能读出能读的键。
            let (text, _) = GB18030.decode_without_bom_handling(bytes);
            Some(ConfigText {
                text: text.into_owned(),
                encoding: GB18030,
            })
        }
    }
}

pub(super) fn encode_config(text: &str, encoding: &'static Encoding) -> LauncherResult<Vec<u8>> {
    if encoding == UTF_8 {
        return Ok(text.as_bytes().to_vec());
    }
    let (bytes, _, had_errors) = encoding.encode(text);
    if had_errors {
        return Err(
            LauncherErrorDto::new(ErrorCode::Internal, "窗口配置写入失败")
                .detail(format!("encoding={} 存在无法编码的字符", encoding.name())),
        );
    }
    Ok(bytes.into_owned())
}

pub(super) fn read_config_path(path: &Path) -> Option<ConfigText> {
    let bytes = std::fs::read(path).ok()?;
    decode_config(&bytes)
}

pub(super) fn write_config_path(
    path: &Path,
    text: &str,
    encoding: &'static Encoding,
) -> LauncherResult<()> {
    let bytes = encode_config(text, encoding)?;
    super::store::atomic_write(path, &bytes)
}

/// Emuera 配置键：Emuera1824 只认日语键，skia 等 fork 另认英语键。
/// 读取时两套都要认，改写时保留原行的键名；追加缺失键时必须跟随配置已有语言，
/// 否则旧引擎会忽略我们补的英语键，而界面却显示「已保存」。
fn key_aliases(key: &str) -> Option<&'static [&'static str]> {
    match key {
        FONT_KEY => Some(&[FONT_KEY, "フォント名:"]),
        FONT_SIZE_KEY => Some(&[FONT_SIZE_KEY, "フォントサイズ:"]),
        LINE_HEIGHT_KEY => Some(&[LINE_HEIGHT_KEY, "一行の高さ:"]),
        WINDOW_WIDTH_KEY => Some(&[WINDOW_WIDTH_KEY, "ウィンドウ幅:"]),
        WINDOW_HEIGHT_KEY => Some(&[WINDOW_HEIGHT_KEY, "ウィンドウ高さ:"]),
        WINDOW_X_KEY => Some(&[WINDOW_X_KEY, "ウィンドウ位置X:"]),
        WINDOW_Y_KEY => Some(&[WINDOW_Y_KEY, "ウィンドウ位置Y:"]),
        FIXED_POSITION_KEY => Some(&[FIXED_POSITION_KEY, "起動時のウィンドウ位置を指定する:"]),
        MAXIMIZE_KEY => Some(&[MAXIMIZE_KEY, "起動時にウィンドウを最大化する:"]),
        _ => None,
    }
}

fn uses_japanese_keys(text: &str) -> bool {
    const KEYS: &[&str] = &[
        FONT_KEY,
        FONT_SIZE_KEY,
        LINE_HEIGHT_KEY,
        WINDOW_WIDTH_KEY,
        WINDOW_HEIGHT_KEY,
        MAXIMIZE_KEY,
    ];
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    KEYS.iter().any(|key| {
        key_aliases(key)
            .unwrap_or(&[])
            .iter()
            .filter(|alias| !alias.is_ascii())
            .any(|alias| {
                body.lines().any(|line| {
                    line.get(..alias.len())
                        .map(|head| head == *alias)
                        .unwrap_or(false)
                })
            })
    })
}

/// 缺失键追加时用配置原本的语言：日语配置补英语键，旧 Emuera 根本不读。
fn preferred_key<'a>(text: &str, key: &'a str) -> &'a str {
    if uses_japanese_keys(text) {
        if let Some(alias) = key_aliases(key)
            .unwrap_or(&[])
            .iter()
            .find(|alias| !alias.is_ascii())
        {
            return alias;
        }
    }
    key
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
/// Emuera 的 `WINDOW WIDTH/HEIGHT` 是绘制区尺寸，实际外框还要加上菜单栏、滚动条、
/// 标题栏和边框。实测 Emuera1824 与 Emuera_skia 在 150% 缩放下外框比配置宽 34、高 64
/// （逻辑像素）；不扣掉的话，自适应窗口底部会超出工作区。
const EMUERA_CHROME_WIDTH: u32 = 34;
const EMUERA_CHROME_HEIGHT: u32 = 64;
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
    /// 启动位置被 `csv/_fixed.config` 固定：改了也不会生效，只能照它的位置开。
    pub position: bool,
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
    pub aa_font: bool,
    /// 窗口超出本机工作区时会被夹到的尺寸；不越界就是 `None`。
    pub fitted_window: Option<WindowSize>,
    /// 配置里是否启用了启动全屏（Emuera 最大化 / EraElectron autoMax）。
    pub maximized: bool,
    /// 按当前屏幕工作区算出的自适应窗口尺寸；拿不到屏幕时 `None`。
    pub adaptive_window: Option<WindowSize>,
    pub window_mode: WindowMode,
    pub window_locks: WindowLocks,
}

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

/// 配置文本（保留 BOM 与原始编码的语义：读取时自动识别 UTF-8 / Shift-JIS / GB18030）。
pub fn read_text(root: &Path) -> Option<String> {
    read_config_path(&config_path(root)).map(|config| config.text)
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
    // 不能因为「没找到这一行」就悄悄不写。行尾跟随文件本身，别把 CRLF 配置搅成混排。
    let eol = if body.contains("\r\n") { "\r\n" } else { "\n" };
    for (key, value) in pending {
        if !out.ends_with('\n') && !out.is_empty() {
            out.push_str(eol);
        }
        out.push_str(preferred_key(body, key));
        out.push_str(value);
        out.push_str(eol);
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
    read_config_path(&path).map(|config| config.text)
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
        position: value_of(fixed, FIXED_POSITION_KEY).is_some()
            || value_of(fixed, WINDOW_X_KEY).is_some()
            || value_of(fixed, WINDOW_Y_KEY).is_some(),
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
    let adaptive_window = emuera_adaptive_window(work_area, scale);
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
        // 全屏时窗口尺寸不生效（引擎会最大化，高度由它撑满），不能拿尺寸去吓玩家。
        fitted_window: if maximized {
            None
        } else {
            fit_emuera_window(window, work_area, scale)
        },
        maximized,
        adaptive_window,
        window_mode: window_mode(window, maximized, adaptive_window),
        window_locks,
    }
}

/// 工作区物理像素折成逻辑像素；拿不到工作区或缩放非法时返回 `None`。
fn logical_work_size(work_area: Option<WindowSize>, scale: f32) -> Option<WindowSize> {
    let work = work_area?;
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    Some(WindowSize {
        width: (work.width as f32 / scale).floor() as u32,
        height: (work.height as f32 / scale).floor() as u32,
    })
}

/// 窗口超出工作区时该夹成多大（按配置尺寸本身，不含 Emuera 外框装饰）。
///
/// 默认的 `fit_window` 只按配置宽高比对工作区减 `WINDOW_MARGIN`，是给 EraElectron
/// 这类「配置即外框」的引擎用的；Emuera 必须走 [`fit_emuera_window`]。
pub fn fit_window(
    window: Option<WindowSize>,
    work_area: Option<WindowSize>,
    scale: f32,
) -> Option<WindowSize> {
    let window = window?;
    let work = logical_work_size(work_area, scale)?;
    // 工作区是物理像素，配置是逻辑像素：折成同一把尺子再比。
    let usable_w = work.width.saturating_sub(WINDOW_MARGIN);
    let usable_h = work.height.saturating_sub(WINDOW_MARGIN);
    let width = window.width.min(usable_w.max(MIN_WINDOW_WIDTH));
    let height = window.height.min(usable_h.max(MIN_WINDOW_HEIGHT));
    if width == window.width && height == window.height {
        return None;
    }
    Some(WindowSize { width, height })
}

/// Emuera 窗口超出工作区时该夹成多大：先扣掉标题栏/菜单栏/滚动条的外框装饰，
/// 保证实际窗口外框也落进工作区并保留 `WINDOW_MARGIN` 的操作余量。
///
/// 同样不套最小尺寸：工作区放不下时宁可比「最小尺寸」小，也不能大到出屏。
pub fn fit_emuera_window(
    window: Option<WindowSize>,
    work_area: Option<WindowSize>,
    scale: f32,
) -> Option<WindowSize> {
    let window = window?;
    let work = logical_work_size(work_area, scale)?;
    let usable_w = work
        .width
        .saturating_sub(WINDOW_MARGIN + EMUERA_CHROME_WIDTH)
        .max(1);
    let usable_h = work
        .height
        .saturating_sub(WINDOW_MARGIN + EMUERA_CHROME_HEIGHT)
        .max(1);
    let width = window.width.min(usable_w);
    let height = window.height.min(usable_h);
    if width == window.width && height == window.height {
        return None;
    }
    Some(WindowSize { width, height })
}

/// 按当前屏幕工作区算出「自适应窗口」的目标尺寸（逻辑像素）。
///
/// 配置里的宽高是内容区逻辑像素，和 `fit_window` 一样先把物理工作区折成逻辑像素，
/// 再四周留 `WINDOW_MARGIN`；最小尺寸兜底，避免宽屏笔记本上被压得没法玩。
/// 这是「配置即外框」的引擎（EraElectron）用的口径，Emuera 走 [`emuera_adaptive_window`]。
pub fn adaptive_window(
    work_area: Option<WindowSize>,
    scale: f32,
    min_width: u32,
    min_height: u32,
) -> Option<WindowSize> {
    let work = logical_work_size(work_area, scale)?;
    let usable_w = work.width.saturating_sub(WINDOW_MARGIN);
    let usable_h = work.height.saturating_sub(WINDOW_MARGIN);
    if usable_w == 0 || usable_h == 0 {
        return None;
    }
    Some(WindowSize {
        width: usable_w.max(min_width),
        height: usable_h.max(min_height),
    })
}

/// Emuera 的自适应摆放：配置里的宽高（绘制区）+ 外框左上角，都是逻辑像素。
///
/// 只改尺寸不够。Emuera 在没指定位置时会把窗口贴到屏幕右下角（实测 2560×1440 上
/// 外框落在 `(48, 48)-(2560, 1440)`），任务栏可见时窗口下沿正好被压在任务栏底下；
/// 玩家从大屏换到小屏时，配置里记着的旧位置还会把窗口整个甩到屏幕外。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowPlacement {
    width: u32,
    height: u32,
    x: u32,
    y: u32,
}

/// 按工作区算 Emuera 的自适应尺寸与位置。
///
/// 尺寸不套最小尺寸兜底：工作区装不下 800×600 时，把窗口强行撑到 800×600 只会
/// 让它比屏幕还大，底部与右侧永远调不到；宁可小，也要整个落在屏幕里。
fn emuera_placement(work_area: Option<WindowSize>, scale: f32) -> Option<WindowPlacement> {
    let work = logical_work_size(work_area, scale)?;
    let width = work
        .width
        .saturating_sub(WINDOW_MARGIN + EMUERA_CHROME_WIDTH)
        .max(1);
    let height = work
        .height
        .saturating_sub(WINDOW_MARGIN + EMUERA_CHROME_HEIGHT)
        .max(1);
    let outer_w = width + EMUERA_CHROME_WIDTH;
    let outer_h = height + EMUERA_CHROME_HEIGHT;
    Some(WindowPlacement {
        width,
        height,
        // 居中：左右各留一半 `WINDOW_MARGIN`，不依赖 Emuera 自己的落点习惯。
        x: work.width.saturating_sub(outer_w) / 2,
        y: work.height.saturating_sub(outer_h) / 2,
    })
}

/// Emuera 的自适应目标尺寸：配置值只描述绘制区，必须扣掉窗口外框装饰的高度/宽度，
/// 这样游戏按配置开出来的窗口外框才真正落在工作区内。
fn emuera_adaptive_window(work_area: Option<WindowSize>, scale: f32) -> Option<WindowSize> {
    emuera_placement(work_area, scale).map(|placement| WindowSize {
        width: placement.width,
        height: placement.height,
    })
}

/// 配置里显式指定的启动位置；没写「指定位置」时 Emuera 不会用 X/Y，视为未指定。
fn specified_position(text: &str) -> Option<(u32, u32)> {
    if flag_of(text, FIXED_POSITION_KEY) != Some(true) {
        return None;
    }
    Some((
        number_of(text, WINDOW_X_KEY)?,
        number_of(text, WINDOW_Y_KEY)?,
    ))
}

/// 这个位置摆出来的外框是否整个落在工作区里。
fn position_fits(
    window: Option<WindowSize>,
    position: (u32, u32),
    work_area: Option<WindowSize>,
    scale: f32,
) -> bool {
    let (Some(window), Some(work)) = (window, logical_work_size(work_area, scale)) else {
        return false;
    };
    position.0 + window.width + EMUERA_CHROME_WIDTH <= work.width
        && position.1 + window.height + EMUERA_CHROME_HEIGHT <= work.height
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
    let Some(config) = read_config_path(&config_path(root)) else {
        return Err(LauncherErrorDto::new(
            ErrorCode::InstanceNotReady,
            "先启动一次游戏，生成配置文件后再调整窗口设置",
        )
        .detail(config_path(root).display().to_string()));
    };
    let text = config.text;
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
            let placement = emuera_placement(work_area, scale).ok_or_else(|| {
                LauncherErrorDto::new(
                    ErrorCode::PlatformUnsupported,
                    "无法读取屏幕可用尺寸，无法使用自适应窗口",
                )
            })?;
            let mut patch: Vec<(&str, String)> = vec![
                (WINDOW_WIDTH_KEY, placement.width.to_string()),
                (WINDOW_HEIGHT_KEY, placement.height.to_string()),
            ];
            if !locks.maximize {
                patch.push((MAXIMIZE_KEY, "NO".to_string()));
            }
            if !locks.position {
                patch.push((WINDOW_X_KEY, placement.x.to_string()));
                patch.push((WINDOW_Y_KEY, placement.y.to_string()));
                patch.push((FIXED_POSITION_KEY, "YES".to_string()));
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
            // 引擎的最大化只撑高度、宽度仍跟着 `ウィンドウ幅`，右侧会留一条桌面；
            // 改成整屏宽能填满，但那会推翻「全屏保留原窗口尺寸」这条既有约定
            // （`japanese_config_keys_are_read_and_preserved_on_write` 锁着），先不动。
            vec![(MAXIMIZE_KEY, "YES".to_string())]
        }
        WindowMode::Custom => {
            return Err(LauncherErrorDto::new(ErrorCode::Internal, "未知的窗口模式"));
        }
    };
    if let Some(next) = rewrite(&text, &next) {
        write_config_path(&config_path(root), &next, config.encoding)?;
    }
    Ok(())
}

/// 启动前保证「自适应窗口」默认开启：已有配置且玩家没有选全屏时，按当前屏幕重写窗口尺寸与位置。
///
/// - 配置里已经是全屏（`MAXIMIZE WINDOW ON STARTUP:YES`）或 `_fixed.config` 强制全屏：不动；
/// - 宽/高被 `_fixed.config` 锁死：无法自适应，`fit_locked` 时退回到把出屏窗口夹回工作区；
/// - 还没有 `emuera.config`（首次启动且游戏不带配置）：`create_missing` 时写一份只含
///   窗口键的配置文件（日语键 + UTF-8 BOM；实测旧 Emuera 只认这套），
///   Emuera 读不到其余键会用自己的默认值，启动后补齐全文。
/// - 位置同样要管：Emuera 未指定位置时会贴屏幕右下，任务栏可见时窗口下沿被压住；
///   玩家换过屏幕后配置里记着的旧位置还会把窗口甩到屏幕外。
///
/// 返回实际应用的自适应尺寸；无需改动或条件不满足时 `None`。
pub fn ensure_adaptive(
    root: &Path,
    work_area: Option<WindowSize>,
    scale: f32,
    create_missing: bool,
    fit_locked: bool,
) -> Option<WindowSize> {
    let fixed = fixed_config_text(root);
    let fixed_text = fixed.as_deref().unwrap_or("");
    let locks = window_locks_of(fixed.as_deref());
    if flag_of(fixed_text, MAXIMIZE_KEY) == Some(true) {
        return None;
    }
    let placement = emuera_placement(work_area, scale)?;
    let target = WindowSize {
        width: placement.width,
        height: placement.height,
    };
    let path = config_path(root);
    let config = match read_config_path(&path) {
        Some(config) => config,
        None => {
            if !create_missing || locks.width || locks.height || path.exists() {
                return if fit_locked && (locks.width || locks.height) {
                    fit_root(root)
                } else {
                    None
                };
            }
            // 实测：Emuera1824 只认日语键，且不认无 BOM 的 UTF-8；Emuera_skia 同样能读日语键。
            // 因此首次生成必须用日语键 + UTF-8 BOM，否则旧引擎会当场忽略窗口设置。
            let mut text = format!(
                "\u{feff}ウィンドウ幅:{}\r\nウィンドウ高さ:{}\r\n",
                placement.width, placement.height
            );
            if !locks.position {
                text.push_str(&format!(
                    "ウィンドウ位置X:{}\r\nウィンドウ位置Y:{}\r\n起動時のウィンドウ位置を指定する:YES\r\n",
                    placement.x, placement.y
                ));
            }
            if !locks.maximize {
                text.push_str("起動時にウィンドウを最大化する:NO\r\n");
            }
            super::store::atomic_write(&path, text.as_bytes()).ok()?;
            return Some(target);
        }
    };
    let text = config.text;
    let (window, maximized, _) = effective_window(root, &text);
    if maximized {
        // 玩家要的是全屏，尺寸归引擎的最大化管，不能顺手改他的窗口宽高。
        return None;
    }
    if locks.width || locks.height {
        return if fit_locked { fit_root(root) } else { None };
    }
    let need_size = window_mode(window, false, Some(target)) != WindowMode::Adaptive;
    // 位置没被游戏锁死时：没指定位置（Emuera 会自己贴屏幕右下）或指定了却落在工作区外，
    // 都要摆回工作区中央。判断要用**改完之后的尺寸**：只改尺寸不动位置的旧位置可能
    // 在放大后再次顶出屏幕，那样窗口右/下沿依旧压在屏幕外。
    let resulting = if need_size { Some(target) } else { window };
    let need_position = !locks.position
        && match specified_position(&text) {
            Some((x, y)) => !position_fits(resulting, (x, y), work_area, scale),
            None => true,
        };
    if !need_size && !need_position {
        return None;
    }
    let mut patch: Vec<(&str, String)> = Vec::new();
    if need_size {
        patch.push((WINDOW_WIDTH_KEY, target.width.to_string()));
        patch.push((WINDOW_HEIGHT_KEY, target.height.to_string()));
        if !locks.maximize {
            patch.push((MAXIMIZE_KEY, "NO".to_string()));
        }
    }
    if need_position {
        patch.push((WINDOW_X_KEY, placement.x.to_string()));
        patch.push((WINDOW_Y_KEY, placement.y.to_string()));
        patch.push((FIXED_POSITION_KEY, "YES".to_string()));
    }
    let next = rewrite(&text, &patch)?;
    write_config_path(&path, &next, config.encoding).ok()?;
    Some(target)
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

/// 按本机工作区把窗口夹一次（尺寸超了缩小、位置飞了就摆回来），返回夹到的新尺寸。
///
/// 只写调用方给的根（overlay 或 copy 的游戏根）：基座的配置一个字都不动。
pub fn fit_root(root: &Path) -> Option<WindowSize> {
    let config = read_config_path(&config_path(root))?;
    let text = config.text;
    let work = crate::platform::screen::work_area().map(|rect| WindowSize {
        width: rect.width,
        height: rect.height,
    });
    let scale = crate::platform::screen::system_scale();
    // 用合并强制配置后的有效窗口来夹；被 `csv/_fixed.config` 锁住的键写不进、
    // 也不能谎报「已修复」。
    let (window, maximized, locks) = effective_window(root, &text);
    // 全屏时窗口尺寸与位置都不生效（引擎最大化会铺满可用区），没有可修的。
    if maximized {
        return None;
    }
    let mut patch: Vec<(&str, String)> = Vec::new();
    let mut fitted = window;
    if let (Some(current), Some(next)) = (window, fit_emuera_window(window, work, scale)) {
        if !locks.width {
            patch.push((WINDOW_WIDTH_KEY, next.width.to_string()));
        }
        if !locks.height {
            patch.push((WINDOW_HEIGHT_KEY, next.height.to_string()));
        }
        // 锁住的那一边写不进，回读的尺寸也得按锁住的值报，不然界面会显示一个假读数。
        fitted = Some(WindowSize {
            width: if locks.width {
                current.width
            } else {
                next.width
            },
            height: if locks.height {
                current.height
            } else {
                next.height
            },
        });
    }
    // 尺寸没超、位置却在工作区外（换过屏幕、或游戏记了个越界位置）同样要摆回来。
    // 按夹完之后的尺寸判断：夹小之后原来合法的位置可能仍然合法，也可能不再合法。
    if !locks.position {
        if let (Some((x, y)), Some(placement)) =
            (specified_position(&text), emuera_placement(work, scale))
        {
            if !position_fits(fitted, (x, y), work, scale) {
                patch.push((WINDOW_X_KEY, placement.x.to_string()));
                patch.push((WINDOW_Y_KEY, placement.y.to_string()));
            }
        }
    }
    let next = rewrite(&text, &patch)?;
    write_config_path(&config_path(root), &next, config.encoding).ok()?;
    fitted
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
        let work = Some(WindowSize {
            width: 1920,
            height: 1000,
        });
        let fitted = fit_window(window, work, 1.0).expect("高度越界要夹");
        assert_eq!(fitted.width, 1800);
        assert_eq!(fitted.height, 1000 - WINDOW_MARGIN);

        let fitted = fit_window(window, work, 1.5).expect("缩放后要夹");
        assert_eq!(fitted.width, 1280 - WINDOW_MARGIN);
        assert_eq!(fitted.height, 666 - WINDOW_MARGIN);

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

    // 风险：Emuera 配置写的是绘制区，外框还会多出标题栏/菜单栏（实测高 64 逻辑像素）；
    // 只按工作区减 48 算自适应，2560×1440 上实际外框 2546×1456，底部会超出屏幕。
    #[test]
    fn emuera_adaptive_reserves_window_chrome() {
        let work = Some(WindowSize {
            width: 2560,
            height: 1440,
        });
        let target = emuera_adaptive_window(work, 1.0).expect("应当算出目标");
        assert_eq!(
            target,
            WindowSize {
                width: 2478,
                height: 1328
            }
        );
        assert!(target.width + EMUERA_CHROME_WIDTH + WINDOW_MARGIN <= 2560);
        assert!(target.height + EMUERA_CHROME_HEIGHT + WINDOW_MARGIN <= 1440);
        assert_eq!(
            emuera_adaptive_window(
                Some(WindowSize {
                    width: 3840,
                    height: 2160
                }),
                1.5
            ),
            Some(target),
            "150% 缩放下物理工作区要折成逻辑像素"
        );
        assert_eq!(
            fit_emuera_window(
                Some(WindowSize {
                    width: 2512,
                    height: 1392
                }),
                work,
                1.0
            ),
            Some(target),
            "旧的自适应配置含外框会出屏，修复时要夹到留出外框的新尺寸"
        );
        assert_eq!(fit_emuera_window(Some(target), work, 1.0), None);

        // 位置也要留够：外框居中后四边都还在工作区里，不再贴屏幕右下。
        let placement = emuera_placement(work, 1.0).expect("应当算出摆放");
        assert_eq!((placement.x, placement.y), (24, 24));
        assert!(placement.x + placement.width + EMUERA_CHROME_WIDTH <= 2560);
        assert!(placement.y + placement.height + EMUERA_CHROME_HEIGHT <= 1440);

        // 风险：工作区装不下最小尺寸时套 800×600 兜底，窗口反比屏幕大，永远调不到边界。
        let small = emuera_placement(
            Some(WindowSize {
                width: 910,
                height: 512,
            }),
            1.0,
        )
        .expect("小屏也要能算");
        assert_eq!(small.width, 910 - WINDOW_MARGIN - EMUERA_CHROME_WIDTH);
        assert_eq!(small.height, 512 - WINDOW_MARGIN - EMUERA_CHROME_HEIGHT);
        assert!(small.width + EMUERA_CHROME_WIDTH <= 910);
        assert!(small.height + EMUERA_CHROME_HEIGHT <= 512);
    }

    // 风险：Emuera 未指定位置时贴屏幕右下（任务栏可见时窗口下沿被压住），指定了位置又可能
    // 停在旧屏幕的坐标上；自适应只改尺寸的话，换屏后窗口会整个落在工作区外。
    #[test]
    fn adaptive_places_window_inside_work_area() {
        let dir = std::env::temp_dir().join(format!("baka-display-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let work = Some(WindowSize {
            width: 1920,
            height: 1040,
        });
        let size = "ウィンドウ幅:1838\r\nウィンドウ高さ:928\r\n";

        // 尺寸已经是自适应目标，位置却来自一台 4K 屏：仍必须摆回屏幕里。
        std::fs::write(
            config_path(&dir),
            format!(
                "{size}ウィンドウ位置X:3000\r\nウィンドウ位置Y:1500\r\n起動時のウィンドウ位置を指定する:YES\r\n起動時にウィンドウを最大化する:NO\r\n"
            ),
        )
        .unwrap();
        assert_eq!(
            ensure_adaptive(&dir, work, 1.0, false, false),
            Some(WindowSize {
                width: 1838,
                height: 928
            })
        );
        let text = read_text(&dir).unwrap();
        assert!(text.contains("ウィンドウ位置X:24"), "{text}");
        assert!(text.contains("ウィンドウ位置Y:24"), "{text}");
        assert_eq!(specified_position(&text), Some((24, 24)));

        // 玩家自己摆在屏幕内的位置不动：每次打开详情页都重置等于抢玩家的窗口。
        std::fs::write(
            config_path(&dir),
            format!(
                "{size}ウィンドウ位置X:40\r\nウィンドウ位置Y:30\r\n起動時のウィンドウ位置を指定する:YES\r\n起動時にウィンドウを最大化する:NO\r\n"
            ),
        )
        .unwrap();
        let before = std::fs::read(config_path(&dir)).unwrap();
        assert_eq!(ensure_adaptive(&dir, work, 1.0, false, false), None);
        assert_eq!(std::fs::read(config_path(&dir)).unwrap(), before);

        // 完全没写位置：Emuera 会自己贴右下，必须替它指定居中位置。
        std::fs::write(
            config_path(&dir),
            format!("{size}起動時にウィンドウを最大化する:NO\r\n"),
        )
        .unwrap();
        assert_eq!(
            ensure_adaptive(&dir, work, 1.0, false, false),
            Some(WindowSize {
                width: 1838,
                height: 928
            })
        );
        let text = read_text(&dir).unwrap();
        assert!(
            text.contains("起動時のウィンドウ位置を指定する:YES"),
            "{text}"
        );
        assert_eq!(specified_position(&text), Some((24, 24)));

        // 位置对旧的小窗口合法，放大到自适应尺寸后就顶出屏幕：只改尺寸会留下半截窗口在屏外。
        std::fs::write(
            config_path(&dir),
            "ウィンドウ幅:1000\r\nウィンドウ高さ:700\r\nウィンドウ位置X:700\r\nウィンドウ位置Y:200\r\n起動時のウィンドウ位置を指定する:YES\r\n起動時にウィンドウを最大化する:NO\r\n",
        )
        .unwrap();
        assert_eq!(
            ensure_adaptive(&dir, work, 1.0, false, false),
            Some(WindowSize {
                width: 1838,
                height: 928
            })
        );
        assert_eq!(
            specified_position(&read_text(&dir).unwrap()),
            Some((24, 24))
        );

        let _ = std::fs::remove_dir_all(&dir);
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
                width: 1838,
                height: 928
            })
        );

        apply_window(&dir, WindowMode::Adaptive, work, 1.0).unwrap();
        let written = read_text(&dir).unwrap();
        assert!(written.contains("ウィンドウ幅:1838"), "{written}");
        assert!(written.contains("ウィンドウ高さ:928"), "{written}");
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
                width: 1838,
                height: 928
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

    // 风险：日文老作的 `emuera.config` 是 Shift-JIS，`read_to_string` 读失败 → 详情页误报
    // 「没有配置文件」，自适应/全屏入口整个消失；写回若转成 UTF-8 还会把原配置改坏。
    #[test]
    fn shift_jis_config_is_read_and_written_in_original_encoding() {
        let dir = std::env::temp_dir().join(format!("baka-display-sjis-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let original = "フォント名:ＭＳ ゴシック\r\nフォントサイズ:16\r\n一行の高さ:18\r\nウィンドウ幅:2000\r\nウィンドウ高さ:1800\r\n起動時にウィンドウを最大化する:NO\r\n";
        let (bytes, _, had_errors) = SHIFT_JIS.encode(original);
        assert!(!had_errors);
        std::fs::write(config_path(&dir), &bytes).unwrap();
        let work = Some(WindowSize {
            width: 1920,
            height: 1040,
        });

        let dto = report(&dir, &[], work, 1.0);
        assert!(dto.config_present, "Shift-JIS 配置必须被认出来");
        assert_eq!(dto.font.as_deref(), Some("ＭＳ ゴシック"));
        assert_eq!(dto.font_size, Some(16));
        assert_eq!(
            dto.window,
            Some(WindowSize {
                width: 2000,
                height: 1800
            })
        );
        assert_eq!(
            dto.adaptive_window,
            Some(WindowSize {
                width: 1838,
                height: 928
            })
        );
        assert_eq!(dto.window_mode, WindowMode::Custom);

        apply_window(&dir, WindowMode::Adaptive, work, 1.0).unwrap();
        let written = std::fs::read(config_path(&dir)).unwrap();
        assert!(
            !written.starts_with(&[0xEF, 0xBB, 0xBF]),
            "不能把 Shift-JIS 文件改写成带 BOM 的 UTF-8"
        );
        let text = SHIFT_JIS
            .decode_without_bom_handling_and_without_replacement(&written)
            .expect("写回后仍应是合法 Shift-JIS");
        assert!(text.contains("ウィンドウ幅:1838"), "{text}");
        assert!(text.contains("ウィンドウ高さ:928"), "{text}");
        assert!(text.contains("起動時にウィンドウを最大化する:NO"), "{text}");
        assert!(
            text.contains("ウィンドウ位置X:24")
                && text.contains("起動時のウィンドウ位置を指定する:YES"),
            "Shift-JIS 配置里位置也要用日语键写回，英语键会被旧引擎忽略：{text}"
        );
        assert!(text.contains("フォント名:ＭＳ ゴシック"), "{text}");
        assert_eq!(
            report(&dir, &[], work, 1.0).window_mode,
            WindowMode::Adaptive
        );

        apply_window(&dir, WindowMode::Fullscreen, work, 1.0).unwrap();
        let written = std::fs::read(config_path(&dir)).unwrap();
        let text = SHIFT_JIS
            .decode_without_bom_handling_and_without_replacement(&written)
            .expect("全屏写回后仍应是合法 Shift-JIS");
        assert!(
            text.contains("起動時にウィンドウを最大化する:YES"),
            "{text}"
        );
        assert_eq!(
            report(&dir, &[], work, 1.0).window_mode,
            WindowMode::Fullscreen
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：Shift-JIS 的 `csv/_fixed.config` 读不出来时锁定被当成不存在，界面允许点击，
    // 写入却永远不生效——玩家以为保存成功，启动还是旧值。
    #[test]
    fn shift_jis_fixed_config_locks_are_detected() {
        let dir =
            std::env::temp_dir().join(format!("baka-display-sjis-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("CSV")).unwrap();
        let fixed = "ウィンドウ高さ:700\r\n起動時にウィンドウを最大化する:NO\r\n";
        let (fixed_bytes, _, _) = SHIFT_JIS.encode(fixed);
        std::fs::write(dir.join("CSV").join("_fixed.config"), &fixed_bytes).unwrap();
        let main =
            "ウィンドウ幅:1400\r\nウィンドウ高さ:1319\r\n起動時にウィンドウを最大化する:NO\r\n";
        let (main_bytes, _, _) = SHIFT_JIS.encode(main);
        std::fs::write(config_path(&dir), &main_bytes).unwrap();
        let work = Some(WindowSize {
            width: 1920,
            height: 1040,
        });

        let dto = report(&dir, &[], work, 1.0);
        assert!(dto.config_present);
        assert_eq!(
            dto.window,
            Some(WindowSize {
                width: 1400,
                height: 700
            })
        );
        assert!(dto.window_locks.height);
        assert!(dto.window_locks.maximize);
        assert!(apply_window(&dir, WindowMode::Adaptive, work, 1.0).is_err());
        assert!(apply_window(&dir, WindowMode::Fullscreen, work, 1.0).is_err());
        assert_eq!(
            std::fs::read(config_path(&dir)).unwrap().as_slice(),
            main_bytes.as_ref()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：中文老作用 GBK 存配置（英文键 + 中文值），读失败同样会让窗口模式入口消失，
    // 或者把中文值写坏成替换符。
    #[test]
    fn gbk_config_keeps_chinese_values_and_encoding() {
        let dir = std::env::temp_dir().join(format!("baka-display-gbk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let original =
            "FONT NAME:黑体\r\nFONT SIZE:18\r\nLINE HEIGHT:18\r\nWINDOW WIDTH:1600\r\nWINDOW HEIGHT:900\r\nMAXIMIZE WINDOW ON STARTUP:NO\r\n";
        let (bytes, _, had_errors) = GB18030.encode(original);
        assert!(!had_errors);
        std::fs::write(config_path(&dir), &bytes).unwrap();
        let work = Some(WindowSize {
            width: 1920,
            height: 1040,
        });

        let dto = report(&dir, &[], work, 1.0);
        assert!(dto.config_present);
        assert_eq!(dto.font.as_deref(), Some("黑体"));
        assert_eq!(
            dto.window,
            Some(WindowSize {
                width: 1600,
                height: 900
            })
        );

        apply_window(&dir, WindowMode::Adaptive, work, 1.0).unwrap();
        let written = std::fs::read(config_path(&dir)).unwrap();
        let text = GB18030
            .decode_without_bom_handling_and_without_replacement(&written)
            .expect("写回后仍应是合法 GB18030");
        assert!(text.contains("FONT NAME:黑体"), "{text}");
        assert!(text.contains("WINDOW WIDTH:1838"), "{text}");
        assert!(text.contains("WINDOW HEIGHT:928"), "{text}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：自适应窗口只在手动点按钮时生效，换屏/重启后又回到旧尺寸或出屏。
    // 默认开启 = 未选全屏的配置在启动前自动重写为当前屏幕自适应尺寸。
    #[test]
    fn ensure_adaptive_is_default_and_keeps_fullscreen() {
        let dir = std::env::temp_dir().join(format!("baka-display-default-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let work = Some(WindowSize {
            width: 1920,
            height: 1040,
        });
        let main = "FONT NAME:黑体\r\nFONT SIZE:18\r\nLINE HEIGHT:18\r\nWINDOW WIDTH:1800\r\nWINDOW HEIGHT:973\r\nMAXIMIZE WINDOW ON STARTUP:NO\r\n";
        std::fs::write(config_path(&dir), main.as_bytes()).unwrap();

        assert_eq!(
            ensure_adaptive(&dir, work, 1.0, false, false),
            Some(WindowSize {
                width: 1838,
                height: 928
            })
        );
        let dto = report(&dir, &[], work, 1.0);
        assert_eq!(dto.window_mode, WindowMode::Adaptive);
        assert_eq!(dto.window, dto.adaptive_window);
        assert_eq!(
            ensure_adaptive(&dir, work, 1.0, false, false),
            None,
            "已是自适应时不应重复写盘"
        );

        apply_window(&dir, WindowMode::Fullscreen, work, 1.0).unwrap();
        let before = std::fs::read(config_path(&dir)).unwrap();
        assert_eq!(
            ensure_adaptive(&dir, work, 1.0, false, false),
            None,
            "玩家选了全屏必须保持全屏"
        );
        assert_eq!(std::fs::read(config_path(&dir)).unwrap(), before);

        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：全屏时窗口尺寸不生效（引擎最大化自己撑高度），却仍按尺寸提示
    // 「窗口尺寸超出屏幕可用范围，启动时将缩小至 …」——玩家被劝去点一个没用的修复。
    #[test]
    fn fullscreen_does_not_report_overflow() {
        let dir = std::env::temp_dir().join(format!("baka-display-full-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let work = Some(WindowSize {
            width: 2560,
            height: 1440,
        });
        std::fs::write(
            config_path(&dir),
            "WINDOW WIDTH:1800\r\nWINDOW HEIGHT:973\r\nMAXIMIZE WINDOW ON STARTUP:YES\r\n",
        )
        .unwrap();

        let dto = report(&dir, &[], work, 1.0);
        assert_eq!(dto.window_mode, WindowMode::Fullscreen);
        assert_eq!(dto.fitted_window, None);
        assert_eq!(
            ensure_adaptive(&dir, work, 1.0, true, true),
            None,
            "全屏时启动不能顺手改尺寸"
        );
        assert_eq!(fit_root(&dir), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：首次启动前没有 `emuera.config` 时自适应不生效（游戏按内置大窗口开在屏幕外）；
    // 详情页这类只读路径则不应凭空造配置文件。
    #[test]
    fn ensure_adaptive_creates_minimal_config_only_on_launch() {
        let dir = std::env::temp_dir().join(format!("baka-display-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let work = Some(WindowSize {
            width: 1920,
            height: 1040,
        });

        assert_eq!(ensure_adaptive(&dir, work, 1.0, false, false), None);
        assert!(!config_path(&dir).exists());

        assert_eq!(
            ensure_adaptive(&dir, work, 1.0, true, true),
            Some(WindowSize {
                width: 1838,
                height: 928
            })
        );
        let raw = std::fs::read(config_path(&dir)).unwrap();
        assert!(
            raw.starts_with(&[0xEF, 0xBB, 0xBF]),
            "首次生成必须是 UTF-8 BOM：旧 Emuera 不认无 BOM 的 UTF-8"
        );
        let text = std::str::from_utf8(&raw).unwrap();
        assert!(text.contains("ウィンドウ幅:1838"), "{text}");
        assert!(text.contains("ウィンドウ高さ:928"), "{text}");
        assert!(text.contains("起動時にウィンドウを最大化する:NO"), "{text}");
        assert!(
            !text.contains("WINDOW WIDTH:"),
            "旧 Emuera 只认日语键，不能写英语键"
        );
        assert!(
            text.contains("起動時のウィンドウ位置を指定する:YES")
                && text.contains("ウィンドウ位置X:24")
                && text.contains("ウィンドウ位置Y:24"),
            "首次生成也要指定位置，否则 Emuera 自己贴屏幕右下：{text}"
        );
        let dto = report(&dir, &[], work, 1.0);
        assert!(dto.config_present);
        assert_eq!(dto.window_mode, WindowMode::Adaptive);
        assert_eq!(ensure_adaptive(&dir, work, 1.0, true, true), None);

        // 换屏后（工作区变小）必须改到新尺寸，且改的是日语键本身。
        let smaller = Some(WindowSize {
            width: 1600,
            height: 900,
        });
        assert_eq!(
            ensure_adaptive(&dir, smaller, 1.0, true, true),
            Some(WindowSize {
                width: 1518,
                height: 788
            })
        );
        let text = read_text(&dir).unwrap();
        assert!(text.contains("ウィンドウ幅:1518"), "{text}");
        assert!(text.contains("ウィンドウ高さ:788"), "{text}");
        assert!(!text.contains("WINDOW WIDTH:"), "{text}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：旧 Emuera 日语配置缺 `MAXIMIZE WINDOW ON STARTUP` 的日语键时，
    // 我们追加英语键 → 旧引擎忽略，点「全屏」显示已保存但游戏根本没最大化。
    #[test]
    fn missing_key_is_appended_in_the_config_language() {
        let text = "フォント名:ＭＳ ゴシック\r\nウィンドウ幅:1400\r\nウィンドウ高さ:900\r\n";
        let out = rewrite(text, &[(MAXIMIZE_KEY, "YES".into())]).expect("应当追加");
        assert!(
            out.contains("起動時にウィンドウを最大化する:YES"),
            "{out:?}"
        );
        assert!(!out.contains("MAXIMIZE WINDOW ON STARTUP"), "{out:?}");
        assert_eq!(flag_of(&out, MAXIMIZE_KEY), Some(true));

        let dir =
            std::env::temp_dir().join(format!("baka-display-ja-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (bytes, _, _) = SHIFT_JIS.encode(text);
        std::fs::write(config_path(&dir), &bytes).unwrap();
        apply_window(
            &dir,
            WindowMode::Fullscreen,
            Some(WindowSize {
                width: 1920,
                height: 1040,
            }),
            1.0,
        )
        .unwrap();
        assert_eq!(
            report(
                &dir,
                &[],
                Some(WindowSize {
                    width: 1920,
                    height: 1040
                }),
                1.0
            )
            .window_mode,
            WindowMode::Fullscreen
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：`csv/_fixed.config` 锁死宽高时仍然写入自适应配置，界面报保存成功但游戏不认。
    #[test]
    fn ensure_adaptive_skips_when_size_is_locked() {
        let dir = std::env::temp_dir().join(format!(
            "baka-display-locked-default-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("CSV")).unwrap();
        std::fs::write(
            dir.join("CSV").join("_fixed.config"),
            b"WINDOW HEIGHT:700\r\n",
        )
        .unwrap();
        let main = "WINDOW WIDTH:1400\r\nWINDOW HEIGHT:900\r\nMAXIMIZE WINDOW ON STARTUP:NO\r\n";
        std::fs::write(config_path(&dir), main.as_bytes()).unwrap();
        let work = Some(WindowSize {
            width: 1920,
            height: 1040,
        });
        assert_eq!(ensure_adaptive(&dir, work, 1.0, false, false), None);
        assert_eq!(std::fs::read(config_path(&dir)).unwrap(), main.as_bytes());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
