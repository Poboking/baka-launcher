//! 工坊源（`DESIGN.md` §10.2）：源的登记、公钥、索引快照。
//!
//! 一个源 = 一个信任锚：`{ id, name, kind, location, publicKey }`。公钥**添加一次**，
//! 之后这个源出的索引与包都自动校验，不再逐包弹信任框。
//!
//! - `kind = dir`：`location` 是本机目录，读 `<dir>/index.json` + `<dir>/index.sig`。
//!   离线、可测试，也是自建源的推荐形态。
//! - `kind = https`：`location` 是索引 URL，`<url>` 与 `<url>.sig` 各取一份。
//! - `kind = git`：`location` 是 `https://…git` 仓库地址，浅克隆到缓存目录再读同一对
//!   文件（`git.rs`）。三种源的索引都走同一套验签，换传输层不放宽信任。
//!
//! 索引与包共用同一批公钥：源既是索引的签名者，也是它分发包的背书者。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::{self, LauncherLayout};
use crate::engine::signed::TrustedKey;

const SOURCES_FILE: &str = "sources.json";
const SOURCES_SCHEMA: u32 = 1;
pub(crate) const INDEX_FILE: &str = "index.json";
pub(crate) const INDEX_SIGNATURE_FILE: &str = "index.sig";

/// 源条目（对前端原样返回；`publicKey` 是十六进制串，不是秘密，可展示）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkshopSourceDto {
    pub id: String,
    pub name: String,
    /// `dir` | `https` | `git`
    pub kind: String,
    pub location: String,
    pub public_key: String,
    pub added_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_count: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourcesDoc {
    schema_version: u32,
    #[serde(default)]
    sources: Vec<WorkshopSourceDto>,
}

fn sources_path(layout: &LauncherLayout) -> PathBuf {
    layout.workshop_dir().join(SOURCES_FILE)
}

fn read_doc(layout: &LauncherLayout) -> LauncherResult<SourcesDoc> {
    let path = sources_path(layout);
    if !path.exists() {
        return Ok(SourcesDoc {
            schema_version: SOURCES_SCHEMA,
            sources: Vec::new(),
        });
    }
    let bytes = std::fs::read(&path).map_err(|err| io_failure("读取工坊源", &path, &err))?;
    let doc: SourcesDoc = serde_json::from_slice(&bytes)
        .map_err(|_| internal("工坊源表损坏").detail(path.display().to_string()))?;
    if doc.schema_version != SOURCES_SCHEMA {
        return Err(
            LauncherErrorDto::new(ErrorCode::SchemaUnsupported, "工坊源表版本不受支持")
                .detail(format!("读到 {}", doc.schema_version)),
        );
    }
    Ok(doc)
}

fn write_doc(layout: &LauncherLayout, doc: &SourcesDoc) -> LauncherResult<()> {
    let path = sources_path(layout);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|err| io_failure("创建工坊目录", dir, &err))?;
    }
    let bytes = serde_json::to_vec_pretty(doc)
        .map_err(|err| internal("序列化工坊源表失败").detail(err.to_string()))?;
    // 原子写：先写 `.tmp` 再 rename，读侧永远看到完整表。
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &bytes).map_err(|err| io_failure("写入工坊源表", &tmp, &err))?;
    std::fs::rename(&tmp, &path).map_err(|err| io_failure("替换工坊源表", &path, &err))
}

pub(crate) fn list(layout: &LauncherLayout) -> LauncherResult<Vec<WorkshopSourceDto>> {
    Ok(read_doc(layout)?.sources)
}

/// 源的落点闸：`dir` 必须是本机绝对目录；`https` 必须 `https://`（明文 HTTP 不接）。
fn location_problem(kind: &str, location: &str) -> Option<String> {
    let location = location.trim();
    if location.is_empty() {
        return Some("源地址不能为空".to_string());
    }
    if location.chars().any(char::is_control) {
        return Some("源地址含控制字符".to_string());
    }
    match kind {
        "dir" => {
            let path = std::path::Path::new(location);
            if !path.is_absolute() {
                return Some("本地源必须填本机绝对路径".to_string());
            }
            if !path.is_dir() {
                return Some(format!("本地源目录不存在：{location}"));
            }
            None
        }
        "https" => {
            if !location.starts_with("https://") {
                return Some("远端源只接受 https:// 地址".to_string());
            }
            None
        }
        "git" => match super::git::checkout_url(location) {
            Ok(_) => None,
            Err(err) => Some(err.message),
        },
        other => Some(format!("未知的源类型：{other}")),
    }
}

/// 添加源：`id` 必须过单段名字闸（它会进目录名），公钥必须能还原成 Ed25519 曲线点。
pub(crate) fn add(
    layout: &LauncherLayout,
    id: &str,
    name: &str,
    kind: &str,
    location: &str,
    public_key: &str,
    now: &str,
) -> LauncherResult<WorkshopSourceDto> {
    let id = id.trim();
    if !paths::valid_component(id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::PathEscape, "源 id 形状非法")
                .detail(format!("id={id}（只认小写字母、数字、点、下划线、连字符）")),
        );
    }
    if TrustedKey::from_hex(id, public_key).is_none() {
        return Err(LauncherErrorDto::new(
            ErrorCode::TrustRequired,
            "公钥不是有效的 Ed25519 十六进制公钥",
        )
        .detail(format!("读到 {} 个字符", public_key.trim().len())));
    }
    if let Some(problem) = location_problem(kind, location) {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "源地址不可用").detail(problem),
        );
    }
    let mut doc = read_doc(layout)?;
    if doc.sources.iter().any(|source| source.id == id) {
        return Err(
            LauncherErrorDto::new(ErrorCode::ContentConflict, "这个源已经添加过了")
                .detail(format!("id={id}")),
        );
    }
    let source = WorkshopSourceDto {
        id: id.to_string(),
        name: if name.trim().is_empty() {
            id.to_string()
        } else {
            name.trim().to_string()
        },
        kind: kind.to_string(),
        location: location.trim().to_string(),
        public_key: public_key.trim().to_ascii_lowercase(),
        added_at: now.to_string(),
        last_sync_at: None,
        package_count: None,
    };
    doc.sources.push(source.clone());
    write_doc(layout, &doc)?;
    Ok(source)
}

/// 删除源：索引缓存一起清（缓存不是真相，删了能重建）。
pub(crate) fn remove(layout: &LauncherLayout, id: &str) -> LauncherResult<()> {
    let mut doc = read_doc(layout)?;
    let before = doc.sources.len();
    doc.sources.retain(|source| source.id != id);
    if doc.sources.len() == before {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "没有这个工坊源")
                .detail(format!("id={id}")),
        );
    }
    write_doc(layout, &doc)?;
    if let Ok(dir) = layout.workshop_cache_dir(id) {
        let _ = std::fs::remove_dir_all(dir);
    }
    Ok(())
}

/// 记一次同步结果（时间 + 包数）：只更新元数据，不动公钥。
pub(crate) fn mark_synced(
    layout: &LauncherLayout,
    id: &str,
    now: &str,
    package_count: usize,
) -> LauncherResult<()> {
    let mut doc = read_doc(layout)?;
    let Some(source) = doc.sources.iter_mut().find(|source| source.id == id) else {
        return Err(
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "没有这个工坊源")
                .detail(format!("id={id}")),
        );
    };
    source.last_sync_at = Some(now.to_string());
    source.package_count = Some(package_count);
    write_doc(layout, &doc)
}

/// 单个源的公钥（装包时限定"必须是这个源签的"）。
pub(crate) fn keys_of(layout: &LauncherLayout, source_id: &str) -> LauncherResult<Vec<TrustedKey>> {
    let doc = read_doc(layout)?;
    match doc.sources.iter().find(|source| source.id == source_id) {
        Some(source) => Ok(TrustedKey::from_hex(&source.id, &source.public_key)
            .into_iter()
            .collect()),
        None => Err(
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "没有这个工坊源")
                .detail(format!("id={source_id}")),
        ),
    }
}

pub(crate) fn get(layout: &LauncherLayout, id: &str) -> LauncherResult<WorkshopSourceDto> {
    read_doc(layout)?
        .sources
        .into_iter()
        .find(|source| source.id == id)
        .ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::SourceNotApproved, "没有这个工坊源")
                .detail(format!("id={id}"))
        })
}
