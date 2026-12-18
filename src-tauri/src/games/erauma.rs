//! EraUma / EraElectron 驱动（`DESIGN.md` §21.3）。
//!
//! 上游事实（2026-12-16 用官方 EraUma 3.304 PC 绿色版实测）：
//! - 官方 3.304 绿色版内置 EraElectron **5.1.0**（`app.asar/package.json`，Electron 45.0.0）；
//!   游戏根是 `game/`，含 `csv/`、`ere/`（`main.js` + `era-electron.js`）、可选 `res/`；
//!   存档在 `game/sav/{saveN.sav,global.sav}`；
//! - 引擎同时支持 bundle 模式：`game/` 下有 `static.json` + `era.bundle.js` + `main.bundle.js`
//!   时走 bundle，否则走 `game/ere/main.js`；两种布局都要放行；
//! - `era-electron.exe` 不读命令行参数，路径来自 `process.cwd()/game` → electron-store `last`
//!   → `process.cwd()/game`，所以**工作目录必须是包含 `game/` 的实例根**；
//! - `ere.config.json` 在 `game/` 下会被引擎原地重写：overlay 物化时不能硬链接；
//! - 默认 `update-game=true` 会在游戏内联网更新并写游戏根：隔离 userData 并关掉它。
//!
//! 引擎运行时装在 `runtime/era-electron/5.1.0/`（签名运行时包）。上游 3.304 说明适配
//! 4.8.5 及以上，5.x 起向后兼容；5.1.0 是官方 3.304 绿色版随包的实测组合，5.2.0 未验证不自动采用。

use std::path::PathBuf;
use std::sync::Arc;

use crate::core::error::ErrorCode;
use crate::core::runtime::{
    LaunchSpec, PrepareContext, PrepareError, ProbeIssue, RuntimeCapabilities, RuntimeDriver,
};
use crate::engine::paths::LauncherLayout;
use crate::engine::process::{build_env, validate_argv};
use crate::engine::runtime as registry;

pub const RUNTIME_ID: &str = "era-electron";
pub const ENGINE_PIN: &str = "5.1.0";
const ENTRY_FILE: &str = "era-electron.exe";
const GAME_DIR: &str = "game";
const BUNDLE_FILES: [&str; 3] = ["static.json", "era.bundle.js", "main.bundle.js"];

pub struct EraElectronDriver {
    #[allow(dead_code)]
    root: PathBuf,
    entry: PathBuf,
}

impl EraElectronDriver {
    pub fn new(root: PathBuf) -> Option<Self> {
        let entry = root.join(ENTRY_FILE);
        entry.is_file().then_some(Self { root, entry })
    }

    fn game_dir(&self, ctx: &PrepareContext) -> PathBuf {
        ctx.game_root.join(GAME_DIR)
    }

    fn missing_game_dir(&self, ctx: &PrepareContext) -> Option<String> {
        let game_dir = self.game_dir(ctx);
        if !game_dir.is_dir() {
            return Some(format!("缺少目录 {}", game_dir.display()));
        }
        // 引擎两套入口：bundle 模式（static.json + 两个 bundle）或官方 3.304 的
        // 标准模式（ere/main.js + ere/era-electron.js）。只认 bundle 会把官方包拒掉。
        let bundle = BUNDLE_FILES
            .iter()
            .all(|name| game_dir.join(name).is_file());
        let classic = game_dir.join("ere").join("main.js").is_file()
            && game_dir.join("ere").join("era-electron.js").is_file();
        if !bundle && !classic {
            return Some(format!(
                "缺少 ere/main.js 或 bundle 入口：{}",
                game_dir.display()
            ));
        }
        if !game_dir.join("csv").is_dir() {
            return Some(format!("缺少目录 {}", game_dir.join("csv").display()));
        }
        None
    }

    /// Electron 的 userData 隔离目录：overlay 实例放 `instance/compiled/`（写域内），
    /// 其它布局退回游戏根内隐藏目录，不写到宿主 AppData 去污染全局。
    ///
    /// overlay 布局下 `game_root` 本身就叫 `overlay`（`instances/<id>/overlay`），
    /// 父目录才是实例根；判据认错层级会把 userData 落进 overlay 里。
    fn user_data_dir(&self, ctx: &PrepareContext) -> PathBuf {
        let in_overlay = ctx
            .game_root
            .file_name()
            .and_then(|name| name.to_str())
            == Some("overlay");
        match (in_overlay, ctx.game_root.parent()) {
            (true, Some(instance_root)) => instance_root.join("compiled").join("era-electron-userdata"),
            _ => ctx.game_root.join(".era-electron-userdata"),
        }
    }
}

fn ensure_user_data(user_data: &std::path::Path) -> Result<(), String> {
    // 玩家误操作可能把 userData 路径占成文件 / 链接；Electron 会直接起不来。
    if let Ok(meta) = std::fs::symlink_metadata(user_data) {
        if crate::platform::fs::is_link_like(&meta) || !meta.is_dir() {
            crate::platform::fs::remove_path_force(user_data)
                .map_err(|err| format!("清理被占用的数据目录失败：{err}"))?;
        }
    }
    std::fs::create_dir_all(user_data).map_err(|err| format!("{err}"))?;

    // 配置必须能解析且关闭游戏内更新器；被写坏 / 改成空文件 / 打开更新开关时
    // 保守修复，保留玩家其它字段，update 开关强制落回 false。
    let config = user_data.join("config.json");
    let mut valid = false;
    let mut rewritten: Option<Vec<u8>> = None;
    if config.is_file() {
        if let Ok(bytes) = std::fs::read(&config) {
            if let Ok(serde_json::Value::Object(mut map)) =
                serde_json::from_slice::<serde_json::Value>(&bytes)
            {
                let game_off = map.get("update-game").and_then(|v| v.as_bool()) == Some(false);
                let engine_off =
                    map.get("update-engine").and_then(|v| v.as_bool()) == Some(false);
                if game_off && engine_off {
                    valid = true;
                } else {
                    map.insert("update-game".to_string(), serde_json::Value::Bool(false));
                    map.insert("update-engine".to_string(), serde_json::Value::Bool(false));
                    rewritten = serde_json::to_vec(&map).ok();
                }
            }
        }
    }
    if !valid {
        let bytes = rewritten
            .unwrap_or_else(|| br#"{"update-game":false,"update-engine":false}"#.to_vec());
        crate::platform::fs::remove_path_force(&config)
            .map_err(|err| format!("清理损坏的配置文件失败：{err}"))?;
        std::fs::write(&config, &bytes).map_err(|err| format!("{err}"))?;
        let _ = crate::platform::fs::clear_readonly(&config);
    }
    Ok(())
}

impl RuntimeDriver for EraElectronDriver {
    fn id(&self) -> &str {
        RUNTIME_ID
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            native_window: true,
            ..RuntimeCapabilities::default()
        }
    }

    fn probe(&self, ctx: &PrepareContext) -> Vec<ProbeIssue> {
        let mut issues = Vec::new();
        if let Some(detail) = self.missing_game_dir(ctx) {
            issues.push(ProbeIssue {
                code: "game-dir-incomplete".to_string(),
                message: "游戏目录不完整，无法启动".to_string(),
                detail: Some(detail),
            });
        }
        if !self.entry.is_file() {
            issues.push(ProbeIssue {
                code: "runtime-entry-missing".to_string(),
                message: "运行环境不可用".to_string(),
                detail: Some(self.entry.display().to_string()),
            });
        }
        for root in &ctx.save_roots {
            if !root.is_dir() {
                issues.push(ProbeIssue {
                    code: "save-root-missing".to_string(),
                    message: "存档目录不存在，游戏会在启动时重建".to_string(),
                    detail: Some(root.display().to_string()),
                });
            }
        }
        issues
    }

    fn prepare(&self, ctx: &PrepareContext) -> Result<LaunchSpec, PrepareError> {
        if !self.entry.is_file() {
            return Err(PrepareError::new("运行环境不可用")
                .detail(self.entry.display().to_string())
                .code(ErrorCode::RuntimeMissing));
        }
        if let Some(detail) = self.missing_game_dir(ctx) {
            return Err(PrepareError::new("游戏目录不完整，无法启动").detail(detail));
        }
        let user_data = self.user_data_dir(ctx);
        ensure_user_data(&user_data).map_err(|detail| {
            PrepareError::new("无法准备游戏数据目录").detail(format!(
                "{}：{detail}",
                user_data.display()
            ))
        })?;
        // 存档根（overlay/game/sav）在官方游戏包里不存在，引擎首次存档直接写文件；
        // 提前在实例写域里建好，确保存档一定落在隔离区内。
        for root in &ctx.save_roots {
            std::fs::create_dir_all(root).map_err(|err| {
                PrepareError::new("无法准备存档目录")
                    .detail(format!("{}：{err}", root.display()))
            })?;
        }
        // 隔离后的 store 里关闭游戏内更新器（默认 true 会写游戏根并触发 era:// 联网）。
        // 配置修复已在 ensure_user_data 中完成，这里只保留参数与存档目录准备。
        let args = vec![format!("--user-data-dir={}", user_data.display())];
        validate_argv(&args)
            .map_err(|err| PrepareError::new(err.message).detail(err.detail.unwrap_or_default()))?;
        let env = build_env(&ctx.executable_env)
            .map_err(|err| PrepareError::new(err.message).detail(err.detail.unwrap_or_default()))?;
        Ok(LaunchSpec {
            program: self.entry.clone(),
            args,
            // 上游只从 process.cwd()/game 找游戏；cwd 必须是 overlay 根（含 game/）。
            cwd: ctx.game_root.clone(),
            env,
            window_mode: ctx.window_mode.clone(),
            kill_tree_on_close: true,
        })
    }

    /// Electron 自己管 `ere.config.json` 与 userData，不需要宿主补引擎/字体/窗口配置。
    fn uses_game_root_config(&self) -> bool {
        false
    }
}

/// 本机只装了非 5.1.0 的 EraElectron（例如 5.2.0）时：覆盖掉通用外部驱动并确定不可用，
/// 不静默采纳未验证版本。
struct EraElectronPinnedMissingDriver {
    found: Vec<String>,
}

impl RuntimeDriver for EraElectronPinnedMissingDriver {
    fn id(&self) -> &str {
        RUNTIME_ID
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            native_window: true,
            ..RuntimeCapabilities::default()
        }
    }

    fn probe(&self, _ctx: &PrepareContext) -> Vec<ProbeIssue> {
        vec![ProbeIssue {
            code: "runtime-pin-missing".to_string(),
            message: "运行环境版本不匹配".to_string(),
            detail: Some(format!(
                "需要 {RUNTIME_ID} {ENGINE_PIN}，本机只有：{}",
                self.found.join("、")
            )),
        }]
    }

    fn prepare(&self, _ctx: &PrepareContext) -> Result<LaunchSpec, PrepareError> {
        Err(
            PrepareError::new("运行环境版本不匹配")
                .detail(format!(
                    "EraUma 需要 {RUNTIME_ID} {ENGINE_PIN}，本机只有：{}",
                    self.found.join("、")
                ))
                .code(ErrorCode::RuntimeMissing),
        )
    }
}

/// 组合根在第三方运行时登记之后调用：钉死的 5.1.0 存在则登记专用驱动；
/// 只找到其它版本时登记「版本不匹配」占位驱动，阻止通用外部驱动误用未验证版本。
pub fn register_installed_drivers(layout: &LauncherLayout) -> bool {
    register_installed_drivers_in(&layout.runtime_dir())
}

/// 同 [`register_installed_drivers`]，但直接接运行时根目录（供 `GameCatalog` 端口回调）。
pub fn register_installed_drivers_in(runtime_root: &std::path::Path) -> bool {
    let base = runtime_root.join(RUNTIME_ID);
    let pinned = base.join(ENGINE_PIN);
    if let Some(driver) = EraElectronDriver::new(pinned) {
        registry::register(Arc::new(driver));
        return true;
    }
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&base) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            if entry.path().join(ENTRY_FILE).is_file() {
                found.push(entry.file_name().to_string_lossy().to_string());
            }
        }
    }
    if found.is_empty() {
        return false;
    }
    found.sort();
    registry::register(Arc::new(EraElectronPinnedMissingDriver { found }));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::definition;
    use std::path::Path;

    fn temp_ctx(tag: &str) -> (PathBuf, PrepareContext) {
        let dir = std::env::temp_dir().join(format!(
            "baka-erauma-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = PrepareContext {
            instance_id: "inst-test".to_string(),
            game_root: dir.clone(),
            executable_relative_path: String::new(),
            executable_args: Vec::new(),
            executable_env: Default::default(),
            window_mode: "auto".to_string(),
            save_roots: vec![dir.join("game").join("sav")],
            content_roots: Vec::new(),
            runtime: None,
        };
        (dir, ctx)
    }

    fn fake_runtime(dir: &Path) -> EraElectronDriver {
        let root = dir.join("runtime").join(RUNTIME_ID).join(ENGINE_PIN);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(ENTRY_FILE), b"MZ fake").unwrap();
        EraElectronDriver::new(root).expect("假入口必须可登记")
    }

    // 风险：缺 static.json / 主 bundle 时仍放行，Electron 启动后只弹「路径不正确」，玩家不知道哪坏了。
    #[test]
    fn incomplete_game_dir_is_refused_before_spawn() {
        let (dir, ctx) = temp_ctx("incomplete");
        let driver = fake_runtime(&dir);
        std::fs::create_dir_all(dir.join("game")).unwrap();
        assert!(driver
            .probe(&ctx)
            .iter()
            .any(|issue| issue.code == "game-dir-incomplete"));
        let err = driver.prepare(&ctx).expect_err("缺文件必须拒启");
        assert!(err.message.contains("游戏目录不完整"), "{}", err.message);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：cwd/参数不对或仍走游戏根配置注入，Electron 找不到 game/ 或被宿主写入配置。
    #[test]
    fn prepare_uses_game_root_cwd_and_isolated_user_data() {
        let (dir, mut ctx) = temp_ctx("launch");
        let driver = fake_runtime(&dir);
        let game = dir.join("game");
        std::fs::create_dir_all(game.join("ere")).unwrap();
        std::fs::create_dir_all(game.join("csv")).unwrap();
        for name in BUNDLE_FILES {
            std::fs::write(game.join(name), b"{}").unwrap();
        }
        ctx.save_roots = vec![game.join("sav")];
        let spec = driver.prepare(&ctx).expect("完整目录必须可启动");
        assert_eq!(spec.cwd, dir);
        assert_eq!(spec.program.file_name().unwrap(), "era-electron.exe");
        assert!(
            spec.args[0].starts_with("--user-data-dir="),
            "{:?}",
            spec.args
        );
        let user_data = spec.args[0].trim_start_matches("--user-data-dir=");
        assert!(Path::new(user_data).join("config.json").is_file());
        assert!(!driver.uses_game_root_config());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：玩家把隔离 userData 路径占成文件或把 config.json 写坏 / 打开更新开关，
    // Electron 启动即崩或回写游戏根；prepare 必须自愈成可解析且更新关闭的配置。
    #[test]
    fn blocked_user_data_and_corrupt_config_are_repaired() {
        let (dir, mut ctx) = temp_ctx("userdata");
        let driver = fake_runtime(&dir);
        let game = dir.join("game");
        std::fs::create_dir_all(game.join("ere")).unwrap();
        std::fs::create_dir_all(game.join("csv")).unwrap();
        std::fs::write(game.join("ere").join("main.js"), b"// main").unwrap();
        std::fs::write(game.join("ere").join("era-electron.js"), b"// sdk").unwrap();
        ctx.save_roots = vec![game.join("sav")];
        let user_data = dir.join(".era-electron-userdata");
        std::fs::write(&user_data, b"blocked").unwrap();
        driver.prepare(&ctx).expect("被占用的 userData 必须能自愈");
        assert!(user_data.is_dir());
        let config = user_data.join("config.json");
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(value["update-game"], false);
        assert_eq!(value["update-engine"], false);

        std::fs::write(&config, b"{broken").unwrap();
        driver.prepare(&ctx).expect("损坏配置必须被修复");
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(value["update-game"], false);
        assert_eq!(value["update-engine"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：官方 EraUma 3.304 是 `ere/main.js` + `era-electron.js` 标准布局，只认 bundle
    // 标记会把真实发行包拒之门外。
    #[test]
    fn classic_ere_layout_is_accepted_and_save_root_is_created() {
        let (dir, mut ctx) = temp_ctx("classic");
        let driver = fake_runtime(&dir);
        let game = dir.join("game");
        std::fs::create_dir_all(game.join("ere")).unwrap();
        std::fs::create_dir_all(game.join("csv")).unwrap();
        std::fs::write(game.join("ere").join("main.js"), b"// main").unwrap();
        std::fs::write(game.join("ere").join("era-electron.js"), b"// sdk").unwrap();
        ctx.save_roots = vec![game.join("sav")];
        let spec = driver.prepare(&ctx).expect("标准布局必须可启动");
        assert_eq!(spec.cwd, dir);
        assert!(game.join("sav").is_dir(), "存档根必须提前在写域建好");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：overlay 布局的 gameRoot 本身叫 overlay，判层级认错会把 userData 落进 overlay 内，
    // 挤占游戏树并破坏「隔离 userData 在 compiled/」的约定。
    #[test]
    fn overlay_layout_puts_user_data_under_compiled() {
        let dir = std::env::temp_dir().join(format!(
            "baka-erauma-overlay-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let game_root = dir.join("instances").join("inst-1").join("overlay");
        std::fs::create_dir_all(game_root.join("game").join("ere")).unwrap();
        std::fs::create_dir_all(game_root.join("game").join("csv")).unwrap();
        std::fs::write(game_root.join("game").join("ere").join("main.js"), b"// main").unwrap();
        std::fs::write(
            game_root.join("game").join("ere").join("era-electron.js"),
            b"// sdk",
        )
        .unwrap();
        let runtime_root = dir.join("runtime").join(RUNTIME_ID).join(ENGINE_PIN);
        std::fs::create_dir_all(&runtime_root).unwrap();
        std::fs::write(runtime_root.join(ENTRY_FILE), b"MZ fake").unwrap();
        let driver = EraElectronDriver::new(runtime_root).expect("假入口");
        let ctx = PrepareContext {
            instance_id: "inst-1".to_string(),
            game_root: game_root.clone(),
            executable_relative_path: String::new(),
            executable_args: Vec::new(),
            executable_env: Default::default(),
            window_mode: "auto".to_string(),
            save_roots: vec![game_root.join("game").join("sav")],
            content_roots: Vec::new(),
            runtime: None,
        };
        let spec = driver.prepare(&ctx).expect("overlay 实例必须可启动");
        let user_data = dir
            .join("instances")
            .join("inst-1")
            .join("compiled")
            .join("era-electron-userdata");
        assert_eq!(spec.args[0], format!("--user-data-dir={}", user_data.display()));
        assert!(user_data.join("config.json").is_file());
        assert!(!game_root.join(".era-electron-userdata").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：本机只装了 5.2.0 时静默采用未验证引擎，EraUma 启动后行为异常却被当成游戏问题。
    #[test]
    fn non_pinned_engine_is_unavailable_not_adopted() {
        let (dir, ctx) = temp_ctx("pin");
        let layout = LauncherLayout::new(&dir);
        let root = layout.runtime_dir().join(RUNTIME_ID).join("5.2.0");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(ENTRY_FILE), b"MZ fake").unwrap();
        assert!(register_installed_drivers(&layout));
        let err = registry::driver_for(Some(&crate::core::runtime::RuntimeRef {
            id: RUNTIME_ID.to_string(),
            version: "5.2.0".to_string(),
            channel: "installed".to_string(),
        }))
        .unwrap()
        .prepare(&ctx)
        .expect_err("未钉版本必须拒启");
        assert_eq!(err.message, "运行环境版本不匹配");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：EraUma 定义缺 installPrefix / runtime pin，安装后游戏树没有 game/ 或版本漂移。
    #[test]
    fn definition_pins_engine_and_wraps_game_dir() {
        let def = definition::get("erauma").expect("内置 erauma 定义");
        assert_eq!(def.runtime.default, RUNTIME_ID);
        assert_eq!(def.runtime.version.as_deref(), Some(ENGINE_PIN));
        assert_eq!(def.install.base_prefix.as_deref(), Some("game"));
        assert!(def.install.executable_from_runtime);
        assert!(def
            .layout
            .save_roots
            .iter()
            .any(|root| root.relative_path == "game/sav"));
    }
}
