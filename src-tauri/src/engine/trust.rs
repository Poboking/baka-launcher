//! 可执行文件信任（DESIGN §14「安全与信任」、AGENTS §2「不弹信任确认框」）。
//!
//! 现行口径：
//! - **哈希由宿主算**：命令签名里没有"哈希"参数，JS 传什么都不存在；实例创建 / overlay
//!   物化 / 基座切换 / 复制完成时由宿主自动登记（`approvedBy = "launcher-auto"`），玩家不裁决。
//! - **启动当场不阻塞**：[`launch_trust_decision`] 只比 `size`（不读内容、不写盘、不报错）；
//!   未登记 / size 漂移 / 元数据读不到时排后台 worker [`recheck_exe_trust`] 流式复算，
//!   变化才原子写回 `instance.json` 与注册表并 emit 实例变更。
//! - [`verify_trust`]（构造 `LAUNCHER_TRUST_REQUIRED` / `LAUNCHER_TRUST_CHANGED`）只保留给
//!   测试钉判定口径；生产启动链不再同步复算、不再弹原生确认框。
//!
//! 本模块把"算哈希 / 建记录 / 后台重算 / 落盘合并"做成纯 IO + 纯字符串，单测直接钉；
//! 进程 spawn 与平台弹窗那一层不在此模块。

use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::store::{self, StoredInstance, StoredTrust};
use super::LauncherHost;
use crate::core::error::{io_failure, LauncherResult};
#[cfg(test)]
use crate::core::error::{ErrorCode, LauncherErrorDto};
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

/// 详情页/状态刷新反复读同一个 exe 时按 路径 + 大小 + mtime 复用摘要。
///
/// 文件未变就不重复整包哈希；任何一项变化或元数据读不到时回落到完整哈希，
/// 不会把旧摘要当成新内容。（后台信任重算仍走 [`sha256_file`] 强制重读。）
pub fn sha256_file_cached(host: &LauncherHost, path: &Path) -> LauncherResult<FileDigest> {
    let Ok(meta) = std::fs::metadata(path) else {
        return sha256_file(path);
    };
    let len = meta.len();
    let modified = meta.modified().ok();
    if let Ok(guard) = host.exe_digest_cache.lock() {
        if let Some((cached_len, cached_modified, digest)) = guard.get(path) {
            if *cached_len == len && *cached_modified == modified {
                return Ok(digest.clone());
            }
        }
    }
    let digest = sha256_file(path)?;
    if let Ok(mut guard) = host.exe_digest_cache.lock() {
        guard.insert(path.to_path_buf(), (len, modified, digest.clone()));
    }
    Ok(digest)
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
        return Err(
            LauncherErrorDto::new(ErrorCode::TrustChanged, "可执行文件已变更")
                .detail(format!(
                    "记录 sha256={}，现算 sha256={}；大小 {} → {} 字节",
                    trust.sha256, actual.sha256, trust.size, actual.size
                ))
                .with_retryable(true),
        );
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
/// 同尺寸且刻意保留 mtime 的原地改写属于启动廉价决策的已知盲区（DESIGN §6），
/// 后台 worker 只在 size 漂移 / 未登记 / 元数据缺失时复算。显式「深度校验」
/// （`verify_instance_deep`）验的是基座清单树，不覆盖 overlay 内的可执行文件信任。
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

/// overlay 静默补引擎后，把内存里的新可执行描述合并落盘。
///
/// 补引擎只改了 `prepare_and_spawn` 里的克隆 `working`（新 `relativePath`、清空参数、
/// 信任置空）；若不落盘，随后的后台重算从磁盘读到旧的缺失路径会直接跳过，信任永不收敛，
/// 详情页也一直报「程序不存在」。这里在 manifest 锁内重读最新清单，只合并可执行描述字段：
/// 信任记录留给后台 worker 按新 exe 哈希覆盖，启动次数 / 退出记录等并发写不被覆盖。
pub fn persist_injected_executable(
    host: &Arc<LauncherHost>,
    instance_id: &str,
    relative_path: &str,
    args: &[String],
) -> LauncherResult<()> {
    host.with_manifest(|layout| {
        let mut latest = store::load_instance(layout, instance_id)?;
        latest.executable.relative_path = relative_path.to_string();
        latest.executable.args = args.to_vec();
        latest.updated_at = super::iso_now();
        store::save_instance(layout, &latest)?;
        let mut registry = store::load_registry(layout)?;
        registry.upsert(latest.registry_entry());
        store::save_registry(layout, &mut registry)?;
        Ok(())
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::engine::paths::LauncherLayout;
    use crate::engine::store;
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
        let dir =
            std::env::temp_dir().join(format!("baka-w27-{tag}-{}-{nanos}", std::process::id()));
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
        assert!(
            loaded.executable_trust.is_none(),
            "缺登记必须视为未登记，不能报错"
        );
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
        assert_eq!(
            launch_trust_decision(&instance, &exe),
            ExeTrustDecision::Recheck
        );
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
        assert_eq!(
            repaired.executable.sha256.as_deref(),
            Some(new_digest.sha256.as_str())
        );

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
        assert!(
            kept.executable_trust.is_some(),
            "读不到哈希时不得删除既有登记"
        );
        assert_eq!(kept.executable_trust.unwrap().sha256, old_digest.sha256);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：overlay 静默补引擎只改内存克隆，若不落盘，后台重算读旧缺失路径会跳过，
    /// 新引擎哈希永不登记（真机 w59 phase h：启动成功但 trust 停在旧值、详情仍报缺失）。
    #[test]
    fn injected_engine_descriptor_persists_and_recheck_converges() {
        let dir = unique_dir("inject");
        let layout = LauncherLayout::new(&dir);
        layout.ensure_root().unwrap();
        let host = test_host(&dir);
        let id = "inject-1";
        layout.ensure_instance_dirs(id).unwrap();

        let game_root = dir.join("game-root");
        std::fs::create_dir_all(&game_root).unwrap();
        let old_exe = game_root.join("old.exe");
        std::fs::write(&old_exe, b"old-recorded-exe").unwrap();
        let old_digest = sha256_file(&old_exe).unwrap();

        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "id": id,
            "name": "inject",
            "adapterId": "eratw",
            "gameId": "eratw",
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "sourceRoot": game_root.to_string_lossy(),
            "isolation": "shared",
            "state": "ready",
            "launchCount": 3,
            "executable": {
                "relativePath": "old.exe", "args": ["--old"], "env": {}, "windowMode": "auto",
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

        // 模拟 inject_silent 已把内置引擎放进游戏根（生产为 overlay 写域；此处用 shared 根验合并逻辑）。
        let injected = game_root.join("Emuera.exe");
        std::fs::write(&injected, b"bundled-engine-bytes-different-size").unwrap();

        // 补引擎落盘：新相对路径 + 清空参数；启动计数保留，旧信任瞬时保留（交给后台重算覆盖）。
        persist_injected_executable(&host, id, "Emuera.exe", &[]).unwrap();
        let persisted = store::load_instance(&layout, id).unwrap();
        assert_eq!(persisted.executable.relative_path, "Emuera.exe");
        assert!(persisted.executable.args.is_empty());
        assert_eq!(persisted.launch_count, 3, "合并不得覆盖启动计数");
        assert_eq!(
            persisted.executable_trust.as_ref().unwrap().sha256,
            old_digest.sha256,
            "落盘瞬间保留旧信任，由后台重算覆盖"
        );

        // 后台 worker 从新路径解析并登记新引擎哈希（修复前会因旧路径缺失而跳过）。
        recheck_exe_trust(&host, id);
        let converged = store::load_instance(&layout, id).unwrap();
        let new_digest = sha256_file(&injected).unwrap();
        let trust = converged
            .executable_trust
            .expect("补引擎后后台重算必须登记");
        assert_eq!(trust.sha256, new_digest.sha256);
        assert_eq!(trust.size, new_digest.size);
        assert_eq!(trust.approved_by, "launcher-auto");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
