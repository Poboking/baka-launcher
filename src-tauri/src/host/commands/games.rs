//! 游戏探测命令：把 `games/` 的纯函数包一层 Tauri 形状。
//!
//! 目录必须已经过 `launcher_pick_source_root` 的授权；本命令只读、只枚举，不写盘。

use crate::games::era::{self, EraCandidate};

/// `launcher_game_probe({ dir })`：列举目录里的可启动候选。
#[tauri::command]
pub async fn launcher_game_probe(dir: String) -> Result<Vec<EraCandidate>, String> {
    era::probe_candidates(&dir)
}
