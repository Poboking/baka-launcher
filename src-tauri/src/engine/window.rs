//! 按引擎类别读/改实例的窗口设置。
//!
//! 两类引擎的配置面完全不同，不能拿 `emuera.config` 的逻辑去写 EraUma：
//! - Emuera（`emuera` 运行时，含无运行时的 legacy 实例）：文本 `emuera.config`，
//!   宽高键 + `MAXIMIZE WINDOW ON STARTUP`；
//! - EraElectron（`era-electron` 运行时，如 EraUma）：`game/ere.config.json`，
//!   `window.width` / `window.height` / `window.autoMax`，JSON 里还有引擎自己的字段，
//!   只改窗口三项，其余字段原样保留；
//! - 其它运行时：不猜配置格式，明确不支持。
//!
//! 这里不判断实例是否在运行/写域是否可写——那是宿主命令的职责（只认实例 ID 与写域）。

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

use super::display::{self, DisplayDto, DisplayEngine, WindowMode, WindowSize};

const ERA_ELECTRON_RUNTIME: &str = "era-electron";
const ERA_ELECTRON_GAME_DIR: &str = "game";
const ERA_ELECTRON_CONFIG: &str = "ere.config.json";
/// 与 EraElectron 自己的窗口下限一致（`background.js`：minWidth 640 / minHeight 480）。
const ERA_ELECTRON_MIN_WIDTH: u32 = 640;
const ERA_ELECTRON_MIN_HEIGHT: u32 = 480;

/// 实例运行时 → 窗口配置归属。`None` 是旧版直启实例，一直按 Emuera 配置处理。
pub fn engine_of(runtime_id: Option<&str>) -> DisplayEngine {
    match runtime_id {
        Some(ERA_ELECTRON_RUNTIME) => DisplayEngine::EraElectron,
        Some("emuera") | None => DisplayEngine::Emuera,
        Some(_) => DisplayEngine::Unsupported,
    }
}

pub fn parse_mode(raw: &str) -> LauncherResult<WindowMode> {
    match raw {
        "adaptive" => Ok(WindowMode::Adaptive),
        "fullscreen" => Ok(WindowMode::Fullscreen),
        other => Err(LauncherErrorDto::new(ErrorCode::Internal, "未知的窗口模式")
            .detail(format!("mode={other}"))),
    }
}

/// 读一个实例的显示面（字体/窗口等），按运行时选择对应的配置文件。
pub fn report(
    root: &Path,
    runtime_id: Option<&str>,
    installed: &[String],
    work_area: Option<WindowSize>,
    scale: f32,
) -> DisplayDto {
    match engine_of(runtime_id) {
        DisplayEngine::Emuera => display::report(root, installed, work_area, scale),
        DisplayEngine::EraElectron => report_era_electron(root, work_area, scale),
        DisplayEngine::Unsupported => DisplayDto {
            engine: DisplayEngine::Unsupported,
            ..DisplayDto::default()
        },
    }
}

/// 写窗口模式。只接受 `Adaptive` / `Fullscreen`；写盘由 `display` 与本模块各自原子完成。
pub fn apply(
    root: &Path,
    runtime_id: Option<&str>,
    mode: WindowMode,
    work_area: Option<WindowSize>,
    scale: f32,
) -> LauncherResult<()> {
    match engine_of(runtime_id) {
        DisplayEngine::Emuera => display::apply_window(root, mode, work_area, scale),
        DisplayEngine::EraElectron => apply_era_electron(root, mode, work_area, scale),
        DisplayEngine::Unsupported => Err(LauncherErrorDto::new(
            ErrorCode::PlatformUnsupported,
            "当前游戏引擎不支持调整窗口设置",
        )),
    }
}

fn era_electron_config_path(root: &Path) -> PathBuf {
    root.join(ERA_ELECTRON_GAME_DIR).join(ERA_ELECTRON_CONFIG)
}

/// 默认开启自适应窗口：启动前（或详情页打开时）把未选择全屏的实例按当前屏幕重写尺寸。
///
/// `create_missing` 只对 Emuera 生效：首次启动还没有 `emuera.config` 时可由宿主写一份最小配置。
/// EraElectron 首次启动前不新建 `ere.config.json`——缺 `system` 字段会让引擎崩，等引擎自己落盘。
pub fn ensure_adaptive_default(
    root: &Path,
    runtime_id: Option<&str>,
    work_area: Option<WindowSize>,
    scale: f32,
    create_missing: bool,
    fit_locked: bool,
) -> Option<WindowSize> {
    match engine_of(runtime_id) {
        DisplayEngine::Emuera => {
            display::ensure_adaptive(root, work_area, scale, create_missing, fit_locked)
        }
        DisplayEngine::EraElectron => ensure_era_electron_adaptive(root, work_area, scale),
        DisplayEngine::Unsupported => None,
    }
}

/// 取当前主屏工作区与缩放，按启动默认值应用自适应窗口。返回实际生效的尺寸。
pub fn ensure_adaptive_default_on_launch(
    root: &Path,
    runtime_id: Option<&str>,
) -> Option<WindowSize> {
    let work = crate::platform::screen::work_area().map(|rect| WindowSize {
        width: rect.width,
        height: rect.height,
    });
    let scale = crate::platform::screen::system_scale();
    ensure_adaptive_default(root, runtime_id, work, scale, true, true)
}

fn ensure_era_electron_adaptive(
    root: &Path,
    work_area: Option<WindowSize>,
    scale: f32,
) -> Option<WindowSize> {
    let dto = report_era_electron(root, work_area, scale);
    if !dto.config_present || dto.maximized {
        return None;
    }
    let target = dto.adaptive_window?;
    if dto.window_mode == WindowMode::Adaptive {
        return None;
    }
    apply_era_electron(root, WindowMode::Adaptive, work_area, scale).ok()?;
    Some(target)
}

fn read_era_electron_config(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    // 引擎自己读配置时会剥 UTF-8 BOM（fuckOffUtf8Bom），这里也得剥，否则 JSON 解析失败。
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let value: Value = serde_json::from_slice(bytes).ok()?;
    value.is_object().then_some(value)
}

fn dimension(value: Option<&Value>) -> Option<u32> {
    let value = match value? {
        Value::Number(number) => number
            .as_u64()
            .map(|raw| raw.min(u32::MAX as u64) as u32)
            .or_else(|| {
                number
                    .as_f64()
                    .filter(|raw| raw.is_finite() && *raw > 0.0)
                    .map(|raw| raw.round().min(u32::MAX as f64) as u32)
            }),
        _ => None,
    }?;
    (value > 0).then_some(value)
}

fn report_era_electron(root: &Path, work_area: Option<WindowSize>, scale: f32) -> DisplayDto {
    let adaptive_window = display::adaptive_window(
        work_area,
        scale,
        ERA_ELECTRON_MIN_WIDTH,
        ERA_ELECTRON_MIN_HEIGHT,
    );
    let Some(value) = read_era_electron_config(&era_electron_config_path(root)) else {
        return DisplayDto {
            engine: DisplayEngine::EraElectron,
            adaptive_window,
            ..DisplayDto::default()
        };
    };
    let window = match (
        dimension(value.pointer("/window/width")),
        dimension(value.pointer("/window/height")),
    ) {
        (Some(width), Some(height)) => Some(WindowSize { width, height }),
        _ => None,
    };
    let maximized = value
        .pointer("/window/autoMax")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    DisplayDto {
        engine: DisplayEngine::EraElectron,
        config_present: true,
        window,
        maximized,
        adaptive_window,
        window_mode: display::window_mode(window, maximized, adaptive_window),
        ..DisplayDto::default()
    }
}

fn apply_era_electron(
    root: &Path,
    mode: WindowMode,
    work_area: Option<WindowSize>,
    scale: f32,
) -> LauncherResult<()> {
    let path = era_electron_config_path(root);
    let Some(mut value) = read_era_electron_config(&path) else {
        let detail = path.display().to_string();
        return Err(if path.exists() {
            LauncherErrorDto::new(
                ErrorCode::ContentBroken,
                "窗口配置文件无法解析，无法调整窗口设置",
            )
            .detail(detail)
        } else {
            LauncherErrorDto::new(
                ErrorCode::InstanceNotReady,
                "先启动一次游戏，生成配置文件后再调整窗口设置",
            )
            .detail(detail)
        });
    };
    let Some(root_object) = value.as_object_mut() else {
        return Err(LauncherErrorDto::new(
            ErrorCode::ContentBroken,
            "窗口配置文件无法解析，无法调整窗口设置",
        ));
    };
    let window = root_object
        .entry("window".to_string())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let Value::Object(window) = window else {
        return Err(LauncherErrorDto::new(
            ErrorCode::ContentBroken,
            "窗口配置文件格式不正确，无法调整窗口设置",
        )
        .detail(path.display().to_string()));
    };
    match mode {
        WindowMode::Adaptive => {
            let target = display::adaptive_window(
                work_area,
                scale,
                ERA_ELECTRON_MIN_WIDTH,
                ERA_ELECTRON_MIN_HEIGHT,
            )
            .ok_or_else(|| {
                LauncherErrorDto::new(
                    ErrorCode::PlatformUnsupported,
                    "无法读取屏幕可用尺寸，无法使用自适应窗口",
                )
            })?;
            window.insert("width".to_string(), Value::from(target.width));
            window.insert("height".to_string(), Value::from(target.height));
            window.insert("autoMax".to_string(), Value::Bool(false));
        }
        WindowMode::Fullscreen => {
            window.insert("autoMax".to_string(), Value::Bool(true));
        }
        WindowMode::Custom => {
            return Err(LauncherErrorDto::new(ErrorCode::Internal, "未知的窗口模式"));
        }
    }
    let bytes = serde_json::to_vec_pretty(&value).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::Internal, "窗口配置写入失败").detail(err.to_string())
    })?;
    super::store::atomic_write(&path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SERIAL: AtomicU64 = AtomicU64::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "baka-window-{tag}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // 风险：把 EraUma（EraElectron）当成 Emuera 去读 `emuera.config`，详情页永远显示没有配置，
    // 或者把窗口参数写到不存在的文件；未知运行时更不能猜。
    #[test]
    fn engines_are_distinguished_by_runtime() {
        assert_eq!(engine_of(Some("emuera")), DisplayEngine::Emuera);
        assert_eq!(engine_of(None), DisplayEngine::Emuera);
        assert_eq!(engine_of(Some("era-electron")), DisplayEngine::EraElectron);
        assert_eq!(engine_of(Some("kotera")), DisplayEngine::Unsupported);
    }

    // 风险：写 `ere.config.json` 时丢掉引擎的 `system` 等字段，或写出不存在的配置，
    // EraUma 启动直接崩；自适应/全屏必须只动 window 三项并保留其余结构。
    #[test]
    fn era_electron_window_apply_preserves_other_fields() {
        let root = temp_root("era-electron");
        let config = era_electron_config_path(&root);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            "\u{feff}{\"system\":{\"foo\":1},\"window\":{\"width\":800,\"height\":600,\"autoMax\":false,\"fontFamily\":\"EraMono SC\"},\"x\":true}",
        )
        .unwrap();
        let work = Some(WindowSize {
            width: 1600,
            height: 900,
        });

        let before = report(&root, Some("era-electron"), &[], work, 1.0);
        assert_eq!(before.engine, DisplayEngine::EraElectron);
        assert!(before.config_present);
        assert_eq!(
            before.window,
            Some(WindowSize {
                width: 800,
                height: 600
            })
        );
        assert_eq!(before.window_mode, WindowMode::Custom);
        assert_eq!(
            before.adaptive_window,
            Some(WindowSize {
                width: 1552,
                height: 852
            })
        );

        apply(&root, Some("era-electron"), WindowMode::Adaptive, work, 1.0).unwrap();
        let value: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(value["system"]["foo"], 1);
        assert_eq!(value["x"], true);
        assert_eq!(value["window"]["fontFamily"], "EraMono SC");
        assert_eq!(value["window"]["width"], 1552);
        assert_eq!(value["window"]["height"], 852);
        assert_eq!(value["window"]["autoMax"], false);
        assert_eq!(
            report(&root, Some("era-electron"), &[], work, 1.0).window_mode,
            WindowMode::Adaptive
        );

        apply(
            &root,
            Some("era-electron"),
            WindowMode::Fullscreen,
            work,
            1.0,
        )
        .unwrap();
        let after = report(&root, Some("era-electron"), &[], work, 1.0);
        assert_eq!(after.window_mode, WindowMode::Fullscreen);
        assert_eq!(
            after.window,
            Some(WindowSize {
                width: 1552,
                height: 852
            })
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：首次启动前没有 `ere.config.json`，静默新建一个缺 system 的配置会让引擎崩；
    // 必须拒绝并给出可执行指引，而不是假装保存成功。
    #[test]
    fn era_electron_missing_config_is_refused() {
        let root = temp_root("era-electron-missing");
        let dto = report(&root, Some("era-electron"), &[], None, 1.0);
        assert!(dto.adaptive_window.is_none());
        assert!(!dto.config_present);
        let err = apply(
            &root,
            Some("era-electron"),
            WindowMode::Fullscreen,
            Some(WindowSize {
                width: 1600,
                height: 900,
            }),
            1.0,
        )
        .expect_err("没有配置不能写");
        assert!(err.message.contains("先启动一次游戏"), "{}", err.message);
        assert!(!era_electron_config_path(&root).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：未知运行时被当成 Emuera 写 `emuera.config`，会给别的引擎制造垃圾文件。
    #[test]
    fn unsupported_runtime_has_no_window_controls() {
        let root = temp_root("unsupported");
        let dto = report(&root, Some("kotera"), &[], None, 1.0);
        assert_eq!(dto.engine, DisplayEngine::Unsupported);
        assert!(!dto.config_present);
        let err = apply(&root, Some("kotera"), WindowMode::Fullscreen, None, 1.0)
            .expect_err("未知引擎不能写配置");
        assert_eq!(err.code, ErrorCode::PlatformUnsupported.as_str());
        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：EraUma 实例默认停在游戏自带的 1800×973 窗口，换屏后出屏；自适应必须默认开启，
    // 但玩家选了全屏（autoMax=true）时不能被启动前默认值覆盖回去，缺配置也不能乱造。
    #[test]
    fn era_electron_adaptive_is_default_but_keeps_fullscreen() {
        let root = temp_root("era-electron-default");
        std::fs::create_dir_all(root.join("game")).unwrap();
        let work = Some(WindowSize {
            width: 1600,
            height: 900,
        });

        assert_eq!(
            ensure_adaptive_default(&root, Some("era-electron"), work, 1.0, true, true),
            None,
            "没有配置时不能新建"
        );
        assert!(!era_electron_config_path(&root).exists());

        std::fs::write(
            era_electron_config_path(&root),
            br#"{"system":{"keep":true},"window":{"width":1800,"height":973,"autoMax":false}}"#,
        )
        .unwrap();
        assert_eq!(
            ensure_adaptive_default(&root, Some("era-electron"), work, 1.0, true, true),
            Some(WindowSize {
                width: 1552,
                height: 852
            })
        );
        let dto = report(&root, Some("era-electron"), &[], work, 1.0);
        assert_eq!(dto.window_mode, WindowMode::Adaptive);
        assert_eq!(dto.window, dto.adaptive_window);
        let value = read_era_electron_config(&era_electron_config_path(&root)).unwrap();
        assert_eq!(value.pointer("/system/keep"), Some(&Value::Bool(true)));
        assert_eq!(
            ensure_adaptive_default(&root, Some("era-electron"), work, 1.0, true, true),
            None
        );

        apply(
            &root,
            Some("era-electron"),
            WindowMode::Fullscreen,
            work,
            1.0,
        )
        .unwrap();
        let before = std::fs::read(era_electron_config_path(&root)).unwrap();
        assert_eq!(
            ensure_adaptive_default(&root, Some("era-electron"), work, 1.0, true, true),
            None,
            "全屏选择不能被默认自适应覆盖"
        );
        assert_eq!(
            std::fs::read(era_electron_config_path(&root)).unwrap(),
            before
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
