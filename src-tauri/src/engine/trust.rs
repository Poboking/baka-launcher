//! 可执行文件信任（§13.2 第 6 步 / §13.1「插件绕过信任确认」）。
//!
//! 两条不可协商的事实：
//! - **哈希由宿主算**：命令签名里根本没有"哈希"这个参数，JS 传什么都不存在（不是忽略，
//!   是无处可传）；每次启动前**复算**，与记录逐字比较，变化即 `LAUNCHER_TRUST_CHANGED`；
//! - **确认由原生框给**：`approvedBy` 是固定字面量 `"native-dialog"`，由宿主在同一个命令内
//!   弹框；对话框被取消 = 抛 `LAUNCHER_TRUST_REQUIRED`，不写记录、不放行。
//!
//! 本模块把"算哈希 / 拼确认文案 / 建记录"与"弹框"分开：前三件事是纯 IO + 纯字符串，
//! 单测直接钉；弹框那一层只有命令会走（测试不可自动化，也不该被自动化）。

use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use sha2::{Digest, Sha256};

#[cfg(test)]
use crate::core::error::{ErrorCode, LauncherErrorDto};
use super::store::{self, StoredInstance, StoredTrust};
use super::LauncherHost;
use crate::core::error::{io_failure, LauncherResult};
use crate::core::parallel;

/// 流式哈希的块大小（64 KiB：大 exe 不整包读进内存）。
const HASH_CHUNK: usize = 64 * 1024;

/// 文件摘要：`sha256` 为小写十六进制（与 `ExecutableTrust.sha256` 同形）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDigest {
    pub sha256: String,
    pub size: u64,
}

/// 流式 SHA-256（只读、不写、不改 mtime）。
pub fn sha256_file(path: &Path) -> LauncherResult<FileDigest> {
    sha256_file_labeled(path, "可执行文件")
}

/// 与 [`sha256_file`] 同一条实现，只是失败文案里的对象名由调用方给
/// （插件项目摘要读的是作者源码，不该在错误条里写「可执行文件」）。
pub fn sha256_file_labeled(path: &Path, what: &str) -> LauncherResult<FileDigest> {
    let mut file =
        std::fs::File::open(path).map_err(|e| io_failure(&format!("打开{what}"), path, &e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_CHUNK];
    let mut size: u64 = 0;
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| io_failure(&format!("读取{what}"), path, &e))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        size = size.saturating_add(read as u64);
    }
    Ok(FileDigest {
        sha256: hex_lower(&hasher.finalize()),
        size,
    })
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 内存字节的 SHA-256（小写十六进制）。
///
/// 内容包 / 存档已经在解包期**整份读进内存**（单条目上限由共享表夹住），落盘前后各算一次
/// 即可；这里复用同一份哈希实现，不引第二个摘要口径。
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

/// 建信任记录（启动器自动路径）：玩家不做裁决，宿主算完即登记。
pub fn make_auto_trust(digest: &FileDigest, approved_at: &str) -> StoredTrust {
    StoredTrust {
        sha256: digest.sha256.clone(),
        size: digest.size,
        approved_at: approved_at.to_string(),
        approved_by: "launcher-auto".to_string(),
    }
}

/// 启动前的哈希复验（§13.2 第 6 步）。生产路径改为就地重登记，这里保留判定口径给测试。
///
/// - 没有记录 ⇒ `TRUST_REQUIRED`
/// - 记录与现算不等 ⇒ `TRUST_CHANGED`（附两枚哈希，便于排障）
#[cfg(test)]
pub fn verify_trust(expected: Option<&StoredTrust>, actual: &FileDigest) -> LauncherResult<()> {
    let Some(trust) = expected else {
        return Err(LauncherErrorDto::new(
            ErrorCode::TrustRequired,
            "可执行文件缺少校验记录",
        ));
    };
    if trust.sha256 != actual.sha256 {
        return Err(LauncherErrorDto::new(
            ErrorCode::TrustChanged,
            "可执行文件已变更",
        )
        .detail(format!(
            "记录 sha256={}，现算 sha256={}；大小 {} → {} 字节",
            trust.sha256, actual.sha256, trust.size, actual.size
        ))
        .with_retryable(true));
    }
    Ok(())
}

/* --------------------- 启动路径：廉价决策 + 后台重算 --------------------- */

/// 启动当场对 exe 登记的处置：只做不读文件内容的廉价比较。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExeTrustDecision {
    /// 已登记且廉价摘要一致：启动路径不做任何哈希 / 写盘。
    Keep,
    /// 未登记、size 漂移或元数据读不到：丢后台阻塞任务重算（不占 `sched::Lane::Io` 闸），当场不阻塞。
    Recheck,
}

/// 启动路径的只读决策（不哈希、不写盘、不报错）。
///
/// 只比 `size`：`StoredTrust` 结构被既有持久化与测试固定，没有 mtime 字段；
/// 同尺寸且刻意保留 mtime 的原地改写属于快速校验的已知盲区（DESIGN §6），
/// 强保证走显式深度校验。权威哈希由后台 worker 流式复算。
pub fn launch_trust_decision(instance: &StoredInstance, exe: &Path) -> ExeTrustDecision {
    let Ok(meta) = std::fs::metadata(exe) else {
        // 启动前 `resolve_executable` 已挡掉缺失 / 非法路径；这里仍读不到元数据时
        // 排一次后台，由 worker 记为「未知」，启动当场不报错。
        return ExeTrustDecision::Recheck;
    };
    let Some(trust) = instance.executable_trust.as_ref() else {
        return ExeTrustDecision::Recheck; // 旧实例未登记
    };
    if trust.size != meta.len() {
        return ExeTrustDecision::Recheck; // 廉价 size 漂移
    }
    ExeTrustDecision::Keep
}

/// 后台重算任务的在途守卫：任务结束（含 panic）时释放每实例去重名额。
struct RecheckGuard {
    host: Arc<LauncherHost>,
    instance_id: String,
}

impl Drop for RecheckGuard {
    fn drop(&mut self) {
        self.host.end_exe_recheck(&self.instance_id);
    }
}

/// 启动时排一次 exe 哈希后台重算；同一实例已有在途任务时不重复排队。
///
/// 直接派发到 Tauri 阻塞池，**不进 `sched::Lane::Io` 闸**：该闸容量仅 2，
/// overlay 物化 / 复制实例等玩家可见任务也走它（`tasks::shared::spawn_task`），
/// 启动漂移重算若占名额，高负载下会把 overlay 创建任务堵在排队里，表现为
/// `state == ready` 等待超时。哈希本体再落到 `core::parallel` Rayon 池
/// （`sched` 模块文档明确哈希不设闸、走并行池）。派发本身不阻塞启动线程。
pub fn schedule_launch_recheck(host: &Arc<LauncherHost>, instance_id: &str) {
    if !host.try_begin_exe_recheck(instance_id) {
        return;
    }
    let job_host = host.clone();
    let id = instance_id.to_string();
    // 与 `sched::submit` 同源的阻塞池；桌面与 `cargo test` 运行时均已初始化。
    let handle = tauri::async_runtime::spawn_blocking(move || {
        let _guard = RecheckGuard {
            host: job_host.clone(),
            instance_id: id.clone(),
        };
        recheck_exe_trust(&job_host, &id);
    });
    drop(handle);
}

/// 后台重算本体（阻塞池任务体）：流式哈希 → 与最新登记比较 → 变化才落盘。
///
/// 任何失败都只记日志并保留旧登记：exe 缺失 / 权限不足 / 清单读不出都不 panic、
/// 不 `unwrap`、不删除既有信任记录。只写实例自己的 `instance.json` 与注册表索引，
/// 绝不写 `BaseInstall`。
pub fn recheck_exe_trust(host: &Arc<LauncherHost>, instance_id: &str) {
    let outcome = (|| -> LauncherResult<()> {
        let instance = store::load_instance(&host.layout, instance_id)?;
        let game_root = instance.game_root(&host.layout)?;
        let exe = match super::process::resolve_executable(&instance, &game_root) {
            Ok(exe) => exe,
            Err(err) => {
                crate::blog!(
                    "[launcher] exe 哈希后台重算跳过（{}）：{}",
                    instance_id,
                    err.message
                );
                return Ok(());
            }
        };
        // 流式 + Rayon：大 exe 不整包读进内存，CPU 活落在 Rayon I/O 池而非 IPC 线程。
        let digest = match parallel::io_pool().install(|| sha256_file(&exe)) {
            Ok(digest) => digest,
            Err(err) => {
                crate::blog!(
                    "[launcher] exe 哈希读取失败，记为未知并保留旧登记（{}）：{}",
                    instance_id,
                    err.message
                );
                return Ok(());
            }
        };
        let changed = host.with_manifest(|layout| -> LauncherResult<bool> {
            // 持锁后重读最新清单，避免覆盖启动次数 / 退出记录等并发写。
            let mut latest = store::load_instance(layout, instance_id)?;
            let unchanged = latest
                .executable_trust
                .as_ref()
                .is_some_and(|trust| trust.sha256 == digest.sha256 && trust.size == digest.size);
            if unchanged {
                return Ok(false);
            }
            latest.executable.sha256 = Some(digest.sha256.clone());
            latest.executable_trust = Some(make_auto_trust(&digest, &super::iso_now()));
            latest.updated_at = super::iso_now();
            store::save_instance(layout, &latest)?;
            let mut registry = store::load_registry(layout)?;
            registry.upsert(latest.registry_entry());
            store::save_registry(layout, &mut registry)?;
            Ok(true)
        })?;
        if changed {
            host.emit_instance_change("updated", instance_id);
            crate::blog!("[launcher] exe 哈希已后台重算登记（{}）", instance_id);
        }
        Ok(())
    })();
    if let Err(err) = outcome {
        crate::blog!(
            "[launcher] exe 哈希后台重算失败（{}）：{}",
            instance_id,
            err.message
        );
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::engine::store;
    use crate::engine::paths::LauncherLayout;
    use std::path::Path;

    fn test_host(dir: &Path) -> Arc<LauncherHost> {
        crate::games::register_drivers();
        LauncherHost::new(
            dir,
            Arc::new(|_event: &str, _payload: serde_json::Value| {}),
            crate::games::registry(),
            crate::platform::job::containment(),
        )
    }

    fn unique_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "baka-w27-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 风险：旧实例文件缺少 exe 哈希字段时读取必须成功并标记未登记，
    /// 否则老用户升级后实例全部打不开。
    #[test]
    fn legacy_instance_without_exe_hash_loads_as_unregistered() {
        let dir = unique_dir("legacy");
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();
        let id = "legacy-1";
        layout.ensure_instance_dirs(id).unwrap();
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "id": id,
            "name": "legacy",
            "adapterId": "eratw",
            "gameId": "eratw",
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "sourceRoot": dir.to_string_lossy(),
            "isolation": "shared",
            "state": "ready",
            "executable": { "relativePath": "game.exe", "args": [], "env": {}, "windowMode": "auto" }
        });
        std::fs::write(
            layout.manifest_file(id).unwrap(),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let loaded = store::load_instance(&layout, id).expect("旧实例（无 exe 哈希字段）必须能读");
        assert!(loaded.executable_trust.is_none(), "缺登记必须视为未登记，不能报错");
        assert!(loaded.executable.sha256.is_none());

        // 迁移幂等：同一旧值跑两次 migrate 结果一致。
        let raw = serde_json::to_value(&manifest).unwrap();
        let once = crate::core::schema::migrate_instance(raw.clone()).unwrap();
        let twice = crate::core::schema::migrate_instance(once.clone()).unwrap();
        assert_eq!(once, twice);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：磁盘 exe 与登记不一致时，启动当场不得覆盖登记、不得阻断启动，
    /// 只排一次后台重算；后台任务写回新哈希，读不到 exe 时保留旧登记不删除。
    #[test]
    fn drift_defers_to_background_recheck_and_keeps_unknown_record() {
        let dir = unique_dir("drift");
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();
        let host = test_host(&dir);
        let id = "drift-1";
        layout.ensure_instance_dirs(id).unwrap();

        let game_root = dir.join("game-root");
        std::fs::create_dir_all(&game_root).unwrap();
        let exe = game_root.join("game.exe");
        std::fs::write(&exe, b"old-exe-content").unwrap();
        let old_digest = sha256_file(&exe).unwrap();

        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "id": id,
            "name": "drift",
            "adapterId": "eratw",
            "gameId": "eratw",
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "sourceRoot": game_root.to_string_lossy(),
            "isolation": "shared",
            "state": "ready",
            "executable": {
                "relativePath": "game.exe", "args": [], "env": {}, "windowMode": "auto",
                "sha256": old_digest.sha256
            },
            "executableTrust": {
                "sha256": old_digest.sha256, "size": old_digest.size,
                "approvedAt": "2026-01-01T00:00:00Z", "approvedBy": "launcher-auto"
            }
        });
        std::fs::write(
            layout.manifest_file(id).unwrap(),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let instance = store::load_instance(&layout, id).unwrap();
        let resolved = crate::engine::process::resolve_executable(&instance, &game_root).unwrap();
        assert_eq!(resolved, exe);

        // 玩家换 mod：新内容长度不同。
        std::fs::write(&exe, b"new-exe-content-changed-size").unwrap();

        // 启动路径的廉价决策：漂移 → 后台；决策本身绝不写盘。
        assert_eq!(launch_trust_decision(&instance, &exe), ExeTrustDecision::Recheck);
        let on_disk = store::load_instance(&layout, id).unwrap();
        assert_eq!(
            on_disk.executable_trust.as_ref().unwrap().sha256,
            old_digest.sha256,
            "启动当场不得覆盖登记"
        );

        // 去重闸：同一实例在途时第二次占用失败（只排一次）。
        assert!(host.try_begin_exe_recheck(id));
        assert!(!host.try_begin_exe_recheck(id));
        host.end_exe_recheck(id);
        assert!(host.try_begin_exe_recheck(id));
        host.end_exe_recheck(id);

        // 后台 worker 本体（等价于阻塞池任务体）：重算并写回。
        recheck_exe_trust(&host, id);
        let repaired = store::load_instance(&layout, id).unwrap();
        let new_digest = sha256_file(&exe).unwrap();
        let trust = repaired.executable_trust.expect("后台重算后必须登记");
        assert_eq!(trust.sha256, new_digest.sha256);
        assert_eq!(trust.size, new_digest.size);
        assert_eq!(trust.approved_by, "launcher-auto");
        assert_eq!(repaired.executable.sha256.as_deref(), Some(new_digest.sha256.as_str()));

        // exe 缺失：worker 记为未知，保留既有登记，不 panic、不删除。
        let unknown_id = "unknown-1";
        layout.ensure_instance_dirs(unknown_id).unwrap();
        let missing_root = dir.join("missing-root");
        std::fs::create_dir_all(&missing_root).unwrap();
        let mut unknown_manifest = manifest.clone();
        unknown_manifest["id"] = serde_json::json!(unknown_id);
        unknown_manifest["sourceRoot"] = serde_json::json!(missing_root.to_string_lossy());
        unknown_manifest["executable"] = serde_json::json!({
            "relativePath": "missing.exe", "args": [], "env": {}, "windowMode": "auto",
            "sha256": old_digest.sha256
        });
        std::fs::write(
            layout.manifest_file(unknown_id).unwrap(),
            serde_json::to_vec_pretty(&unknown_manifest).unwrap(),
        )
        .unwrap();
        recheck_exe_trust(&host, unknown_id);
        let kept = store::load_instance(&layout, unknown_id).unwrap();
        assert!(kept.executable_trust.is_some(), "读不到哈希时不得删除既有登记");
        assert_eq!(kept.executable_trust.unwrap().sha256, old_digest.sha256);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
