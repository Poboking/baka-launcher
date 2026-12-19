//! 落盘层：注册表、实例清单、批准表、运行锁。
//!
//! 三条纪律：
//! - **原子写**：同目录 `temp` → `flush + sync_all` → `rename`（Windows 上 `rename` 走
//!   `MoveFileEx(REPLACE_EXISTING)`，同卷原子的替换）。直接 `fs::write` 目标文件会在中途
//!   崩溃时留下半份 JSON——启动器的注册表一旦半份，整库读不出来。
//! - **读失败 = fail-closed**：文件不存在是"首次运行"（合法空态），**其余任何读/解析失败
//!   一律报错**，不静默回退到空表（空表会让下一次写把整库覆盖掉）。
//! - **派生字段不落盘**：`instanceRoot` / `gameRoot` 由宿主按当前 appData 现算，清单里只有
//!   `sourceRoot`（用户选的绝对源根）与相对路径。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::core::schema::{
    migrate_approvals, migrate_base, migrate_instance, migrate_lock, migrate_registry, SchemaError,
};

use super::paths::{self, LauncherLayout};
use super::process;
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};

pub use crate::core::base::BaseInstall;
pub use crate::core::model::{ContentLock, RuntimeRef};
pub use crate::core::schema::{BASE_SCHEMA_VERSION, INSTANCE_SCHEMA_VERSION, SCHEMA_VERSION};

/* ------------------------------- 原子写 ------------------------------- */

/// 原子写：同目录临时文件写完 → `sync_all` → rename 覆盖目标。
///
/// 临时名、同卷落点交给 `tempfile`；Windows 上杀软/索引器偶发握着目标句柄，
/// 保留原有的有限重试。`persist` 在 Windows 走替换式 rename，语义与旧实现一致。
pub fn atomic_write(path: &Path, bytes: &[u8]) -> LauncherResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| internal("写盘目标没有父目录").detail(path.display().to_string()))?;
    std::fs::create_dir_all(parent).map_err(|e| io_failure("创建目录", parent, &e))?;

    // tempfile 的 persist 在 Windows 走裸 MoveFileExW/SetFileAttributesW，不吃 std 的
    // verbatim 处理；数据根/实例路径超 MAX_PATH 时临时文件建得成、替换却 os error 3。
    // 临时目录与目标都补前缀，保证 persist 的 old/new 两条裸 API 路径都安全。
    let parent_v = crate::platform::fs::verbatim(parent);
    let target_v = crate::platform::fs::verbatim(path);
    // Windows 上目标带只读位时 MoveFileExW 替换会直接失败；实例清单 / 锁被玩家
    // 或旧介质设成只读时不能把启动永久卡死。
    let _ = crate::platform::fs::clear_readonly(path);

    let mut tmp = tempfile::NamedTempFile::new_in(&parent_v)
        .map_err(|e| io_failure("创建临时文件", parent, &e))?;
    let write_result = (|| -> std::io::Result<()> {
        tmp.write_all(bytes)?;
        // flush + sync：不 fsync 的话断电后 rename 可能指向"长度对、内容空"的块
        tmp.flush()?;
        tmp.as_file().sync_all()
    })();
    if let Err(err) = write_result {
        let tmp_path = tmp.path().to_path_buf();
        drop(tmp);
        return Err(io_failure("写入临时文件", &tmp_path, &err));
    }

    let mut last_err = None;
    for _ in 0..5 {
        match tmp.persist(&target_v) {
            Ok(_) => return Ok(()),
            Err(err) => {
                last_err = Some(err.error);
                tmp = err.file;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
    let tmp_path = crate::platform::fs::normalize_root(tmp.path());
    drop(tmp);
    Err(io_failure(
        "替换目标文件",
        path,
        &last_err.unwrap_or_else(|| {
            std::io::Error::other(format!("rename failed（临时文件 {}）", tmp_path.display()))
        }),
    ))
}

/// 读 JSON：不存在 = `Ok(None)`；存在但读不出 / 解析不出 = `Err`（fail-closed）。
pub fn read_json<T: DeserializeOwned>(path: &Path, what: &str) -> LauncherResult<Option<T>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_failure(&format!("读取{what}"), path, &err)),
    };
    let value = serde_json::from_slice::<T>(&bytes).map_err(|err| {
        internal(format!("{what}无法解析")).detail(format!("{}：{err}", path.display()))
    })?;
    Ok(Some(value))
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> LauncherResult<()> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| internal("序列化失败").detail(e.to_string()))?;
    atomic_write(path, &bytes)
}

/* ------------------------------- 注册表 ------------------------------- */

/// 注册表里的索引条目：**派生缓存**，权威是每个实例目录里的 `instance.json`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RegistryEntry {
    pub id: String,
    pub name: String,
    pub adapter_id: String,
    pub game_id: String,
    pub isolation: String,
    pub state: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Registry {
    pub schema_version: u32,
    pub rev: u64,
    pub instances: Vec<RegistryEntry>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            rev: 0,
            instances: Vec::new(),
        }
    }
}

fn decode_migrated<T: DeserializeOwned>(
    value: Value,
    migrate: fn(Value) -> Result<Value, SchemaError>,
    what: &str,
    supported: u32,
    path: &Path,
) -> LauncherResult<T> {
    let value = migrate(value).map_err(|err| match err {
        SchemaError::Unsupported(version) => LauncherErrorDto::new(
            ErrorCode::SchemaUnsupported,
            format!("{what}版本高于本应用支持的版本，请升级应用"),
        )
        .detail(format!(
            "{}：schemaVersion={}（本机支持 {}）",
            path.display(),
            version,
            supported
        )),
        other => internal(format!("{what}无法迁移")).detail(format!("{}：{other}", path.display())),
    })?;
    serde_json::from_value(value).map_err(|err| {
        internal(format!("{what}迁移后无法解析")).detail(format!("{}：{err}", path.display()))
    })
}

pub fn load_registry(layout: &LauncherLayout) -> LauncherResult<Registry> {
    let path = layout.registry_file();
    let Some(raw) = read_json::<Value>(&path, "实例注册表")? else {
        return Ok(Registry::default());
    };
    let registry: Registry =
        decode_migrated(raw, migrate_registry, "实例注册表", SCHEMA_VERSION, &path)?;
    Ok(registry)
}

pub fn save_registry(layout: &LauncherLayout, registry: &mut Registry) -> LauncherResult<()> {
    registry.schema_version = SCHEMA_VERSION;
    registry.rev = registry.rev.saturating_add(1);
    write_json(&layout.registry_file(), registry)
}

impl Registry {
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.instances.iter().position(|e| e.id == id)
    }

    pub fn upsert(&mut self, entry: RegistryEntry) {
        match self.index_of(&entry.id) {
            Some(idx) => self.instances[idx] = entry,
            None => self.instances.push(entry),
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        match self.index_of(id) {
            Some(idx) => {
                self.instances.remove(idx);
                true
            }
            None => false,
        }
    }
}

/* ------------------------------- 实例清单 ------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StoredExecutable {
    pub relative_path: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_window_mode")]
    pub window_mode: String,
    /// 宿主在创建 / 信任时算好写回；**JS 传的值一律忽略**。
    #[serde(default)]
    pub sha256: Option<String>,
}

fn default_window_mode() -> String {
    "auto".to_string()
}

fn default_overlay_mode() -> String {
    "legacy".to_string()
}

fn default_save_policy() -> String {
    "legacy".to_string()
}

impl Default for StoredExecutable {
    fn default() -> Self {
        Self {
            relative_path: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: default_window_mode(),
            sha256: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StoredTrust {
    pub sha256: String,
    pub size: u64,
    pub approved_at: String,
    /// 登记来源：自动登记为 `launcher-auto`；历史原生确认框来源为 `native-dialog`。
    pub approved_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StoredExit {
    pub session_id: String,
    pub started_at: String,
    pub ended_at: String,
    pub exit_code: Option<i64>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredInstance {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub adapter_id: String,
    pub game_id: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub source_root: Option<String>,
    pub isolation: String,
    pub state: String,
    /// P1 建立 BaseInstall 后写入；v1 迁移实例为 `null`，继续原地启动。
    #[serde(default)]
    pub base_id: Option<String>,
    #[serde(default = "default_overlay_mode")]
    pub overlay_mode: String,
    #[serde(default = "default_save_policy")]
    pub save_policy: String,
    pub executable: StoredExecutable,
    /// 运行时声明。旧 `runtimeId` 在迁移时折叠进这里，不再单独落盘。
    #[serde(default)]
    pub runtime: Option<RuntimeRef>,
    #[serde(default)]
    pub content: ContentLock,
    #[serde(default)]
    pub locale: Option<Value>,
    #[serde(default)]
    pub encoding: Option<Value>,
    #[serde(default)]
    pub save_roots: Vec<Value>,
    #[serde(default)]
    pub content_roots: Vec<Value>,
    /// 宿主自动登记的 exe 摘要（`StoredTrust`）。旧实例缺失 = `None`（未登记），
    /// 经 `#[serde(default)]` 与 `migrate_instance` 兼容读取；它是实例清单 schemaVersion 2
    /// 的可选附加字段，不单独升版本。启动漂移时由后台 Io 任务重算写回，不弹确认框。
    #[serde(default)]
    pub executable_trust: Option<StoredTrust>,
    #[serde(default)]
    pub launch_count: u64,
    #[serde(default)]
    pub last_launched_at: Option<String>,
    #[serde(default)]
    pub last_exit: Option<StoredExit>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

impl StoredInstance {
    pub fn registry_entry(&self) -> RegistryEntry {
        RegistryEntry {
            id: self.id.clone(),
            name: self.name.clone(),
            adapter_id: self.adapter_id.clone(),
            game_id: self.game_id.clone(),
            isolation: self.isolation.clone(),
            state: self.state.clone(),
            updated_at: self.updated_at.clone(),
        }
    }

    pub fn game_root(&self, layout: &LauncherLayout) -> LauncherResult<PathBuf> {
        layout.game_root(&self.id, &self.isolation, self.source_root.as_deref())
    }

    /// 旧调用点只关心“是否声明了运行时 / 它的 id”，不复制 `runtimeId` 字段。
    pub fn runtime_id(&self) -> Option<&str> {
        self.runtime.as_ref().map(|runtime| runtime.id.as_str())
    }

    /// 在存档根 / 内容根里按 `rootId` 找声明（宿主不解释语义，只读相对路径）。
    pub fn root_spec(&self, root_id: &str) -> Option<&Value> {
        self.content_roots
            .iter()
            .chain(self.save_roots.iter())
            .find(|spec| root_spec_id(spec) == Some(root_id))
    }
}

/// `ContentRootSpec` / `SaveRootSpec` 的公共读法：宿主只认 `id` 与 `relativePath`。
pub fn root_spec_id(spec: &Value) -> Option<&str> {
    spec.get("id").and_then(Value::as_str)
}

pub fn root_spec_relative_path(spec: &Value) -> Option<&str> {
    spec.get("relativePath").and_then(Value::as_str)
}

pub fn load_instance(layout: &LauncherLayout, id: &str) -> LauncherResult<StoredInstance> {
    let path = layout.manifest_file(id)?;
    let Some(raw) = read_json::<Value>(&path, "实例清单")? else {
        return Err(
            LauncherErrorDto::new(ErrorCode::InstanceNotFound, "找不到这个实例")
                .detail(format!("id={id}")),
        );
    };
    let instance: StoredInstance = decode_migrated(
        raw,
        migrate_instance,
        "实例清单",
        INSTANCE_SCHEMA_VERSION,
        &path,
    )?;
    if instance.id != id {
        return Err(internal("实例清单的 id 与目录名不一致")
            .detail(format!("目录={id} 清单={}", instance.id)));
    }
    Ok(instance)
}

pub fn save_instance(layout: &LauncherLayout, instance: &StoredInstance) -> LauncherResult<()> {
    let path = layout.manifest_file(&instance.id)?;
    // 写路径统一盖当前版本，避免调用方漏改结构体字段后把旧版本写回去。
    let mut value = serde_json::to_value(instance)
        .map_err(|err| internal("实例清单序列化失败").detail(err.to_string()))?;
    if let Some(map) = value.as_object_mut() {
        map.insert("schemaVersion".to_string(), json!(INSTANCE_SCHEMA_VERSION));
    }
    write_json(&path, &value)
}

pub fn load_base(
    layout: &LauncherLayout,
    game_id: &str,
    base_id: &str,
) -> LauncherResult<BaseInstall> {
    let path = layout.base_meta_file(game_id, base_id)?;
    let Some(raw) = read_json::<Value>(&path, "游戏基座")? else {
        return Err(
            LauncherErrorDto::new(ErrorCode::InstanceNotReady, "找不到游戏基座")
                .detail(format!("game={game_id} base={base_id}")),
        );
    };
    let base: BaseInstall =
        decode_migrated(raw, migrate_base, "游戏基座", BASE_SCHEMA_VERSION, &path)?;
    if base.id != base_id || base.game_id != game_id {
        return Err(internal("基座清单的 id 与目录不一致").detail(format!(
            "目录={game_id}/{base_id} 清单={}/{}",
            base.game_id, base.id
        )));
    }
    Ok(base)
}

pub fn save_base(layout: &LauncherLayout, base: &BaseInstall) -> LauncherResult<()> {
    let path = layout.base_meta_file(&base.game_id, &base.id)?;
    let mut value = serde_json::to_value(base)
        .map_err(|err| internal("基座清单序列化失败").detail(err.to_string()))?;
    if let Some(map) = value.as_object_mut() {
        map.insert("schemaVersion".to_string(), json!(BASE_SCHEMA_VERSION));
    }
    write_json(&path, &value)
}

/// 按注册表顺序读全部实例清单（**读不出任何一份就报错**，不静默跳过）。
/// 启动时把派生索引对齐盘上事实。返回收养的条目数。
///
/// `registry.json` 只是索引，权威是每个实例目录里的 `instance.json`（§9）。两条规则都很窄：
///
/// - **目录没了 → 摘掉条目**。留着它会让 `load_all_instances` 整份失败，库视图直接空掉；
///   摘条目不改玩家数据，实例清单/z 存档都还在原处。
/// - **索引文件整个丢了 → 按目录重建**。这时是索引丢了，不是"删除失败"。反过来，索引还在、
///   只是少了某一条，说明那次删除已经提交过（`remove_instance` 先删索引再删目录），
///   那一条**绝不收养**，否则被删掉的实例会原地复活。
pub fn reconcile_registry(layout: &LauncherLayout) -> LauncherResult<usize> {
    let registry_path = layout.registry_file();
    let rebuilt = !registry_path.exists();
    let mut present: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(layout.instances_dir()) {
        for entry in entries.flatten() {
            // DirEntry 的文件类型来自目录枚举本身；`path().is_dir()` 会逐条再 stat。
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            present.push(entry.file_name().to_string_lossy().to_string());
        }
    }
    let mut registry = load_registry(layout)?;
    let mut adopted = 0usize;
    let before = registry.instances.len();
    let present_ids: std::collections::HashSet<&str> = present.iter().map(String::as_str).collect();
    registry.instances.retain(|entry| {
        let alive = present_ids.contains(entry.id.as_str());
        if !alive {
            eprintln!("[launcher] 实例目录已不在，摘掉索引条目：{}", entry.id);
        }
        alive
    });
    let mut touched = registry.instances.len() != before;
    if rebuilt {
        present.sort();
        for id in &present {
            if registry.index_of(id).is_some() {
                continue;
            }
            match load_instance(layout, id) {
                Ok(instance) => {
                    registry.upsert(instance.registry_entry());
                    adopted += 1;
                }
                // 清单读不出就不收养：索引缺失时宁可少列，也不要把半截目录当实例。
                Err(err) => eprintln!(
                    "[launcher] 索引重建跳过 {id}：{}（{:?}）",
                    err.message, err.detail
                ),
            }
        }
        touched |= adopted > 0;
    }
    if touched {
        save_registry(layout, &mut registry)?;
    }
    Ok(adopted)
}

pub fn load_all_instances(layout: &LauncherLayout) -> LauncherResult<Vec<StoredInstance>> {
    let registry = load_registry(layout)?;
    let seen: std::collections::HashSet<&str> = registry
        .instances
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    let mut out = Vec::with_capacity(registry.instances.len());
    for entry in &registry.instances {
        let instance = load_instance(layout, &entry.id).map_err(|err| {
            let detail = match err.detail {
                Some(detail) => format!("{detail}（注册表条目 {}）", entry.id),
                None => format!("注册表条目 {}", entry.id),
            };
            LauncherErrorDto {
                code: err.code,
                message: err.message,
                detail: Some(detail),
                retryable: err.retryable,
            }
        })?;
        out.push(instance);
    }
    // 目录里存在但注册表没记的实例：**不静默收养**（那是"删除失败后复活"的来源），
    // 但也不删——只在启动器日志里出声，由用户决定。
    if let Ok(entries) = std::fs::read_dir(layout.instances_dir()) {
        for entry in entries.flatten() {
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            if !seen.contains(id.as_str()) {
                eprintln!("[launcher] 发现未登记的实例目录：{id}（未收养）");
            }
        }
    }
    Ok(out)
}

/* ------------------------------- 批准表 ------------------------------- */

/// 来源根批准 + shared 写授权（粒度 = 实例 × rootId）。**只由原生对话框写入**。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedRoot {
    pub path: String,
    pub approved_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedWriteRoot {
    pub instance_id: String,
    pub root_id: String,
    pub path: String,
    pub approved_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Approvals {
    pub schema_version: u32,
    #[serde(default)]
    pub source_roots: Vec<ApprovedRoot>,
    #[serde(default)]
    pub write_roots: Vec<ApprovedWriteRoot>,
}

impl Default for Approvals {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            source_roots: Vec::new(),
            write_roots: Vec::new(),
        }
    }
}

pub fn load_approvals(layout: &LauncherLayout) -> LauncherResult<Approvals> {
    let path = layout.approvals_file();
    let Some(raw) = read_json::<Value>(&path, "启动器批准表")? else {
        return Ok(Approvals::default());
    };
    decode_migrated(
        raw,
        migrate_approvals,
        "启动器批准表",
        SCHEMA_VERSION,
        &path,
    )
}

fn save_approvals(layout: &LauncherLayout, approvals: &Approvals) -> LauncherResult<()> {
    let mut approvals = approvals.clone();
    approvals.schema_version = SCHEMA_VERSION;
    write_json(&layout.approvals_file(), &approvals)
}

/// 路径是否已被批准为来源根（规范化后逐组件比；大小写按平台口径）。
pub fn is_source_approved(layout: &LauncherLayout, path: &Path) -> LauncherResult<bool> {
    let approvals = load_approvals(layout)?;
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    Ok(approvals.source_roots.iter().any(|root| {
        let approved = PathBuf::from(&root.path);
        let approved = std::fs::canonicalize(&approved).unwrap_or(approved);
        paths::path_has_prefix(&approved, &target)
    }))
}

/// 登记来源根（只由 `launcher_pick_source_root` 在对话框确认后调用）。
pub fn approve_source_root(layout: &LauncherLayout, path: &Path, now: &str) -> LauncherResult<()> {
    let mut approvals = load_approvals(layout)?;
    let text = path.to_string_lossy().to_string();
    if approvals.source_roots.iter().any(|root| root.path == text) {
        return Ok(());
    }
    approvals.source_roots.push(ApprovedRoot {
        path: text,
        approved_at: now.to_string(),
    });
    save_approvals(layout, &approvals)
}

/// 登记 shared 写授权（实例 × rootId）。
pub fn approve_write_root(
    layout: &LauncherLayout,
    instance_id: &str,
    root_id: &str,
    path: &Path,
    now: &str,
) -> LauncherResult<()> {
    let mut approvals = load_approvals(layout)?;
    let text = path.to_string_lossy().to_string();
    if let Some(existing) = approvals
        .write_roots
        .iter_mut()
        .find(|entry| entry.instance_id == instance_id && entry.root_id == root_id)
    {
        existing.path = text;
        existing.approved_at = now.to_string();
    } else {
        approvals.write_roots.push(ApprovedWriteRoot {
            instance_id: instance_id.to_string(),
            root_id: root_id.to_string(),
            path: text,
            approved_at: now.to_string(),
        });
    }
    save_approvals(layout, &approvals)
}

/// 该实例该根的已授权落点（没有 = `None`，调用方据此报 `SOURCE_NOT_APPROVED`）。
///
/// L3a 只写这张表（`launcher_pick_write_root`）；复验消费在 L3b 的安装 / 恢复流程。
#[allow(dead_code)]
pub fn approved_write_root(
    layout: &LauncherLayout,
    instance_id: &str,
    root_id: &str,
) -> LauncherResult<Option<PathBuf>> {
    let approvals = load_approvals(layout)?;
    Ok(approvals
        .write_roots
        .iter()
        .find(|entry| entry.instance_id == instance_id && entry.root_id == root_id)
        .map(|entry| PathBuf::from(&entry.path)))
}

/* ------------------------------- 运行锁 ------------------------------- */

/// 实例目录内的 `running.lock`：内存表之外的第二道保险（跨宿主进程）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StoredLock {
    pub schema_version: u32,
    pub instance_id: String,
    pub pid: u32,
    pub session_id: String,
    pub started_at: String,
    /// 进程创建时间（FILETIME  ticks）：pid 被复用时的核对位。
    #[serde(default)]
    pub process_start_ticks: Option<u64>,
    pub written_at: String,
}

pub fn read_lock(layout: &LauncherLayout, id: &str) -> LauncherResult<Option<StoredLock>> {
    let path = layout.lock_file(id)?;
    let Some(raw) = read_json::<Value>(&path, "运行锁")? else {
        return Ok(None);
    };
    decode_migrated(raw, migrate_lock, "运行锁", SCHEMA_VERSION, &path).map(Some)
}

pub fn write_lock(layout: &LauncherLayout, lock: &StoredLock) -> LauncherResult<()> {
    let mut lock = lock.clone();
    lock.schema_version = SCHEMA_VERSION;
    write_json(&layout.lock_file(&lock.instance_id)?, &lock)
}

/// 只删属于该会话的锁（避免把下一场会话刚写的锁删掉）。
pub fn clear_lock(layout: &LauncherLayout, id: &str, session_id: &str) {
    let Ok(path) = layout.lock_file(id) else {
        return;
    };
    let matches = read_json::<StoredLock>(&path, "运行锁")
        .ok()
        .flatten()
        .map(|lock| lock.session_id == session_id)
        .unwrap_or(true);
    if matches {
        let _ = crate::platform::fs::remove_path_force(&path);
    }
}

/// 陈旧锁判定：pid 不存在 ⇒ 陈旧；pid 存在但创建时间与记录不符 ⇒ 陈旧（pid 复用）。
pub fn lock_is_stale(lock: &StoredLock) -> bool {
    match process::process_start_ticks(lock.pid) {
        None => true,
        Some(ticks) => match lock.process_start_ticks {
            Some(recorded) => recorded != ticks,
            // 记录里没有时间戳（旧版本写的锁）：只认 pid 存活与否
            None => false,
        },
    }
}

#[cfg(all(test, windows))]
mod long_path_tests {
    use super::*;

    // 风险：atomic_write 经 tempfile persist（裸 MoveFileExW/SetFileAttributesW）替换目标，
    // 数据根/实例目录总路径超 MAX_PATH 时临时文件建得成、替换却 os error 3，实例清单等
    // 权威 JSON 静默落盘失败。atomic_write 必须在真实越界路径下成功且逐字节一致。
    #[test]
    fn atomic_write_succeeds_beyond_max_path() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!("baka-w69-aw-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let mut dir = base.clone();
        let seg = "seg0123456789abcdef";
        while dir.to_string_lossy().len() < 250 {
            dir = dir.join(seg);
        }
        let target = dir.join("instance.json");
        assert!(
            target.to_string_lossy().len() > 260,
            "夹具目标必须真实越界，实际 {} 字符",
            target.to_string_lossy().len()
        );

        let payload = b"{\"name\":\"w69-long-path\"}";
        atomic_write(&target, payload).expect("长路径 atomic_write 必须成功");
        let read_back = std::fs::read(&target).expect("长路径目标必须可读回");
        assert_eq!(read_back, payload);

        let _ = std::fs::remove_dir_all(&base);
    }
}
