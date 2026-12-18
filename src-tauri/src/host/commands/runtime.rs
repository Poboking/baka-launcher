//! 运行时包命令面（`DESIGN.md` §9.3）：列表 / 安装 / 卸载 / 探测 / 公钥。
//!
//! 形状纪律：
//! - 安装由命令内原生对话框选包，选文件与安装同一命令完成，前端不持有路径（AGENTS §1.5）；
//! - 公钥添加一次长期有效，之后的包自动校验，不逐包弹信任框；
//! - 运行时目录落点全部由 `LauncherLayout::runtime_dir` 拼，命令不接受任何落点参数。

use std::path::Path;

use tauri::State;

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::runtime::package::{self, InstalledRuntimeDto, TrustedKeyDto};
use crate::engine::LauncherHost;

use super::block;

type HostState<'a> = State<'a, std::sync::Arc<LauncherHost>>;

/// 玩家在本机缺系统运行时（.NET）时，唯一能自己去补的地方。
///
/// 命令面只认白名单 id，**不接受任意 URL**：一个能打开任意地址的命令，等于把
/// 「让玩家在我们的窗口里点开一个没审过的站点」这条面装进启动器（§1.5 的同一条道理）。
const RUNTIME_DOWNLOADS: &[(&str, &str)] = &[
    (
        "dotnet-desktop",
        "https://dotnet.microsoft.com/zh-cn/download/dotnet",
    ),
    // CLR 2 的 era 引擎要的是 Windows 可选功能「.NET Framework 3.5」，不是 .NET 8 桌面运行时。
    (
        "dotnet-framework35",
        "https://learn.microsoft.com/zh-cn/dotnet/framework/install/dotnet-35-windows",
    ),
    // CLR 4 的引擎理论上 Win10/11 自带 4.8；真缺 4.x 时也不能把人带到 .NET 8 下载页。
    (
        "dotnet-framework4",
        "https://dotnet.microsoft.com/zh-cn/download/dotnet-framework",
    ),
];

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
) -> LauncherResult<Option<InstalledRuntimeDto>> {
    // 本地运行时包只能由原生对话框选入：选文件与安装在同一命令内完成，
    // 前端拿不到任意路径入口（AGENTS §1.5）。玩家取消选择时返回 None。
    let Some(picked) = rfd::AsyncFileDialog::new()
        .set_title("选择本地运行时包")
        .add_filter("ZIP 压缩包", &["zip"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };
    let archive_path = picked.path().to_path_buf();
    let host = state.inner().clone();
    let dto = block("launcher_runtime_install", move || {
        let dto = package::install(&host.layout, &archive_path)?;
        // 专用驱动（EraElectron）要在通用外部运行时驱动登记之后覆盖上去。
        crate::games::register_installed_drivers(&host.layout);
        Ok::<_, crate::core::error::LauncherErrorDto>(dto)
    })
    .await?;
    Ok(Some(dto))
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
