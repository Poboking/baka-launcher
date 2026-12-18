//! 来源助手的发现、内置/下载安装与状态（`DESIGN.md` §21.2）。
//!
//! 两个助手的来路不同：
//! - `baka-mega-helper`（MIT，源码在本仓 `tools/mega-helper/`）：**随主包内置**，编译期嵌入，
//!   首次探测时落盘到 `launcher/helpers/mega/<version>/`，不联网、不弹下载框；
//! - `baka-yunx-bridge`（AGPL-3.0，独立仓库）：不随主包分发，用到时从该仓库的 Release 拉签名包，
//!   验签后装到 `launcher/helpers/yunx/<version>/`。
//! 签名与哈希校验直接复用运行时包那一套（`runtime.json` + `runtime.sig` + 信任公钥表）。

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::LauncherLayout;
use crate::engine::{download, paths, runtime, store, EmitFn, EVENT_HELPER_DOWNLOAD};

pub const MEGA_HELPER: &str = "mega";
pub const YUNX_HELPER: &str = "yunx";
const HELPERS: [&str; 2] = [MEGA_HELPER, YUNX_HELPER];
const INSTALL_FILE: &str = "installed.json";
const INSTALL_SCHEMA_VERSION: u32 = 1;
const HELPER_DIR: &str = "helpers";

/// 内置 MEGA 助手的版本与入口（与 `tools/mega-helper` 的 `helperVersion` 保持一致）。
const MEGA_BUILTIN_VERSION: &str = "0.1.0";
const MEGA_BUILTIN_ENTRY: &str = "baka-mega-helper.exe";
/// MIT 许可的 MEGA 助手二进制；`tools/mega-helper` 纯标准库可复现构建：
/// `cd tools/mega-helper && go build -trimpath -ldflags "-s -w" -o ../../src-tauri/resources/baka-mega-helper.exe .`
const MEGA_BUILTIN_BYTES: &[u8] = include_bytes!("../../../resources/baka-mega-helper.exe");

/// YunX 助手包的发布地址前缀：它有自己的仓库，Release 也归它。
const YUNX_RELEASE_BASE: &str = "https://github.com/Poboking/baka-yunx-bridge/releases/download";
/// 官方分发的助手包：`(id, version, release tag, asset name)`，与运行时包同一官方信任锚。
///
/// 只按固定表取地址：命令面不接受任意 URL（AGENTS §1.5），玩家也不该自己找包。
/// MEGA 内置在可执行文件里，不在此表。
const OFFICIAL_HELPERS: &[(&str, &str, &str, &str)] =
    &[(YUNX_HELPER, "1.3.4", "helper-yunx-1.3.4", "yunx-1.3.4.zip")];
/// 单次下载进度事件的节流间隔（10 Hz，AGENTS §3）。
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);
/// 助手包（~221 MB）的分段并发：比普通安装包的默认 6 段多一倍，单连接限速时更容易跑满带宽。
const HELPER_DOWNLOAD_SEGMENTS: usize = 12;

/// 助手下载状态（`launcher_source_helpers_*` 与 `baka:helper-download` 事件同形）。
///
/// 状态所有权在引擎的进程级表里：对话框关掉、组件卸载都不会中断下载。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HelperDownloadDto {
    pub id: String,
    /// `idle` / `downloading` / `done` / `failed`
    pub state: String,
    pub done: u64,
    pub total: u64,
    pub error: Option<LauncherErrorDto>,
}

impl HelperDownloadDto {
    fn new(id: &str, state: &str) -> Self {
        Self {
            id: id.to_string(),
            state: state.to_string(),
            done: 0,
            total: 0,
            error: None,
        }
    }
}

/// 进程级下载表：key 是 helper id。启动器一次只跑一个实例，不按 layout 分桶。
static DOWNLOADS: Mutex<BTreeMap<String, HelperDownloadDto>> = Mutex::new(BTreeMap::new());

fn downloads_lock() -> MutexGuard<'static, BTreeMap<String, HelperDownloadDto>> {
    DOWNLOADS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelperStatusDto {
    pub id: String,
    /// 只有「入口文件在盘上且版本不低于要求」才为 true；旧版按不可用处理，界面须给安装/更新入口。
    pub available: bool,
    pub version: Option<String>,
    #[serde(default)]
    pub required_version: Option<String>,
    /// `ready` / `missing` / `outdated`（稳定枚举，前端据此门控助手弹窗）。
    pub state: String,
}

/// 每个助手被本机主程序要求的版本；内置 MEGA 固定随主程序版本，YunX 跟随官方包表。
pub fn required_version(id: &str) -> Option<&'static str> {
    if id == MEGA_HELPER {
        return Some(MEGA_BUILTIN_VERSION);
    }
    OFFICIAL_HELPERS
        .iter()
        .find(|(helper_id, _, _, _)| *helper_id == id)
        .map(|(_, version, _, _)| *version)
}

/// 极简点分数字版本比较（`1.3.4` ≥ `1.3.2`）；解析不了按不满足处理，失败关闭。
pub fn version_at_least(installed: &str, required: &str) -> bool {
    fn parts(raw: &str) -> Option<Vec<u64>> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        let mut out = Vec::new();
        for piece in trimmed.split('.') {
            let digits: String = piece.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                return None;
            }
            out.push(digits.parse::<u64>().ok()?);
        }
        (!out.is_empty()).then_some(out)
    }
    let (Some(installed), Some(required)) = (parts(installed), parts(required)) else {
        return false;
    };
    let len = installed.len().max(required.len());
    for index in 0..len {
        let left = installed.get(index).copied().unwrap_or(0);
        let right = required.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperInstallDoc {
    #[serde(default = "default_schema")]
    schema_version: u32,
    id: String,
    version: String,
    /// 入口相对 `helpers/<id>/<version>/` 的路径（posix）。
    entry: String,
    signer: String,
    installed_at: String,
}

fn default_schema() -> u32 {
    INSTALL_SCHEMA_VERSION
}

fn helpers_root(layout: &LauncherLayout) -> PathBuf {
    layout.root().join(HELPER_DIR)
}

fn install_file(layout: &LauncherLayout, id: &str) -> PathBuf {
    helpers_root(layout).join(id).join(INSTALL_FILE)
}

fn read_install(layout: &LauncherLayout, id: &str) -> Option<HelperInstallDoc> {
    let path = install_file(layout, id);
    let text = std::fs::read_to_string(path).ok()?;
    let doc: HelperInstallDoc = serde_json::from_str(&text).ok()?;
    if doc.schema_version > INSTALL_SCHEMA_VERSION || doc.id != id {
        return None;
    }
    Some(doc)
}

/// 已安装（或内置落盘）且入口文件真的在盘上才返回；缺失/损坏都收敛成 None。
/// MEGA 助手缺失时会就地恢复内置二进制，因此永远可用。
pub fn helper_program(layout: &LauncherLayout, id: &str) -> Option<(PathBuf, String)> {
    if let Some(doc) = read_install(layout, id) {
        if paths::valid_component(&doc.version) {
            let root = helpers_root(layout).join(id).join(&doc.version);
            if let Ok(program) = paths::resolve_relative(&root, &doc.entry) {
                if program.is_file() {
                    return Some((program, doc.version));
                }
            }
        }
    }
    materialize_builtin_helper(layout, id)
        .map(|program| (program, MEGA_BUILTIN_VERSION.to_string()))
}

/// 把内置的 MEGA 助手写到 `helpers/mega/<version>/` 并记一条安装记录。
///
/// 只有 `MEGA_HELPER` 有内置包；先写临时文件再改名，避免覆盖正在运行的旧进程时被截断。
fn materialize_builtin_helper(layout: &LauncherLayout, id: &str) -> Option<PathBuf> {
    if id != MEGA_HELPER {
        return None;
    }
    let dir = helpers_root(layout)
        .join(MEGA_HELPER)
        .join(MEGA_BUILTIN_VERSION);
    let program = dir.join(MEGA_BUILTIN_ENTRY);
    if !program.is_file() {
        std::fs::create_dir_all(&dir).ok()?;
        let tmp = dir.join(format!(".{MEGA_BUILTIN_ENTRY}.tmp"));
        std::fs::write(&tmp, MEGA_BUILTIN_BYTES).ok()?;
        if std::fs::rename(&tmp, &program).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
    }
    let doc = HelperInstallDoc {
        schema_version: INSTALL_SCHEMA_VERSION,
        id: MEGA_HELPER.to_string(),
        version: MEGA_BUILTIN_VERSION.to_string(),
        entry: MEGA_BUILTIN_ENTRY.to_string(),
        signer: "builtin".to_string(),
        installed_at: crate::engine::iso_now(),
    };
    let needs_doc = read_install(layout, MEGA_HELPER)
        .map(|existing| {
            existing.version != doc.version
                || existing.entry != doc.entry
                || existing.signer != doc.signer
        })
        .unwrap_or(true);
    if needs_doc {
        let _ = store::write_json(&install_file(layout, MEGA_HELPER), &doc);
    }
    Some(program)
}

pub fn status_of(layout: &LauncherLayout, id: &str) -> HelperStatusDto {
    let required = required_version(id).map(str::to_string);
    match helper_program(layout, id) {
        Some((_, version)) => {
            let ready = required
                .as_deref()
                .is_none_or(|needed| version_at_least(&version, needed));
            HelperStatusDto {
                id: id.to_string(),
                available: ready,
                version: Some(version),
                required_version: required,
                state: if ready { "ready" } else { "outdated" }.to_string(),
            }
        }
        None => HelperStatusDto {
            id: id.to_string(),
            available: false,
            version: None,
            required_version: required,
            state: "missing".to_string(),
        },
    }
}

pub fn statuses(layout: &LauncherLayout) -> Vec<HelperStatusDto> {
    HELPERS.iter().map(|id| status_of(layout, id)).collect()
}

/* ------------------------------ 内置下载 ------------------------------ */

/// 官方助手包的内置下载地址；只认固定表，表外 id（含内置的 mega）一律 `None`。
pub fn official_url(id: &str) -> Option<String> {
    OFFICIAL_HELPERS
        .iter()
        .find(|(helper_id, _, _, _)| *helper_id == id)
        .map(|(_, _, tag, asset)| format!("{YUNX_RELEASE_BASE}/{tag}/{asset}"))
}

/// 确保官方助手可用：已装直接返回；缺失则从内置地址下载 → 验签 → 安装。
///
/// 解耦入口：任何「要用到助手」的流程（对话框、未来的 MEGA 安装 / 网盘登录）都调它，
/// 调用方不关心包从哪来，也不传路径或 URL。注意：阻塞直到装完，界面要后台跑请用
/// [`start_downloads`]。
pub fn ensure_helper(
    layout: &LauncherLayout,
    id: &str,
    cancel: &AtomicBool,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> LauncherResult<HelperStatusDto> {
    let current = status_of(layout, id);
    if current.available {
        return Ok(current);
    }
    if id == MEGA_HELPER {
        // MEGA 随主程序内置，只做本地落盘，不联网；落不下去说明本机目录/权限坏了。
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceHelperUnavailable, "下载助手不可用")
                .detail("内置 MEGA 下载助手无法落盘"),
        );
    }
    let Some((version, _, _)) = OFFICIAL_HELPERS
        .iter()
        .find(|(helper_id, _, _, _)| *helper_id == id)
        .map(|(_, version, tag, asset)| (*version, *tag, *asset))
    else {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "不认识的助手")
                .detail(format!("id={id}")),
        );
    };
    let url = official_url(id).ok_or_else(|| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "不认识的助手").detail(format!("id={id}"))
    })?;
    let root = helpers_root(layout);
    std::fs::create_dir_all(&root).map_err(|err| io_failure("创建助手目录", &root, &err))?;
    let archive = root.join(format!(".official-{id}-{version}.zip"));
    let require_available = |status: HelperStatusDto| -> LauncherResult<HelperStatusDto> {
        if !status.available {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceHelperUnavailable,
                "下载助手版本不匹配",
            )
            .detail(format!(
                "id={id} installed={:?} required={:?}",
                status.version, status.required_version
            )));
        }
        Ok(status)
    };
    // 上次已经下完（验过签）但装到一半失败/进程退出：直接复用本地签名包，不再重下 200 MB。
    if archive.is_file() {
        if crate::engine::runtime::package::verify_archive(layout, &archive).is_ok() {
            let result = install_helper(layout, &archive);
            if result.is_ok() {
                let _ = std::fs::remove_file(&archive);
            }
            return require_available(result?);
        }
        let _ = std::fs::remove_file(&archive);
    }
    let client = crate::engine::install::client()?;
    let outcome = tauri::async_runtime::block_on(download::download_with_segments(
        &client,
        &url,
        &archive,
        None,
        cancel,
        progress,
        HELPER_DOWNLOAD_SEGMENTS,
    ));
    if let Err(err) = outcome {
        let _ = std::fs::remove_file(&archive);
        return Err(err);
    }
    let result = install_helper(layout, &archive);
    if result.is_ok() {
        let _ = std::fs::remove_file(&archive);
    }
    require_available(result?)
}

/// 两个助手的下载状态快照（与 `HELPERS` 同序）；盘上已就绪的直接算 `done`。
pub fn download_states(layout: &LauncherLayout) -> Vec<HelperDownloadDto> {
    let stored = downloads_lock().clone();
    HELPERS
        .iter()
        .map(|id| {
            if status_of(layout, id).available {
                HelperDownloadDto::new(id, "done")
            } else {
                stored
                    .get(*id)
                    .cloned()
                    .unwrap_or_else(|| HelperDownloadDto::new(id, "idle"))
            }
        })
        .collect()
}

fn emit_state(emit: &EmitFn, dto: &HelperDownloadDto) {
    if let Ok(value) = serde_json::to_value(dto) {
        emit(EVENT_HELPER_DOWNLOAD, value);
    }
}

fn write_state(emit: &EmitFn, dto: HelperDownloadDto) {
    downloads_lock().insert(dto.id.clone(), dto.clone());
    emit_state(emit, &dto);
}

/// 确保所有官方助手就位：已装的跳过，缺失/失败的后台线程下载安装，立即返回当前快照。
///
/// 下载的所有者是这张进程级表，不是发起它的界面：关掉对话框、切走页面都会继续，
/// 进度与终态经 `baka:helper-download` 逐条推送（10 Hz 节流）。
pub fn start_downloads(
    layout: &LauncherLayout,
    emit: EmitFn,
    only: Option<&str>,
) -> LauncherResult<Vec<HelperDownloadDto>> {
    if let Some(id) = only {
        if !HELPERS.contains(&id) {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "不认识的助手")
                    .detail(format!("id={id}")),
            );
        }
    }
    for id in HELPERS {
        if only.is_some_and(|wanted| wanted != id) {
            continue;
        }
        if status_of(layout, id).available {
            downloads_lock().insert(id.to_string(), HelperDownloadDto::new(id, "done"));
            continue;
        }
        if id == MEGA_HELPER {
            // 内置助手不需要下载；落盘失败直接报终态，不能让界面永远等 downloading。
            write_state(
                &emit,
                HelperDownloadDto {
                    error: Some(
                        LauncherErrorDto::new(ErrorCode::SourceHelperUnavailable, "下载助手不可用")
                            .detail("内置 MEGA 下载助手无法落盘"),
                    ),
                    ..HelperDownloadDto::new(id, "failed")
                },
            );
            continue;
        }
        {
            let mut map = downloads_lock();
            if map.get(id).is_some_and(|dto| dto.state == "downloading") {
                continue;
            }
            map.insert(id.to_string(), HelperDownloadDto::new(id, "downloading"));
        }
        emit_state(&emit, &HelperDownloadDto::new(id, "downloading"));
        let worker_layout = layout.clone();
        let worker_emit = emit.clone();
        let worker_id = id.to_string();
        if let Err(err) = std::thread::Builder::new()
            .name(format!("baka-helper-{id}"))
            .spawn(move || run_download(worker_layout, worker_emit, worker_id))
        {
            write_state(
                &emit,
                HelperDownloadDto {
                    error: Some(internal("启动助手下载失败").detail(err.to_string())),
                    ..HelperDownloadDto::new(id, "failed")
                },
            );
        }
    }
    Ok(download_states(layout))
}

fn run_download(layout: LauncherLayout, emit: EmitFn, id: String) {
    let last_emit: Mutex<Option<Instant>> = Mutex::new(None);
    let progress = |done: u64, total: u64| {
        let dto = HelperDownloadDto {
            id: id.clone(),
            state: "downloading".to_string(),
            done,
            total,
            error: None,
        };
        downloads_lock().insert(id.clone(), dto.clone());
        let mut last = last_emit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let due = last.is_none_or(|at| at.elapsed() >= PROGRESS_EMIT_INTERVAL);
        if due {
            *last = Some(Instant::now());
            drop(last);
            emit_state(&emit, &dto);
        }
    };
    let cancel = AtomicBool::new(false);
    let terminal = match ensure_helper(&layout, &id, &cancel, &progress) {
        Ok(status) if status.available => HelperDownloadDto::new(&id, "done"),
        Ok(status) => HelperDownloadDto {
            error: Some(
                LauncherErrorDto::new(ErrorCode::SourceHelperUnavailable, "下载助手版本不匹配")
                    .detail(format!("id={id} version={:?}", status.version)),
            ),
            ..HelperDownloadDto::new(&id, "failed")
        },
        Err(err) => HelperDownloadDto {
            error: Some(err),
            ..HelperDownloadDto::new(&id, "failed")
        },
    };
    write_state(&emit, terminal);
}

/// 安装签名助手包。校验不过（未签名/未知助手/哈希不符/路径逃逸）一律不落盘。
pub fn install_helper(
    layout: &LauncherLayout,
    archive_path: &Path,
) -> LauncherResult<HelperStatusDto> {
    let (package, signer) = runtime::package::verify_archive(layout, archive_path)?;
    if !HELPERS.contains(&package.id.as_str()) {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "不认识的助手包")
                .detail(format!("id={}", package.id)),
        );
    }
    if package.kind != "exe" {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包类型必须是 exe")
                .detail(format!("kind={}", package.kind)),
        );
    }
    if !package.entry.to_ascii_lowercase().ends_with(".exe") {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手入口必须是 .exe")
                .detail(package.entry.clone()),
        );
    }

    let root = helpers_root(layout).join(&package.id);
    std::fs::create_dir_all(&root).map_err(|err| io_failure("创建助手目录", &root, &err))?;
    let target = root.join(&package.version);
    let staging = root.join(format!(".staging-{}-{}", package.id, package.version));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|err| io_failure("清理助手暂存", &staging, &err))?;
    }
    std::fs::create_dir_all(&staging).map_err(|err| io_failure("创建助手暂存", &staging, &err))?;

    let outcome = (|| -> LauncherResult<()> {
        let file = std::fs::File::open(archive_path)
            .map_err(|err| io_failure("打开助手包", archive_path, &err))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|err| {
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包不是有效的 ZIP")
                .detail(err.to_string())
        })?;
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).map_err(|err| {
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包条目不可读")
                    .detail(err.to_string())
            })?;
            let Some(name) = entry.enclosed_name() else {
                return Err(
                    LauncherErrorDto::new(ErrorCode::PathEscape, "助手包里有逃逸条目")
                        .detail(entry.name().to_string()),
                );
            };
            let relative = name.to_string_lossy().replace('\\', "/");
            if relative.ends_with('/')
                || relative == crate::core::runtime_pkg::MANIFEST_NAME
                || relative == crate::core::runtime_pkg::SIGNATURE_NAME
            {
                continue;
            }
            let target = paths::resolve_relative(&staging, &relative)?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| io_failure("创建助手子目录", parent, &err))?;
            }
            let mut bytes = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut bytes).map_err(|err| {
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包条目读取失败")
                    .detail(format!("{relative}：{err}"))
            })?;
            store::atomic_write(&target, &bytes)?;
        }
        let entry_path = paths::resolve_relative(&staging, package.entry_relative())?;
        if !entry_path.is_file() {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手入口文件没有落盘")
                    .detail(entry_path.display().to_string()),
            );
        }
        if target.exists() {
            std::fs::remove_dir_all(&target)
                .map_err(|err| io_failure("替换旧助手版本", &target, &err))?;
        }
        std::fs::rename(&staging, &target)
            .map_err(|err| io_failure("提交助手版本", &target, &err))?;
        Ok(())
    })();

    if let Err(err) = outcome {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }

    let doc = HelperInstallDoc {
        schema_version: INSTALL_SCHEMA_VERSION,
        id: package.id.clone(),
        version: package.version.clone(),
        entry: package.entry.clone(),
        signer,
        installed_at: crate::engine::iso_now(),
    };
    store::write_json(&install_file(layout, &package.id), &doc)?;
    Ok(status_of(layout, &package.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：yunx 地址指错仓库/tag/asset，或表外 id 也能拼出地址——玩家点下载只能拿到 404 或别的包。
    #[test]
    fn official_helper_urls_come_only_from_fixed_table() {
        assert_eq!(official_url(MEGA_HELPER), None);
        assert_eq!(
            official_url(YUNX_HELPER).as_deref(),
            Some("https://github.com/Poboking/baka-yunx-bridge/releases/download/helper-yunx-1.3.4/yunx-1.3.4.zip")
        );
        assert_eq!(official_url("../evil"), None);
        assert_eq!(official_url("https://example.com/a.zip"), None);
    }

    // 风险：内置 MEGA 助手没落盘或版本记录不对，状态页永远显示缺失、MEGA 来源全链不可用。
    #[test]
    fn builtin_mega_helper_materializes_without_network() {
        let dir = std::env::temp_dir().join(format!("baka-helper-builtin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();

        let (program, version) = helper_program(&layout, MEGA_HELPER).expect("内置 mega 必须可用");
        assert_eq!(version, MEGA_BUILTIN_VERSION);
        assert!(program.is_file());
        assert_eq!(
            std::fs::metadata(&program).unwrap().len(),
            MEGA_BUILTIN_BYTES.len() as u64
        );
        assert!(status_of(&layout, MEGA_HELPER).available);
        // 不联网的 yunx 仍按缺失处理。
        assert!(!status_of(&layout, YUNX_HELPER).available);
        assert!(official_url(YUNX_HELPER).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：未登记公钥的助手包被直接装进可执行目录，等于绕过签名闸放任意 exe 运行。
    #[test]
    fn unsigned_helper_package_is_refused() {
        let dir = std::env::temp_dir().join(format!("baka-helper-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();

        // 最小 ZIP：只有 runtime.json / runtime.sig，签名是假的、也没有公钥登记。
        let archive = dir.join("helper.zip");
        let file = std::fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("runtime.json", options).unwrap();
        std::io::Write::write_all(
            &mut zip,
            br#"{"schemaVersion":1,"id":"mega","version":"0.1.0","kind":"exe","entry":"baka-mega-helper.exe","files":[]}"#,
        )
        .unwrap();
        zip.start_file("runtime.sig", options).unwrap();
        std::io::Write::write_all(&mut zip, b"00").unwrap();
        zip.finish().unwrap();

        let err = install_helper(&layout, &archive).expect_err("无公钥必须拒");
        assert!(
            matches!(
                err.code.as_str(),
                "LAUNCHER_TRUST_REQUIRED" | "LAUNCHER_ARCHIVE_INVALID"
            ),
            "{}",
            err.code
        );
        // mega 已随主包内置：状态可用，且安装记录必须仍是内置那份；未签名包不能顶掉它。
        assert!(status_of(&layout, MEGA_HELPER).available);
        assert_eq!(
            read_install(&layout, MEGA_HELPER).map(|doc| doc.signer),
            Some("builtin".to_string())
        );
        assert!(!status_of(&layout, YUNX_HELPER).available);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：盘上装着旧版助手仍被判 ready，玩家点安装永远等不到，也不弹升级入口。
    #[test]
    fn outdated_installed_helper_reports_outdated_and_not_downloaded() {
        let dir = std::env::temp_dir().join(format!("baka-helper-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();
        let old = helpers_root(&layout).join(YUNX_HELPER).join("1.0.0");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("yunx.exe"), b"MZfake").unwrap();
        let doc = HelperInstallDoc {
            schema_version: INSTALL_SCHEMA_VERSION,
            id: YUNX_HELPER.to_string(),
            version: "1.0.0".to_string(),
            entry: "yunx.exe".to_string(),
            signer: "test".to_string(),
            installed_at: "2026-01-01T00:00:00Z".to_string(),
        };
        store::write_json(&install_file(&layout, YUNX_HELPER), &doc).unwrap();

        let status = status_of(&layout, YUNX_HELPER);
        assert!(!status.available);
        assert_eq!(status.state, "outdated");
        assert_eq!(status.version.as_deref(), Some("1.0.0"));
        assert_eq!(status.required_version.as_deref(), Some("1.3.4"));
        assert!(version_at_least("1.3.4", "1.3.4"));
        assert!(version_at_least("1.4", "1.3.4"));
        assert!(!version_at_least("1.3.3", "1.3.4"));
        assert!(!version_at_least("garbage", "1.3.4"));

        let state = download_states(&layout)
            .into_iter()
            .find(|dto| dto.id == YUNX_HELPER)
            .unwrap();
        assert_eq!(state.state, "idle", "旧版不能算 done");
        // 未知助手 id 必须直接拒绝，不能静默成功让界面空等。
        assert!(start_downloads(&layout, std::sync::Arc::new(|_, _| {}), Some("../evil")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：无法下载助手时，启动下载后状态永不终结（卡在 downloading）。
    #[test]
    fn unsupported_helper_download_does_not_stay_downloading() {
        let dir = std::env::temp_dir().join(format!("baka-helper-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();
        let err = start_downloads(
            &layout,
            std::sync::Arc::new(|_, _| {}),
            Some("unknown-helper"),
        )
        .expect_err("未知助手必须拒绝");
        assert_eq!(err.code, "LAUNCHER_ARCHIVE_INVALID");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
