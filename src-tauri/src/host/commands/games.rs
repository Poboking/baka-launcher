//! 游戏探测与定义命令：只做参数搬运，规则全在 `GameCatalog` 后面。
//!
//! 目录必须已经过 `launcher_pick_source_root` 的授权；这两个命令都只读，不写盘。
//! 有了 `launcher_game_define`，前端不再自己写死任何目录布局（存档根 / 内容根）。
//!
//! 端口层返回 `String` 是给引擎内部用的排障串；命令边界必须包成 `LauncherErrorDto`，
//! 否则 Tauri 会把裸字符串当拒绝值，前端 `toError` 拿不到稳定 `code`，原始串会直接上主行。

use tauri::State;

use super::block;
use crate::core::error::{internal, LauncherResult};
use crate::core::ports::games::{GameCandidate, GameDefinitionView};
use crate::engine::LauncherHost;

/// `launcher_game_probe({ dir })`：列举目录里的可启动候选。
///
/// 探测会读盘（必要时还要读 exe 内容取证），放到阻塞线程池，别把 IPC 线程钉住。
#[tauri::command]
pub async fn launcher_game_probe(
    state: State<'_, std::sync::Arc<LauncherHost>>,
    dir: String,
) -> LauncherResult<Vec<GameCandidate>> {
    let host = state.inner().clone();
    block("launcher_game_probe", move || {
        host.games
            .probe(&dir)
            .map_err(|e| internal("游戏探测失败").detail(e))
    })
    .await
}

/// `launcher_game_define({ gameId })`：返回游戏定义；未知 or 定义坏掉都是错误，不给默认值。
/// 只读内存里的定义，不涉及磁盘。
#[tauri::command]
pub async fn launcher_game_define(
    state: State<'_, std::sync::Arc<LauncherHost>>,
    game_id: String,
) -> LauncherResult<GameDefinitionView> {
    state
        .games
        .definition(&game_id)
        .map_err(|e| internal("游戏定义读取失败").detail(e))
}
