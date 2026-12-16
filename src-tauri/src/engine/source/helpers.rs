//! 来源助手的发现、签名包安装与状态（`DESIGN.md` §21.2）。
//!
//! 助手（`baka-mega-helper` / `baka-yunx-bridge`）是**外部伴随进程**，不随主包分发：
//! 设置页按需从本地选择签名包安装到 `launcher/helpers/<helperId>/<version>/`。
//! 签名与哈希校验直接复用运行时包那一套（`runtime.json` + `runtime.sig` + 信任公钥表），
//! 不另造一套签名，也不把未签名二进制放进可执行路径。

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::error::{io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::LauncherLayout;
use crate::engine::{paths, runtime, store};

pub const MEGA_HELPER: &str = "mega";
pub const YUNX_HELPER: &str = "yunx";
const HELPERS: [&str; 2] = [MEGA_HELPER, YUNX_HELPER];
const INSTALL_FILE: &str = "installed.json";
const INSTALL_SCHEMA_VERSION: u32 = 1;
const HELPER_DIR: &str = "helpers";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelperStatusDto {
    pub id: String,
    pub available: bool,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperInstallDoc {
    #[serde(default = "default_schema")]
    schema_version: u32,
    id: String,
    version: String,
    /// 入口相对 `helpers/<id>/<version>/` 的路径（posix）。
    entry: String,
    signer: String,
    installed_at: String,
}

fn default_schema() -> u32 {
    INSTALL_SCHEMA_VERSION
}

fn helpers_root(layout: &LauncherLayout) -> PathBuf {
    layout.root().join(HELPER_DIR)
}

fn install_file(layout: &LauncherLayout, id: &str) -> PathBuf {
    helpers_root(layout).join(id).join(INSTALL_FILE)
}

fn read_install(layout: &LauncherLayout, id: &str) -> Option<HelperInstallDoc> {
    let path = install_file(layout, id);
    let text = std::fs::read_to_string(path).ok()?;
    let doc: HelperInstallDoc = serde_json::from_str(&text).ok()?;
    if doc.schema_version > INSTALL_SCHEMA_VERSION || doc.id != id {
        return None;
    }
    Some(doc)
}

/// 已安装且入口文件真的在盘上才返回（缺失/损坏都收敛成 None，界面显示未安装）。
pub fn helper_program(layout: &LauncherLayout, id: &str) -> Option<(PathBuf, String)> {
    let doc = read_install(layout, id)?;
    if !paths::valid_component(&doc.version) {
        return None;
    }
    let root = helpers_root(layout).join(id).join(&doc.version);
    let program = paths::resolve_relative(&root, &doc.entry).ok()?;
    if !program.is_file() {
        return None;
    }
    Some((program, doc.version))
}

pub fn status_of(layout: &LauncherLayout, id: &str) -> HelperStatusDto {
    match helper_program(layout, id) {
        Some((_, version)) => HelperStatusDto {
            id: id.to_string(),
            available: true,
            version: Some(version),
        },
        None => HelperStatusDto {
            id: id.to_string(),
            available: false,
            version: None,
        },
    }
}

pub fn statuses(layout: &LauncherLayout) -> Vec<HelperStatusDto> {
    HELPERS.iter().map(|id| status_of(layout, id)).collect()
}

/// 安装签名助手包。校验不过（未签名/未知助手/哈希不符/路径逃逸）一律不落盘。
pub fn install_helper(
    layout: &LauncherLayout,
    archive_path: &Path,
) -> LauncherResult<HelperStatusDto> {
    let (package, signer) = runtime::package::verify_archive(layout, archive_path)?;
    if !HELPERS.contains(&package.id.as_str()) {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "不认识的助手包")
                .detail(format!("id={}", package.id)),
        );
    }
    if package.kind != "exe" {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包类型必须是 exe")
                .detail(format!("kind={}", package.kind)),
        );
    }
    if !package.entry.to_ascii_lowercase().ends_with(".exe") {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手入口必须是 .exe")
                .detail(package.entry.clone()),
        );
    }

    let root = helpers_root(layout).join(&package.id);
    std::fs::create_dir_all(&root).map_err(|err| io_failure("创建助手目录", &root, &err))?;
    let target = root.join(&package.version);
    let staging = root.join(format!(".staging-{}-{}", package.id, package.version));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|err| io_failure("清理助手暂存", &staging, &err))?;
    }
    std::fs::create_dir_all(&staging).map_err(|err| io_failure("创建助手暂存", &staging, &err))?;

    let outcome = (|| -> LauncherResult<()> {
        let file = std::fs::File::open(archive_path)
            .map_err(|err| io_failure("打开助手包", archive_path, &err))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|err| {
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包不是有效的 ZIP")
                .detail(err.to_string())
        })?;
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).map_err(|err| {
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包条目不可读")
                    .detail(err.to_string())
            })?;
            let Some(name) = entry.enclosed_name() else {
                return Err(
                    LauncherErrorDto::new(ErrorCode::PathEscape, "助手包里有逃逸条目")
                        .detail(entry.name().to_string()),
                );
            };
            let relative = name.to_string_lossy().replace('\\', "/");
            if relative.ends_with('/')
                || relative == crate::core::runtime_pkg::MANIFEST_NAME
                || relative == crate::core::runtime_pkg::SIGNATURE_NAME
            {
                continue;
            }
            let target = paths::resolve_relative(&staging, &relative)?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| io_failure("创建助手子目录", parent, &err))?;
            }
            let mut bytes = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut bytes).map_err(|err| {
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手包条目读取失败")
                    .detail(format!("{relative}：{err}"))
            })?;
            store::atomic_write(&target, &bytes)?;
        }
        let entry_path = paths::resolve_relative(&staging, package.entry_relative())?;
        if !entry_path.is_file() {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "助手入口文件没有落盘")
                    .detail(entry_path.display().to_string()),
            );
        }
        if target.exists() {
            std::fs::remove_dir_all(&target)
                .map_err(|err| io_failure("替换旧助手版本", &target, &err))?;
        }
        std::fs::rename(&staging, &target)
            .map_err(|err| io_failure("提交助手版本", &target, &err))?;
        Ok(())
    })();

    if let Err(err) = outcome {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }

    let doc = HelperInstallDoc {
        schema_version: INSTALL_SCHEMA_VERSION,
        id: package.id.clone(),
        version: package.version.clone(),
        entry: package.entry.clone(),
        signer,
        installed_at: crate::engine::iso_now(),
    };
    store::write_json(&install_file(layout, &package.id), &doc)?;
    Ok(status_of(layout, &package.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：未登记公钥的助手包被直接装进可执行目录，等于绕过签名闸放任意 exe 运行。
    #[test]
    fn unsigned_helper_package_is_refused() {
        let dir = std::env::temp_dir().join(format!("baka-helper-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();

        // 最小 ZIP：只有 runtime.json / runtime.sig，签名是假的、也没有公钥登记。
        let archive = dir.join("helper.zip");
        let file = std::fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("runtime.json", options).unwrap();
        std::io::Write::write_all(
            &mut zip,
            br#"{"schemaVersion":1,"id":"mega","version":"0.1.0","kind":"exe","entry":"baka-mega-helper.exe","files":[]}"#,
        )
        .unwrap();
        zip.start_file("runtime.sig", options).unwrap();
        std::io::Write::write_all(&mut zip, b"00").unwrap();
        zip.finish().unwrap();

        let err = install_helper(&layout, &archive).expect_err("无公钥必须拒");
        assert!(
            matches!(
                err.code.as_str(),
                "LAUNCHER_TRUST_REQUIRED" | "LAUNCHER_ARCHIVE_INVALID"
            ),
            "{}",
            err.code
        );
        assert!(statuses(&layout).iter().all(|item| !item.available));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
