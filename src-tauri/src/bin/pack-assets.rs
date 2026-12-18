//! 前端资源热更包生产工具：扫描 dist → 与客户端 `engine::assets` 同一套红线预检 →
//! 生成紧凑清单 + raw ed25519 签名 → 写 flat stored zip（`web-assets-<version>.zip`）。
//!
//! 校验纯函数（路径归一化、可执行扩展名、大小/数量上限、树哈希、清单结构）由
//! `baka_launcher_lib` 再导出（engine::assets / engine::paths），本文件只负责参数解析、
//! 目录遍历、逐文件哈希、清单组装、签名与 zip 落盘，不复制一份会漂移的规则。
//!
//! 用法：
//!   cargo run --bin pack-assets -- --check [--dist dist] [--version 0.1.6]
//!   cargo run --bin pack-assets -- --dist dist --version 0.1.6 --out <dir> \
//!       --key <64hex ed25519 种子> --signer <id>
//! 密钥也可走环境变量 `BAKA_ASSETS_SIGNING_KEY` / `BAKA_ASSETS_SIGNER`。
//!
//! 包格式契约（与客户端安装闸逐字对齐）：
//!   zip 扁平根（不要 dist/ 前缀）：assets-manifest.json（紧凑、字段序
//!   schemaVersion/version/treeHash/files，files[] 为 path/blake3/size）、
//!   assets-manifest.sig（64 字节原始 ed25519，覆盖清单字节原样）、全部 dist 文件。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use baka_launcher_lib::paths;
use baka_launcher_lib::{
    blake3_of, compute_tree_hash, forbidden_extension, validate_manifest, AssetFileEntry,
    AssetManifest, ENTRY_FILE, MANIFEST_FILE, MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_UNPACKED_BYTES,
    SCHEMA_VERSION, SIGNATURE_FILE,
};
use ed25519_dalek::{Signer, SigningKey};
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

const USAGE: &str = r#"用法：
  cargo run --bin pack-assets -- --check [--dist dist] [--version 0.1.6] [--signer <id>] [--out <dir>]
  cargo run --bin pack-assets -- --dist dist --version 0.1.6 --out <dir> --key <64hex 种子> --signer <id>

离线预检（不写盘、不签名、不需要密钥、不联网）：
  --check  扫描 dist 并按客户端 engine::assets 同一套红线核对，打印将生成的资产摘要。

签名打包写入：
  --dist <目录>      前端构建产物目录，默认 dist（相对当前工作目录）
  --version <版本>   包版本，默认读 src-tauri/tauri.conf.json 的 version 真源
  --out <目录>       输出目录，默认当前目录；产物为 <out>/web-assets-<version>.zip
  --key <64hex>       ed25519 32 字节种子的十六进制；也可用 BAKA_ASSETS_SIGNING_KEY
  --signer <id>      签名者标识（仅日志/信任锚对应）；也可用 BAKA_ASSETS_SIGNER
  --help, -h         显示本帮助"#;

struct Args {
    check: bool,
    dist: PathBuf,
    version: Option<String>,
    out: Option<PathBuf>,
    key: Option<String>,
    signer: Option<String>,
    help: bool,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut args = Args {
        check: false,
        dist: PathBuf::from("dist"),
        version: None,
        out: None,
        key: None,
        signer: None,
        help: false,
    };
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (arg.clone(), None),
        };
        let take_value =
            |i: &mut usize, name: &str, inline: Option<String>| -> Result<String, String> {
                if let Some(v) = inline {
                    return Ok(v);
                }
                if *i + 1 >= argv.len() {
                    return Err(format!("{name} 缺少值"));
                }
                *i += 1;
                Ok(argv[*i].clone())
            };
        match name.as_str() {
            "--help" | "-h" => args.help = true,
            "--check" => args.check = true,
            "--dist" => args.dist = PathBuf::from(take_value(&mut i, "--dist", inline)?),
            "--version" => args.version = Some(take_value(&mut i, "--version", inline)?),
            "--out" => args.out = Some(PathBuf::from(take_value(&mut i, "--out", inline)?)),
            "--key" => args.key = Some(take_value(&mut i, "--key", inline)?),
            "--signer" => args.signer = Some(take_value(&mut i, "--signer", inline)?),
            other => return Err(format!("未知参数：{other}")),
        }
        i += 1;
    }
    Ok(args)
}

/// 版本形状与客户端安装闸对齐：`paths::valid_component`（ASCII 字母数字 + `-_.`、
/// 1..64、不以点开头）且 core 为 `major.minor.patch` 数字段；预发布用 `-` 后缀。
/// 客户端清单校验只认 valid_component，这里先拦掉必被拒的形状。
fn valid_version_shape(version: &str) -> bool {
    if !paths::valid_component(version) {
        return false;
    }
    let core = version.split('-').next().unwrap_or(version);
    let mut segments = core.split('.');
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    numeric(segments.next().unwrap_or(""))
        && numeric(segments.next().unwrap_or(""))
        && numeric(segments.next().unwrap_or(""))
        && segments.next().is_none()
}

fn read_source_version() -> Result<String, String> {
    for candidate in ["src-tauri/tauri.conf.json", "tauri.conf.json"] {
        let path = Path::new(candidate);
        if path.is_file() {
            let raw =
                fs::read_to_string(path).map_err(|e| format!("读取 {candidate} 失败：{e}"))?;
            let value: serde_json::Value =
                serde_json::from_str(&raw).map_err(|e| format!("解析 {candidate} 失败：{e}"))?;
            let version = value
                .get("version")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("{candidate} 缺少字符串 version"))?;
            return Ok(version.to_string());
        }
    }
    Err("未找到 tauri.conf.json，请用 --version 显式指定".into())
}

struct ScannedFile {
    rel: String,
    abs: PathBuf,
    size: u64,
}

fn walk_files(dir: &Path, root: &Path, out: &mut Vec<ScannedFile>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_dir() {
            walk_files(&path, root, out)?;
        } else if file_type.is_file() {
            // 只收普通文件；符号链接/其它类型不跟随，避免把 dist 外文件带进包。
            let rel = path
                .strip_prefix(root)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let size = entry.metadata()?.len();
            out.push(ScannedFile {
                rel,
                abs: path,
                size,
            });
        }
    }
    Ok(())
}

struct ScanReport {
    files: Vec<ScannedFile>,
    total_bytes: u64,
}

/// 扫描 dist 并跑客户端同一套红线；任一不过即返回全部问题（不写盘）。
fn scan_dist(dist: &Path) -> Result<ScanReport, Vec<String>> {
    let mut walked = Vec::new();
    walk_files(dist, dist, &mut walked)
        .map_err(|e| vec![format!("读取 dist 目录失败 {}：{e}", dist.display())])?;

    let mut problems = Vec::new();
    let mut seen_lower = std::collections::HashSet::new();
    let mut total_bytes = 0u64;
    let mut files = Vec::new();

    for file in walked {
        // dist 残留的清单/签名不进包（由打包器重新生成）。
        if file.rel == MANIFEST_FILE || file.rel == SIGNATURE_FILE {
            continue;
        }
        if let Err(err) = paths::normalize_relative(&file.rel) {
            problems.push(format!("{}（{}）", err.message, file.rel));
            continue;
        }
        if let Some(ext) = forbidden_extension(&file.rel) {
            problems.push(format!(
                "资源包内带可执行文件，已拒绝：{}（.{ext}）",
                file.rel
            ));
            continue;
        }
        if !seen_lower.insert(file.rel.to_lowercase()) {
            problems.push(format!("资源包内有重复条目：{}", file.rel));
            continue;
        }
        if file.size == 0 {
            problems.push(format!("资源文件大小为 0：{}", file.rel));
            continue;
        }
        if file.size > MAX_ENTRY_BYTES {
            problems.push(format!(
                "文件超过 64MiB：{}（{} 字节）",
                file.rel, file.size
            ));
            continue;
        }
        total_bytes = total_bytes.saturating_add(file.size);
        files.push(file);
    }

    if files.is_empty() {
        problems.push("dist 内没有可打包文件".into());
    }
    if files.len() > MAX_ENTRIES {
        problems.push(format!("文件数 {} 超过上限 {}", files.len(), MAX_ENTRIES));
    }
    if total_bytes > MAX_UNPACKED_BYTES {
        problems.push(format!(
            "解压后总字节 {} 超过上限 {}",
            total_bytes, MAX_UNPACKED_BYTES
        ));
    }
    if !files.iter().any(|f| f.rel == ENTRY_FILE) {
        problems.push(format!("缺少入口文件 {ENTRY_FILE}（客户端安装必拒）"));
    }

    if !problems.is_empty() {
        return Err(problems);
    }
    files.sort_by(|a, b| a.rel.as_bytes().cmp(b.rel.as_bytes()));
    Ok(ScanReport { files, total_bytes })
}

fn print_check(dist: &Path, version: &str, out_dir: &Path, signer: &str, report: &ScanReport) {
    let asset_name = format!("web-assets-{version}.zip");
    let planned_out = out_dir.join(&asset_name);
    println!("前端资源包离线预检（--check，不写盘、不签名、不联网）");
    println!("  dist 目录      : {}", dist.display());
    println!("  版本           : {version}");
    println!("  计划资产名     : {asset_name}");
    println!("  计划输出路径   : {}", planned_out.display());
    println!("  文件数         : {}", report.files.len());
    println!("  总字节         : {}", report.total_bytes);
    println!("  签名者         : {signer}");
    println!("  清单字段计划   : schemaVersion={SCHEMA_VERSION}, version, treeHash=<打包时 BLAKE3>, files[].{{path,blake3,size}}");
    println!(
        "  签名文件       : {SIGNATURE_FILE}（64 字节原始 ed25519，覆盖 {MANIFEST_FILE} 字节原样）"
    );
    println!(
        "  签名密钥       : 打包时从 --key 或环境变量 BAKA_ASSETS_SIGNING_KEY 读取（64hex 种子）"
    );
    println!("  CI 上传计划    : gh release upload <tag> {asset_name} --clobber --repo $env:GITHUB_REPOSITORY");
    println!("  CI 跳过策略    : 未配置 BAKA_ASSETS_SIGNING_KEY 或 BAKA_ASSETS_SIGNER 时该步骤跳过、不阻断发版");
    println!("  红线复核       : 路径归一化/拒绝 .. 与绝对路径、无 exe/dll 等可执行扩展、入口 index.html、大小与数量上限");
    println!("预检通过：dist 可进入签名打包（去掉 --check 即产出 zip）。");
}

fn execute(args: Args) -> Result<(), String> {
    if args.help {
        println!("{USAGE}");
        return Ok(());
    }

    let version = match args.version {
        Some(v) => v,
        None => read_source_version()?,
    };
    if !valid_version_shape(&version) {
        return Err(format!("版本号形状非法或不能作为包目录名：{version}"));
    }

    let dist = if args.dist.is_absolute() {
        args.dist.clone()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("取当前工作目录失败：{e}"))?
            .join(&args.dist)
    };
    if !dist.is_dir() {
        return Err(format!(
            "dist 目录不存在：{}（先跑 pnpm --config.verify-deps-before-run=false run build）",
            dist.display()
        ));
    }

    let out_dir = match args.out {
        Some(p) if p.is_absolute() => p,
        Some(p) => std::env::current_dir()
            .map_err(|e| format!("取当前工作目录失败：{e}"))?
            .join(p),
        None => std::env::current_dir().map_err(|e| format!("取当前工作目录失败：{e}"))?,
    };

    let signer = args
        .signer
        .or_else(|| std::env::var("BAKA_ASSETS_SIGNER").ok())
        .unwrap_or_default();

    let report = scan_dist(&dist).map_err(|problems| problems.join("\n  - "))?;

    if args.check {
        let signer_display = if signer.is_empty() {
            "<打包时由 --signer / BAKA_ASSETS_SIGNER 提供>".to_string()
        } else {
            signer.clone()
        };
        print_check(&dist, &version, &out_dir, &signer_display, &report);
        return Ok(());
    }

    // 写包模式：密钥与签名者必填。
    let key_hex = args
        .key
        .or_else(|| std::env::var("BAKA_ASSETS_SIGNING_KEY").ok())
        .ok_or_else(|| {
            "缺少签名密钥：用 --key <64hex 种子> 或设置 BAKA_ASSETS_SIGNING_KEY".to_string()
        })?;
    if signer.is_empty() {
        return Err("缺少签名者标识：用 --signer <id> 或设置 BAKA_ASSETS_SIGNER".into());
    }
    let seed_bytes =
        hex::decode(key_hex.trim()).map_err(|e| format!("签名密钥不是合法 hex：{e}"))?;
    let seed: [u8; 32] = seed_bytes.as_slice().try_into().map_err(|_| {
        format!(
            "签名密钥必须是 32 字节（64 hex）种子，实际 {} 字节",
            seed_bytes.len()
        )
    })?;
    let signing_key = SigningKey::from_bytes(&seed);
    let public_hex = hex::encode(signing_key.verifying_key().to_bytes());

    // 逐文件 BLAKE3（与安装侧 blake3_of 同一实现），清单按 path 字节序排序。
    let mut packed: Vec<(ScannedFile, AssetFileEntry)> = Vec::new();
    for file in &report.files {
        let mut reader = fs::File::open(&file.abs)
            .map_err(|e| format!("打开待打包文件 {} 失败：{e}", file.rel))?;
        let digest =
            blake3_of(&mut reader).map_err(|e| format!("计算 {} 的 BLAKE3 失败：{e}", file.rel))?;
        packed.push((
            // 重新借用：file 是 &ScannedFile，clone 出 owned 副本供写 zip 阶段使用。
            ScannedFile {
                rel: file.rel.clone(),
                abs: file.abs.clone(),
                size: file.size,
            },
            AssetFileEntry {
                path: file.rel.clone(),
                blake3: digest,
                size: file.size,
            },
        ));
    }
    packed.sort_by(|a, b| a.1.path.as_bytes().cmp(b.1.path.as_bytes()));

    let entries: Vec<AssetFileEntry> = packed.iter().map(|(_, entry)| entry.clone()).collect();
    let tree_hash = compute_tree_hash(&entries);
    let manifest = AssetManifest {
        schema_version: SCHEMA_VERSION,
        version: version.clone(),
        tree_hash: tree_hash.clone(),
        files: entries,
    };
    // 签名前先过客户端同款清单闸，保证产出的清单不会被安装侧拒。
    validate_manifest(&manifest).map_err(|e| {
        format!(
            "清单自检失败：{} {}",
            e.message,
            e.detail.unwrap_or_default()
        )
    })?;

    let manifest_bytes =
        serde_json::to_vec(&manifest).map_err(|e| format!("清单序列化失败：{e}"))?;
    let signature = signing_key.sign(&manifest_bytes);
    let signature_bytes = signature.to_bytes();
    debug_assert_eq!(signature_bytes.len(), 64);

    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("创建输出目录 {} 失败：{e}", out_dir.display()))?;
    let zip_path = out_dir.join(format!("web-assets-{version}.zip"));
    let zip_file = fs::File::create(&zip_path)
        .map_err(|e| format!("创建 zip {} 失败：{e}", zip_path.display()))?;
    let mut zip = zip::ZipWriter::new(zip_file);
    // 资源包用 stored（不压缩）：客户端安装侧只做校验与解压，stored 让打包/校验更快，
    // 且 zip 内文件字节与磁盘一致，便于排障；体积由前端文本资源决定，压缩收益有限。
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    zip.start_file(MANIFEST_FILE, options)
        .map_err(|e| format!("写入 {MANIFEST_FILE} 失败：{e}"))?;
    zip.write_all(&manifest_bytes)
        .map_err(|e| format!("写入 {MANIFEST_FILE} 失败：{e}"))?;
    zip.start_file(SIGNATURE_FILE, options)
        .map_err(|e| format!("写入 {SIGNATURE_FILE} 失败：{e}"))?;
    zip.write_all(&signature_bytes)
        .map_err(|e| format!("写入 {SIGNATURE_FILE} 失败：{e}"))?;

    for (scanned, _entry) in &packed {
        zip.start_file(&scanned.rel, options)
            .map_err(|e| format!("写入 {} 失败：{e}", scanned.rel))?;
        let mut reader =
            fs::File::open(&scanned.abs).map_err(|e| format!("打开 {} 失败：{e}", scanned.rel))?;
        std::io::copy(&mut reader, &mut zip)
            .map_err(|e| format!("写入 {} 失败：{e}", scanned.rel))?;
    }
    zip.finish().map_err(|e| format!("收尾 zip 失败：{e}"))?;

    let zip_len = fs::metadata(&zip_path)
        .map_err(|e| format!("读取产物大小失败：{e}"))?
        .len();

    println!("前端资源包签名打包完成");
    println!("  资产名         : web-assets-{version}.zip");
    println!("  输出路径       : {}", zip_path.display());
    println!("  文件数         : {}", manifest.files.len());
    println!("  载荷总字节     : {}", report.total_bytes);
    println!("  zip 字节       : {zip_len}");
    println!("  treeHash       : {tree_hash}");
    println!("  treeHash 前缀  : {}", &tree_hash[..16]);
    println!("  签名者         : {signer}");
    println!("  签名公钥       : {public_hex}");
    println!("  清单字节       : {}", manifest_bytes.len());
    println!("  签名字节       : {}", signature_bytes.len());
    println!("  信任锚配置     : 客户端 <数据根>/webview-assets/trusted-keys.json 增加");
    println!("                   {{\"schemaVersion\":1,\"keys\":[{{\"id\":\"{signer}\",\"publicKey\":\"{public_hex}\"}}]}}");
    Ok(())
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(&argv) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match execute(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
