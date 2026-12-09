//! 游戏探测与定义命令：只做参数搬运，规则全在 `GameCatalog` 后面。
//!
//! 目录必须已经过 `launcher_pick_source_root` 的授权；这两个命令都只读，不写盘。
//! 有了 `launcher_game_define`，前端不再自己写死任何目录布局（存档根 / 内容根）。

use tauri::State;

use crate::core::ports::games::{GameCandidate, GameDefinitionView};
use crate::engine::LauncherHost;

/// `launcher_game_probe({ dir })`：列举目录里的可启动候选。
#[tauri::command]
pub async fn launcher_game_probe(
    state: State<'_, std::sync::Arc<LauncherHost>>,
    dir: String,
) -> Result<Vec<GameCandidate>, String> {
    state.games.probe(&dir)
}

/// `launcher_game_define({ gameId })`：返回游戏定义；未知 or 定义坏掉都是错误，不给默认值。
#[tauri::command]
pub async fn launcher_game_define(
    state: State<'_, std::sync::Arc<LauncherHost>>,
    game_id: String,
) -> Result<GameDefinitionView, String> {
    state.games.definition(&game_id)
}
