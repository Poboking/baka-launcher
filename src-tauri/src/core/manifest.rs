//! 基座清单：文件级 BLAKE3 + 确定性树哈希 + postcard 编码。
//!
//! 清单只描述**普通文件**；符号链接/目录不进入条目。路径统一为 posix 相对路径，
//! 排序后才算树哈希，保证同一棵树在不同机器上得到同一 identity。

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

pub const MANIFEST_SCHEMA_VERSION: u32 = 2;
pub const MANIFEST_ALGO: &str = "blake3";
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

fn collect_files(root: &Path) -> Result<Vec<(String, PathBuf, u64)>, ManifestError> {
    let mut out = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|err| ManifestError::Io(format!("{}：{err}", root.display())))?;
        if entry.path() == root {
            continue;
        }
        if !entry.file_type().is_file() {
            // 符号链接不跟随；目录不进入清单。
            continue;
        }
        let rel = relative_path(root, entry.path())?;
        let size = entry
            .metadata()
            .map_err(|err| ManifestError::Io(format!("{}：{err}", entry.path().display())))?
            .len();
        out.push((rel, entry.path().to_path_buf(), size));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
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
        let hashed: Vec<Result<ManifestFile, ManifestError>> = raw
            .par_iter()
            .map(|(rel, path, size)| {
                Ok(ManifestFile {
                    path: rel.clone(),
                    size: *size,
                    hash: hash_file(path)?,
                })
            })
            .collect();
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
    pub fn verify(&self, root: &Path) -> Result<Vec<Finding>, ManifestError> {
        let actual = collect_files(root)?;
        let actual_map: BTreeMap<String, (PathBuf, u64)> = actual
            .into_iter()
            .map(|(rel, path, size)| (rel, (path, size)))
            .collect();
        let expected: BTreeMap<String, &ManifestFile> =
            self.files.iter().map(|f| (f.path.clone(), f)).collect();

        // 哈希是校验的大头：只对「存在且 size 相同」的文件并行读盘。
        let checked: Vec<Result<Option<Finding>, ManifestError>> = self
            .files
            .par_iter()
            .map(|file| {
                let Some((absolute, size)) = actual_map.get(&file.path) else {
                    return Ok(Some(Finding {
                        kind: FindingKind::Missing,
                        path: file.path.clone(),
                        expected: Some(file.hash.clone()),
                        actual: None,
                    }));
                };
                if *size != file.size {
                    return Ok(Some(Finding {
                        kind: FindingKind::SizeChanged,
                        path: file.path.clone(),
                        expected: Some(file.size.to_string()),
                        actual: Some(size.to_string()),
                    }));
                }
                let hash = hash_file(absolute)?;
                if hash != file.hash {
                    return Ok(Some(Finding {
                        kind: FindingKind::HashChanged,
                        path: file.path.clone(),
                        expected: Some(file.hash.clone()),
                        actual: Some(hash),
                    }));
                }
                Ok(None)
            })
            .collect();
        let mut findings = Vec::new();
        for item in checked {
            if let Some(finding) = item? {
                findings.push(finding);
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
        Ok(findings)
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
}
