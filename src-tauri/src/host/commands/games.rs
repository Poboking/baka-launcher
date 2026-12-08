//! 游戏探测与定义命令：把 `games/` 的纯函数包一层 Tauri 形状。
//!
//! 目录必须已经过 `launcher_pick_source_root` 的授权；这两个命令都只读，不写盘。
//! 有了 `launcher_game_define`，前端不再自己写死任何目录布局（存档根 / 内容根）。

use serde::Serialize;

use crate::games::definition;
use crate::games::era::{self, EraCandidate};

/// `launcher_game_probe({ dir })`：列举目录里的可启动候选。
#[tauri::command]
pub async fn launcher_game_probe(dir: String) -> Result<Vec<EraCandidate>, String> {
    era::probe_candidates(&dir)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownExecutableDto {
    pub id: String,
    pub file: String,
    pub arch: Option<String>,
    pub recommended: bool,
}

/// `GameDefinitionDto`：前端建实例所需的一切（不含任何探测结果）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameDefinitionDto {
    pub id: String,
    pub name: String,
    pub runtime_id: String,
    pub save_roots: Vec<serde_json::Value>,
    pub content_roots: Vec<serde_json::Value>,
    pub executables: Vec<KnownExecutableDto>,
    pub catalog_entry_id: Option<String>,
}

/// `launcher_game_define({ gameId })`：返回游戏定义；未知 or 定义坏掉都是错误，不给默认值。
#[tauri::command]
pub async fn launcher_game_define(game_id: String) -> Result<GameDefinitionDto, String> {
    let def = definition::get(&game_id)?;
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
                }
                value
            })
            .collect()
    };
    Ok(GameDefinitionDto {
        id: def.id.clone(),
        name: def.name.clone(),
        runtime_id: def.runtime.default.clone(),
        save_roots: root_json(&def.layout.save_roots, false),
        content_roots: root_json(&def.layout.content_roots, true),
        executables: def
            .executable
            .known
            .iter()
            .map(|known| KnownExecutableDto {
                id: known.id.clone(),
                file: known.file.clone(),
                arch: known.arch.clone(),
                recommended: known.recommended,
            })
            .collect(),
        catalog_entry_id: def.catalog.as_ref().map(|catalog| catalog.entry_id.clone()),
    })
}
