//! 签名索引快照（`DESIGN.md` §10.2）：**一份签过名的包清单**，本地缓存一份，可重建。
//!
//! 索引只回答"有什么包、多大、从哪下、哈希是多少"；它不承诺可用性，也不含脚本。
//! 签名覆盖 `index.json` 的字节原样，公钥来自源登记（`source.rs`）。
//!
//! 缓存落点 `launcher/workshop/cache/<source>/{index.json,index.sig}`：启动不读，进工坊
//! 视图才懒加载；源删掉缓存一起清，重建只靠一次同步。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use super::source::{WorkshopSourceDto, INDEX_FILE, INDEX_SIGNATURE_FILE};
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::{self, LauncherLayout};
use crate::engine::signed::{self, TrustedKey};

pub(crate) const INDEX_SCHEMA: u32 = 1;
/// 索引字节上限：1 万包的量级也就几 MB；8 MiB 是"明显畸形"的分界。
pub(crate) const MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;

/// 索引里的一条包（`WorkshopPackage`）。未知字段原样保留，宿主只是过客。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexPackageDto {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub game_id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// 包下载地址：`https://…`，或相对本地源目录的路径。
    pub download_url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub load_order: i64,
    #[serde(default)]
    pub requires: Vec<IndexRequirementDto>,
    #[serde(default)]
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexRequirementDto {
    pub id: String,
    #[serde(default)]
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkshopIndexDto {
    pub schema_version: u32,
    pub source: String,
    #[serde(default)]
    pub generated_at: Option<String>,
    pub packages: Vec<IndexPackageDto>,
}

fn cache_pair(layout: &LauncherLayout, source_id: &str) -> LauncherResult<(PathBuf, PathBuf)> {
    let dir = layout.workshop_cache_dir(source_id)?;
    Ok((dir.join(INDEX_FILE), dir.join(INDEX_SIGNATURE_FILE)))
}

/// 缓存索引的最后落盘时刻 = 这个源最近一次**成功**同步的时间。
///
/// 用文件 mtime 而不是 `sources.json` 里的 `lastSyncAt`：缓存和索引是同一件事的两面，
/// 同步失败时两者一起停在原地；元数据表和真实缓存分开记，迟早会出现"表说刚同步过、
/// 盘上还是上个月的索引"。没有缓存返回 `None`（另一个错误负责"还没同步过"）。
pub(crate) fn cache_age(
    layout: &LauncherLayout,
    source_id: &str,
) -> LauncherResult<Option<std::time::Duration>> {
    let (index_path, _) = cache_pair(layout, source_id)?;
    let Ok(meta) = std::fs::metadata(&index_path) else {
        return Ok(None);
    };
    Ok(meta
        .modified()
        .ok()
        .and_then(|modified| std::time::SystemTime::now().duration_since(modified).ok()))
}

/// 验签 + 解析 + 缓存。**先验签再解析**：一份没签过的索引没有资格参与决策。
pub(crate) fn accept(
    layout: &LauncherLayout,
    source: &WorkshopSourceDto,
    bytes: &[u8],
    signature_text: &str,
) -> LauncherResult<WorkshopIndexDto> {
    if bytes.len() > MAX_INDEX_BYTES {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveLimit, "工坊索引过大")
                .detail(format!("{} 字节", bytes.len())),
        );
    }
    let keys = super::source::keys_of(layout, &source.id)?;
    verify(keys, bytes, signature_text, &source.id)?;
    let index: WorkshopIndexDto = serde_json::from_slice(bytes)
        .map_err(|err| internal("工坊索引无法解析").detail(err.to_string()))?;
    if let Some(problem) = index_problem(&index, &source.id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "工坊索引不可用").detail(problem),
        );
    }
    write_cache(layout, &source.id, bytes, signature_text)?;
    Ok(index)
}

fn verify(
    keys: Vec<TrustedKey>,
    bytes: &[u8],
    signature_text: &str,
    source_id: &str,
) -> LauncherResult<()> {
    let signature = signed::decode_signature(signature_text)?;
    let signer = signed::verify(&keys, bytes, signature, &format!("工坊索引（{source_id}）"))?;
    if signer != source_id {
        return Err(
            LauncherErrorDto::new(ErrorCode::TrustRequired, "索引不是这个源签的")
                .detail(format!("源 {source_id} / 签名者 {signer}")),
        );
    }
    Ok(())
}

fn index_problem(index: &WorkshopIndexDto, source_id: &str) -> Option<String> {
    if index.schema_version != INDEX_SCHEMA {
        return Some(format!(
            "schemaVersion 只认 {INDEX_SCHEMA}，读到 {}",
            index.schema_version
        ));
    }
    if index.source != source_id {
        return Some(format!("索引声明的源是 {}，与 {}", index.source, source_id));
    }
    let mut seen = std::collections::BTreeSet::new();
    for package in &index.packages {
        if !paths::valid_component(&package.id) {
            return Some(format!("包 id 形状非法：{}", package.id));
        }
        if !paths::valid_component(&package.version) {
            return Some(format!(
                "{} 的版本形状非法：{}",
                package.id, package.version
            ));
        }
        if package.download_url.trim().is_empty() {
            return Some(format!("{} 没有下载地址", package.id));
        }
        if !crate::engine::content::is_hex_sha256(&package.sha256) {
            return Some(format!("{} 的 sha256 形状非法", package.id));
        }
        if !seen.insert(format!("{}@{}", package.id, package.version)) {
            return Some(format!(
                "索引里重复的版本：{}@{}",
                package.id, package.version
            ));
        }
    }
    None
}

fn write_cache(
    layout: &LauncherLayout,
    source_id: &str,
    bytes: &[u8],
    signature_text: &str,
) -> LauncherResult<()> {
    let (index_path, sig_path) = cache_pair(layout, source_id)?;
    if let Some(dir) = index_path.parent() {
        std::fs::create_dir_all(dir).map_err(|err| io_failure("创建工坊缓存", dir, &err))?;
    }
    // 先写签名再写索引：反过来的话，中途失败会留下"新索引 + 旧签名"的错配。
    let sig_tmp = sig_path.with_extension("sig.tmp");
    std::fs::write(&sig_tmp, signature_text.trim().as_bytes())
        .map_err(|err| io_failure("写入索引签名", &sig_tmp, &err))?;
    std::fs::rename(&sig_tmp, &sig_path)
        .map_err(|err| io_failure("替换索引签名", &sig_path, &err))?;
    let index_tmp = index_path.with_extension("json.tmp");
    std::fs::write(&index_tmp, bytes)
        .map_err(|err| io_failure("写入索引缓存", &index_tmp, &err))?;
    std::fs::rename(&index_tmp, &index_path)
        .map_err(|err| io_failure("替换索引缓存", &index_path, &err))
}

/// 读缓存（不做网络）：离线打开工坊也能看见上次的清单。
///
/// 验签 + 解析结果按「签名文件内容 + 索引长度/修改时间」缓存在进程内。
///
/// 搜索每敲一个字都会走这里；不缓存就要每次重读几 MB、重跑一遍 Ed25519。
/// 缓存键里放签名内容而不是只有 mtime：签名变了必须重验，这是唯一真实的信任输入。
pub(crate) struct CachedWorkshopIndex {
    pub(crate) index: WorkshopIndexDto,
    search: std::sync::OnceLock<super::search::SearchIndex>,
}

impl std::ops::Deref for CachedWorkshopIndex {
    type Target = WorkshopIndexDto;

    fn deref(&self) -> &Self::Target {
        &self.index
    }
}

impl CachedWorkshopIndex {
    pub(crate) fn search_index(&self) -> &super::search::SearchIndex {
        self.search
            .get_or_init(|| super::search::SearchIndex::new(&self.index.packages))
    }
}

pub(crate) fn read_cached_arc(
    layout: &LauncherLayout,
    source: &WorkshopSourceDto,
) -> LauncherResult<Option<Arc<CachedWorkshopIndex>>> {
    let (index_path, sig_path) = cache_pair(layout, &source.id)?;
    if !index_path.is_file() || !sig_path.is_file() {
        return Ok(None);
    }
    let signature_text = std::fs::read_to_string(&sig_path)
        .map_err(|err| io_failure("读取索引签名", &sig_path, &err))?;
    let meta = std::fs::metadata(&index_path)
        .map_err(|err| io_failure("读取索引缓存", &index_path, &err))?;
    // 键用签名文件路径：它已唯一标识「哪台机、哪个源」，比裸 source id 稳。
    let cache_key = sig_path.to_string_lossy().to_string();
    let stamp = Stamp {
        signature: signature_text.trim().to_string(),
        len: meta.len(),
        mtime: meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|delta| delta.as_nanos() as u64)
            .unwrap_or(0),
    };
    if let Some(index) = cache_get(&cache_key, &stamp) {
        return Ok(Some(index));
    }
    let bytes =
        std::fs::read(&index_path).map_err(|err| io_failure("读取索引缓存", &index_path, &err))?;
    let keys = super::source::keys_of(layout, &source.id)?;
    verify(keys, &bytes, &signature_text, &source.id)?;
    let index: WorkshopIndexDto = serde_json::from_slice(&bytes)
        .map_err(|err| internal("索引缓存无法解析").detail(err.to_string()))?;
    if let Some(problem) = index_problem(&index, &source.id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "索引缓存不可用").detail(problem),
        );
    }
    let index = Arc::new(CachedWorkshopIndex {
        index,
        search: std::sync::OnceLock::new(),
    });
    cache_put(cache_key, stamp, Arc::clone(&index));
    Ok(Some(index))
}

#[derive(PartialEq, Eq)]
struct Stamp {
    signature: String,
    len: u64,
    mtime: u64,
}

fn cache() -> &'static Mutex<HashMap<String, (Stamp, Arc<CachedWorkshopIndex>)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Stamp, Arc<CachedWorkshopIndex>)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &str, stamp: &Stamp) -> Option<Arc<CachedWorkshopIndex>> {
    let guard = cache().lock().ok()?;
    let (cached, index) = guard.get(key)?;
    (cached == stamp).then(|| Arc::clone(index))
}

fn cache_put(key: String, stamp: Stamp, index: Arc<CachedWorkshopIndex>) {
    if let Ok(mut guard) = cache().lock() {
        // 一个源只留一条；源删了缓存跟着重写时被覆盖。
        guard.insert(key, (stamp, index));
    }
}

/// 本地目录源：`<dir>/index.json` + `<dir>/index.sig`。
pub(crate) fn read_dir_source(location: &str) -> LauncherResult<(Vec<u8>, String)> {
    let dir = Path::new(location);
    let index_path = dir.join(INDEX_FILE);
    let sig_path = dir.join(INDEX_SIGNATURE_FILE);
    let bytes = std::fs::read(&index_path).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "源目录里没有 index.json")
            .detail(format!("{}：{err}", index_path.display()))
    })?;
    let signature = std::fs::read_to_string(&sig_path).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "源目录里没有 index.sig")
            .detail(format!("{}：{err}", sig_path.display()))
    })?;
    Ok((bytes, signature))
}

/// HTTPS 源：`<url>` 与 `<url>.sig` 各取一份，各有字节上限。
pub(crate) async fn fetch_https(
    client: &reqwest::Client,
    url: &str,
) -> LauncherResult<(Vec<u8>, String)> {
    if !url.starts_with("https://") {
        return Err(LauncherErrorDto::new(
            ErrorCode::SourceNotApproved,
            "远端源只接受 https:// 地址",
        )
        .detail(url.to_string()));
    }
    let body = http_text(client, url, MAX_INDEX_BYTES).await?;
    let signature = http_text(client, &format!("{url}.sig"), 4096).await?;
    let signature = String::from_utf8(signature)
        .map_err(|_| internal("索引签名不是文本").detail(url.to_string()))?;
    Ok((body, signature))
}

/// 按源类型取「`index.json` + `index.sig`」这一对字节：不验签、不改 `sources.json`。
///
/// dir / https / git 三种源的**唯一分派点**：前台同步与后台更新检查共用这一条链路。
/// git 的运输归 `engine::fetch`（gix），这里只决定"取哪对文件、worktree 落在哪"。
pub(crate) async fn snapshot(
    layout: &LauncherLayout,
    source: &WorkshopSourceDto,
) -> LauncherResult<(Vec<u8>, String)> {
    match source.kind.as_str() {
        "dir" => read_dir_source(&source.location),
        "https" => {
            let client = crate::engine::install::client()?;
            fetch_https(&client, &source.location).await
        }
        "git" => {
            let layout = layout.clone();
            let source = source.clone();
            tauri::async_runtime::spawn_blocking(move || git_snapshot(&layout, &source))
                .await
                .map_err(|err| internal("工坊源同步线程失败").detail(err.to_string()))?
        }
        other => Err(
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "这个源类型暂不支持同步")
                .detail(other.to_string()),
        ),
    }
}

fn git_snapshot(
    layout: &LauncherLayout,
    source: &WorkshopSourceDto,
) -> LauncherResult<(Vec<u8>, String)> {
    let dest = super::cache::worktree_dir(layout, &source.id)?;
    let spec = crate::engine::fetch::FetchSpec::Repo(crate::engine::fetch::RepoFetch {
        repo: crate::core::fetch::HttpsRepo::parse(&source.location)?,
        depth: std::num::NonZeroU32::new(1).expect("1 非零"),
    });
    let report = crate::engine::fetch::fetch(
        &spec,
        &dest,
        &std::sync::atomic::AtomicBool::new(false),
        &|_| {},
    )?;
    crate::blog!(
        "[workshop] git 源已同步：{} bytes={} rev={}",
        source.id,
        report.bytes,
        report.revision.as_deref().unwrap_or("?")
    );
    read_worktree_pair(&dest)
}

/// 从 git 源的 worktree 读索引：只认普通文件（仓库里指向仓库外的符号链接不该被读进内存），带上限。
fn read_worktree_pair(dir: &Path) -> LauncherResult<(Vec<u8>, String)> {
    let index_path = dir.join(INDEX_FILE);
    let sig_path = dir.join(INDEX_SIGNATURE_FILE);
    for path in [&index_path, &sig_path] {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => {
                return Err(
                    LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "git 仓库里没有索引")
                        .detail(format!("缺少 {}（或它不是普通文件）", path.display())),
                )
            }
        }
    }
    if let Ok(meta) = std::fs::metadata(&index_path) {
        if meta.len() as usize > MAX_INDEX_BYTES {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveLimit, "工坊索引过大")
                    .detail(format!("{} 字节", meta.len())),
            );
        }
    }
    let bytes =
        std::fs::read(&index_path).map_err(|err| io_failure("读取索引", &index_path, &err))?;
    if bytes.len() > MAX_INDEX_BYTES {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveLimit, "工坊索引过大")
                .detail(format!("{} 字节", bytes.len())),
        );
    }
    let signature = std::fs::read_to_string(&sig_path)
        .map_err(|err| io_failure("读取索引签名", &sig_path, &err))?;
    Ok((bytes, signature))
}

async fn http_text(client: &reqwest::Client, url: &str, limit: usize) -> LauncherResult<Vec<u8>> {
    // 流式累计上限：Content-Length 预检 + 逐块累计，超限在接收过程中中止，不先整包缓冲。
    match crate::engine::download::read_bounded_bytes(
        client,
        url,
        limit,
        Some(std::time::Duration::from_secs(60)),
    )
    .await
    {
        Ok(bytes) => Ok(bytes),
        Err(crate::engine::download::BoundedReadError::Limit { declared, received }) => {
            let length = declared.unwrap_or(received);
            Err(
                LauncherErrorDto::new(ErrorCode::ArchiveLimit, "工坊索引过大")
                    .detail(format!("{url}：{length} 字节")),
            )
        }
        Err(crate::engine::download::BoundedReadError::Status(status)) => {
            Err(internal("取工坊索引失败").detail(format!("{url} 返回 HTTP {status}")))
        }
        Err(crate::engine::download::BoundedReadError::Connect(err)) => {
            Err(internal("取工坊索引失败").detail(format!("{url}：{err}")))
        }
        Err(crate::engine::download::BoundedReadError::Read(err)) => {
            Err(internal("读工坊索引失败").detail(format!("{url}：{err}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn key_hex() -> String {
        hex::encode(
            SigningKey::from_bytes(&[11u8; 32])
                .verifying_key()
                .to_bytes(),
        )
    }

    fn layout(tag: &str) -> LauncherLayout {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let unique = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "baka-workshop-index-{tag}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();
        layout
    }

    fn source(layout: &LauncherLayout) -> WorkshopSourceDto {
        super::super::source::add(
            layout,
            "era-community",
            "ERB 工坊",
            "dir",
            &std::env::temp_dir().to_string_lossy(),
            &key_hex(),
            "2026-12-09T02:00:00Z",
        )
        .expect("加源")
    }

    fn index_bytes(source_id: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "source": source_id,
            "generatedAt": "2026-12-09T02:00:00Z",
            "packages": [{
                "id": "era-extra-voices",
                "name": "追加口上",
                "version": "1.2.0",
                "kind": "mod",
                "gameId": "eratw",
                "downloadUrl": "packages/era-extra-voices-1.2.0.zip",
                "sha256": "a".repeat(64),
                "size": 1024,
                "loadOrder": 10,
                "requires": [{ "id": "eratw", "version": "^0.1" }],
                "conflicts": []
            }]
        }))
        .unwrap()
    }

    /// 风险：索引被改一字节还照用，工坊就成了"任意包清单注入"。
    #[test]
    fn tampered_index_is_refused() {
        let layout = layout("tamper");
        let source = source(&layout);
        let bytes = index_bytes(&source.id);
        let signature = hex::encode(SigningKey::from_bytes(&[11u8; 32]).sign(&bytes).to_bytes());
        accept(&layout, &source, &bytes, &signature).expect("正常索引");

        let mut tampered = bytes.clone();
        tampered.push(b' ');
        let err = accept(&layout, &source, &tampered, &signature).expect_err("改过索引必须拒");
        assert_eq!(
            err.code,
            ErrorCode::TrustRequired.as_str(),
            "{}",
            err.message
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：别的源签的索引被当成本源索引（跨源替换），包来源就串了。
    #[test]
    fn index_from_other_source_is_refused() {
        let layout = layout("other");
        let source = source(&layout);
        let bytes = index_bytes("someone-else");
        let signature = hex::encode(SigningKey::from_bytes(&[11u8; 32]).sign(&bytes).to_bytes());
        let err = accept(&layout, &source, &bytes, &signature).expect_err("换源必须拒");
        assert!(err.message.contains("不可用"), "{}", err.message);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 风险：进程内缓存不看磁盘变化，同步完还是旧清单——搜索会给出已经不存在的包。
    #[test]
    fn cache_follows_a_resynced_index() {
        let layout = layout("resync");
        let source = source(&layout);
        let bytes = index_bytes(&source.id);
        let signature = hex::encode(SigningKey::from_bytes(&[11u8; 32]).sign(&bytes).to_bytes());
        accept(&layout, &source, &bytes, &signature).expect("落缓存");
        let first = read_cached_arc(&layout, &source)
            .expect("读缓存")
            .expect("有缓存");
        assert_eq!(first.packages.len(), 1);

        let mut doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let mut extra = doc["packages"][0].clone();
        extra["id"] = serde_json::Value::String("era-second-mod".to_string());
        extra["downloadUrl"] =
            serde_json::Value::String("packages/era-second-mod-1.0.0.zip".to_string());
        doc["packages"].as_array_mut().unwrap().push(extra);
        let newer = serde_json::to_vec(&doc).unwrap();
        let newer_sig = hex::encode(SigningKey::from_bytes(&[11u8; 32]).sign(&newer).to_bytes());
        accept(&layout, &source, &newer, &newer_sig).expect("落新缓存");

        let second = read_cached_arc(&layout, &source)
            .expect("读缓存")
            .expect("有缓存");
        assert_eq!(second.packages.len(), 2, "同步后的索引不能还读旧缓存");
        let _ = std::fs::remove_dir_all(layout.root());
    }

    /// 缓存必须能离线读回，且读回时照样验签。
    #[test]
    fn cache_roundtrip_verifies_again() {
        let layout = layout("cache");
        let source = source(&layout);
        let bytes = index_bytes(&source.id);
        let signature = hex::encode(SigningKey::from_bytes(&[11u8; 32]).sign(&bytes).to_bytes());
        accept(&layout, &source, &bytes, &signature).expect("落缓存");
        let cached = read_cached_arc(&layout, &source)
            .expect("读缓存")
            .expect("有缓存");
        assert_eq!(cached.packages.len(), 1);
        assert_eq!(cached.packages[0].load_order, 10);
        let (_, sig_path) = cache_pair(&layout, &source.id).unwrap();
        std::fs::write(&sig_path, hex::encode([0u8; 64])).unwrap();
        assert!(
            read_cached_arc(&layout, &source).is_err(),
            "缓存签名坏了必须重验并报错"
        );
        let _ = std::fs::remove_dir_all(layout.root());
    }
}
