use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use super::*;

/* ------------------------------- 读已装 ------------------------------- */

pub(super) struct InstalledPack {
    pub(super) pack_id: String,
    pub(super) manifest: Option<PackManifestDto>,
    pub(super) ownership: Option<OwnershipDoc>,
    pub(super) state: Option<PackStateDoc>,
}

pub(super) fn installed_pack_ids(
    layout: &LauncherLayout,
    instance_id: &str,
) -> LauncherResult<Vec<String>> {
    let dir = layout.content_dir(instance_id)?;
    let mut ids = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                ids.push(entry.file_name().to_string_lossy().to_string());
            }
        }
    }
    ids.sort();
    Ok(ids)
}

pub(super) fn load_ownership(
    layout: &LauncherLayout,
    instance_id: &str,
    pack_id: &str,
) -> LauncherResult<Option<OwnershipDoc>> {
    let doc = store::read_json::<OwnershipDoc>(
        &layout
            .pack_dir(instance_id, pack_id)?
            .join(paths::OWNERSHIP_FILE),
        "内容包 ownership",
    )?;
    if let Some(doc) = doc.as_ref() {
        for file in &doc.files {
            guard_file_ref(&file.root_id, &file.path, "ownership.json")?;
        }
    }
    Ok(doc)
}

pub(super) fn load_state(
    layout: &LauncherLayout,
    instance_id: &str,
    pack_id: &str,
) -> LauncherResult<Option<PackStateDoc>> {
    store::read_json::<PackStateDoc>(
        &layout
            .pack_dir(instance_id, pack_id)?
            .join(paths::PACK_STATE_FILE),
        "内容包状态",
    )
}

pub(super) fn load_manifest(
    layout: &LauncherLayout,
    instance_id: &str,
    pack_id: &str,
) -> LauncherResult<Option<PackManifestDto>> {
    store::read_json::<PackManifestDto>(
        &layout
            .pack_dir(instance_id, pack_id)?
            .join(paths::PACK_MANIFEST_FILE),
        "内容包清单",
    )
}

/// 内容包依赖版本约束：空串/`*` 视为任意；其余按工坊同一套 semver 范围解析。
///
/// `Ok(())` 表示满足；`Err(原因)` 表示缺包、版本不满足或要求串无法解析。
/// 已装版本号不是 semver 时按不满足处理——不能证明满足就不静默放行。
pub(super) fn check_requirement_version(
    requirement: &ManifestRequirementDto,
    installed: Option<&PackManifestDto>,
) -> Result<(), String> {
    // 先确认依赖确实已装：`*`/空版本只表示“任意版本”，不表示“可以缺失”。
    let Some(manifest) = installed else {
        return Err(format!("缺少依赖包 {}", requirement.id));
    };
    let range_raw = requirement.version.trim();
    if range_raw.is_empty() || range_raw == "*" {
        return Ok(());
    }
    let Some(range) = crate::engine::workshop::resolve::VersionReq::parse(range_raw) else {
        return Err(format!("依赖要求无法解析：{} {}", requirement.id, requirement.version));
    };
    let Some(version) = crate::engine::workshop::resolve::Version::parse(&manifest.version) else {
        return Err(format!("{} 已装版本 {} 无法识别", requirement.id, manifest.version));
    };
    if range.matches(&version) {
        Ok(())
    } else {
        Err(format!(
            "{} 已装 {}，不满足要求 {}",
            requirement.id,
            manifest.version,
            range.raw()
        ))
    }
}

pub(super) fn load_installed(
    layout: &LauncherLayout,
    instance_id: &str,
) -> LauncherResult<Vec<InstalledPack>> {
    let mut out = Vec::new();
    for pack_id in installed_pack_ids(layout, instance_id)? {
        out.push(InstalledPack {
            manifest: load_manifest(layout, instance_id, &pack_id)?,
            ownership: load_ownership(layout, instance_id, &pack_id)?,
            state: load_state(layout, instance_id, &pack_id)?,
            pack_id,
        });
    }
    Ok(out)
}

/// 重建 overlay 时按 loadOrder 重放的包（只含启用且有 ownership 的包）。
pub(crate) struct RebuildPack {
    pub pack_id: String,
    pub order: i64,
    pub files: Vec<RebuildFile>,
}

pub(crate) struct RebuildFile {
    pub root_id: String,
    pub path: String,
    pub merge: bool,
}

pub(crate) fn installed_packs_for_rebuild(
    layout: &LauncherLayout,
    instance_id: &str,
) -> LauncherResult<Vec<RebuildPack>> {
    let mut out: Vec<RebuildPack> = load_installed(layout, instance_id)?
        .into_iter()
        .filter_map(|pack| {
            let state = pack.state?;
            if !state.enabled {
                return None;
            }
            let ownership = pack.ownership?;
            Some(RebuildPack {
                pack_id: pack.pack_id,
                order: state.order,
                files: ownership
                    .files
                    .into_iter()
                    .map(|file| RebuildFile {
                        root_id: file.root_id,
                        path: file.path,
                        merge: file.merge,
                    })
                    .collect(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.pack_id.cmp(&b.pack_id))
    });
    Ok(out)
}

/// 内容根在游戏根内的相对前缀（`""` = 根本身）。只读声明，不拼绝对路径。
pub(crate) fn content_root_relative(instance: &StoredInstance, root_id: &str) -> Option<String> {
    content_root(instance, root_id).map(|spec| spec.relative_path)
}

/// 全库 ownership 索引：`(rootId, path)`（大小写折叠）→ 包 id。
pub(super) fn ownership_index(packs: &[InstalledPack]) -> HashMap<String, String> {
    let mut index = HashMap::new();
    for pack in packs {
        let Some(ownership) = pack.ownership.as_ref() else {
            continue;
        };
        for file in &ownership.files {
            index
                .entry(ref_key(&file.root_id, &file.path))
                .or_insert_with(|| pack.pack_id.clone());
        }
    }
    index
}

/// 一个路径的全部 owner（合并文件允许一条路径有多个 owner）。
pub(super) fn owners_for(
    packs: &[InstalledPack],
    root_id: &str,
    path: &str,
) -> Vec<(String, bool)> {
    let key = ref_key(root_id, path);
    let mut owners = Vec::new();
    for pack in packs {
        let Some(ownership) = pack.ownership.as_ref() else {
            continue;
        };
        if let Some(file) = ownership
            .files
            .iter()
            .find(|file| ref_key(&file.root_id, &file.path) == key)
        {
            owners.push((pack.pack_id.clone(), file.merge));
        }
    }
    owners
}

/* ------------------------------- 列表 / 诊断 ------------------------------- */

pub(super) fn file_present(
    layout: &LauncherLayout,
    instance: &StoredInstance,
    pack_id: &str,
    file: &OwnedFile,
) -> (bool, bool) {
    let Ok(root) = write_root(instance, layout, &file.root_id, false) else {
        return (false, false);
    };
    let Ok(target) = paths::resolve_relative(&root, &file.path) else {
        return (false, false);
    };
    if !target.is_file() {
        return (false, false);
    }
    if file.merge {
        // 合并文件的目标是合成结果，不能拿整文件哈希对贡献哈希；
        // 校验包内副本仍在、且仍是安装时那份贡献。
        let Ok(payload) = layout.pack_payload_dir(&instance.id, pack_id) else {
            return (true, false);
        };
        let Ok(source) =
            paths::resolve_relative(&payload, &format!("{}/{}", file.root_id, file.path))
        else {
            return (true, false);
        };
        return match trust::sha256_file(&source) {
            Ok(digest) => (true, digest.sha256 == file.sha256),
            Err(_) => (true, false),
        };
    }
    match trust::sha256_file(&target) {
        Ok(digest) => (true, digest.sha256 == file.sha256),
        Err(_) => (true, false),
    }
}

pub fn list(
    host: &Arc<LauncherHost>,
    instance_id: &str,
) -> LauncherResult<Vec<InstalledContentDto>> {
    let layout = host.layout.clone();
    let instance = store::load_instance(&layout, instance_id)?;
    let packs = load_installed(&layout, instance_id)?;
    // 计数与诊断同源：列表和「诊断」按钮不可能再说出两套问题数。
    let issues = scan_issues(&layout, &instance, &packs);
    let mut counts: HashMap<String, u32> = HashMap::new();
    for issue in &issues {
        *counts.entry(issue.pack_id.clone()).or_default() += 1;
    }
    let mut out = Vec::new();
    for pack in &packs {
        let issue_count = counts.get(&pack.pack_id).copied().unwrap_or(0);
        let Some(manifest) = pack.manifest.clone() else {
            // 装坏了：不藏起来（铁律 4），用最小形状如实报出
            out.push(InstalledContentDto {
                manifest: PackManifestDto {
                    schema_version: CONTENT_SCHEMA_VERSION,
                    id: pack.pack_id.clone(),
                    name: pack.pack_id.clone(),
                    version: String::new(),
                    kind: String::new(),
                    game_id: instance.game_id.clone(),
                    files: Vec::new(),
                    load_order: 0,
                    requires: None,
                    conflicts: None,
                    author: None,
                    license: None,
                    homepage: None,
                    description: None,
                    capabilities: None,
                    game_version: None,
                    api_version: None,
                    save_impact: None,
                    entrypoints: None,
                    extra: BTreeMap::new(),
                },
                enabled: false,
                order: -1,
                installed_at: String::new(),
                owned_files: Vec::new(),
                status: "broken".to_string(),
                issue_count,
                file_count: 0,
                total_bytes: 0,
            });
            continue;
        };
        let owned: Vec<FileRefDto> = pack
            .ownership
            .as_ref()
            .map(|doc| {
                doc.files
                    .iter()
                    .map(|file| FileRefDto {
                        root_id: file.root_id.clone(),
                        path: file.path.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        // `broken` 只看记录是否完整；`conflict` 覆盖缺文件、哈希变化和归属冲突。
        let status = if pack.ownership.is_none() {
            "broken"
        } else if issue_count > 0 {
            "conflict"
        } else {
            "ok"
        };
        let file_count = manifest.files.len() as u64;
        let total_bytes = manifest.files.iter().map(|file| file.size).sum::<u64>();
        out.push(InstalledContentDto {
            manifest,
            enabled: pack.state.as_ref().map(|s| s.enabled).unwrap_or(true),
            order: pack.state.as_ref().map(|s| s.order).unwrap_or(-1),
            installed_at: pack
                .state
                .as_ref()
                .map(|s| s.installed_at.clone())
                .unwrap_or_default(),
            owned_files: owned,
            status: status.to_string(),
            issue_count,
            file_count,
            total_bytes,
        });
    }
    out.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.manifest.id.cmp(&b.manifest.id))
    });
    Ok(out)
}

/// 只读诊断（§6.6 `ContentDiagnosis`；码表之外的两档见 `IssueDto`）。
pub fn diagnose(host: &Arc<LauncherHost>, instance_id: &str) -> LauncherResult<DiagnosisDto> {
    let layout = host.layout.clone();
    let instance = store::load_instance(&layout, instance_id)?;
    let packs = load_installed(&layout, instance_id)?;
    let issues = scan_issues(&layout, &instance, &packs);
    Ok(DiagnosisDto {
        instance_id: instance_id.to_string(),
        issues,
    })
}

/// 列表与诊断共用的唯一扫描：问题只在这里算一次口径。
fn scan_issues(
    layout: &LauncherLayout,
    instance: &StoredInstance,
    packs: &[InstalledPack],
) -> Vec<IssueDto> {
    let mut issues: Vec<IssueDto> = Vec::new();

    for pack in packs {
        let pack_id = pack.pack_id.clone();
        let Some(ownership) = pack.ownership.as_ref() else {
            issues.push(IssueDto {
                pack_id: pack_id.clone(),
                code: "conflict".to_string(),
                path: None,
                message: "缺少 ownership.json：这个包的文件归属无法核对".to_string(),
            });
            continue;
        };
        if pack.manifest.is_none() {
            issues.push(IssueDto {
                pack_id: pack_id.clone(),
                code: "conflict".to_string(),
                path: None,
                message: "缺少 pack.json：安装记录已损坏".to_string(),
            });
        }
        // 停用会主动把本包文件从 overlay 撤下（启用时再从 payload 重放）；停用态下
        // 文件缺席、哈希不符或与他人争路径都是预期结果，不能计为冲突——否则干净停用
        // 一个包也会被标成 conflict、行内亮红「N 个问题」，与启停状态自相矛盾。
        // 记录完整性（ownership/manifest/孤儿副本/版本）、依赖与启用顺序仍照常检查。
        let enabled = pack.state.as_ref().map(|s| s.enabled).unwrap_or(true);
        for file in &ownership.files {
            if !enabled {
                continue;
            }
            let (present, matches) = file_present(&layout, &instance, &pack_id, file);
            if !present {
                issues.push(IssueDto {
                    pack_id: pack_id.clone(),
                    code: "missing-file".to_string(),
                    path: Some(format!("{}/{}", file.root_id, file.path)),
                    message: "本包写入的文件已不存在".to_string(),
                });
            } else if !matches {
                issues.push(IssueDto {
                    pack_id: pack_id.clone(),
                    code: "hash-mismatch".to_string(),
                    path: Some(format!("{}/{}", file.root_id, file.path)),
                    message: "文件内容已被改动（哈希与安装记录不符）".to_string(),
                });
            }
            let owners = owners_for(packs, &file.root_id, &file.path);
            let other = owners
                .iter()
                .find(|(id, merge)| id != &pack_id && (!file.merge || !*merge));
            if let Some((other, _)) = other {
                issues.push(IssueDto {
                    pack_id: pack_id.clone(),
                    code: "conflict".to_string(),
                    path: Some(format!("{}/{}", file.root_id, file.path)),
                    message: format!("同一路径同时归属 {other}，两个包会互相撤文件"),
                });
            }
        }
        // 孤儿：payload 里有、ownership 里没有（撤销过半截事务的痕迹）
        if let Ok(payload) = layout.pack_payload_dir(&instance.id, &pack_id) {
            let owned: BTreeSet<String> = ownership
                .files
                .iter()
                .map(|file| format!("{}/{}", file.root_id, file.path))
                .collect();
            for entry in walkdir::WalkDir::new(&payload)
                .follow_links(false)
                .into_iter()
                .flatten()
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                let Ok(rel) = entry.path().strip_prefix(&payload) else {
                    continue;
                };
                let name = rel.to_string_lossy().replace('\\', "/");
                if !owned.contains(&name) {
                    issues.push(IssueDto {
                        pack_id: pack_id.clone(),
                        code: "orphan-file".to_string(),
                        path: Some(name),
                        message: "包内副本里有不属于本包 ownership 的文件".to_string(),
                    });
                }
            }
        }
        if ownership.schema_version > CONTENT_SCHEMA_VERSION {
            issues.push(IssueDto {
                pack_id: pack_id.clone(),
                code: "conflict".to_string(),
                path: None,
                message: format!(
                    "ownership 版本 {} 高于本机支持的 {}，请升级应用",
                    ownership.schema_version, CONTENT_SCHEMA_VERSION
                ),
            });
        }
    }

    // 启用顺序异常：并列 order 的已启用包，加载次序不确定（插件侧同一判据）
    let mut by_order: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for pack in packs {
        let Some(state) = pack.state.as_ref() else {
            continue;
        };
        if state.order < 0 {
            issues.push(IssueDto {
                pack_id: pack.pack_id.clone(),
                code: "load-order".to_string(),
                path: None,
                message: format!(
                    "启用顺序异常：order 必须是 ≥0 的整数（当前 {}）",
                    state.order
                ),
            });
            continue;
        }
        if state.enabled {
            by_order
                .entry(state.order)
                .or_default()
                .push(pack.pack_id.clone());
        }
    }
    for (order, ids) in &by_order {
        if ids.len() < 2 {
            continue;
        }
        for id in ids {
            let others: Vec<&String> = ids.iter().filter(|other| *other != id).collect();
            issues.push(IssueDto {
                pack_id: id.clone(),
                code: "load-order".to_string(),
                path: None,
                message: format!(
                    "启用顺序异常：与 {} 并列在 {order}，加载次序不确定",
                    others
                        .iter()
                        .map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join("、")
                ),
            });
        }
    }

    // 依赖缺失/版本不满足（按已装清单判；不启用也算"装了"——启停是另一个维度）
    for pack in packs {
        let Some(manifest) = pack.manifest.as_ref() else {
            continue;
        };
        for requirement in manifest.requires.iter().flatten() {
            if requirement.id == pack.pack_id {
                issues.push(IssueDto {
                    pack_id: pack.pack_id.clone(),
                    code: "missing-dependency".to_string(),
                    path: None,
                    message: format!("循环依赖：{} 依赖自身", pack.pack_id),
                });
                continue;
            }
            let dep = packs.iter().find(|p| p.pack_id == requirement.id);
            match check_requirement_version(requirement, dep.and_then(|p| p.manifest.as_ref())) {
                Ok(()) => {}
                Err(reason) => issues.push(IssueDto {
                    pack_id: pack.pack_id.clone(),
                    code: "missing-dependency".to_string(),
                    path: None,
                    message: format!("依赖缺失：{reason}"),
                }),
            }
        }
    }

    issues.sort_by(|a, b| {
        a.pack_id
            .cmp(&b.pack_id)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.code.cmp(&b.code))
            .then_with(|| a.message.cmp(&b.message))
    });
    issues
}
