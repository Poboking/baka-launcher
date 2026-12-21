//! 启动前的字体兜底：`emuera.config` 指了一个本机没装的字体时，把它换成一个确实装着的、
//! 撑得住等宽制表的字体。
//!
//! 触发面很具体：Emuera 找不到字体**不报错**，静默回退 Microsoft Sans Serif（比例字体），
//! 于是表格式口上错位、字符画（AA）糊成一团，玩家只会觉得「这个启动器装出来的游戏是坏的」。
//! 蛇版（画蛇添足）自带 `font/Saitamaar.ttf`，V18 会加载同目录 `font/` 下的 ttf/otf ——
//! AA 字体因此有兜底；但 `FONT NAME:` 指的正文/界面字体仍按系统装上没有算。
//!
//! 写域只有 overlay（调用点保证）：基座与 copy 一个字都不动，玩家自己改过的配置也只在
//! 「这个字体本机根本没有」时才被改写 —— 那种配置本来就已经在跑回退字体了。

use std::path::Path;

const FONT_KEY: &str = "FONT NAME:";
const FONT_KEY_JA: &str = "フォント名:";

/// 常见字体族的别名：同一套字，中文系统报中文名，英文系统报英文名。
///
/// Emuera 的 `FONT NAME:` 写的是玩家/作品作者习惯的名字（多半是中文名），
/// 而系统字体表按当前语言报一次 —— 两张名字表对不上就会把「其实装着」判成「没有」。
const ALIASES: &[&[&str]] = &[
    &["黑体", "SimHei"],
    &["宋体", "SimSun"],
    &["新宋体", "NSimSun"],
    &["楷体", "KaiTi"],
    &["仿宋", "FangSong"],
    &["微软雅黑", "Microsoft YaHei"],
    &["ＭＳ ゴシック", "MS Gothic"],
    &["ＭＳ 明朝", "MS Mincho"],
    &["ＭＳ Ｐゴシック", "MS PGothic"],
];

/// 回退顺序：先等宽中文字体，再日文等宽，最后才是 Emuera 自己的默认。
///
/// 不写 Microsoft Sans Serif：那是 Emuera 已经在用的兜底，写上去等于什么都没做。
const FALLBACKS: &[&str] = &[
    "黑体",
    "SimHei",
    "新宋体",
    "NSimSun",
    "宋体",
    "SimSun",
    "ＭＳ ゴシック",
    "MS Gothic",
    "ＭＳ 明朝",
    "MS Mincho",
];

/// 读 overlay 的 `emuera.config`，必要时把字体换成可用的一档。
///
/// 返回换成的字体名（宿主日志用）；不需要动或无从判断时返回 `None`。
pub fn ensure(overlay_root: &Path) -> Option<String> {
    let path = overlay_root.join("emuera.config");
    let config = super::display::read_config_path(&path)?;
    let configured = font_name(&config.text)?;
    let installed = crate::platform::fonts::families();
    // 查不到字体表 = 这个平台没有字体枚举，放弃判定，别拿猜测去改玩家配置。
    if installed.is_empty() {
        return None;
    }
    let replacement = pick_font(&configured, &installed)?;
    let next = rewrite_font_name(&config.text, &replacement)?;
    super::display::write_config_path(&path, &next, config.encoding).ok()?;
    Some(replacement)
}

fn font_name(text: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        for key in [FONT_KEY, FONT_KEY_JA] {
            if let Some(value) = line.strip_prefix(key) {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

/// 配置里的字体没装 → 该换成哪一个；装了或者一个都挑不出来 → `None`。
///
/// 纯函数：字体表由调用方给，测试不碰注册表。`engine::display` 也用它算
/// 「缺字体会被换成什么」，两处不许各算一套。
pub(super) fn pick_font(configured: &str, installed: &[String]) -> Option<String> {
    if available(configured, installed) {
        return None;
    }
    FALLBACKS
        .iter()
        .find(|name| available(name, installed) && !same_family(name, configured))
        .map(|name| name.to_string())
}

pub(super) fn available(name: &str, installed: &[String]) -> bool {
    let want = normalize(name);
    installed.iter().any(|family| {
        let have = normalize(family);
        have == want || same_alias_group(&have, &want)
    })
}

fn same_family(a: &str, b: &str) -> bool {
    let (a, b) = (normalize(a), normalize(b));
    a == b || same_alias_group(&a, &b)
}

fn same_alias_group(a: &str, b: &str) -> bool {
    ALIASES.iter().any(|group| {
        let mut has_a = false;
        let mut has_b = false;
        for name in group.iter() {
            let name = normalize(name);
            has_a |= name == a;
            has_b |= name == b;
        }
        has_a && has_b
    })
}

fn normalize(name: &str) -> String {
    name.trim().to_lowercase()
}

/// 只改 `FONT NAME:` 那一行，行尾、BOM 与其余内容逐字保留（这文件是玩家手改过的）。
fn rewrite_font_name(text: &str, family: &str) -> Option<String> {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    let mut seen = false;
    for segment in body.split_inclusive('\n') {
        let (line, ending) = match segment.strip_suffix("\r\n") {
            Some(line) => (line, "\r\n"),
            None => match segment.strip_suffix('\n') {
                Some(line) => (line, "\n"),
                None => (segment, ""),
            },
        };
        if !seen {
            for key in [FONT_KEY, FONT_KEY_JA] {
                if let Some(value) = line.strip_prefix(key) {
                    seen = true;
                    if value.trim() != family {
                        out.push_str(key);
                        out.push_str(family);
                        out.push_str(ending);
                        changed = true;
                    } else {
                        out.push_str(segment);
                    }
                    break;
                }
            }
            if seen {
                continue;
            }
        }
        out.push_str(segment);
    }
    changed.then(|| format!("{bom}{out}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    // 风险：中文系统只报英文族名（或反过来），别名认不出来 → 本机明明装着黑体，
    // 却被判成缺失，把玩家好好的配置改掉。
    #[test]
    fn alias_names_count_as_installed() {
        let installed = table(&["SimHei", "SimSun", "MS Gothic"]);
        assert!(
            pick_font("黑体", &installed).is_none(),
            "SimHei 装着就是装着"
        );
        let installed = table(&["黑体", "宋体"]);
        assert_eq!(
            pick_font("MS Gothic", &installed).as_deref(),
            Some("黑体"),
            "日文等宽缺失时换中文等宽，而不是继续跑比例字体"
        );
    }

    // 风险：一个都装不上时硬塞一个更差的字体，或者把配置写成 Emuera 自己的兜底
    // （Microsoft Sans Serif），等于把「对不齐」写死进文件。
    #[test]
    fn missing_font_falls_back_to_a_monospace_family() {
        let installed = table(&["宋体", "…others…"]);
        assert_eq!(
            pick_font("某不存在字体", &installed).as_deref(),
            Some("宋体")
        );
        let empty = table(&["Microsoft Sans Serif"]);
        assert!(
            pick_font("某不存在字体", &empty).is_none(),
            "没有可用等宽字体时不改"
        );
    }

    // 风险：改写把玩家 config 的行尾、注释、其他键弄乱 —— 那是他的手改文件。
    #[test]
    fn rewrite_touches_only_the_font_line_and_keeps_line_endings() {
        let text = "\u{feff}FONT NAME:黑体\r\nFONT SIZE:18\r\n; 注释\r\n";
        let out = rewrite_font_name(text, "宋体").expect("应当改写");
        assert_eq!(out, "\u{feff}FONT NAME:宋体\r\nFONT SIZE:18\r\n; 注释\r\n");
        assert!(
            rewrite_font_name("FONT NAME:宋体\n", "宋体").is_none(),
            "已经是目标字体就不重写"
        );
        assert!(
            rewrite_font_name("FONT SIZE:18\n", "宋体").is_none(),
            "没有这一行就不动"
        );
    }

    // 风险：日文老作用 `フォント名:` 而不是英文键，只认英文键会把「字体没装」当成无配置；
    // 或者把日语键改写成英文键，留下重复键让 Emuera 读错一行。
    #[test]
    fn japanese_font_key_is_read_and_rewritten_without_duplicating() {
        let text = "フォント名:ＭＳ ゴシック\r\nフォントサイズ:16\r\n";
        assert_eq!(font_name(text).as_deref(), Some("ＭＳ ゴシック"));
        let out = rewrite_font_name(text, "SimSun").expect("应当改写");
        assert_eq!(out, "フォント名:SimSun\r\nフォントサイズ:16\r\n");
        assert!(rewrite_font_name("フォント名:SimSun\n", "SimSun").is_none());
    }
}
