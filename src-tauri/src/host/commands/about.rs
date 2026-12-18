//! 关于卡数据命令：GitHub Star 数。只读远端页面，不落盘、不触发写。

use crate::core::error::LauncherResult;
use crate::engine::about::{self, RepoStarsDto};

#[tauri::command]
pub async fn launcher_repo_stars() -> LauncherResult<RepoStarsDto> {
    about::fetch_repo_stars().await
}
