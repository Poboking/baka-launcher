use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;

/* ------------------------------- 预检 ------------------------------- */

/// `launcher_content_plan`：只读预检（解到暂存，**不写游戏根**）。
pub fn plan(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    archive_path: &str,
    limits: Option<StagingLimits>,
) -> LauncherResult<ContentPlanDto> {
    let layout = host.layout.clone();
    let instance = store::load_instance(&layout, instance_id)?;
    layout.ensure_instance_dirs(instance_id)?;

    let archive = validate_archive_argument(archive_path)?;
    let limits = limits.unwrap_or(default_staging_limits()?);
    let limits = archive::cap_staging_limits(limits);

    let plan_id = new_plan_id();
    let staging = layout.staging_plan_dir(instance_id, &plan_id)?;
    if staging.exists() {
        return Err(internal("暂存目录已存在，未复用").detail(staging.display().to_string()));
    }
    std::fs::create_dir_all(&staging).map_err(|e| io_failure("创建暂存目录", &staging, &e))?;

    let outcome = build_plan(
        host, &layout, &instance, &archive, &plan_id, &staging, &limits,
    );
    match outcome {
        Ok(stored) => {
            let dto = plan_dto(&plan_id, &stored);
            store::write_json(&staging.join(PLAN_FILE), &stored)?;
            host.emit_instance_change("updated", instance_id);
            Ok(dto)
        }
        Err(err) => {
            // 预检失败不留半成品暂存（与 `extract_staging` 的清扫口径一致）
            let _ = std::fs::remove_dir_all(&staging);
            Err(err)
        }
    }
}

/// `archivePath` 是用户在原生对话框里选中的**输入件**（唯一允许从外部进来的绝对路径）；
/// 这里只做形态闸：本机绝对路径、存在、是文件、非 UNC、无控制字符。
///
/// 存档导入（`saves::plan_import`）复用同一道闸——两条链路对"输入件"的口径只此一份。
pub(crate) fn validate_archive_argument(archive_path: &str) -> LauncherResult<PathBuf> {
    if archive_path.trim().is_empty() || archive_path.chars().any(|c| c.is_control()) {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "没有选中有效的压缩包（应由原生文件对话框给出）",
        ));
    }
    let path = PathBuf::from(archive_path);
    if !path.is_absolute() {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "压缩包必须是本机绝对路径")
                .detail(archive_path.to_string()),
        );
    }
    // 判 UNC 必须先剥 `\\?\`：本机盘经 canonical / 原生对话框回来就是那个形态，
    // 只看字符串开头会把玩家自己的 D 盘当成远程盘拒掉（与建实例那条闸同一口径）。
    if paths::is_network_path(&path) {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "不支持网络路径上的压缩包")
                .detail(archive_path.to_string()),
        );
    }
    let path = paths::strip_verbatim(&path);
    if !path.is_file() {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "压缩包不存在或不是文件")
                .detail(path.display().to_string()),
        );
    }
    Ok(path)
}

fn build_plan(
    host: &Arc<LauncherHost>,
    layout: &LauncherLayout,
    instance: &StoredInstance,
    archive: &Path,
    plan_id: &str,
    staging: &Path,
    limits: &StagingLimits,
) -> LauncherResult<StoredPlan> {
    let container = staging.join(STAGING_CONTAINER);
    std::fs::copy(archive, &container).map_err(|e| io_failure("抄入暂存区", &container, &e))?;
    let extracted = archive::extract_staging(staging, STAGING_CONTAINER, STAGING_UNPACKED, limits)
        .map_err(archive_error)?;
    let _ = std::fs::remove_file(&container);
    let unpacked = staging.join(STAGING_UNPACKED);

    let manifest_path = match (
        unpacked.join(MANIFEST_FILE).is_file(),
        unpacked.join(EXTERNAL_MANIFEST_FILE).is_file(),
    ) {
        (true, false) => unpacked.join(MANIFEST_FILE),
        (false, true) => unpacked.join(EXTERNAL_MANIFEST_FILE),
        (true, true) => {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "内容包里同时有 pack.json 与 baka.package.json，已拒绝",
            )
            .detail(format!("{}", unpacked.display())));
        }
        (false, false) => {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "内容包里没有清单").detail(
                    format!("{}：缺 pack.json / baka.package.json", unpacked.display()),
                ),
            );
        }
    };
    let manifest_bytes = std::fs::read(&manifest_path).map_err(|e| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "内容包清单读不出来")
            .detail(format!("{}：{e}", manifest_path.display()))
    })?;
    let manifest: PackManifestDto = serde_json::from_slice(&manifest_bytes).map_err(|e| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "包清单无法解析").detail(e.to_string())
    })?;
    // 外部清单在暂存里落成内部名：apply 之后整条链路只认识 `pack.json` 一份。
    // 字节原样复制——签名验的是它，改一个空格就与来源脱钩了。
    if manifest_path.file_name().and_then(|name| name.to_str()) == Some(EXTERNAL_MANIFEST_FILE) {
        let internal = unpacked.join(MANIFEST_FILE);
        std::fs::write(&internal, &manifest_bytes)
            .map_err(|e| io_failure("落内部清单", &internal, &e))?;
    }
    validate_manifest(&manifest, instance)?;

    // 包内条目：只认 `{rootId}/{path}`（清单是唯一权威，多余条目只报不计）
    let available: BTreeMap<String, u64> = extracted
        .entries
        .iter()
        .map(|entry| (entry.path.clone(), entry.bytes))
        .collect();

    let mut staged: Vec<StagedFile> = Vec::new();
    let mut additions: Vec<FileRefDto> = Vec::new();
    let mut overwrites: Vec<FileRefDto> = Vec::new();
    let mut merges: Vec<FileRefDto> = Vec::new();
    let mut conflicts: Vec<ConflictDto> = Vec::new();
    let mut targets: Vec<TargetDto> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut roots: HashMap<String, PathBuf> = HashMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    let packs = load_installed(layout, &instance.id)?;
    let index = ownership_index(&packs);
    let merge_roots = merge_roots(host, instance);

    let mut installed_ids: BTreeSet<String> = packs.iter().map(|p| p.pack_id.clone()).collect();
    installed_ids.remove(&manifest.id);

    for file in &manifest.files {
        let root_id = file.root_id.trim();
        if let Some(problem) = root_id_problem(root_id) {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceNotApproved,
                "清单里的内容根 id 形状非法，已拒绝",
            )
            .detail(format!("{}：{problem}", manifest.id)));
        }
        let spec = content_root(instance, root_id).ok_or_else(|| {
            LauncherErrorDto::new(
                ErrorCode::SourceNotApproved,
                "内容包的目标根不在实例已声明的内容根内，已拒绝",
            )
            .detail(format!(
                "rootId={root_id}（{} / {}）",
                manifest.id, file.path
            ))
        })?;
        if instance.isolation == "shared" && !spec.writable_in_shared {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceNotApproved,
                "该内容根在共享实例下未声明可写，需先逐根授权",
            )
            .detail(format!("rootId={root_id}（{}）", spec.label)));
        }
        if let Some(accepts) = spec.accepts.as_ref() {
            if !accepts.iter().any(|kind| kind == &manifest.kind) {
                return Err(LauncherErrorDto::new(
                    ErrorCode::ContentConflict,
                    "目标内容根不接受该类型的包，已拒绝",
                )
                .detail(format!(
                    "rootId={root_id} 接受 [{}]，包类型为 {}",
                    accepts.join("、"),
                    manifest.kind
                )));
            }
        }

        let path = paths::normalize_relative(&file.path)?;
        let key = format!("{root_id}/{path}");
        if !seen.insert(ref_key(root_id, &path)) {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "清单里同一路径声明了两次，已拒绝",
            )
            .detail(key));
        }
        if !is_hex_sha256(&file.sha256) {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "清单里的文件哈希不是 sha256，已拒绝",
            )
            .detail(format!("{key}：{:?}", file.sha256)));
        }

        let Some(&declared_bytes) = available.get(&key) else {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "清单里声明的文件不在包内",
            )
            .detail(format!("缺少条目 {key}（包内条目名 = 根 id + 相对路径）")));
        };
        let source = paths::resolve_relative(&unpacked, &key)?;
        let bytes = std::fs::read(&source).map_err(|e| io_failure("读取包内条目", &source, &e))?;
        let actual = trust::sha256_bytes(&bytes);
        if actual != file.sha256.to_lowercase() || declared_bytes != bytes.len() as u64 {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveInvalid,
                "包内文件与清单对不上，已拒绝（清单可能被改过）",
            )
            .detail(format!(
                "{key}：清单 sha256={} / size={}，实测 sha256={} / size={}",
                file.sha256,
                file.size,
                actual,
                bytes.len()
            )));
        }

        let root_path = match roots.get(root_id) {
            Some(cached) => cached.clone(),
            None => {
                let resolved = write_root(instance, layout, root_id, false)?;
                roots.insert(root_id.to_string(), resolved.clone());
                resolved
            }
        };
        let target = paths::resolve_relative(&root_path, &path)?;
        paths::assert_no_reparse_between(&root_path, &target)?;
        if !targets.iter().any(|item| item.root_id == root_id) {
            targets.push(TargetDto {
                root_id: root_id.to_string(),
                relative_path: String::new(),
            });
        }

        let owner = index.get(&ref_key(root_id, &path)).cloned();
        let owners = owners_for(&packs, root_id, &path);
        let filename = target
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let parent = target.parent().map(Path::to_path_buf).unwrap_or_default();
        let variant = if target.exists() {
            None
        } else {
            case_variant(&parent, &filename)
        };

        if target.exists() && !target.is_file() {
            return Err(LauncherErrorDto::new(
                ErrorCode::ContentConflict,
                "目标路径已被目录占用，无法写入文件",
            )
            .detail(target.display().to_string()));
        }

        let merge_requested = is_merge_candidate(merge_roots.contains(root_id), &path);
        let all_merge = !owners.is_empty() && owners.iter().all(|(_, merge)| *merge);
        let self_only = owners.len() == 1 && owners[0].0 == manifest.id;
        // 补丁资源通常是把改过的整张 CSV 直接盖回游戏根：若走 csv-rows 行追加，
        // 基座旧行仍在、补丁新行只能堆在后面，修改行不生效或产生重复键。
        // 只有补丁 CSV 的所有数据键都是新增时才按增量行合并，其余按整文件替换。
        let patch_csv_replace = manifest.kind == "patch"
            && merge_requested
            && target.is_file()
            && patch_csv_replaces(&target, &bytes);
        let merge = merge_requested
            && !patch_csv_replace
            && variant.is_none()
            && (owners.is_empty() || all_merge || (self_only && owners[0].1));

        if merge {
            merges.push(FileRefDto {
                root_id: root_id.to_string(),
                path: path.clone(),
            });
        } else if let Some(other) = owner.as_ref().filter(|id| *id != &manifest.id) {
            conflicts.push(ConflictDto {
                root_id: root_id.to_string(),
                path: path.clone(),
                kind: "other-pack".to_string(),
                existing_pack_id: Some(other.clone()),
                existing_path: None,
                resolution: "abort".to_string(),
            });
        } else if !target.exists() {
            if let Some(existing) = variant {
                conflicts.push(ConflictDto {
                    root_id: root_id.to_string(),
                    path: path.clone(),
                    kind: "case-collision".to_string(),
                    existing_pack_id: index.get(&ref_key(root_id, &existing)).cloned(),
                    existing_path: Some(existing),
                    resolution: "abort".to_string(),
                });
            } else {
                additions.push(FileRefDto {
                    root_id: root_id.to_string(),
                    path: path.clone(),
                });
            }
        } else if owner.as_deref() == Some(manifest.id.as_str()) {
            // 自己的旧版本文件：升级覆盖，不算冲突
            overwrites.push(FileRefDto {
                root_id: root_id.to_string(),
                path: path.clone(),
            });
        } else {
            conflicts.push(ConflictDto {
                root_id: root_id.to_string(),
                path: path.clone(),
                kind: "base-file".to_string(),
                existing_pack_id: None,
                existing_path: None,
                resolution: "abort".to_string(),
            });
        }

        staged.push(StagedFile {
            root_id: root_id.to_string(),
            path,
            sha256: actual,
            bytes: bytes.len() as u64,
        });
    }

    // 依赖 / 声明冲突（§10.2：命中即 abort，用户卸载冲突包后重试）
    let mut missing_requirements: Vec<String> = Vec::new();
    for requirement in manifest.requires.iter().flatten() {
        // 自依赖就是环：直接拒，不进"缺依赖"列表（否则玩家永远装不上也看不懂）。
        if requirement.id == manifest.id {
            return Err(
                LauncherErrorDto::new(ErrorCode::PluginDependency, "内容包不能依赖自身")
                    .detail(format!("packId={}", manifest.id)),
            );
        }
        let installed_pack = packs.iter().find(|p| p.pack_id == requirement.id);
        match check_requirement_version(
            requirement,
            installed_pack.and_then(|p| p.manifest.as_ref()),
        ) {
            Ok(()) => {}
            Err(reason) => missing_requirements.push(reason),
        }
    }
    if let Some(declared) = manifest.conflicts.as_ref() {
        let hit: Vec<&String> = declared
            .iter()
            .filter(|id| installed_ids.contains(id.as_str()))
            .collect();
        if !hit.is_empty() {
            return Err(LauncherErrorDto::new(
                ErrorCode::PluginDependency,
                "包声明与已安装的内容冲突，已拒绝",
            )
            .detail(
                hit.iter()
                    .map(|id| id.as_str())
                    .collect::<Vec<_>>()
                    .join("、"),
            ));
        }
    }

    // 包内多余条目：只报名（清单是权威，未声明的文件不会被安装）
    let declared: BTreeSet<String> = staged
        .iter()
        .map(|file| format!("{}/{}", file.root_id, file.path))
        .collect();
    let mut extras: Vec<&String> = available
        .keys()
        .filter(|name| {
            let name = name.as_str();
            name != MANIFEST_FILE
                && name != EXTERNAL_MANIFEST_FILE
                && name != EXTERNAL_SIGNATURE_FILE
                && !declared.contains(name)
        })
        .collect();
    if !extras.is_empty() {
        extras.sort();
        let preview: Vec<String> = extras
            .iter()
            .take(MAX_LISTED_EXTRAS)
            .map(|name| (*name).clone())
            .collect();
        warnings.push(format!(
            "包内有 {} 个条目不在清单中，将不会安装：{}{}",
            extras.len(),
            preview.join("、"),
            if extras.len() > MAX_LISTED_EXTRAS {
                "…"
            } else {
                ""
            }
        ));
    }
    for conflict in &conflicts {
        if conflict.kind == "case-collision" {
            warnings.push(format!(
                "大小写碰撞：{}/{} 与既有 {} 在大小写不敏感的文件系统上等价",
                conflict.root_id,
                conflict.path,
                conflict.existing_path.as_deref().unwrap_or("同名条目")
            ));
        }
    }
    if staged.is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "内容包清单没有声明任何文件，已拒绝",
        )
        .detail(format!("{}（{}）", manifest.id, plan_id)));
    }

    let created = unix_ms();
    Ok(StoredPlan {
        schema_version: CONTENT_SCHEMA_VERSION,
        instance_id: instance.id.clone(),
        created_at: iso_from_unix_ms(created),
        expires_at: iso_from_unix_ms(created + PLAN_TTL_MS),
        manifest,
        targets,
        additions,
        overwrites,
        merges,
        conflicts,
        missing_requirements,
        warnings,
        staged,
    })
}

/// 判断补丁包里的 CSV 是否应整文件替换现有文件，而不是按行追加。
///
/// 风险：把修改既有行的补丁 CSV 当成增量行合并，基座旧行保留、补丁行追加，
/// 补丁不生效或产生重复主键。反过来把纯新增行的小补丁整文件替换，会抹掉基座数据。
fn patch_csv_replaces(target: &Path, patch_bytes: &[u8]) -> bool {
    let Ok(base_bytes) = std::fs::read(target) else {
        return false;
    };
    patch_csv_replaces_bytes(&base_bytes, patch_bytes)
}

fn patch_csv_replaces_bytes(base_bytes: &[u8], patch_bytes: &[u8]) -> bool {
    let base_rows = csv_row_keys(base_bytes);
    let patch_rows = csv_row_keys(patch_bytes);
    if base_rows.is_empty() || patch_rows.is_empty() {
        return false;
    }
    if patch_rows.iter().any(|key| base_rows.contains(key)) {
        return true;
    }
    // 全量重编号后的新表：行数与基座相当或更多，按整表替换处理，避免旧表行残留。
    base_rows.len() >= 4 && patch_rows.len() >= base_rows.len()
}

fn csv_row_keys(bytes: &[u8]) -> BTreeSet<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut keys = BTreeSet::new();
    for raw in text.lines() {
        let line = raw.trim_start_matches('\u{feff}').trim();
        if line.is_empty()
            || line.starts_with(';')
            || line.starts_with('#')
            || line.starts_with("//")
        {
            continue;
        }
        let first = line
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches('"');
        if !first.is_empty() {
            keys.insert(first.to_string());
        }
    }
    keys
}

fn merge_roots(host: &Arc<LauncherHost>, instance: &StoredInstance) -> BTreeSet<String> {
    let mut roots = BTreeSet::new();
    let mut collect = |specs: &[Value]| {
        for spec in specs {
            let Ok(parsed) = serde_json::from_value::<ContentRootSpecDto>(spec.clone()) else {
                continue;
            };
            if parsed.merge_mode.as_deref() == Some("csv-rows") {
                roots.insert(parsed.id);
            }
        }
    };
    collect(&instance.content_roots);
    // 老实例的 contentRoots 是建实例时抄下来的，没有后来新增的 mergeMode；
    // 定义是唯一权威，在这里补一层，不要求玩家重建实例。
    if let Ok(def) = host.games.definition(&instance.game_id) {
        collect(&def.content_roots);
    }
    roots
}

fn validate_manifest(manifest: &PackManifestDto, instance: &StoredInstance) -> LauncherResult<()> {
    if manifest.schema_version != 1 {
        return Err(LauncherErrorDto::new(
            ErrorCode::SchemaUnsupported,
            "内容包清单版本不受支持，请升级应用",
        )
        .detail(format!("schemaVersion={}", manifest.schema_version)));
    }
    if !paths::valid_component(&manifest.id) {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "内容包 id 不是合法的单段名，已拒绝",
        )
        .detail(format!("id={:?}", manifest.id)));
    }
    if manifest.name.trim().is_empty() || manifest.version.trim().is_empty() {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "内容包清单缺少名称或版本，已拒绝",
        )
        .detail(format!("id={}", manifest.id)));
    }
    if instance.isolation != "copy"
        && instance.isolation != "shared"
        && instance.isolation != "overlay"
    {
        return Err(LauncherErrorDto::new(
            ErrorCode::PlatformUnsupported,
            "这个隔离模式暂不支持安装内容包",
        )
        .detail(format!("isolation={}", instance.isolation)));
    }
    if instance.game_id != manifest.game_id {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "内容包声明的游戏与实例不一致，已拒绝",
        )
        .detail(format!(
            "包 {} / 实例 {}",
            manifest.game_id, instance.game_id
        )));
    }
    Ok(())
}

fn plan_dto(plan_id: &str, stored: &StoredPlan) -> ContentPlanDto {
    ContentPlanDto {
        plan_id: plan_id.to_string(),
        manifest: stored.manifest.clone(),
        targets: stored.targets.clone(),
        additions: stored.additions.clone(),
        overwrites: stored.overwrites.clone(),
        merges: stored.merges.clone(),
        conflicts: stored.conflicts.clone(),
        missing_requirements: stored.missing_requirements.clone(),
        warnings: stored.warnings.clone(),
        expires_at: stored.expires_at.clone(),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// 风险：对话框/落盘串带 `\\?\` 前缀时被"看 `\\` 就拒"的闸判成网络压缩包 ——
    /// 本机 ZIP 一律装不上（内容包预检与存档导入共用这道闸）。
    #[test]
    fn verbatim_local_archive_passes_the_network_gate() {
        let dir = crate::engine::tests::TestDir::new("content-archive-verbatim");
        let archive = dir.join("pack.zip");
        std::fs::write(&archive, b"PK").expect("写压缩包");

        let resolved = validate_archive_argument(&format!(r"\\?\{}", archive.display()))
            .expect("本机盘上的压缩包必须通过");
        assert_eq!(
            resolved, archive,
            "返回值要归一成 DOS 形态，别把前缀带进计划"
        );

        let err = validate_archive_argument(r"\\?\UNC\server\share\pack.zip")
            .expect_err("verbatim UNC 仍然要拒");
        assert!(err.message.contains("网络路径"), "{}", err.message);
    }

    /// 风险：补丁 CSV 修改既有行却走按行追加，基座旧行保留、补丁不生效或产生重复键。
    #[test]
    fn patch_csv_replaces_modified_rows_but_merges_new_rows() {
        let base = b"\xef\xbb\xbf;\xe6\x84\x9f\xe8\xa6\x9a\r\n0,A\r\n1,B\r\n2,C\r\n3,D\r\n";
        // 修改既有键：整表替换
        assert!(patch_csv_replaces_bytes(
            base,
            b"0,A2\r\n1,B\r\n2,C\r\n3,D\r\n"
        ));
        // 完整复制基座并追加：整表替换（同样保留全部基座行）
        assert!(patch_csv_replaces_bytes(
            base,
            b"0,A\r\n1,B\r\n2,C\r\n3,D\r\n4,E\r\n"
        ));
        // 只含新增键的小增量：按行合并
        assert!(!patch_csv_replaces_bytes(base, b";add\r\n4,E\r\n5,F\r\n"));
        // 全量重编号的新表：整表替换，旧行不能残留
        assert!(patch_csv_replaces_bytes(
            base,
            b"10,W\r\n11,X\r\n12,Y\r\n13,Z\r\n"
        ));
        // 纯注释：不触发替换
        assert!(!patch_csv_replaces_bytes(base, b";only comment\r\n"));
    }
}
