//! era 系引擎的启动面探测与 Emuera 运行时驱动。
//!
//! 判据分两档，顺序即优先级：
//!
//! 1. **命名惯例**：根层 `Emuera*` / `emuera*` + `.exe`。绝大多数分发都这么叫；
//! 2. **内容取证**：名字被改过的引擎（`eraQueenA+.exe`、`EraSQN.exe`）——判 PE 是托管程序集，
//!    且文件里 `Emuera` 这个标记出现足够多次。实测真引擎 31~274 次，作者的 .NET 外壳只有个位数，
//!    8 次是两者之间的安全缝。
//!
//! 早期只有第 1 档，于是改名引擎一律看不见；安装器顺手塞一份外来兜底引擎进去，
//! 玩家启动的就不再是他下载的那个引擎了。
//!
//! 同目录的 `update.exe` 一类不是游戏本体，不能退化成「根目录任意 exe 都算候选」。
//!
//! 驱动口径（`DESIGN.md` §9.1）：exe 与 cwd 由实例清单决定，`cwd = 运行根`；
//! 预检只读三件事（exe 在、`sav/` 可写、`emuera.config` 可读），不扫全树、不联网。
//! 游戏名只出现在本文件，宿主与引擎不认识 `Emuera`。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::definition::{self, GameDefinition};
use crate::core::error::ErrorCode;
use crate::core::ports::games::GameCandidate;
use crate::core::runtime::{
    LaunchSpec, PrepareContext, PrepareError, ProbeIssue, RuntimeCapabilities, RuntimeDriver,
};
use crate::engine::process::{build_env, resolve_executable_in, validate_argv};
use crate::engine::runtime as registry;
use crate::platform::pe::{self, ManagedImage};

/// 引擎在二进制里必然反复出现的标记（命名空间、类型名、配置名都带它）。
const ENGINE_MARK: &[u8] = b"Emuera";
/// 标记出现次数门槛：真引擎实测 ≥31，作者外壳通常 1~3。
const ENGINE_MARK_MIN: usize = 8;
/// 取证只扫前 96 MiB：era 引擎最大也就 24 MiB，再大的文件不可能是它。
const EVIDENCE_SCAN_LIMIT: u64 = 96 * 1024 * 1024;

/// 名字像但绝对不能当游戏本体的根层程序：更新器、卸载器、安装器。
const NOT_ENGINE_NAMES: &[&str] = &[
    "update.exe",
    "updater.exe",
    "unins000.exe",
    "uninstall.exe",
    "setup.exe",
    "dxsetup.exe",
    "vcredist_x86.exe",
    "vcredist_x64.exe",
];

fn arch_of(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if lower.contains("x64") || lower.contains("amd64") {
        Some("x64")
    } else if lower.contains("x86") || lower.contains("win32") {
        Some("x86")
    } else {
        None
    }
}

fn slug_of(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(lower.as_str());
    let trimmed = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    if trimmed.is_empty() {
        "exe".to_string()
    } else {
        trimmed
    }
}

/// 列举候选可执行体：先看根层，根层没有时沿**唯一子目录**最多下探 3 层包装；
/// 确认是游戏根（命中多个声明的根目录）但引擎不在根层时，再在根内子目录找引擎。
///
/// 判定来自 `games/eratw.json` + 内容取证：前缀 / 后缀决定"按惯例算不算候选"，
/// `known` 决定"哪档是推荐的"，`ENGINE_MARK` 决定"名字被改过的算不算候选"。
///
/// 玩家从压缩包解出来的目录常常还套着一两层：GitLab 归档自带 `<仓>-<sha>/`，
/// Windows「全部解压缩」还会以压缩包名再建一层——玩家点中外面那层就一个 exe 都看不到。
/// 多目录的父目录（下载夹/桌面）不猜：静默挑一个游戏比报找不到更坏。
pub fn probe_candidates(dir: &str) -> Result<Vec<GameCandidate>, String> {
    let def = definition::get("eratw")?;
    probe_candidates_of(dir, def)
}

const MAX_WRAPPER_DEPTH: usize = 3;
/// 游戏根内再找引擎的子目录层数（ERB/CSV/sav 在根、`Emuera/Emuera.exe` 在子目录）。
const MAX_ENGINE_SUBDIR_DEPTH: usize = 2;
/// 子目录探测最多看多少个目录：数据目录可能有上千子目录，不能把探测拖成扫全树。
const MAX_ENGINE_SUBDIR_VISITS: usize = 64;

pub fn probe_candidates_of(dir: &str, def: &GameDefinition) -> Result<Vec<GameCandidate>, String> {
    let root = Path::new(dir);
    if !root.is_dir() {
        return Err(format!("目录不可用：{dir}"));
    }
    let mut current = root.to_path_buf();
    let mut prefix: Vec<String> = Vec::new();
    for depth in 0..=MAX_WRAPPER_DEPTH {
        let found = probe_root(&current, def)?;
        if !found.is_empty() {
            return Ok(with_root_prefix(found, &prefix, ""));
        }
        // 引擎不一定在游戏根：有的整合包把 Emuera 放在子目录里，ERB/CSV/sav 仍在根层。
        // 只在当前目录"长得像游戏根"时往下找；多目录的父目录/下载夹依旧不猜。
        if has_layout_root(&current, def) {
            let nested = probe_engine_in_subdirs(&current, def, &prefix)?;
            if !nested.is_empty() {
                return Ok(nested);
            }
        }
        if depth == MAX_WRAPPER_DEPTH {
            break;
        }
        let Some((name, child)) = single_wrapper_child(&current) else {
            break;
        };
        prefix.push(name);
        current = child;
    }
    Ok(Vec::new())
}

/// 给候选挂上两层前缀：`root_prefix` 是游戏根相对探测目录的路径，
/// `extra` 是游戏根内 exe 所在子目录（空 = exe 就在游戏根）。
fn with_root_prefix(
    candidates: Vec<GameCandidate>,
    root_prefix: &[String],
    extra: &str,
) -> Vec<GameCandidate> {
    let root_rel = root_prefix.join("/");
    let mut full_prefix = root_rel.clone();
    if !extra.is_empty() {
        if !full_prefix.is_empty() {
            full_prefix.push('/');
        }
        full_prefix.push_str(extra);
    }
    candidates
        .into_iter()
        .map(|mut candidate| {
            if !full_prefix.is_empty() {
                candidate.relative_path = format!("{full_prefix}/{}", candidate.relative_path);
            }
            candidate.root_relative_path = root_rel.clone();
            candidate
        })
        .collect()
}

/// 解压/仓库带来的噪音条目：不以目录身份参与包装目录判断，也不能被钻进去找 exe。
fn is_noise_name(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "__macosx"
            | "thumbs.db"
            | "desktop.ini"
            | "system volume information"
            | "$recycle.bin"
            | "node_modules"
            | "__pycache__"
    )
}

/// 定义里声明的存档/内容根的第一段目录名（如 ERB / CSV / sav），小写。
fn layout_first_segments(def: &GameDefinition) -> Vec<String> {
    let mut out: Vec<String> = def
        .layout
        .save_roots
        .iter()
        .chain(def.layout.content_roots.iter())
        .filter_map(|root| root.relative_path.split('/').next())
        .map(|name| name.to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// 当前目录是否"像游戏根"：至少命中两个声明根目录，且其中至少一个是内容根。
///
/// 只认一个 `sav/` 不够——下载夹里可能恰好有个存档备份目录；宁可继续按包装目录下探。
fn has_layout_root(root: &Path, def: &GameDefinition) -> bool {
    let content: Vec<String> = def
        .layout
        .content_roots
        .iter()
        .filter_map(|root| root.relative_path.split('/').next())
        .map(|name| name.to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    let all = layout_first_segments(def);
    if content.is_empty() || all.is_empty() {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    let present: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|entry| entry.file_name().to_string_lossy().to_ascii_lowercase())
        .collect();
    let hits = all.iter().filter(|name| present.contains(name)).count();
    hits >= 2 && content.iter().any(|name| present.contains(name))
}

/// 在"像游戏根"的目录下找引擎 exe（BFS，最多两层、最多访问固定数量目录）。
/// 名字像引擎的目录优先：数据目录可能有大量子目录，不能挤掉真正的引擎目录。
fn probe_engine_in_subdirs(
    root: &Path,
    def: &GameDefinition,
    root_prefix: &[String],
) -> Result<Vec<GameCandidate>, String> {
    use std::collections::VecDeque;

    let skip = layout_first_segments(def);
    let engine_hint = def.executable.prefix.to_ascii_lowercase();
    let mut out: Vec<GameCandidate> = Vec::new();
    let mut visits = 0usize;
    let mut queue: VecDeque<(PathBuf, String, usize)> =
        VecDeque::from([(root.to_path_buf(), String::new(), 0usize)]);
    while let Some((dir, rel, depth)) = queue.pop_front() {
        if depth >= MAX_ENGINE_SUBDIR_DEPTH || visits >= MAX_ENGINE_SUBDIR_VISITS {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            if is_noise_name(&name) || skip.contains(&lower) {
                continue;
            }
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                children.push((name, entry.path()));
            }
        }
        children.sort_by_key(|(name, _)| {
            let lower = name.to_ascii_lowercase();
            let hint = if !engine_hint.is_empty() && lower.contains(&engine_hint) {
                0
            } else {
                1
            };
            (hint, lower)
        });
        for (name, path) in children {
            if visits >= MAX_ENGINE_SUBDIR_VISITS {
                break;
            }
            visits += 1;
            let child_rel = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let found = probe_root(&path, def)?;
            if !found.is_empty() {
                for mut candidate in with_root_prefix(found, root_prefix, &child_rel) {
                    candidate.id = ensure_unique_id(&out, candidate.id);
                    out.push(candidate);
                }
            }
            queue.push_back((path, child_rel, depth + 1));
        }
    }
    Ok(out)
}

fn ensure_unique_id(existing: &[GameCandidate], id: String) -> String {
    if !existing.iter().any(|candidate| candidate.id == id) {
        return id;
    }
    let mut n = 2;
    loop {
        let next = format!("{id}-{n}");
        if !existing.iter().any(|candidate| candidate.id == next) {
            return next;
        }
        n += 1;
    }
}

/// 根下有且只有一个子目录时返回它；解压噪音（`__MACOSX`、`.git` 等）不算目录。
/// 符号链接/junction 不跟（`file_type` 不跟随），按"不是目录"忽略。
fn single_wrapper_child(root: &Path) -> Option<(String, PathBuf)> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut dirs: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if is_noise_name(&name) {
            continue;
        }
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            dirs.push((name, entry.path()));
            if dirs.len() > 1 {
                return None;
            }
        }
    }
    dirs.pop()
}

fn probe_root(root: &Path, def: &GameDefinition) -> Result<Vec<GameCandidate>, String> {
    let exec = &def.executable;
    let prefix = exec.prefix.to_ascii_lowercase();
    let suffix = exec.suffix.to_ascii_lowercase();
    let id_prefix = if exec.id_prefix.is_empty() {
        def.id.as_str()
    } else {
        exec.id_prefix.as_str()
    };
    let entries = std::fs::read_dir(root).map_err(|e| format!("读取目录失败：{e}"))?;

    // 根层所有可执行文件：命名惯例与内容取证共用这一份列表，避免各读一遍目录。
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
        if !is_file {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.to_ascii_lowercase().ends_with(&suffix) {
            continue;
        }
        if NOT_ENGINE_NAMES
            .iter()
            .any(|skip| name.eq_ignore_ascii_case(skip))
        {
            continue;
        }
        files.push((name, entry.path()));
    }

    let mut out: Vec<GameCandidate> = Vec::new();
    let mut claimed: Vec<String> = Vec::new();

    for known in &exec.known {
        if let Some((hit, _)) = files
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&known.file))
        {
            claimed.push(hit.to_ascii_lowercase());
            out.push(GameCandidate {
                id: known.id.clone(),
                relative_path: hit.clone(),
                root_relative_path: String::new(),
                arch: known.arch.clone(),
                recommended: known.recommended,
            });
        }
    }

    // 命名惯例：`Emuera*` / `emuera*`。
    let mut named: Vec<&(String, PathBuf)> = files
        .iter()
        .filter(|(name, _)| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with(&prefix) && lower.ends_with(&suffix) && !claimed.contains(&lower)
        })
        .collect();
    named.sort_by_key(|(name, _)| name.to_ascii_lowercase());
    for (name, _) in named {
        claimed.push(name.to_ascii_lowercase());
        out.push(GameCandidate {
            id: unique_id(&out, id_prefix, &slug_of(name)),
            relative_path: name.clone(),
            root_relative_path: String::new(),
            arch: arch_of(name).map(str::to_string),
            recommended: false,
        });
    }

    // 内容取证：名字不像，但内容就是引擎。这一档以前完全缺失，改名引擎因此被塞外来引擎覆盖。
    let mut evidence: Vec<(&(String, PathBuf), ManagedImage)> = files
        .iter()
        .filter(|(name, _)| !claimed.contains(&name.to_ascii_lowercase()))
        .filter_map(|item| engine_evidence(&item.1).map(|image| (item, image)))
        .collect();
    evidence.sort_by_key(|((name, _), _)| name.to_ascii_lowercase());
    for ((name, _), image) in evidence {
        claimed.push(name.to_ascii_lowercase());
        out.push(GameCandidate {
            id: unique_id(&out, id_prefix, &slug_of(name)),
            relative_path: name.clone(),
            root_relative_path: String::new(),
            arch: Some(image.arch().to_string()),
            recommended: false,
        });
    }

    Ok(out)
}

fn unique_id(existing: &[GameCandidate], id_prefix: &str, slug: &str) -> String {
    let mut id = format!("{id_prefix}-{slug}");
    let mut n = 2;
    while existing.iter().any(|candidate| candidate.id == id) {
        id = format!("{id_prefix}-{slug}-{n}");
        n += 1;
    }
    id
}

/// 内容取证：这个文件是不是 era 引擎本体。
///
/// 两个条件都必须成立：托管程序集（PE 里有 CLR 头），且 `Emuera` 标记反复出现。
/// 只满足第一个会把作者的 .NET 外壳当引擎；只看标记会让纯文本误伤。
pub fn engine_evidence(path: &Path) -> Option<ManagedImage> {
    let image = pe::inspect(path)?;
    if image.clr_version.is_none() {
        return None;
    }
    if engine_mark_count(path)? < ENGINE_MARK_MIN {
        return None;
    }
    Some(image)
}

/// 数文件里 `ENGINE_MARK` 出现几次（不重叠）。分块读，块间留标记长度-1 的重叠，
/// 避免刚好跨块的匹配漏掉。读失败返回 `None`。
fn engine_mark_count(path: &Path) -> Option<usize> {
    use std::io::Read;

    let mut file = std::fs::File::open(path).ok()?;
    let mut buffer = vec![0u8; 1 << 20];
    let overlap = ENGINE_MARK.len() - 1;
    let mut carry: Vec<u8> = Vec::new();
    let mut total = 0usize;
    let mut scanned = 0u64;
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        scanned += read as u64;
        if scanned > EVIDENCE_SCAN_LIMIT {
            break;
        }
        let mut chunk = std::mem::take(&mut carry);
        chunk.extend_from_slice(&buffer[..read]);
        let mut index = 0;
        while index + ENGINE_MARK.len() <= chunk.len() {
            if &chunk[index..index + ENGINE_MARK.len()] == ENGINE_MARK {
                total += 1;
                index += ENGINE_MARK.len();
                continue;
            }
            index += 1;
        }
        // 尾部可能截断了一个标记：留给下一块。
        carry = chunk[chunk.len().saturating_sub(overlap)..].to_vec();
    }
    Some(total)
}

/// 安装期用它回答"这个包里该拿哪个 exe 当启动目标"：命名惯例优先，内容取证兜底。
///
/// 与 [`probe_candidates`] 的区别是递归一层子目录——很多包会多裹一层 `<游戏名>/`，
/// 而剥包装只剥"根下只有一个目录"的情形，不保证一定剥干净。
pub fn probe_executable(root: &Path) -> Option<String> {
    let mut named: Vec<String> = Vec::new();
    let mut evidence: Vec<String> = Vec::new();
    collect_executables(root, root, 0, &mut named, &mut evidence);
    named.sort_by_key(|name| sort_key(name));
    if let Some(first) = named.into_iter().next() {
        return Some(first);
    }
    evidence.sort_by_key(|name| sort_key(name));
    evidence.into_iter().next()
}

/// 命名档的排序：x64 → 无标记 → x86，同档里 LazyLoading 优先（与既有口径一致）。
fn sort_key(name: &str) -> (u8, u8, String) {
    let lower = name.to_ascii_lowercase();
    let arch = if lower.contains("x64") {
        0
    } else if lower.contains("x86") {
        2
    } else {
        1
    };
    let lazy = if lower.contains("lazyloading") { 0 } else { 1 };
    (arch, lazy, name.to_string())
}

fn collect_executables(
    root: &Path,
    dir: &Path,
    depth: usize,
    named: &mut Vec<String>,
    evidence: &mut Vec<String>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if depth == 0 {
                collect_executables(root, &path, depth + 1, named, evidence);
            }
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_ascii_lowercase();
        if !lower.ends_with(".exe") {
            continue;
        }
        if NOT_ENGINE_NAMES.iter().any(|skip| lower == *skip) {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let relative = rel.to_string_lossy().replace('\\', "/");
        if lower.starts_with("emuera") {
            named.push(relative);
        } else if engine_evidence(&path).is_some() {
            evidence.push(relative);
        }
    }
}

/// Emuera 驱动：与直启同形，但**多一条预检**（存档可写 / config 可读）。
///
/// 它不解析 ERB、不编 erbc、不装 Java：那是 Kotera 驱动的事。
pub struct EmueraDriver;

impl RuntimeDriver for EmueraDriver {
    fn id(&self) -> &'static str {
        "emuera"
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }

    fn probe(&self, ctx: &PrepareContext) -> Vec<ProbeIssue> {
        let mut issues = Vec::new();
        if let Err(err) = resolve_executable_in(&ctx.game_root, &ctx.executable_relative_path) {
            issues.push(ProbeIssue {
                code: "executable-missing".to_string(),
                message: err.message,
                detail: err.detail,
            });
        }
        for root in &ctx.save_roots {
            if !root.is_dir() {
                issues.push(ProbeIssue {
                    code: "save-root-missing".to_string(),
                    message: "存档目录不存在，游戏会在启动时重建".to_string(),
                    detail: Some(root.display().to_string()),
                });
                continue;
            }
            // 只读探针：不写测试文件，避免在玩家存档根里留垃圾。
            if crate::platform::fs::is_readonly(root) {
                issues.push(ProbeIssue {
                    code: "save-root-readonly".to_string(),
                    message: "存档目录只读，存档不会写入".to_string(),
                    detail: Some(root.display().to_string()),
                });
            }
        }
        let config = ctx.game_root.join("emuera.config");
        if config.exists() && std::fs::File::open(&config).is_err() {
            issues.push(ProbeIssue {
                code: "config-unreadable".to_string(),
                message: "配置文件无法读取，游戏会按默认配置启动".to_string(),
                detail: Some(config.display().to_string()),
            });
        }
        // 内容根缺失只影响 Mod 落点，不影响本次启动：报一声就够，不拦。
        for root in &ctx.content_roots {
            if !root.is_dir() {
                issues.push(ProbeIssue {
                    code: "content-root-missing".to_string(),
                    message: "内容目录不存在，内容包不会落在这里".to_string(),
                    detail: Some(root.display().to_string()),
                });
            }
        }
        issues
    }

    fn prepare(&self, ctx: &PrepareContext) -> Result<LaunchSpec, PrepareError> {
        let program = resolve_executable_in(&ctx.game_root, &ctx.executable_relative_path)
            .map_err(|err| {
                PrepareError::new(err.message).detail(
                    err.detail
                        .unwrap_or_else(|| format!("cwd={}", ctx.game_root.display())),
                )
            })?;
        // 运行时预检的判据来自二进制本身，不来自文件名：改名引擎（`EraSQN.exe`）以前
        // 名字里没有 `emuera` 就整段跳过检查；换成 v24 这种 .NET Framework 引擎后，
        // 按老口径又会把能跑的游戏误拦成"缺少 .NET 运行时"。三代运行时按 CLR 头与
        // runtimeconfig 分流（判据在 platform::dotnet）；架构不兼容也在拉起前拦。
        if let Some(image) = pe::inspect(&program) {
            if !image.runnable_on_host() {
                return Err(PrepareError::new("程序不支持当前系统架构")
                    .detail(format!(
                        "{} 架构={}，本机={}",
                        program.display(),
                        image.arch(),
                        crate::platform::pe::host_arch()
                    ))
                    .code(ErrorCode::PlatformUnsupported));
            }
            if let Some(missing) = crate::platform::dotnet::missing_runtime(&program, &image) {
                let err = crate::engine::process::dotnet_missing_error(missing);
                return Err(PrepareError::new(err.message)
                    .detail(err.detail.unwrap_or_default())
                    .code(ErrorCode::DotnetMissing));
            }
        }
        validate_argv(&ctx.executable_args)
            .map_err(|err| PrepareError::new(err.message).detail(err.detail.unwrap_or_default()))?;
        let env = build_env(&ctx.executable_env)
            .map_err(|err| PrepareError::new(err.message).detail(err.detail.unwrap_or_default()))?;
        Ok(LaunchSpec {
            program,
            args: ctx.executable_args.clone(),
            cwd: ctx.game_root.clone(),
            env,
            window_mode: ctx.window_mode.clone(),
            kill_tree_on_close: true,
        })
    }
}

/// 组合根调用：把内置驱动登记进引擎注册表（宿主不 import 具体驱动）。
///
/// 登记什么由定义决定：没有定义声明 `emuera`，就不该有 Emuera 驱动在册。
pub fn register_drivers() {
    let declared = definition::all()
        .map(|all| {
            all.values()
                .any(|def| def.runtime.drivers.iter().any(|id| id == "emuera"))
        })
        .unwrap_or(true);
    if declared {
        registry::register(Arc::new(EmueraDriver));
        // 安装器要知道"这个包里哪个 exe 才是引擎"。判定是游戏知识，所以由这里提供，
        // `engine` 只保留注册点（engine 不 import games）。
        crate::engine::execprobe::register(Arc::new(EraExecutableProbe));
    }
}

/// 把 [`probe_executable`] 接到引擎侧的注册点上。
pub struct EraExecutableProbe;

impl crate::engine::execprobe::ExecutableProbe for EraExecutableProbe {
    fn probe(&self, root: &Path) -> Option<String> {
        probe_executable(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 内置通用引擎的真实字节：取证只对它、对真实引擎成立，假造一个 MZ 头没有意义。
    fn engine_bytes() -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/engine/Emuera1824+v24.exe");
        std::fs::read(path).expect("内置引擎必须存在")
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "baka-era-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 风险：改名引擎（`eraQueenA+.exe`、`EraSQN.exe`）不被识别，安装器于是注入一份
    /// 外来引擎，玩家下的游戏跑的根本不是它自带的引擎。
    #[test]
    fn renamed_engine_is_recognized_by_content() {
        let dir = temp_dir("renamed");
        std::fs::write(dir.join("EraSQN.exe"), engine_bytes()).unwrap();
        std::fs::write(dir.join("README.txt"), b"not an engine").unwrap();

        let candidates = probe_candidates_of(
            dir.to_str().unwrap(),
            definition::get("eratw").expect("内置定义"),
        )
        .expect("探测必须成功");
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        assert_eq!(candidates[0].relative_path, "EraSQN.exe");
        assert_eq!(candidates[0].arch.as_deref(), Some("x86"));

        assert_eq!(
            probe_executable(&dir).as_deref(),
            Some("EraSQN.exe"),
            "安装期也必须认出来"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：把任意 exe 当成引擎（退回"根目录任意 exe 都算候选"），于是启动的是更新器。
    #[test]
    fn plain_pe_without_engine_mark_is_not_a_candidate() {
        let dir = temp_dir("plain");
        std::fs::write(dir.join("update.exe"), b"MZ\x00\x00 not really pe").unwrap();
        let candidates = probe_candidates_of(
            dir.to_str().unwrap(),
            definition::get("eratw").expect("内置定义"),
        )
        .unwrap();
        assert!(candidates.is_empty(), "{candidates:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：玩家点中解压出来的外层目录（游戏根还套在唯一子目录里）时探测为空，
    /// 界面只报「未找到游戏程序」，exe 明明就在下一层。
    #[test]
    fn probe_descends_single_wrapper_directory() {
        let outer = temp_dir("wrapped");
        // 两层包装：解压工具按压缩包名建一层，归档自身再带一层。
        let game = outer
            .join("eraTW4.981-261216")
            .join("eratw-sub-modding-712d4e1d");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("Emuera_skiaV18.0.2_x64.exe"), b"MZ wrapper test").unwrap();
        let def = definition::get("eratw").expect("内置定义");

        // 解压噪音（__MACOSX 目录、散落的说明文件）不能把唯一子目录判成"多目录"。
        std::fs::create_dir_all(outer.join("__MACOSX")).unwrap();
        std::fs::write(outer.join("README.txt"), b"readme").unwrap();

        let candidates = probe_candidates_of(outer.to_str().unwrap(), def).expect("探测必须成功");
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        assert_eq!(
            candidates[0].relative_path,
            "eraTW4.981-261216/eratw-sub-modding-712d4e1d/Emuera_skiaV18.0.2_x64.exe"
        );

        // 多目录的父目录（下载夹/桌面）不猜：宁可报找不到，也不替玩家挑一个游戏。
        std::fs::create_dir_all(outer.join("另一个游戏")).unwrap();
        let ambiguous = probe_candidates_of(outer.to_str().unwrap(), def).expect("探测必须成功");
        assert!(ambiguous.is_empty(), "{ambiguous:?}");
        let _ = std::fs::remove_dir_all(&outer);

        // 根层已有候选时不下探：子目录里就算还有一个 exe 也不改选。
        let direct = temp_dir("direct");
        std::fs::create_dir_all(direct.join("sub")).unwrap();
        std::fs::write(direct.join("Emuera_skiaV18.0_x64.exe"), b"MZ root").unwrap();
        std::fs::write(
            direct.join("sub").join("Emuera_skiaV18.0.2_x64.exe"),
            b"MZ sub",
        )
        .unwrap();
        let picked = probe_candidates_of(direct.to_str().unwrap(), def).expect("探测必须成功");
        assert_eq!(picked.len(), 1, "{picked:?}");
        assert_eq!(picked[0].relative_path, "Emuera_skiaV18.0_x64.exe");
        let _ = std::fs::remove_dir_all(&direct);
    }

    /// 风险：克隆/解压目录里带着 `.git` 等隐藏目录，把唯一游戏包装目录判成"多目录"，探测为空。
    #[test]
    fn probe_ignores_noise_dirs_when_descending() {
        let outer = temp_dir("noise");
        let game = outer.join("eratw");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("Emuera_x64.exe"), b"MZ wrapper test").unwrap();
        std::fs::create_dir_all(outer.join(".git")).unwrap();
        std::fs::create_dir_all(outer.join(".vscode")).unwrap();
        std::fs::create_dir_all(outer.join("__pycache__")).unwrap();

        let def = definition::get("eratw").expect("内置定义");
        let candidates = probe_candidates_of(outer.to_str().unwrap(), def).expect("探测必须成功");
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        assert_eq!(candidates[0].relative_path, "eratw/Emuera_x64.exe");
        assert_eq!(candidates[0].root_relative_path, "eratw");
        let _ = std::fs::remove_dir_all(&outer);
    }

    /// 风险：整合包把引擎放在游戏根的子目录（ERB/CSV/sav 在根、`Emuera/Emuera.exe` 在下一层）时
    /// 探测只看根层文件，玩家点中游戏根却报「未找到游戏程序」。
    #[test]
    fn probe_finds_engine_under_layout_game_root() {
        let outer = temp_dir("layout-subdir");
        let game = outer.join("wrapper").join("eratw");
        std::fs::create_dir_all(game.join("ERB")).unwrap();
        std::fs::create_dir_all(game.join("CSV")).unwrap();
        std::fs::create_dir_all(game.join("sav")).unwrap();
        std::fs::create_dir_all(game.join("Emuera")).unwrap();
        std::fs::write(game.join("Emuera").join("Emuera_x64.exe"), b"MZ wrapped").unwrap();
        let def = definition::get("eratw").expect("内置定义");

        // 点中游戏根本身：root 保持游戏根，exe 路径带上子目录。
        let picked = probe_candidates_of(game.to_str().unwrap(), def).expect("探测必须成功");
        assert_eq!(picked.len(), 1, "{picked:?}");
        assert_eq!(picked[0].relative_path, "Emuera/Emuera_x64.exe");
        assert_eq!(picked[0].root_relative_path, "");

        // 点中外层包装：root 指向包装里的游戏根，exe 仍带游戏根内的子目录。
        let wrapped = probe_candidates_of(outer.to_str().unwrap(), def).expect("探测必须成功");
        assert_eq!(wrapped.len(), 1, "{wrapped:?}");
        assert_eq!(
            wrapped[0].relative_path,
            "wrapper/eratw/Emuera/Emuera_x64.exe"
        );
        assert_eq!(wrapped[0].root_relative_path, "wrapper/eratw");
        let _ = std::fs::remove_dir_all(&outer);
    }

    /// 风险：外层目录恰好有个 `sav` 备份目录时被当成游戏根，嵌套探测把子目录里的
    /// exe 挂到外层根上（sav/ERB/CSV 全找错地方）。
    #[test]
    fn stray_save_dir_is_not_mistaken_for_game_root() {
        let outer = temp_dir("stray-sav");
        std::fs::create_dir_all(outer.join("sav")).unwrap();
        let game = outer.join("eratw");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("Emuera_x64.exe"), b"MZ inner").unwrap();
        let def = definition::get("eratw").expect("内置定义");

        let candidates = probe_candidates_of(outer.to_str().unwrap(), def).expect("探测必须成功");
        assert!(candidates.is_empty(), "{candidates:?}");
        let _ = std::fs::remove_dir_all(&outer);
    }
}
