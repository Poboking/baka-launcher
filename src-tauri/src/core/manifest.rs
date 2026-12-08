//! 基座清单：文件级 BLAKE3 + 确定性树哈希 + postcard 编码。
//!
//! 清单只描述**普通文件**；符号链接/目录不进入条目。路径统一为 posix 相对路径，
//! 排序后才算树哈希，保证同一棵树在不同机器上得到同一 identity。

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::parallel;

pub const MANIFEST_SCHEMA_VERSION: u32 = 2;
pub const MANIFEST_ALGO: &str = "blake3";
pub const VERIFY_CACHE_SCHEMA_VERSION: u32 = 1;
const TREE_DOMAIN: &[u8] = b"baka.manifest.v2\0";

#[derive(Debug)]
pub enum ManifestError {
    Io(String),
    Encode(String),
    Decode(String),
    Unsupported(String),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(detail) => write!(f, "读取文件失败：{detail}"),
            Self::Encode(detail) => write!(f, "清单编码失败：{detail}"),
            Self::Decode(detail) => write!(f, "清单解析失败：{detail}"),
            Self::Unsupported(detail) => write!(f, "清单版本不支持：{detail}"),
        }
    }
}

impl std::error::Error for ManifestError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub schema: u32,
    pub algo: String,
    pub tree: String,
    pub files: Vec<ManifestFile>,
}

/// 校验热缓存：只记录“当前清单 identity 下，某路径的 size + mtime 曾通过哈希校验”。
///
/// 它不替代清单；清单 identity 一变，整份缓存作废。作用是把重复校验从“重读全部
/// 文件”降成“读目录项”。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyCache {
    pub schema: u32,
    pub identity: String,
    pub entries: BTreeMap<String, CachedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedFile {
    pub size: u64,
    pub modified_ns: u64,
}

impl Default for VerifyCache {
    fn default() -> Self {
        Self {
            schema: VERIFY_CACHE_SCHEMA_VERSION,
            identity: String::new(),
            entries: BTreeMap::new(),
        }
    }
}

impl VerifyCache {
    pub fn decode(bytes: &[u8]) -> Result<Self, ManifestError> {
        let cache: Self =
            postcard::from_bytes(bytes).map_err(|err| ManifestError::Decode(err.to_string()))?;
        if cache.schema != VERIFY_CACHE_SCHEMA_VERSION {
            return Err(ManifestError::Unsupported(format!(
                "verify cache schema={}（本机支持 {}）",
                cache.schema, VERIFY_CACHE_SCHEMA_VERSION
            )));
        }
        Ok(cache)
    }

    pub fn encode(&self) -> Result<Vec<u8>, ManifestError> {
        postcard::to_allocvec(self).map_err(|err| ManifestError::Encode(err.to_string()))
    }

    fn usable_for(&self, identity: &str) -> bool {
        self.schema == VERIFY_CACHE_SCHEMA_VERSION && self.identity == identity
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    Missing,
    SizeChanged,
    HashChanged,
    Extra,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub kind: FindingKind,
    pub path: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
}

fn hash_file(path: &Path) -> Result<String, ManifestError> {
    let mut file = std::fs::File::open(path)
        .map_err(|err| ManifestError::Io(format!("{}：{err}", path.display())))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|err| ManifestError::Io(format!("{}：{err}", path.display())))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn relative_path(root: &Path, path: &Path) -> Result<String, ManifestError> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| ManifestError::Io(format!("路径无法相对化：{}", path.display())))?;
    let text = rel.to_string_lossy().replace('\\', "/");
    if text.is_empty() {
        return Err(ManifestError::Io("空相对路径".to_string()));
    }
    Ok(text)
}

fn collect_files(root: &Path) -> Result<Vec<ActualFile>, ManifestError> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|err| ManifestError::Io(format!("{}：{err}", dir.display())))?;
        for entry in entries {
            let entry =
                entry.map_err(|err| ManifestError::Io(format!("{}：{err}", dir.display())))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|err| ManifestError::Io(format!("{}：{err}", path.display())))?;
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file() {
                // 符号链接不跟随；目录不进入清单。
                continue;
            }
            // Windows 上 `DirEntry::metadata` 直接复用目录枚举里的
            // WIN32_FIND_DATA，不逐文件 open；比按路径 stat 快一个数量级。
            let metadata = entry
                .metadata()
                .map_err(|err| ManifestError::Io(format!("{}：{err}", path.display())))?;
            out.push(ActualFile {
                relative: relative_path(root, &path)?,
                absolute: path,
                size: metadata.len(),
                modified_ns: metadata.modified().ok().and_then(system_time_ns),
            });
        }
    }
    out.sort_by(|a, b| a.relative.cmp(&b.relative));
    Ok(out)
}

struct ActualFile {
    relative: String,
    absolute: PathBuf,
    size: u64,
    modified_ns: Option<u64>,
}

fn system_time_ns(time: std::time::SystemTime) -> Option<u64> {
    let nanos = time.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some(nanos.min(u64::MAX as u128) as u64)
}

fn tree_hash(files: &[ManifestFile]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(TREE_DOMAIN);
    for file in files {
        hasher.update(file.path.as_bytes());
        hasher.update(&[0]);
        hasher.update(&file.size.to_le_bytes());
        hasher.update(&[0]);
        hasher.update(file.hash.as_bytes());
        hasher.update(&[0]);
    }
    hasher.finalize().to_hex().to_string()
}

impl Manifest {
    /// 扫描并哈希一棵树。并行只跨文件；单文件顺序读，避免随机 I/O 放大。
    pub fn build(root: &Path) -> Result<Self, ManifestError> {
        let raw = collect_files(root)?;
        let hashed: Vec<Result<ManifestFile, ManifestError>> = parallel::io_pool().install(|| {
            raw.par_iter()
                .map(|file| {
                    Ok(ManifestFile {
                        path: file.relative.clone(),
                        size: file.size,
                        hash: hash_file(&file.absolute)?,
                    })
                })
                .collect()
        });
        let mut files = Vec::with_capacity(hashed.len());
        for item in hashed {
            files.push(item?);
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let tree = tree_hash(&files);
        Ok(Self {
            schema: MANIFEST_SCHEMA_VERSION,
            algo: MANIFEST_ALGO.to_string(),
            tree,
            files,
        })
    }

    pub fn identity(&self) -> String {
        format!("blake3:{}", self.tree)
    }

    pub fn encode(&self) -> Result<Vec<u8>, ManifestError> {
        postcard::to_allocvec(self).map_err(|err| ManifestError::Encode(err.to_string()))
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ManifestError> {
        let manifest: Self =
            postcard::from_bytes(bytes).map_err(|err| ManifestError::Decode(err.to_string()))?;
        if manifest.schema != MANIFEST_SCHEMA_VERSION {
            return Err(ManifestError::Unsupported(format!(
                "schema={}（本机支持 {}）",
                manifest.schema, MANIFEST_SCHEMA_VERSION
            )));
        }
        if manifest.algo != MANIFEST_ALGO {
            return Err(ManifestError::Unsupported(format!(
                "algo={}（本机支持 {MANIFEST_ALGO}）",
                manifest.algo
            )));
        }
        // 清单自身可被本地篡改：树哈希必须能由条目重算出来。
        let recomputed = tree_hash(&manifest.files);
        if manifest.tree != recomputed {
            return Err(ManifestError::Decode("树哈希与文件条目不一致".to_string()));
        }
        Ok(manifest)
    }

    /// 只读校验：不修复、不覆盖。返回缺失/大小/哈希/额外文件。
    #[cfg(test)]
    pub fn verify(&self, root: &Path) -> Result<Vec<Finding>, ManifestError> {
        self.verify_with_cache(root, None)
            .map(|(findings, _)| findings)
    }

    /// 带热缓存的只读校验：size + mtime 未变的文件不重读，直接视为通过。
    ///
    /// 缓存只在同一份清单 identity 下生效；调用方负责把返回的缓存落盘。
    pub fn verify_with_cache(
        &self,
        root: &Path,
        cache: Option<&VerifyCache>,
    ) -> Result<(Vec<Finding>, VerifyCache), ManifestError> {
        let actual = collect_files(root)?;
        let actual_map: BTreeMap<String, &ActualFile> = actual
            .iter()
            .map(|file| (file.relative.clone(), file))
            .collect();
        let expected: BTreeMap<String, &ManifestFile> =
            self.files.iter().map(|f| (f.path.clone(), f)).collect();
        let identity = self.identity();
        let cache = cache.filter(|cache| cache.usable_for(&identity));

        type Checked = Result<(Option<Finding>, Option<(String, CachedFile)>), ManifestError>;
        let checked: Vec<Checked> = parallel::bulk_pool().install(|| {
            self.files
                .par_iter()
                .map(|file| {
                    let Some(actual) = actual_map.get(&file.path) else {
                        return Ok((
                            Some(Finding {
                                kind: FindingKind::Missing,
                                path: file.path.clone(),
                                expected: Some(file.hash.clone()),
                                actual: None,
                            }),
                            None,
                        ));
                    };
                    if actual.size != file.size {
                        return Ok((
                            Some(Finding {
                                kind: FindingKind::SizeChanged,
                                path: file.path.clone(),
                                expected: Some(file.size.to_string()),
                                actual: Some(actual.size.to_string()),
                            }),
                            None,
                        ));
                    }
                    if let (Some(cache), Some(modified_ns)) = (cache, actual.modified_ns) {
                        if let Some(entry) = cache.entries.get(&file.path) {
                            if entry.size == actual.size && entry.modified_ns == modified_ns {
                                return Ok((None, Some((file.path.clone(), entry.clone()))));
                            }
                        }
                    }
                    let hash = hash_file(&actual.absolute)?;
                    if hash != file.hash {
                        return Ok((
                            Some(Finding {
                                kind: FindingKind::HashChanged,
                                path: file.path.clone(),
                                expected: Some(file.hash.clone()),
                                actual: Some(hash),
                            }),
                            None,
                        ));
                    }
                    let cached = actual.modified_ns.map(|modified_ns| {
                        (
                            file.path.clone(),
                            CachedFile {
                                size: actual.size,
                                modified_ns,
                            },
                        )
                    });
                    Ok((None, cached))
                })
                .collect()
        });

        let mut findings = Vec::new();
        let mut next = VerifyCache {
            identity,
            ..VerifyCache::default()
        };
        for item in checked {
            let (finding, cached) = item?;
            if let Some(finding) = finding {
                findings.push(finding);
            }
            if let Some((path, entry)) = cached {
                next.entries.insert(path, entry);
            }
        }
        for path in actual_map.keys() {
            if !expected.contains_key(path) {
                findings.push(Finding {
                    kind: FindingKind::Extra,
                    path: path.clone(),
                    expected: None,
                    actual: None,
                });
            }
        }
        findings.sort_by(|a, b| a.path.cmp(&b.path).then(a.kind.cmp(&b.kind)));
        Ok((findings, next))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempTree {
        path: PathBuf,
    }

    impl TempTree {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "baka-manifest-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(path.join("ERB")).unwrap();
            std::fs::create_dir_all(path.join("CSV")).unwrap();
            std::fs::write(path.join("ERB").join("main.ERB"), b"print 1").unwrap();
            std::fs::write(path.join("CSV").join("a.csv"), b"a").unwrap();
            std::fs::write(path.join("CSV").join("b.csv"), b"b").unwrap();
            std::fs::write(path.join("emuera.config"), b"config").unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn build_is_deterministic_and_roundtrips() {
        let dir = TempTree::new();
        let a = Manifest::build(dir.path()).unwrap();
        let b = Manifest::build(dir.path()).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.files.len(), 4);
        assert!(a.identity().starts_with("blake3:"));
        let bytes = a.encode().unwrap();
        assert_eq!(Manifest::decode(&bytes).unwrap(), a);

        let mut tampered = a.clone();
        tampered.tree = "0".repeat(64);
        assert!(Manifest::decode(&tampered.encode().unwrap()).is_err());
    }

    #[test]
    fn verify_locates_missing_changed_and_extra() {
        // 风险：删除/篡改后仍报“完好吗”，或覆盖用户文件。
        let dir = TempTree::new();
        let manifest = Manifest::build(dir.path()).unwrap();
        std::fs::remove_file(dir.path().join("ERB").join("main.ERB")).unwrap();
        std::fs::remove_file(dir.path().join("CSV").join("a.csv")).unwrap();
        std::fs::remove_file(dir.path().join("CSV").join("b.csv")).unwrap();
        std::fs::write(dir.path().join("emuera.config"), b"changed").unwrap();
        std::fs::write(dir.path().join("extra.txt"), b"extra").unwrap();

        let findings = manifest.verify(dir.path()).unwrap();
        let kinds: Vec<(FindingKind, &str)> =
            findings.iter().map(|f| (f.kind, f.path.as_str())).collect();
        assert!(kinds.contains(&(FindingKind::Missing, "ERB/main.ERB")));
        assert!(kinds.contains(&(FindingKind::Missing, "CSV/a.csv")));
        assert!(kinds.contains(&(FindingKind::Missing, "CSV/b.csv")));
        assert!(kinds.contains(&(FindingKind::SizeChanged, "emuera.config")));
        assert!(kinds.contains(&(FindingKind::Extra, "extra.txt")));
    }

    #[test]
    fn verify_cache_rehashes_only_when_size_or_mtime_moves() {
        // 风险：热缓存把玩家改过的同尺寸文件当成“未变”，校验永远报通过。
        let dir = TempTree::new();
        let manifest = Manifest::build(dir.path()).unwrap();
        let (findings, cache) = manifest.verify_with_cache(dir.path(), None).unwrap();
        assert!(findings.is_empty());
        assert_eq!(cache.entries.len(), 4);

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.path().join("ERB").join("main.ERB"), b"print 2").unwrap();
        let (findings, next) = manifest
            .verify_with_cache(dir.path(), Some(&cache))
            .unwrap();
        assert!(findings
            .iter()
            .any(|finding| finding.kind == FindingKind::HashChanged
                && finding.path == "ERB/main.ERB"));
        assert!(!next.entries.contains_key("ERB/main.ERB"));
    }
}
