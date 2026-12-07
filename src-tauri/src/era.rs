//! era 系引擎的启动面探测。
//!
//! 判据来自多盘实测：引擎可执行体稳定前缀是 `Emuera`，版本号 / 汉化标记 / 分支名都在其后。
//! 同目录的 `update.exe` 一类不是游戏本体，不能退化成「根目录任意 exe 都算候选」。

use std::path::Path;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EraCandidate {
    pub id: String,
    pub label: String,
    pub relative_path: String,
    pub arch: Option<String>,
    pub notes: String,
}

const KNOWN: &[(&str, &str, &str, &str)] = &[
    (
        "Emuera_LazyLoadingV3.0_x64.exe",
        "eratw-lazyloading-x64",
        "x64",
        "x64 懒加载版",
    ),
    (
        "Emuera_LazyLoadingV3.0_x86.exe",
        "eratw-lazyloading-x86",
        "x86",
        "x86 懒加载版",
    ),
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
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name);
    let slug: String = stem
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "exe".to_string()
    } else {
        trimmed
    }
}

/// 列举目录根层的 `Emuera*.exe`；已知档位在前，其余按文件名排序。
#[tauri::command]
pub fn baka_era_probe(dir: String) -> Result<Vec<EraCandidate>, String> {
    let root = Path::new(&dir);
    if !root.is_dir() {
        return Err(format!("目录不可用：{dir}"));
    }
    let entries = std::fs::read_dir(root).map_err(|e| format!("读取目录失败：{e}"))?;

    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
        if !is_file {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("emuera") && lower.ends_with(".exe") {
            names.push(name);
        }
    }

    let mut out: Vec<EraCandidate> = Vec::new();
    let mut claimed: Vec<String> = Vec::new();

    for (file, id, arch, label) in KNOWN {
        if let Some(hit) = names.iter().find(|n| n.eq_ignore_ascii_case(file)) {
            claimed.push(hit.to_ascii_lowercase());
            out.push(EraCandidate {
                id: id.to_string(),
                label: format!("{label}（推荐）"),
                relative_path: hit.clone(),
                arch: Some(arch.to_string()),
                notes: "引擎命名家族内的已知档位。".to_string(),
            });
        }
    }

    names.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
    for name in names {
        if claimed.contains(&name.to_ascii_lowercase()) {
            continue;
        }
        let mut id = format!("eratw-{}", slug_of(&name));
        let mut n = 2;
        while out.iter().any(|c| c.id == id) {
            id = format!("eratw-{}-{n}", slug_of(&name));
            n += 1;
        }
        out.push(EraCandidate {
            id,
            label: name.clone(),
            relative_path: name.clone(),
            arch: arch_of(&name).map(str::to_string),
            notes: "命名家族命中，档位未经验证。".to_string(),
        });
    }

    Ok(out)
}
