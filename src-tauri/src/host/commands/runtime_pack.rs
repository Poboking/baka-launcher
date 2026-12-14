//! 内置运行时包（通用 Emuera + AA 字体）的玩家可见状态与手动刷新命令面。
//!
//! 命令实体必须落在 `host::commands` 模块内（`generate_handler!` 生成的 `__cmd__*`
//! 无法经 `pub use` 转发）。状态投影与刷新语义都在 `engine::runtime_pack`，这里只做搬运。
//! 命令不接受任何路径参数：落点全部由 `LauncherLayout` 拼。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use tauri::State;

use crate::core::error::LauncherResult;
use crate::engine::runtime_pack::{self, RuntimePackStatusDto};
use crate::engine::LauncherHost;

use super::block;

type HostState<'a> = State<'a, Arc<LauncherHost>>;

/// 当前生效引擎/字体版本、可更新判定、上次检查时间与信任锚状态。纯本地只读，不联网。
#[tauri::command]
pub async fn launcher_runtime_pack_state(
    state: HostState<'_>,
) -> LauncherResult<RuntimePackStatusDto> {
    let host = state.inner().clone();
    block("launcher_runtime_pack_state", move || {
        Ok(runtime_pack::pack_status(&host.layout))
    })
    .await
}

/// 玩家手动刷新运行时包清单：默认绕过 6h TTL 强制联网拉取并验签，返回刷新后的状态。
///
/// 无信任锚时引擎层返回 `Ok(NoTrustAnchor)`，这里照常回状态（前端显示「未配置更新源」），
/// 不把它当错误；网络 / 验签失败走既有错误码，前端按 code 取玩家文案。
#[tauri::command]
pub async fn launcher_runtime_pack_refresh(
    state: HostState<'_>,
    force: Option<bool>,
) -> LauncherResult<RuntimePackStatusDto> {
    let host = state.inner().clone();
    block("launcher_runtime_pack_refresh", move || {
        let cancel = AtomicBool::new(false);
        // 玩家手动点「刷新」默认绕过 TTL；显式传 false 时仍走节流。
        let force = force.unwrap_or(true);
        runtime_pack::refresh_if_due(&host.layout, &cancel, force)?;
        Ok(runtime_pack::pack_status(&host.layout))
    })
    .await
}
