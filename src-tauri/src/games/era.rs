//! era 系引擎的启动面探测与 Emuera 运行时驱动。
//!
//! 判据来自多盘实测：引擎可执行体稳定前缀是 `Emuera`，版本号 / 汉化标记 / 分支名都在其后。
//! 同目录的 `update.exe` 一类不是游戏本体，不能退化成「根目录任意 exe 都算候选」。
//!
//! 驱动口径（`DESIGN.md` §9.1）：exe 与 cwd 由实例清单决定，`cwd = 运行根`；
//! 预检只读三件事（exe 在、`sav/` 可写、`emuera.config` 可读），不扫全树、不联网。
//! 游戏名只出现在本文件，宿主与引擎不认识 `Emuera`。

use std::path::Path;
use std::sync::Arc;

use super::definition::{self, GameDefinition};
use crate::core::error::ErrorCode;
use crate::core::ports::games::GameCandidate;
use crate::core::runtime::{
    LaunchSpec, PrepareContext, PrepareError, ProbeIssue, RuntimeCapabilities, RuntimeDriver,
};
use crate::engine::process::{build_env, resolve_executable_in, validate_argv};
use crate::engine::runtime as registry;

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
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name);
    let trimmed = stem
        .to_ascii_lowercase()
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

/// 列举目录根层的候选可执行体：已知档位在前（定义里的顺序），其余按文件名排序。
///
/// 判定完全来自 `games/eratw.json`：前缀 / 后缀决定"算不算候选"，`known` 决定"哪档是推荐的"。
pub fn probe_candidates(dir: &str) -> Result<Vec<GameCandidate>, String> {
    let def = definition::get("eratw")?;
    probe_candidates_of(dir, def)
}

pub fn probe_candidates_of(
    dir: &str,
    def: &GameDefinition,
) -> Result<Vec<GameCandidate>, String> {
    let root = Path::new(dir);
    if !root.is_dir() {
        return Err(format!("目录不可用：{dir}"));
    }
    let exec = &def.executable;
    let prefix = exec.prefix.to_ascii_lowercase();
    let suffix = exec.suffix.to_ascii_lowercase();
    let id_prefix = if exec.id_prefix.is_empty() {
        def.id.as_str()
    } else {
        exec.id_prefix.as_str()
    };
    let entries = std::fs::read_dir(root).map_err(|e| format!("读取目录失败：{e}"))?;

    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
        if !is_file {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_ascii_lowercase();
        if lower.starts_with(&prefix) && lower.ends_with(&suffix) {
            names.push(name);
        }
    }

    let mut out: Vec<GameCandidate> = Vec::new();
    let mut claimed: Vec<String> = Vec::new();

    for known in &exec.known {
        if let Some(hit) = names.iter().find(|n| n.eq_ignore_ascii_case(&known.file)) {
            claimed.push(hit.to_ascii_lowercase());
            out.push(GameCandidate {
                id: known.id.clone(),
                relative_path: hit.clone(),
                arch: known.arch.clone(),
                recommended: known.recommended,
            });
        }
    }

    names.sort_by_key(|a| a.to_ascii_lowercase());
    for name in names {
        if claimed.contains(&name.to_ascii_lowercase()) {
            continue;
        }
        let mut id = format!("{id_prefix}-{}", slug_of(&name));
        let mut n = 2;
        while out.iter().any(|c| c.id == id) {
            id = format!("{id_prefix}-{}-{n}", slug_of(&name));
            n += 1;
        }
        out.push(GameCandidate {
            id,
            relative_path: name.clone(),
            arch: arch_of(&name).map(str::to_string),
            recommended: false,
        });
    }

    Ok(out)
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
        // 框架依赖的 Emuera 在没装 Desktop Runtime 的机器上**不会报错给我们**：
        // apphost 弹个框自己退出，启动器只看到窗口没了。先明确拦下，玩家至少知道装什么。
        let emuera_exe = ctx
            .executable_relative_path
            .to_ascii_lowercase()
            .contains("emuera");
        if emuera_exe && !crate::platform::dotnet::present() {
            return Err(PrepareError::new("缺少 .NET 运行时")
                .detail("未找到 dotnet/shared 下的 Microsoft.WindowsDesktop.App 或 Microsoft.NETCore.App")
                .code(ErrorCode::RuntimeMissing));
        }
        let program =
            resolve_executable_in(&ctx.game_root, &ctx.executable_relative_path).map_err(|err| {
                PrepareError::new(err.message).detail(
                    err.detail
                        .unwrap_or_else(|| format!("cwd={}", ctx.game_root.display())),
                )
            })?;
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
    }
}
