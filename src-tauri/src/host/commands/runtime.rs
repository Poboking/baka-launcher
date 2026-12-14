//! 运行时包命令面（`DESIGN.md` §9.3）：列表 / 安装 / 卸载 / 探测 / 公钥。
//!
//! 形状纪律：
//! - 安装只接受**本机绝对路径**（用户在原生对话框里选中的包），命令内不拼落点；
//! - 公钥添加一次长期有效，之后的包自动校验，不逐包弹信任框；
//! - 运行时目录落点全部由 `LauncherLayout::runtime_dir` 拼，命令不接受任何落点参数。

use std::path::{Path, PathBuf};

use tauri::State;

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::runtime::package::{self, InstalledRuntimeDto, TrustedKeyDto};
use crate::engine::LauncherHost;

use super::block;

type HostState<'a> = State<'a, std::sync::Arc<LauncherHost>>;

fn archive_argument(raw: &str) -> LauncherResult<PathBuf> {
    let path = PathBuf::from(raw);
    if !path.is_absolute() || raw.contains('\0') {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包必须选本机文件")
                .detail(raw.to_string()),
        );
    }
    if !path.is_file() {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "运行时包不存在").detail(raw.to_string()),
        );
    }
    Ok(path)
}

/// 玩家在本机缺系统运行时（.NET）时，唯一能自己去补的地方。
///
/// 命令面只认白名单 id，**不接受任意 URL**：一个能打开任意地址的命令，等于把
/// 「让玩家在我们的窗口里点开一个没审过的站点」这条面装进启动器（§1.5 的同一条道理）。
const RUNTIME_DOWNLOADS: &[(&str, &str)] = &[(
    "dotnet-desktop",
    "https://dotnet.microsoft.com/zh-cn/download/dotnet/8.0",
)];

#[tauri::command]
pub async fn launcher_runtime_download(
    app: tauri::AppHandle,
    which: String,
) -> LauncherResult<()> {
    let url = RUNTIME_DOWNLOADS
        .iter()
        .find(|(id, _)| *id == which)
        .map(|(_, url)| *url)
        .ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::RuntimeMissing, "没有这个运行时的下载页")
                .detail(format!("which={which}"))
        })?;
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|err| {
            LauncherErrorDto::new(ErrorCode::RuntimeMissing, "打不开浏览器")
                .detail(err.to_string())
        })
}

#[tauri::command]
pub async fn launcher_runtime_list(state: HostState<'_>) -> LauncherResult<Vec<InstalledRuntimeDto>> {
    let host = state.inner().clone();
    block("launcher_runtime_list", move || {
        Ok(package::list(&host.layout))
    })
    .await
}

#[tauri::command]
pub async fn launcher_runtime_probe(
    state: HostState<'_>,
    runtime_id: String,
    version: String,
) -> LauncherResult<InstalledRuntimeDto> {
    let host = state.inner().clone();
    block("launcher_runtime_probe", move || {
        package::probe(&host.layout, &runtime_id, &version)
    })
    .await
}

#[tauri::command]
pub async fn launcher_runtime_install(
    state: HostState<'_>,
    archive_path: String,
) -> LauncherResult<InstalledRuntimeDto> {
    let host = state.inner().clone();
    block("launcher_runtime_install", move || {
        let archive = archive_argument(&archive_path)?;
        package::install(&host.layout, &archive)
    })
    .await
}

#[tauri::command]
pub async fn launcher_runtime_remove(
    state: HostState<'_>,
    runtime_id: String,
    version: String,
) -> LauncherResult<()> {
    let host = state.inner().clone();
    block("launcher_runtime_remove", move || {
        package::remove(&host.layout, &runtime_id, &version)
    })
    .await
}

#[tauri::command]
pub async fn launcher_runtime_keys(state: HostState<'_>) -> LauncherResult<Vec<TrustedKeyDto>> {
    let host = state.inner().clone();
    block("launcher_runtime_keys", move || {
        package::trusted_keys(&host.layout)
    })
    .await
}

#[tauri::command]
pub async fn launcher_runtime_add_key(
    state: HostState<'_>,
    public_key: String,
) -> LauncherResult<TrustedKeyDto> {
    let host = state.inner().clone();
    block("launcher_runtime_add_key", move || {
        package::add_trusted_key(&host.layout, &public_key)
    })
    .await
}

/// 内部复用：判断"这个路径是不是运行时包"（给未来的拖放入口用，不做盘上探测）。
#[allow(dead_code)]
pub(crate) fn looks_like_runtime_archive(path: &Path) -> bool {
    path.extension()
        .map(|ext| ext.eq_ignore_ascii_case("zip"))
        .unwrap_or(false)
}
