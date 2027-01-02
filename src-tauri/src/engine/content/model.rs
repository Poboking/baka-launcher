use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::*;

/// 计划 / 状态 / ownership 的结构版本（升高 = 旧版应用必须拒读，不静默迁移）。
pub const CONTENT_SCHEMA_VERSION: u32 = 1;
/// 计划有效期：预检与确认之间不持有实例锁，只能靠时间界（§10.1「关键不变量」）。
pub const PLAN_TTL_MS: u128 = 10 * 60 * 1000;

pub(super) const PLAN_FILE: &str = "plan.json";
/// 暂存容器名：必须过共享表的命名闸（小写 `[a-z0-9._-]` + `.zip` 后缀）。
pub(super) const STAGING_CONTAINER: &str = "pack.zip";
pub(super) const STAGING_UNPACKED: &str = "unpacked";
pub(super) const MANIFEST_FILE: &str = "pack.json";
/// 对外包清单（`P5-0` 冻结）：工坊包在外层带 `baka.package.json` + 签名，进链路后
/// 与本地内容包走同一条落盘路径。清单按顺序找，先找到的为准；两个都在 ⇒ 拒（不猜用哪个）。
pub(super) const EXTERNAL_MANIFEST_FILE: &str = "baka.package.json";
/// 外部包签名文件名：进暂存后不再是"多余条目"，也不参与落盘（签名属于来源，不属于内容）。
pub(super) const EXTERNAL_SIGNATURE_FILE: &str = "baka.package.sig";
/// 计划里列出的「包内多余条目」上限（全列会把 UI 打满）。
pub(super) const MAX_LISTED_EXTRAS: usize = 5;

/// `ContentFileRef`（计划、ownership、冲突决议共用这一形状）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRefDto {
    pub root_id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestFileDto {
    pub root_id: String,
    pub path: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestRequirementDto {
    pub id: String,
    #[serde(default)]
    pub version: String,
}

/// `ContentPackManifest`（契约 §5.4）。**未知字段原样保留**（`extra`）：宿主只是过客，
/// 不该因为"我不认识"就把作者写的扩展字段从 `pack.json` 快照里抹掉。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackManifestDto {
    pub schema_version: u32,
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub game_id: String,
    #[serde(default)]
    pub files: Vec<ManifestFileDto>,
    #[serde(default)]
    pub load_order: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<Vec<ManifestRequirementDto>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_impact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoints: Option<Vec<FileRefDto>>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// 计划里的一条冲突（比契约多一档 `case-collision`：大小写折叠是**落盘语义**，
/// 只有看见磁盘的宿主判得了；映射回契约二分在 TS `content-manager` 里做）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictDto {
    pub root_id: String,
    pub path: String,
    /// `other-pack` | `base-file` | `case-collision`
    pub kind: String,
    pub existing_pack_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_path: Option<String>,
    /// 缺省决议（契约 `ContentConflict.resolution`）：内容包一律 `abort`，
    /// 覆盖必须由用户在 UI 上显式给 `overwrite` / `replace`。
    pub resolution: String,
}

/// 一个目标根（`ContentInstallPlan.targets`）。本宿主恒写 `''`：落点就是根本身。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetDto {
    pub root_id: String,
    pub relative_path: String,
}

/// `launcher_content_plan` 的返回（`ContentInstallPlan` 同形；多一档冲突见上）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentPlanDto {
    pub plan_id: String,
    pub manifest: PackManifestDto,
    pub targets: Vec<TargetDto>,
    pub additions: Vec<FileRefDto>,
    pub overwrites: Vec<FileRefDto>,
    /// 按行合并的 CSV（目标可以是基础文件或其它包的合并文件）。
    pub merges: Vec<FileRefDto>,
    pub conflicts: Vec<ConflictDto>,
    pub missing_requirements: Vec<String>,
    pub warnings: Vec<String>,
    pub expires_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolutionDto {
    pub root_id: String,
    pub path: String,
    pub action: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlanOptionsDto {
    pub limits: Option<StagingLimits>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledContentDto {
    pub manifest: PackManifestDto,
    pub enabled: bool,
    pub order: i64,
    pub installed_at: String,
    pub owned_files: Vec<FileRefDto>,
    pub status: String,
    /// 与 `diagnose` 同源的问题数：0 = 列表已能证明干净。
    pub issue_count: u32,
    /// 列表摘要：manifest 声明的文件数（明细 `manifest.files` 在 IPC 列表里清空）。
    pub file_count: u64,
    /// 列表摘要：manifest 声明文件的总字节。
    pub total_bytes: u64,
}

/// 诊断码：契约四项 + 宿主多报的两档（`orphan-file` / `load-order`，TS 映射进 `conflict`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueDto {
    pub pack_id: String,
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosisDto {
    pub instance_id: String,
    pub issues: Vec<IssueDto>,
}

/// `content/{packId}/ownership.json`：**本包写进游戏根的文件清单**（唯一删改凭据）。
///
/// 只有根 id + 相对路径：绝不存绝对路径（实例换 appData、游戏目录搬家都不该让它失效）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OwnershipDoc {
    pub schema_version: u32,
    pub pack_id: String,
    pub written_at: String,
    #[serde(default)]
    pub files: Vec<OwnedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OwnedFile {
    pub root_id: String,
    pub path: String,
    /// 合并文件的 sha256 是**本包贡献**的哈希，不是合成后目标的哈希。
    pub sha256: String,
    pub bytes: u64,
    pub written_at: String,
    /// 目标文件由本包与其它包按行合成；卸载/停用必须重算，不能整文件撤下。
    #[serde(default)]
    pub merge: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackStateDoc {
    pub schema_version: u32,
    pub pack_id: String,
    pub enabled: bool,
    pub order: i64,
    pub installed_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub kind: String,
}

/// 暂存计划（`staging/{planId}/plan.json`）：`apply` 的唯一输入，一次性消费。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StoredPlan {
    pub(super) schema_version: u32,
    pub(super) instance_id: String,
    pub(super) created_at: String,
    pub(super) expires_at: String,
    pub(super) manifest: PackManifestDto,
    pub(super) targets: Vec<TargetDto>,
    pub(super) additions: Vec<FileRefDto>,
    pub(super) overwrites: Vec<FileRefDto>,
    #[serde(default)]
    pub(super) merges: Vec<FileRefDto>,
    pub(super) conflicts: Vec<ConflictDto>,
    pub(super) missing_requirements: Vec<String>,
    pub(super) warnings: Vec<String>,
    /// 载荷条目（archive 名 = `{rootId}/{path}`；sha256 / bytes 是**实测**读数）
    pub(super) staged: Vec<StagedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StagedFile {
    pub(super) root_id: String,
    pub(super) path: String,
    pub(super) sha256: String,
    pub(super) bytes: u64,
}

/// 一个内容根的声明（`ContentRootSpec`；宿主只读 `id` / `relativePath` / `accepts` /
/// `writableInShared`，不解释 `kind` / `label`）。
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentRootSpecDto {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub relative_path: String,
    #[serde(default)]
    pub accepts: Option<Vec<String>>,
    #[serde(default)]
    pub writable_in_shared: bool,
    /// `csv-rows`：目标已存在时按物理行追加并去重，而不是整文件覆盖。
    #[serde(default)]
    pub merge_mode: Option<String>,
}

/// 每实例单飞（§10.1「同一实例同时只允许一个内容/插件变更任务」）。
///
/// 键 = 作用域字符串（`content:{instanceId}` / `save:{instanceId}:{op}`）；占位失败**就是**
/// 并发协议，报既有码 `LAUNCHER_TASK_BUSY`——不自造"同义词"。
pub(super) fn flight_slots() -> &'static Mutex<BTreeSet<String>> {
    static SLOTS: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    SLOTS.get_or_init(|| Mutex::new(BTreeSet::new()))
}

pub(crate) struct FlightGuard {
    key: String,
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        flight_slots()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

pub(crate) fn flight_enter(
    key: &str,
    message: &str,
    detail: String,
) -> LauncherResult<FlightGuard> {
    let mut slots = flight_slots().lock().unwrap_or_else(|e| e.into_inner());
    if slots.contains(key) {
        return Err(LauncherErrorDto::new(ErrorCode::TaskBusy, message).detail(detail));
    }
    slots.insert(key.to_string());
    Ok(FlightGuard {
        key: key.to_string(),
    })
}

/// 实例级互斥锁：键带实例根路径，同一数据根内按实例互斥，不同数据根（如并行测试/独立目录）互不占位。
pub(crate) fn instance_mutation_flight(
    layout: &LauncherLayout,
    instance_id: &str,
) -> LauncherResult<FlightGuard> {
    let scope = layout
        .instance_root(instance_id)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| instance_id.to_string());
    flight_enter(
        &format!("instance-mutate:{scope}"),
        "该实例正在执行其他变更，请等它结束",
        format!("instance={instance_id}"),
    )
}

/// 存档操作互斥锁：备份/恢复/导入/删除共享同一把锁，避免边备边恢复或边导边删撕裂存档。
pub(crate) fn save_operation_flight(
    layout: &LauncherLayout,
    instance_id: &str,
) -> LauncherResult<FlightGuard> {
    let scope = layout
        .instance_root(instance_id)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| instance_id.to_string());
    flight_enter(
        &format!("save:{scope}"),
        "同一实例的存档操作正在进行",
        format!("instance={instance_id}"),
    )
}

/// ISO-8601（UTC，秒精度，`Z` 结尾）→ Unix 毫秒。只认宿主自己写的形态。
pub(crate) fn parse_iso_ms(text: &str) -> Option<u128> {
    let text = text.trim();
    if text.len() < 20 || !text.ends_with('Z') {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<i64> { text.get(range)?.parse().ok() };
    let year = number(0..4)?;
    let month = number(5..7)?;
    let day = number(8..10)?;
    let hour = number(11..13)?;
    let minute = number(14..16)?;
    let second = number(17..19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    if secs < 0 {
        return None;
    }
    Some(secs as u128 * 1000)
}

/// Howard Hinnant 的 `days_from_civil`：与 `mod.rs` 的 `civil_from_days` 互逆。
pub(super) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(super) fn new_plan_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    // 前缀 `plan-c-` 让"内容包计划"与"存档导入计划"（`plan-s-`）永不同名：
    // 两者共用 `staging/{planId}/`，撞名会变成"暂存目录已存在"的假故障。
    format!(
        "plan-c-{}-{}",
        crate::engine::session_stamp().to_lowercase(),
        COUNTER.fetch_add(1, Ordering::SeqCst) % 1000
    )
}

pub(super) fn default_staging_limits() -> LauncherResult<StagingLimits> {
    let contract = archive::zip_roundtrip_contract()
        .map_err(|e| internal("ZIP 往返契约表不可用").detail(e))?;
    Ok(StagingLimits {
        max_entries: contract.limits.max_entries,
        max_depth: contract.limits.max_depth,
        max_unpacked_bytes: contract.limits.max_unpacked_bytes,
    })
}

/// 解包失败 → 契约码（限额 / 越界 / 其余归归档不合法，与 TS `zipEntryContractProblem`
/// 同一套映射，别让同一个坏包在两层说两句不同的话）。
pub(super) fn archive_error(err: archive::ExtractFailure) -> LauncherErrorDto {
    err.into_launcher_error(|detail| archive_error_for("内容包", detail))
}

/// 同一条码映射，只在人话里点名对象（插件项目解包复用；**判据只有这一份**）。
pub(crate) fn archive_error_for(what: &str, detail: String) -> LauncherErrorDto {
    let lower = detail.to_lowercase();
    if lower.contains("entries-limit")
        || lower.contains("bytes-limit")
        || lower.contains("path-depth")
    {
        return LauncherErrorDto::new(
            ErrorCode::ArchiveLimit,
            format!("{what}超出解包限额，已中止"),
        )
        .detail(detail);
    }
    if lower.contains("path-dotdot")
        || lower.contains("path-absolute")
        || lower.contains("path-drive")
    {
        return LauncherErrorDto::new(ErrorCode::PathEscape, "包内路径越出了目标根，已拒绝")
            .detail(detail);
    }
    LauncherErrorDto::new(
        ErrorCode::ArchiveInvalid,
        format!("{what}不是可安全解开的 ZIP"),
    )
    .detail(detail)
}

pub(crate) fn is_hex_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 根 id 的形状闸。根 id 来自 adapter（宿主不解释语义），但它会参与**字符串对账**，
/// 所以这里只保证「它拼不出路径」：不许分隔符、冒号、上下级、控制字符。
pub(crate) fn root_id_problem(root_id: &str) -> Option<String> {
    if root_id.is_empty() || root_id.len() > 64 {
        return Some(format!("根 id 长度必须在 1..=64：{root_id:?}"));
    }
    if root_id.contains('/') || root_id.contains('\\') || root_id.contains(':') {
        return Some(format!("根 id 不许含分隔符或冒号：{root_id:?}"));
    }
    if root_id == "." || root_id == ".." {
        return Some(format!("根 id 不能是点名：{root_id:?}"));
    }
    if root_id.chars().any(|c| c.is_control()) {
        return Some(format!("根 id 含控制字符：{root_id:?}"));
    }
    if !paths::valid_component(root_id) {
        return Some(format!("根 id 不是合法的单段名：{root_id:?}"));
    }
    None
}

/// 盘上读回来的文件引用要**再过一遍**形状闸（`ownership.json` / 计划文件都可能被手改）。
///
/// 这些字符串随后要拼进快照目录名与目标路径；不在这一层拦，`op_dir.join(rootId).join(path)`
/// 就成了绕过 `paths::` 判据的第二条拼路径通道。
pub(crate) fn guard_file_ref(root_id: &str, path: &str, what: &str) -> LauncherResult<()> {
    if let Some(problem) = root_id_problem(root_id) {
        return Err(LauncherErrorDto::new(
            ErrorCode::ContentBroken,
            format!("{what}里的根 id 非法，已拒绝"),
        )
        .detail(problem));
    }
    if let Err(err) = paths::normalize_relative(path) {
        return Err(LauncherErrorDto::new(
            ErrorCode::ContentBroken,
            format!("{what}里的相对路径非法，已拒绝"),
        )
        .detail(err.detail.unwrap_or_else(|| path.to_string())));
    }
    Ok(())
}

pub(super) fn spec_of(specs: &[Value], root_id: &str) -> Option<ContentRootSpecDto> {
    specs.iter().find_map(|spec| {
        let parsed: ContentRootSpecDto = serde_json::from_value(spec.clone()).ok()?;
        (parsed.id == root_id).then_some(parsed)
    })
}

pub(super) fn content_root(instance: &StoredInstance, root_id: &str) -> Option<ContentRootSpecDto> {
    spec_of(&instance.content_roots, root_id)
}

pub(super) fn save_root(instance: &StoredInstance, root_id: &str) -> Option<ContentRootSpecDto> {
    spec_of(&instance.save_roots, root_id)
}

/// 一个根的**写落点**（§9.1）。
///
/// - `copy`：实例内 `game/{relativePath}`（不需要授权，写的是副本）；
/// - `overlay`：实例内 `overlay/{relativePath}`（不需要授权，写的是硬链接层）；
/// - `shared` / 其它：只认 `approvals.json` 里 `(instanceId, rootId)` 那条授权路径——
///   授权目录必须仍然存在，且仍在声明根内（复核，不扩大范围）。
pub(crate) fn write_root(
    instance: &StoredInstance,
    layout: &LauncherLayout,
    root_id: &str,
    for_saves: bool,
) -> LauncherResult<PathBuf> {
    let what = if for_saves { "存档根" } else { "内容根" };
    let spec = if for_saves {
        save_root(instance, root_id)
    } else {
        content_root(instance, root_id)
    }
    .ok_or_else(|| {
        LauncherErrorDto::new(
            ErrorCode::SourceNotApproved,
            format!("实例里没有这个{what}"),
        )
        .detail(format!("instance={} rootId={root_id}", instance.id))
    })?;
    let relative = spec.relative_path.trim();
    let game_root = instance.game_root(layout)?;
    let declared = if relative.is_empty() {
        game_root.clone()
    } else {
        paths::resolve_relative(&game_root, relative)?
    };

    if matches!(instance.isolation.as_str(), "copy" | "overlay") {
        return Ok(declared);
    }
    let approved = store::approved_write_root(layout, &instance.id, root_id)?.ok_or_else(|| {
        LauncherErrorDto::new(
            ErrorCode::SourceNotApproved,
            format!("这个{what}还没有获得写入授权，请用原生目录对话框逐根批准"),
        )
        .detail(format!(
            "instance={} rootId={root_id}（{}）",
            instance.id, spec.label
        ))
    })?;
    if !approved.is_dir() {
        return Err(LauncherErrorDto::new(
            ErrorCode::SourceNotApproved,
            format!("已授权的{what}目录已不可用，请重新授权"),
        )
        .detail(approved.display().to_string()));
    }
    // 复核：授权落点必须仍在声明根内（授权不因一次成功而扩大范围，§9.1）
    if declared.is_dir() {
        paths::assert_inside_existing(&declared, &approved)?;
    }
    Ok(approved)
}

/// 目标名在父目录里的**大小写变体**（Windows 落盘不区分大小写：`Data/A` 与 `data/a`
/// 是同一个文件，清单里写另一种大小写会静默互覆）。
pub(super) fn case_variant(parent: &Path, name: &str) -> Option<String> {
    let entries = std::fs::read_dir(parent).ok()?;
    let mut found: Option<String> = None;
    for entry in entries.flatten() {
        let candidate = entry.file_name().to_string_lossy().to_string();
        if candidate != name && candidate.eq_ignore_ascii_case(name) {
            found = Some(candidate);
            break;
        }
    }
    found
}

pub(super) fn ref_key(root_id: &str, path: &str) -> String {
    format!(
        "{}/{}",
        root_id.to_lowercase(),
        path.replace('\\', "/").to_lowercase()
    )
}

/// 停游戏（§10.3「任何启停 / 卸载前必须先停游戏」；本模块的写动作一律先停）。
pub(crate) fn ensure_stopped(host: &Arc<LauncherHost>, instance_id: &str) -> LauncherResult<()> {
    if !host.running_map().contains_key(instance_id) {
        return Ok(());
    }
    let _ = process::stop_blocking(
        host,
        instance_id,
        false,
        Some(process::DEFAULT_STOP_TIMEOUT_MS),
    );
    if host.running_map().contains_key(instance_id) {
        return Err(LauncherErrorDto::new(
            ErrorCode::InstanceBusy,
            "游戏还没停稳，内容包变更未执行",
        )
        .detail(format!("instance={instance_id}")));
    }
    Ok(())
}
