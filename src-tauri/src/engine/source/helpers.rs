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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::runtime_pkg::{MANIFEST_NAME, SIGNATURE_NAME};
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
    &[(YUNX_HELPER, "1.3.7", "helper-yunx-1.3.7", "yunx-1.3.7.zip")];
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
    /// `idle` / `downloading` / `done` / `failed` / `cancelled`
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
/// 正在跑的下载线程各自的取消开关；取消命令只置位并发布终态，线程自己收尾清表。
static DOWNLOAD_CANCELS: Mutex<BTreeMap<String, Arc<AtomicBool>>> = Mutex::new(BTreeMap::new());

fn downloads_lock() -> MutexGuard<'static, BTreeMap<String, HelperDownloadDto>> {
    DOWNLOADS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn cancels_lock() -> MutexGuard<'static, BTreeMap<String, Arc<AtomicBool>>> {
    DOWNLOAD_CANCELS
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

/// 极简点分数字版本比较（`1.3.5` ≥ `1.3.2`）；解析不了按不满足处理，失败关闭。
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

/// 入口不仅要在盘上，还要像一个完整的 Windows PE（非空且带 `MZ` 头）：
/// 0 字节、截断下载或误写成文本的“入口”都必须按损坏处理，不能报 ready 让后续 spawn 必炸。
fn valid_exe_entry(program: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(program) else {
        return false;
    };
    if !meta.is_file() || meta.len() < 2 {
        return false;
    }
    let mut head = [0u8; 2];
    let Ok(mut file) = std::fs::File::open(program) else {
        return false;
    };
    file.read_exact(&mut head).is_ok() && &head == b"MZ"
}

/// 进程级安装闸：两个入口同时触发安装时串行提交，避免互删对方的 staging / 备份。
static INSTALL_LOCK: Mutex<()> = Mutex::new(());

/// 云析助手包把 jlink 裁剪运行时一起带着走（`runtime\bin\server\jvm.dll` + 依赖 DLL），
/// 自研启动器在本进程里直接 `LoadLibrary(内置 jvm.dll)`，**不经过 PATH / JAVA_HOME / java.exe**。
/// 这些是运行的最低文件集合：缺任何一个都不该报 ready，否则玩家只会看到启动失败。
const YUNX_REQUIRED_RUNTIME: [&str; 10] = [
    "runtime/bin/server/jvm.dll",
    "runtime/bin/java.dll",
    "runtime/bin/msvcp140.dll",
    "runtime/bin/vcruntime140.dll",
    "runtime/bin/vcruntime140_1.dll",
    "runtime/bin/ucrtbase.dll",
    "runtime/lib/modules",
    "runtime/release",
    "app/YunX-Desktop.cfg",
    "app/desktop.jar",
];
/// 读盘自检时做完整哈希的关键载荷（约 48 MB）：入口、自带 JVM、CRT、模块与主 jar。
/// 全包 245 MB 每次状态查询都哈希太重；其余清单文件用「存在 + 大小」快速核对，
/// 安装时已经逐一核过 SHA-256。
const YUNX_CRITICAL_HASHED: [&str; 11] = [
    "YunX-Desktop.exe",
    "runtime/bin/server/jvm.dll",
    "runtime/bin/java.dll",
    "runtime/bin/msvcp140.dll",
    "runtime/bin/vcruntime140.dll",
    "runtime/bin/vcruntime140_1.dll",
    "runtime/bin/ucrtbase.dll",
    "runtime/lib/modules",
    "runtime/release",
    "app/YunX-Desktop.cfg",
    "app/desktop.jar",
];
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 4096;

fn builtin_mega_intact(program: &Path) -> bool {
    std::fs::metadata(program)
        .map(|meta| meta.is_file() && meta.len() == MEGA_BUILTIN_BYTES.len() as u64)
        .unwrap_or(false)
        && valid_exe_entry(program)
}

/// 云析自带运行时的静态自检：PE 架构一致且本机可跑 + 关键文件非空 + `release` 声明了
/// `java.base` 模块，足以挡住「只留了个 exe / JRE 被删或截断 / 32 位错包」的情况。
fn yunx_runtime_intact(root: &Path, entry_path: &Path) -> bool {
    let Some(entry_image) = crate::platform::pe::inspect(entry_path) else {
        return false;
    };
    if !entry_image.runnable_on_host() {
        return false;
    }
    let Ok(jvm_path) = paths::resolve_relative(root, "runtime/bin/server/jvm.dll") else {
        return false;
    };
    let Some(jvm_image) = crate::platform::pe::inspect(&jvm_path) else {
        return false;
    };
    // 启动器进程按 x64 编译并直接 LoadLibrary(jvm.dll)：两者机器位不一致（例如 x86 JRE）必然起不来。
    if jvm_image.machine != entry_image.machine || !jvm_image.runnable_on_host() {
        return false;
    }
    for relative in YUNX_REQUIRED_RUNTIME {
        let Ok(path) = paths::resolve_relative(root, relative) else {
            return false;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            return false;
        };
        if !meta.is_file() || meta.len() == 0 {
            return false;
        }
    }
    let Ok(release) = std::fs::read_to_string(root.join("runtime").join("release")) else {
        return false;
    };
    let has_version = release.lines().any(|line| {
        line.trim_start()
            .strip_prefix("JAVA_VERSION=")
            .is_some_and(|value| !value.trim_matches('"').trim().is_empty())
    });
    let has_modules = release.lines().any(|line| {
        line.trim_start()
            .strip_prefix("MODULES=")
            .is_some_and(|value| {
                value
                    .split_whitespace()
                    .any(|item| item.trim_matches('"') == "java.base")
            })
    });
    let cfg =
        std::fs::read_to_string(root.join("app").join("YunX-Desktop.cfg")).unwrap_or_default();
    let jar_ok = std::fs::File::open(root.join("app").join("desktop.jar"))
        .ok()
        .and_then(|mut file| {
            let mut head = [0u8; 2];
            file.read_exact(&mut head).ok().map(|_| head == *b"PK")
        })
        .unwrap_or(false);
    has_version && has_modules && cfg.contains("app.mainclass=") && jar_ok
}

/// 带签名清单的安装：清单签名必须仍是官方/已登记公钥签的，所有文件大小与清单一致，
/// 关键载荷重新哈希；任何一项不符都按损坏处理，让门控重新安装而不是报 ready 后启动炸。
fn yunx_manifest_install_intact(
    layout: &LauncherLayout,
    root: &Path,
    entry_path: &Path,
    version: &str,
    entry_rel: &str,
) -> bool {
    let Ok(manifest_bytes) = std::fs::read(root.join(MANIFEST_NAME)) else {
        return false;
    };
    let Ok(signature_text) = std::fs::read_to_string(root.join(SIGNATURE_NAME)) else {
        return false;
    };
    let Ok((package, _signer)) =
        runtime::package::verify_manifest_bytes(layout, &manifest_bytes, &signature_text)
    else {
        return false;
    };
    if package.id != YUNX_HELPER
        || package.version != version
        || package.kind != "exe"
        || package.entry != entry_rel
    {
        return false;
    }
    for file in &package.files {
        let Ok(path) = paths::resolve_relative(root, &file.path) else {
            return false;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            return false;
        };
        if !meta.is_file() || meta.len() != file.size {
            return false;
        }
    }
    for relative in YUNX_CRITICAL_HASHED {
        let Some(expected) = package.files.iter().find(|file| file.path == relative) else {
            return false;
        };
        let Ok(path) = paths::resolve_relative(root, relative) else {
            return false;
        };
        let Ok(digest) = crate::engine::trust::sha256_file(&path) else {
            return false;
        };
        if !digest.sha256.eq_ignore_ascii_case(&expected.sha256) {
            return false;
        }
    }
    yunx_runtime_intact(root, entry_path)
}

/// 已装 YunX 助手是否真的可用：入口 PE + 内置 JRE；有签名清单时按清单严格核，
/// 早期安装（清单尚未随包落盘）按关键文件结构核，不要求老用户为升级校验重下 221 MB。
fn valid_yunx_install(
    layout: &LauncherLayout,
    root: &Path,
    version: &str,
    entry_rel: &str,
) -> bool {
    let Ok(entry_path) = paths::resolve_relative(root, entry_rel) else {
        return false;
    };
    if !valid_exe_entry(&entry_path) {
        return false;
    }
    let manifest_present = root.join(MANIFEST_NAME).exists() || root.join(SIGNATURE_NAME).exists();
    if manifest_present {
        return yunx_manifest_install_intact(layout, root, &entry_path, version, entry_rel);
    }
    yunx_runtime_intact(root, &entry_path)
}

/// 已安装（或内置落盘）且入口文件真的在盘上才返回；缺失/损坏都收敛成 None。
/// MEGA 助手缺失或损坏时会就地恢复内置二进制，因此永远可用。
pub fn helper_program(layout: &LauncherLayout, id: &str) -> Option<(PathBuf, String)> {
    if id == MEGA_HELPER {
        // MEGA 只有内置这一份：不信任盘上任意同目录文件，尺寸不符 / 截断 / 非 PE 直接重写。
        return materialize_builtin_helper(layout, id)
            .map(|program| (program, MEGA_BUILTIN_VERSION.to_string()));
    }
    if let Some(doc) = read_install(layout, id) {
        if paths::valid_component(&doc.version) {
            let root = helpers_root(layout).join(id).join(&doc.version);
            if let Ok(program) = paths::resolve_relative(&root, &doc.entry) {
                let intact = if id == YUNX_HELPER {
                    valid_yunx_install(layout, &root, &doc.version, &doc.entry)
                } else {
                    valid_exe_entry(&program)
                };
                if intact {
                    return Some((program, doc.version));
                }
            }
        }
    }
    None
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
    if !builtin_mega_intact(&program) {
        std::fs::create_dir_all(&dir).ok()?;
        let tmp = dir.join(format!(".{MEGA_BUILTIN_ENTRY}.tmp"));
        std::fs::write(&tmp, MEGA_BUILTIN_BYTES).ok()?;
        // Windows 的 rename 不覆盖既有目标：损坏文件先移除再原子改名；运行中的旧进程删不掉时放弃修复。
        if program.exists() && std::fs::remove_file(&program).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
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
        None => {
            // 旧版本即使入口/运行时不符合当前要求，也要报 outdated 给出「更新」入口，
            // 不能因为旧包不完整就误报 missing 让玩家以为要从头找包。
            if let Some(doc) = read_install(layout, id) {
                if required
                    .as_deref()
                    .is_some_and(|needed| !version_at_least(&doc.version, needed))
                {
                    return HelperStatusDto {
                        id: id.to_string(),
                        available: false,
                        version: Some(doc.version),
                        required_version: required,
                        state: "outdated".to_string(),
                    };
                }
            }
            HelperStatusDto {
                id: id.to_string(),
                available: false,
                version: None,
                required_version: required,
                state: "missing".to_string(),
            }
        }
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
                match stored.get(*id) {
                    // 旧快照说 done，但盘上入口已损坏/被删：不能继续冒充完成，回到 idle 允许重下。
                    Some(dto) if dto.state == "done" => HelperDownloadDto::new(id, "idle"),
                    Some(dto) => dto.clone(),
                    None => HelperDownloadDto::new(id, "idle"),
                }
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
        let cancel = Arc::new(AtomicBool::new(false));
        // 固定加锁顺序 cancels → downloads：取消后立刻重下时，旧线程落终态与新线程起跑互不踩踏。
        {
            let mut cancels = cancels_lock();
            {
                let mut map = downloads_lock();
                if map.get(id).is_some_and(|dto| dto.state == "downloading") {
                    continue;
                }
                map.insert(id.to_string(), HelperDownloadDto::new(id, "downloading"));
            }
            cancels.insert(id.to_string(), cancel.clone());
        }
        emit_state(&emit, &HelperDownloadDto::new(id, "downloading"));
        let worker_layout = layout.clone();
        let worker_emit = emit.clone();
        let worker_id = id.to_string();
        let worker_cancel = cancel.clone();
        if let Err(err) = std::thread::Builder::new()
            .name(format!("baka-helper-{id}"))
            .spawn(move || run_download(worker_layout, worker_emit, worker_id, worker_cancel))
        {
            {
                let mut cancels = cancels_lock();
                if cancels
                    .get(id)
                    .is_some_and(|flag| Arc::ptr_eq(flag, &cancel))
                {
                    write_state(
                        &emit,
                        HelperDownloadDto {
                            error: Some(internal("启动助手下载失败").detail(err.to_string())),
                            ..HelperDownloadDto::new(id, "failed")
                        },
                    );
                    cancels.remove(id);
                }
            }
        }
    }
    Ok(download_states(layout))
}

/// 取消一个正在下载的助手：置位取消开关并立即发布 `cancelled` 终态；下载线程收尾时清掉取消表项。
///
/// 取消后可立即重新发起下载；未完成的下载进度不会在取消后继续覆盖终态。
pub fn cancel_download(
    layout: &LauncherLayout,
    emit: EmitFn,
    id: &str,
) -> LauncherResult<Vec<HelperDownloadDto>> {
    if !HELPERS.contains(&id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "不认识的助手")
                .detail(format!("id={id}")),
        );
    }
    let cancels = cancels_lock();
    let Some(flag) = cancels.get(id).cloned() else {
        drop(cancels);
        return Ok(download_states(layout));
    };
    let cancelled = {
        let mut map = downloads_lock();
        if map.get(id).is_some_and(|dto| dto.state == "downloading") {
            flag.store(true, Ordering::SeqCst);
            let dto = HelperDownloadDto::new(id, "cancelled");
            map.insert(id.to_string(), dto.clone());
            Some(dto)
        } else {
            None
        }
    };
    drop(cancels);
    if let Some(dto) = cancelled {
        emit_state(&emit, &dto);
    }
    Ok(download_states(layout))
}

fn run_download(layout: LauncherLayout, emit: EmitFn, id: String, cancel: Arc<AtomicBool>) {
    let last_emit: Mutex<Option<Instant>> = Mutex::new(None);
    let progress = |done: u64, total: u64| {
        // 已请求取消后不再发布进度，避免把刚显示的「已取消」又覆盖回「下载中」。
        if cancel.load(Ordering::SeqCst) {
            return;
        }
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
    // 任何 panic 都必须落成终态，否则这条下载会永远停在 downloading，后续点击也被去重跳过。
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ensure_helper(&layout, &id, &cancel, &progress)
    }));
    let cancelled = cancel.load(Ordering::SeqCst);
    let terminal = match outcome {
        Ok(Ok(status)) if status.available => HelperDownloadDto::new(&id, "done"),
        Ok(Err(_)) if cancelled => HelperDownloadDto::new(&id, "cancelled"),
        Ok(Ok(status)) => HelperDownloadDto {
            error: Some(
                LauncherErrorDto::new(ErrorCode::SourceHelperUnavailable, "下载助手版本不匹配")
                    .detail(format!("id={id} version={:?}", status.version)),
            ),
            ..HelperDownloadDto::new(&id, "failed")
        },
        Ok(Err(err)) => HelperDownloadDto {
            error: Some(err),
            ..HelperDownloadDto::new(&id, "failed")
        },
        Err(_) => HelperDownloadDto {
            error: Some(internal("助手下载异常终止")),
            ..HelperDownloadDto::new(&id, "failed")
        },
    };
    // 取消后玩家可能立刻重新下载：只有仍持有本代取消开关的线程才能落终态，
    // 否则旧线程收尾时会把新线程的 downloading 覆盖成 cancelled。
    // 持 cancels 锁写终态，避免检查与写入之间被新线程插队。
    let mut cancels = cancels_lock();
    if cancels
        .get(&id)
        .is_some_and(|flag| Arc::ptr_eq(flag, &cancel))
    {
        write_state(&emit, terminal);
        cancels.remove(&id);
    }
}

/// 安装签名助手包。校验不过（未签名/未知助手/哈希不符/路径逃逸）一律不落盘。
pub fn install_helper(
    layout: &LauncherLayout,
    archive_path: &Path,
) -> LauncherResult<HelperStatusDto> {
    let _install_guard = INSTALL_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    install_helper_locked(layout, archive_path)
}

fn install_helper_locked(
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
    // 崩溃/强退留下的暂存与旧备份先清掉，不能让它们占着空间或干扰下一次换入。
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".staging-") || name.starts_with(".old-") {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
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
        let mut manifest_bytes: Option<Vec<u8>> = None;
        let mut signature_text: Option<String> = None;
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
            if relative.ends_with('/') {
                continue;
            }
            // 清单与签名也落盘：之后状态自检可核对签名与关键文件哈希，不靠「exe 在就算好」。
            if relative == MANIFEST_NAME {
                if entry.size() > MAX_MANIFEST_BYTES {
                    return Err(
                        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包清单过大")
                            .detail(format!("bytes={}", entry.size())),
                    );
                }
                let mut bytes = Vec::with_capacity(entry.size() as usize);
                entry.read_to_end(&mut bytes).map_err(|err| {
                    LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包清单读取失败")
                        .detail(err.to_string())
                })?;
                manifest_bytes = Some(bytes);
                continue;
            }
            if relative == SIGNATURE_NAME {
                if entry.size() > MAX_SIGNATURE_BYTES {
                    return Err(LauncherErrorDto::new(
                        ErrorCode::ArchiveInvalid,
                        "助手包签名文件过大",
                    )
                    .detail(format!("bytes={}", entry.size())));
                }
                let mut text = String::new();
                entry.read_to_string(&mut text).map_err(|err| {
                    LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包签名读取失败")
                        .detail(err.to_string())
                })?;
                signature_text = Some(text);
                continue;
            }
            // 验签之后重新打开 ZIP，仍按已验签清单逐条核大小与哈希：防验签与解压之间被换包。
            let Some(expected) = package.files.iter().find(|file| file.path == relative) else {
                return Err(LauncherErrorDto::new(
                    ErrorCode::ArchiveInvalid,
                    "助手包里有清单没写的文件",
                )
                .detail(relative));
            };
            if entry.size() != expected.size {
                return Err(LauncherErrorDto::new(
                    ErrorCode::ArchiveInvalid,
                    "助手包文件大小与清单不符",
                )
                .detail(format!(
                    "{relative}：清单 {} / 实际 {}",
                    expected.size,
                    entry.size()
                )));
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
            let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
            sha2::Digest::update(&mut hasher, &bytes);
            let digest = hex::encode(sha2::Digest::finalize(hasher));
            if !digest.eq_ignore_ascii_case(&expected.sha256) {
                return Err(LauncherErrorDto::new(
                    ErrorCode::ArchiveInvalid,
                    "助手包文件哈希与清单不符",
                )
                .detail(format!(
                    "{relative}：清单 {} / 实际 {digest}",
                    expected.sha256
                )));
            }
            store::atomic_write(&target, &bytes)?;
        }

        let manifest_bytes = manifest_bytes.ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包缺少 runtime.json")
        })?;
        let signature_text = signature_text
            .ok_or_else(|| LauncherErrorDto::new(ErrorCode::TrustRequired, "助手包没有签名"))?;
        // 重新核落盘的清单/签名，并要求与第一次验签返回的包完全一致（防换包/夹带）。
        let (verified_package, verified_signer) =
            runtime::package::verify_manifest_bytes(layout, &manifest_bytes, &signature_text)?;
        if verified_package != package || verified_signer != signer {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "助手包内容在安装过程中发生变化",
            )
            .detail(format!("id={} version={}", package.id, package.version)));
        }
        store::atomic_write(&staging.join(MANIFEST_NAME), &manifest_bytes)?;
        store::atomic_write(&staging.join(SIGNATURE_NAME), signature_text.as_bytes())?;

        let entry_path = paths::resolve_relative(&staging, package.entry_relative())?;
        if !entry_path.is_file() {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手入口文件没有落盘")
                    .detail(entry_path.display().to_string()),
            );
        }
        let staged_ok = if package.id == YUNX_HELPER {
            // 安装前必须已经具备可启动的内置 JRE（jvm.dll/模块/依赖 DLL/入口架构全部核对）。
            valid_yunx_install(layout, &staging, &package.version, &package.entry)
        } else {
            valid_exe_entry(&entry_path)
        };
        if !staged_ok {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "助手包缺少可用的运行环境",
            )
            .detail(format!("id={} version={}", package.id, package.version)));
        }
        // 旧版本目录先挪到同卷备份再换入新目录；rename 失败还能还原，不在提交瞬间把旧助手删没。
        let backup = root.join(format!(".old-{}-{}", package.id, package.version));
        if backup.exists() {
            let _ = std::fs::remove_dir_all(&backup);
        }
        let had_target = target.exists();
        if had_target {
            std::fs::rename(&target, &backup)
                .map_err(|err| io_failure("备份旧助手版本", &target, &err))?;
        }
        if let Err(err) = std::fs::rename(&staging, &target) {
            if had_target && backup.exists() {
                let _ = std::fs::rename(&backup, &target);
            }
            return Err(io_failure("提交助手版本", &target, &err));
        }
        if backup.exists() {
            let _ = std::fs::remove_dir_all(&backup);
        }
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
    if package.id == YUNX_HELPER {
        // 常驻助手可能还占着旧版本目录里的文件：先收掉（关 stdin 优雅退出），旧目录才删得干净；
        // 下一次用到网盘时懒启动自然拉起新版本。这里不做预热。
        crate::engine::source::yunx::shutdown_warm();
    }
    // 成功落盘后再清旧版本目录（best effort；正被占用的目录删不掉也不影响新版本）。
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == package.version || !name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                continue;
            }
            if entry.path().is_dir() {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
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
            Some("https://github.com/Poboking/baka-yunx-bridge/releases/download/helper-yunx-1.3.7/yunx-1.3.7.zip")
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
        assert_eq!(status.required_version.as_deref(), Some("1.3.7"));
        assert!(version_at_least("1.3.7", "1.3.7"));
        assert!(version_at_least("1.4", "1.3.7"));
        assert!(!version_at_least("1.3.5", "1.3.7"));
        assert!(!version_at_least("garbage", "1.3.7"));

        let state = download_states(&layout)
            .into_iter()
            .find(|dto| dto.id == YUNX_HELPER)
            .unwrap();
        assert_eq!(state.state, "idle", "旧版不能算 done");
        // 未知助手 id 必须直接拒绝，不能静默成功让界面空等。
        assert!(start_downloads(&layout, std::sync::Arc::new(|_, _| {}), Some("../evil")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 风险：入口被截断/写成 0 字节仍被当 ready；或内置 MEGA 损坏后不修复，所有 MEGA 来源永久失败。
    #[test]
    fn corrupted_helper_entry_is_not_ready_and_builtin_is_repaired() {
        let dir = std::env::temp_dir().join(format!("baka-helper-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();

        let yunx_dir = helpers_root(&layout).join(YUNX_HELPER).join("1.3.7");
        std::fs::create_dir_all(&yunx_dir).unwrap();
        std::fs::write(yunx_dir.join("yunx.exe"), b"").unwrap();
        let doc = HelperInstallDoc {
            schema_version: INSTALL_SCHEMA_VERSION,
            id: YUNX_HELPER.to_string(),
            version: "1.3.7".to_string(),
            entry: "yunx.exe".to_string(),
            signer: "test".to_string(),
            installed_at: "2026-01-01T00:00:00Z".to_string(),
        };
        store::write_json(&install_file(&layout, YUNX_HELPER), &doc).unwrap();
        let broken = status_of(&layout, YUNX_HELPER);
        assert!(!broken.available, "0 字节入口不能算可用");
        assert_eq!(broken.state, "missing");

        let (mega_program, _) = helper_program(&layout, MEGA_HELPER).expect("内置 MEGA 应当落盘");
        std::fs::write(&mega_program, b"truncated").unwrap();
        assert_eq!(
            status_of(&layout, MEGA_HELPER).state,
            "ready",
            "损坏的内置 MEGA 必须在探测时就地修复"
        );
        assert_eq!(std::fs::read(&mega_program).unwrap(), MEGA_BUILTIN_BYTES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_legacy_yunx(root: &Path) {
        std::fs::create_dir_all(root.join("runtime/bin/server")).unwrap();
        std::fs::create_dir_all(root.join("runtime/lib")).unwrap();
        std::fs::create_dir_all(root.join("app")).unwrap();
        // 用当前测试进程自身（真实 x64 PE）当入口/JVM 桩；不把内嵌二进制再写到临时目录，
        // 避免静态查杀把「写出自带 PE」误判成释放器。
        let me = std::env::current_exe().unwrap();
        std::fs::copy(&me, root.join("YunX-Desktop.exe")).unwrap();
        std::fs::copy(&me, root.join("runtime/bin/server/jvm.dll")).unwrap();
        for name in [
            "runtime/bin/java.dll",
            "runtime/bin/msvcp140.dll",
            "runtime/bin/vcruntime140.dll",
            "runtime/bin/vcruntime140_1.dll",
            "runtime/bin/ucrtbase.dll",
            "runtime/lib/modules",
        ] {
            std::fs::write(root.join(name), b"runtime").unwrap();
        }
        std::fs::write(
            root.join("runtime/release"),
            b"JAVA_VERSION=\"17.0.21.1\"\nMODULES=\"java.base java.desktop\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("app/YunX-Desktop.cfg"),
            b"app.mainclass=com.yunx.app.MainKt\n",
        )
        .unwrap();
        std::fs::write(root.join("app/desktop.jar"), b"PK\x03\x04stub").unwrap();
    }

    // 风险：YunX 包自带 JRE 被删/截断/换错架构仍被判 ready，玩家点下载才在启动处炸；
    // 或已落盘的清单/签名损坏时退回「只看 exe」把被篡改的安装放行。
    #[test]
    fn damaged_yunx_runtime_is_repaired_as_missing_and_manifest_fails_closed() {
        let dir = std::env::temp_dir().join(format!("baka-helper-jre-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();

        let root = helpers_root(&layout).join(YUNX_HELPER).join("1.3.7");
        write_legacy_yunx(&root);
        let doc = HelperInstallDoc {
            schema_version: INSTALL_SCHEMA_VERSION,
            id: YUNX_HELPER.to_string(),
            version: "1.3.7".to_string(),
            entry: "YunX-Desktop.exe".to_string(),
            signer: "baka-launcher-official".to_string(),
            installed_at: "2026-01-01T00:00:00Z".to_string(),
        };
        store::write_json(&install_file(&layout, YUNX_HELPER), &doc).unwrap();
        assert!(
            status_of(&layout, YUNX_HELPER).available,
            "完整内置 JRE 的老安装（无清单）应判可用"
        );

        // 1) JRE 核心 DLL 损坏（只剩 MZ）→ 不能报 ready。
        std::fs::write(root.join("runtime/bin/server/jvm.dll"), b"MZ").unwrap();
        let broken = status_of(&layout, YUNX_HELPER);
        assert!(!broken.available);
        assert_eq!(broken.state, "missing");
        assert!(helper_program(&layout, YUNX_HELPER).is_none());

        // 2) 换回 32 位 / 架构不一致的 JVM → 也不能报 ready。
        write_legacy_yunx(&root);
        // 把 jvm.dll 的 PE Machine 改成 x86（0x014C）：与 x64 启动器架构不一致。
        let mut jvm = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join("runtime/bin/server/jvm.dll"))
            .unwrap();
        use std::io::{Seek, SeekFrom, Write};
        jvm.seek(SeekFrom::Start(0x3C)).unwrap();
        let mut off = [0u8; 4];
        jvm.read_exact(&mut off).unwrap();
        let pe_offset = u32::from_le_bytes(off) as u64;
        jvm.seek(SeekFrom::Start(pe_offset + 4)).unwrap();
        jvm.write_all(&0x014Cu16.to_le_bytes()).unwrap();
        drop(jvm);
        assert!(
            !status_of(&layout, YUNX_HELPER).available,
            "架构不一致必须拒绝"
        );
        write_legacy_yunx(&root);
        assert!(status_of(&layout, YUNX_HELPER).available);

        // 3) 模块清单被删掉 java.base / 主 jar 被换成非 ZIP → 缺失 JRE 语义。
        std::fs::write(
            root.join("runtime/release"),
            b"JAVA_VERSION=\"17\"\nMODULES=\"\"",
        )
        .unwrap();
        assert!(!status_of(&layout, YUNX_HELPER).available);
        write_legacy_yunx(&root);
        std::fs::write(root.join("app/desktop.jar"), b"not-a-zip").unwrap();
        assert!(!status_of(&layout, YUNX_HELPER).available);
        write_legacy_yunx(&root);

        // 4) 清单在场但签名/内容损坏：必须 fail-closed，不能退回结构检查。
        std::fs::write(root.join(MANIFEST_NAME), b"{}").unwrap();
        std::fs::write(root.join(SIGNATURE_NAME), b"deadbeef").unwrap();
        assert!(!status_of(&layout, YUNX_HELPER).available);
        std::fs::remove_file(root.join(MANIFEST_NAME)).unwrap();
        std::fs::remove_file(root.join(SIGNATURE_NAME)).unwrap();
        assert!(status_of(&layout, YUNX_HELPER).available);

        // MEGA 原生助手不依赖这套 JRE 检查，始终随主包内置可用。
        assert!(status_of(&layout, MEGA_HELPER).available);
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
        assert!(
            cancel_download(&layout, std::sync::Arc::new(|_, _| {}), "unknown-helper").is_err()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
