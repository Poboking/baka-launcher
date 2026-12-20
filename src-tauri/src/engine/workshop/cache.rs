//! 工坊缓存布局：`launcher/workshop/cache/<source>/{index.json,index.sig}` 与 `…/git/`。
//!
//! 落点由工坊这一层决定并传给传输层（`engine::fetch`），传输层不认识这个布局。

use std::path::PathBuf;

use crate::core::error::LauncherResult;
use crate::engine::paths::LauncherLayout;

pub(crate) const WORK_DIR: &str = "git";

pub(crate) fn worktree_dir(layout: &LauncherLayout, source_id: &str) -> LauncherResult<PathBuf> {
    Ok(layout.workshop_cache_dir(source_id)?.join(WORK_DIR))
}
