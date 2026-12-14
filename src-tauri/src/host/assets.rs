//! 前端资源热更的 Tauri 适配层：`baka://` 自定义协议与命令面。
//!
//! 协议只负责把生效版本目录里的文件按 MIME 返回；选版本、兜底、验签、
//! 安装与回滚都在 [`crate::engine::assets`]，宿主不做资源业务判断。

use std::sync::Arc;

use tauri::{Manager, State, UriSchemeContext};

use crate::core::error::{internal, LauncherResult};
use crate::engine::assets::{self, AssetsState, InstallReport};
use crate::engine::LauncherHost;

/// 注册 `baka://` 协议。Windows 下自定义协议实际源为 `http://baka.localhost`
/// （与内置 `asset:` 协议同形），wry 会把请求 URI 还原为 `baka://` 形态交给本处理器。
pub fn handle_protocol(
    ctx: UriSchemeContext<'_, tauri::Wry>,
    request: tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    let app = ctx.app_handle();
    let Some(host) = app.try_state::<Arc<LauncherHost>>() else {
        return protocol_error(500, "host not ready");
    };
    let root = host.layout.root();
    let active = assets::resolve_active(root);
    if active.source != "hot" {
        // 窗口在内嵌模式下不应发起 baka 请求；真发生了也只给 404，不回读数据根外文件。
        return protocol_error(404, "no hot assets");
    }
    let Some(dir) = active.dir.as_deref() else {
        return protocol_error(404, "no active asset dir");
    };
    let uri_path = request.uri().path().to_string();
    let Some(file) = assets::resolve_protocol_file(dir, &uri_path) else {
        return protocol_error(404, "asset not found");
    };
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(_) => return protocol_error(404, "asset read failed"),
    };

    let mut builder = tauri::http::Response::builder()
        .status(200)
        .header("content-type", assets::mime_for(&file));
    // 自定义协议响应不经 Tauri 的 CSP 注入，这里把 tauri.conf.json 的策略原样带上，
    // 保证热更源文档与内嵌源受同一套 CSP 约束。
    if let Some(csp) = app.config().app.security.csp.as_ref() {
        builder = builder.header("content-security-policy", csp.to_string());
    }
    builder
        .body(bytes)
        .unwrap_or_else(|_| protocol_error(500, "response build failed"))
}

fn protocol_error(status: u16, message: &str) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .body(message.as_bytes().to_vec())
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}

#[tauri::command]
pub async fn launcher_assets_state(
    state: State<'_, Arc<LauncherHost>>,
) -> LauncherResult<AssetsState> {
    let root = state.inner().layout.root().to_path_buf();
    let result = tauri::async_runtime::spawn_blocking(move || Ok(assets::state(&root)))
        .await
        .map_err(|e| internal("读取前端资源状态失败").detail(e.to_string()))?;
    result
}

#[tauri::command]
pub async fn launcher_assets_apply(
    state: State<'_, Arc<LauncherHost>>,
    package_path: String,
) -> LauncherResult<InstallReport> {
    let root = state.inner().layout.root().to_path_buf();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let keys = assets::load_trusted_keys(&root)?;
        assets::install_package(&root, std::path::Path::new(&package_path), &keys)
    })
    .await
    .map_err(|e| internal("安装前端资源失败").detail(e.to_string()))?;
    result
}

#[tauri::command]
pub async fn launcher_assets_rollback(
    state: State<'_, Arc<LauncherHost>>,
) -> LauncherResult<AssetsState> {
    let root = state.inner().layout.root().to_path_buf();
    let result = tauri::async_runtime::spawn_blocking(move || assets::rollback(&root))
        .await
        .map_err(|e| internal("回滚前端资源失败").detail(e.to_string()))?;
    result
}
