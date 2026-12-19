//! 游戏适配：只放具体游戏的探测规则与运行时驱动；宿主与引擎不得出现具体游戏名。
//!
//! 游戏知识的成文处是 `games/<id>.json`（见 `definition`）；本目录的代码只负责
//! "把定义解释成宿主能用的东西"：探测候选、登记驱动、按 id 给出定义视图。
//!
//! 对外只有一个出口：`registry()` 返回的 `GameCatalog`。组合根把它注入宿主，
//! 命令层从宿主取——任何 `host/*.rs` 都不出现 `games::era` 这样的具体模块路径。

pub mod definition;
pub mod era;
pub mod erauma;

use std::sync::Arc;

use crate::core::ports::games::{GameCandidate, GameCatalog, GameDefinitionView, KnownExecutable};

/// 组合根（`lib.rs`）调用一次：把内置运行时驱动登记进引擎注册表。
///
/// 为什么注册而不是让引擎直接引用：`engine` 不许 import `games`，游戏知识只往这边沉。
pub fn register_drivers() {
    era::register_drivers();
    let wants_direct = definition::all()
        .map(|all| {
            all.values()
                .any(|def| def.runtime.drivers.iter().any(|id| id == "direct"))
        })
        .unwrap_or(false);
    if wants_direct {
        crate::engine::runtime::register(Arc::new(
            crate::engine::runtime::DirectExecutableDriver,
        ));
    }
}

/// 组合根在第三方运行时登记**之后**调用：把 EraElectron 专用驱动覆盖上去
/// （外部通用驱动要求非空 argv 模板，而 EraElectron 不吃参数、靠 cwd/game 启动）。
pub fn register_installed_drivers(layout: &crate::engine::paths::LauncherLayout) -> bool {
    erauma::register_installed_drivers(layout)
}

/// 全部内置游戏定义。
///
/// 现在是静态注册（只有 era 系一支）；等第三方定义真的出现，再谈动态装载。
pub struct BuiltinGames;

impl GameCatalog for BuiltinGames {
    fn probe(&self, dir: &str) -> Result<Vec<GameCandidate>, String> {
        era::probe_candidates(dir)
    }

    fn definition(&self, id: &str) -> Result<GameDefinitionView, String> {
        let def = definition::get(id)?;
        let root_json = |roots: &[definition::RootRule], content: bool| -> Vec<serde_json::Value> {
            roots
                .iter()
                .map(|root| {
                    let mut value = serde_json::json!({
                        "id": root.id,
                        "label": root.label,
                        "relativePath": root.relative_path,
                        "writableInShared": root.writable_in_shared,
                    });
                    if let Some(format) = root.format.as_ref() {
                        value["format"] = serde_json::Value::String(format.clone());
                    }
                    if content {
                        value["accepts"] = serde_json::json!(root.accepts);
                        if let Some(mode) = root.merge_mode.as_ref() {
                            value["mergeMode"] = serde_json::Value::String(mode.clone());
                        }
                    }
                    value
                })
                .collect()
        };
        Ok(GameDefinitionView {
            id: def.id.clone(),
            name: def.name.clone(),
            runtime_id: def.runtime.default.clone(),
            save_roots: root_json(&def.layout.save_roots, false),
            content_roots: root_json(&def.layout.content_roots, true),
            executables: def
                .executable
                .known
                .iter()
                .map(|known| KnownExecutable {
                    id: known.id.clone(),
                    file: known.file.clone(),
                    arch: known.arch.clone(),
                    recommended: known.recommended,
                })
                .collect(),
            catalog_entry_id: def.catalog.as_ref().map(|catalog| catalog.entry_id.clone()),
            install_prefix: def.install.base_prefix.clone(),
            executable_from_runtime: def.install.executable_from_runtime,
            runtime_version: def.runtime.version.clone(),
            archive_password: def.install.archive_password.clone(),
        })
    }

    fn register_runtime_drivers(&self, runtime_root: &std::path::Path) {
        erauma::register_installed_drivers_in(runtime_root);
    }
}

/// 组合根注入用：当前构建里唯一的游戏注册表。
pub fn registry() -> Arc<dyn GameCatalog> {
    Arc::new(BuiltinGames)
}
