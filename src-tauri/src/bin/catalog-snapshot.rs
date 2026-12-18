//! 在线安装清单快照生成器：抓取上游 → 规范成不可变快照 + `latest.json` 指针。
//!
//! 校验与构建逻辑全部复用 `baka_launcher_lib` 内的 `engine::catalog`，本文件只负责
//! 参数解析、文件落盘与种子同步，不复制一份会漂移的解析规则。
//!
//! 用法：
//!   cargo run --bin catalog-snapshot -- --out dist-catalog [--sync-seed src-tauri/data/catalog-seed.v1.json]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use baka_launcher_lib::{build_snapshot, scrape_upstream, BuiltSnapshot, MAX_CATALOG_BYTES};

const USAGE: &str = r#"用法：
  cargo run --bin catalog-snapshot -- [--out <目录>] [--sync-seed <文件>] [--stamp <文件名时间戳>]

  --out <目录>        输出目录，默认 dist-catalog
  --sync-seed <文件>  把快照字节同步写入内置种子文件（字节一致）
  --stamp <文本>      快照文件名里的时间戳；默认取清单 fetchedAt 的安全形式
  --help, -h          显示本帮助"#;

struct Args {
    out: PathBuf,
    sync_seed: Option<PathBuf>,
    stamp: Option<String>,
    help: bool,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut args = Args {
        out: PathBuf::from("dist-catalog"),
        sync_seed: None,
        stamp: None,
        help: false,
    };
    let mut index = 0;
    while index < argv.len() {
        match argv[index].as_str() {
            "--out" => {
                index += 1;
                let value = argv.get(index).ok_or("--out 缺少目录")?;
                args.out = PathBuf::from(value);
            }
            "--sync-seed" => {
                index += 1;
                let value = argv.get(index).ok_or("--sync-seed 缺少文件路径")?;
                args.sync_seed = Some(PathBuf::from(value));
            }
            "--stamp" => {
                index += 1;
                let value = argv.get(index).ok_or("--stamp 缺少值")?;
                args.stamp = Some(value.clone());
            }
            "--help" | "-h" => args.help = true,
            other => return Err(format!("未知参数：{other}")),
        }
        index += 1;
    }
    Ok(args)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("输出路径无效：{}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|err| format!("创建目录失败 {}：{err}", parent.display()))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("输出文件名无效：{}", path.display()))?;
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    fs::write(&tmp, bytes).map_err(|err| format!("写入临时文件失败 {}：{err}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!("替换文件失败 {}：{err}", path.display())
    })
}

fn write_dist(out: &Path, built: &BuiltSnapshot) -> Result<(), String> {
    if built.snapshot_bytes.len() > MAX_CATALOG_BYTES {
        return Err(format!(
            "快照体积 {} 超过上限 {MAX_CATALOG_BYTES}",
            built.snapshot_bytes.len()
        ));
    }
    atomic_write(&out.join(&built.snapshot_rel_path), &built.snapshot_bytes)?;
    atomic_write(&out.join("catalog.v1.json"), &built.snapshot_bytes)?;
    let manifest = serde_json::json!({
        "schemaVersion": built.pointer.schema_version,
        "revision": built.revision,
        "generatedAt": built.pointer.generated_at,
        "contentHash": built.content_hash,
        "snapshot": built.snapshot_rel_path,
        "sha256": built.pointer.sha256,
        "bytes": built.pointer.bytes,
    });
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|err| format!("序列化 manifest 失败：{err}"))?;
    manifest_bytes.push(b'\n');
    atomic_write(&out.join("v1/manifest.json"), &manifest_bytes)?;
    // latest.json 在本地产物里也放最后写；发布脚本会按同样顺序上传并在最后推指针。
    atomic_write(&out.join("latest.json"), &built.pointer_bytes)?;
    Ok(())
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(&argv) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("catalog-snapshot: {message}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    if args.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    let page = match tauri::async_runtime::block_on(scrape_upstream()) {
        Ok(page) => page,
        Err(err) => {
            eprintln!(
                "catalog-snapshot: 抓取清单失败：{} {} {:?}",
                err.code.as_str(),
                err.message,
                err.detail
            );
            return ExitCode::FAILURE;
        }
    };
    let stamp = args
        .stamp
        .unwrap_or_else(|| page.fetched_at.replace([':', '.'], "-"));
    let built = match build_snapshot(page, &stamp) {
        Ok(built) => built,
        Err(err) => {
            eprintln!(
                "catalog-snapshot: 构建快照失败：{} {} {:?}",
                err.code.as_str(),
                err.message,
                err.detail
            );
            return ExitCode::FAILURE;
        }
    };
    if let Err(message) = write_dist(&args.out, &built) {
        eprintln!("catalog-snapshot: 写产物失败：{message}");
        return ExitCode::FAILURE;
    }
    if let Some(seed) = args.sync_seed.as_deref() {
        if let Err(message) = atomic_write(seed, &built.snapshot_bytes) {
            eprintln!("catalog-snapshot: 同步内置种子失败：{message}");
            return ExitCode::FAILURE;
        }
    }
    println!(
        "catalog-snapshot: {} 条 -> {} ({} B, sha256={}, contentHash={}, revision={})",
        built.entry_count,
        args.out.join(&built.snapshot_rel_path).display(),
        built.snapshot_bytes.len(),
        built.pointer.sha256,
        built.content_hash,
        built.revision
    );
    ExitCode::SUCCESS
}
