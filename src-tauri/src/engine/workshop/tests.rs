//! 工坊端到端判据：**一个本地源 + 一只签名包 → 实例 overlay 上真出现文件 + 锁文件写对**。
//!
//! 全程不联网、不碰真游戏目录：源就是临时目录，包就是临时 ZIP，公钥就是固定种子。
//! 断言的仍是盘上事实（文件内容 / 锁文件 / 任务终态），不是中间对象。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;

use super::index;
use super::install;
use super::source;
use crate::engine::content;
use crate::engine::content_tests::content_root_json;
use crate::engine::{tasks, LauncherHost};

const SEED: [u8; 32] = [13u8; 32];
const SOURCE_ID: &str = "era-community";
const PACK_ID: &str = "extra-voices";
const PAYLOAD: &str = "@SYSTEM_TITLE\nPRINTL 追記\n";

struct Fixture {
    dir: PathBuf,
    host: std::sync::Arc<LauncherHost>,
    source_dir: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for _ in 0..10 {
            if std::fs::remove_dir_all(&self.dir).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

fn signing_key() -> SigningKey {
    SigningKey::from_bytes(&SEED)
}

fn write_signature(dir: &Path, name: &str, bytes: &[u8]) {
    let signature = signing_key().sign(bytes);
    std::fs::write(dir.join(name), hex::encode(signature.to_bytes())).expect("写签名");
}

fn build_pack(path: &Path) {
    build_pack_as(path, PACK_ID, "1.2.0", 20, "EXTRA/KOUJOU.ERB", PAYLOAD);
}

fn build_pack_as(path: &Path, id: &str, version: &str, load_order: i64, rel: &str, payload: &str) {
    let manifest = json!({
        "schemaVersion": 1,
        "id": id,
        "name": "追加口上",
        "version": version,
        "kind": "script",
        "gameId": "test-game",
        "loadOrder": load_order,
        "files": [{
            "rootId": "erb",
            "path": rel,
            "sha256": crate::engine::trust::sha256_bytes(payload.as_bytes()),
            "size": payload.len(),
        }],
    });
    let bytes = serde_json::to_vec_pretty(&manifest).expect("清单 JSON");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("包目录");
    }
    let file = std::fs::File::create(path).expect("建包");
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("baka.package.json", options)
        .expect("清单条目");
    zip.write_all(&bytes).expect("写清单");
    zip.start_file("baka.package.sig", options)
        .expect("签名条目");
    let signature = signing_key().sign(&bytes);
    zip.write_all(hex::encode(signature.to_bytes()).as_bytes())
        .expect("写签名");
    zip.start_file(format!("erb/{rel}"), options)
        .expect("载荷条目");
    zip.write_all(payload.as_bytes()).expect("写载荷");
    zip.finish().expect("封包");
}

fn setup() -> Fixture {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("baka-workshop-e2e-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("临时目录");
    let host = crate::engine::content_tests::test_host(&dir.join("app"));

    // 源：索引 + 签名 + 包
    let source_dir = dir.join("source");
    std::fs::create_dir_all(&source_dir).expect("源目录");
    build_pack(
        &source_dir
            .join("packages")
            .join(format!("{PACK_ID}-1.2.0.zip")),
    );
    let archive_bytes = std::fs::read(
        source_dir
            .join("packages")
            .join(format!("{PACK_ID}-1.2.0.zip")),
    )
    .expect("读包");
    let archive_sha = crate::engine::trust::sha256_bytes(&archive_bytes);
    let index_bytes = serde_json::to_vec_pretty(&json!({
        "schemaVersion": 1,
        "source": SOURCE_ID,
        "generatedAt": "2026-12-09T02:00:00Z",
        "packages": [{
            "id": PACK_ID,
            "name": "追加口上",
            "version": "1.2.0",
            "kind": "script",
            "gameId": "test-game",
            "description": "给主要角色追加台词",
            "downloadUrl": format!("packages/{PACK_ID}-1.2.0.zip"),
            "sha256": archive_sha,
            "size": archive_bytes.len(),
            "loadOrder": 20,
        }],
    }))
    .expect("索引 JSON");
    std::fs::write(source_dir.join("index.json"), &index_bytes).expect("写索引");
    write_signature(&source_dir, "index.sig", &index_bytes);

    Fixture {
        dir,
        host,
        source_dir,
    }
}

const PACK_B: &str = "second-pack";
const PAYLOAD_B: &str = "@SYSTEM_TITLE\nPRINTL 二\n";

/// 两个包的源：A 正常，B 的索引 sha 故意写错（模拟"下完一半发现第二个坏了"）。
fn setup_partial() -> Fixture {
    let dir = std::env::temp_dir().join(format!("baka-workshop-partial-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("临时目录");
    let host = crate::engine::content_tests::test_host(&dir.join("app"));

    let source_dir = dir.join("source");
    std::fs::create_dir_all(&source_dir).expect("源目录");
    let pack_a = source_dir.join(format!("packages/{PACK_ID}-1.2.0.zip"));
    let pack_b = source_dir.join(format!("packages/{PACK_B}-1.0.0.zip"));
    build_pack_as(&pack_a, PACK_ID, "1.2.0", 20, "EXTRA/KOUJOU.ERB", PAYLOAD);
    build_pack_as(&pack_b, PACK_B, "1.0.0", 30, "EXTRA/SECOND.ERB", PAYLOAD_B);
    let sha_a = crate::engine::trust::sha256_bytes(&std::fs::read(&pack_a).expect("读 A"));
    let size_a = std::fs::metadata(&pack_a).expect("A 元数据").len();

    let index_bytes = serde_json::to_vec_pretty(&json!({
        "schemaVersion": 1,
        "source": SOURCE_ID,
        "generatedAt": "2026-12-09T02:00:00Z",
        "packages": [
            {
                "id": PACK_ID, "name": "追加口上", "version": "1.2.0", "kind": "script",
                "gameId": "test-game", "downloadUrl": format!("packages/{PACK_ID}-1.2.0.zip"),
                "sha256": sha_a, "size": size_a, "loadOrder": 20,
            },
            {
                "id": PACK_B, "name": "第二个包", "version": "1.0.0", "kind": "script",
                "gameId": "test-game", "downloadUrl": format!("packages/{PACK_B}-1.0.0.zip"),
                "sha256": "0".repeat(64), "size": 1, "loadOrder": 30,
            }
        ],
    }))
    .expect("索引 JSON");
    std::fs::write(source_dir.join("index.json"), &index_bytes).expect("写索引");
    write_signature(&source_dir, "index.sig", &index_bytes);

    Fixture {
        dir,
        host,
        source_dir,
    }
}

fn wait_task(host: &std::sync::Arc<LauncherHost>, task_id: &str) -> tasks::TaskDto {
    let started = Instant::now();
    loop {
        let dto = {
            let tasks = host.tasks.lock().unwrap_or_else(|p| p.into_inner());
            tasks.get(task_id).map(|slot| slot.dto.clone())
        };
        if let Some(dto) = dto {
            if dto.state == "succeeded" || dto.state == "failed" || dto.state == "cancelled" {
                return dto;
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "工坊安装 30 s 未收口"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 风险：签名索引能同步、包能装上，但落盘位置或锁文件错了——这是工坊"看起来能用其实坏了"的形态。
#[test]
fn signed_package_installs_into_overlay_and_writes_lock() {
    let fixture = setup();
    let layout = fixture.host.layout.clone();

    // 1. 源 + 同步（命令行同一条路径：read_dir_source → accept → mark_synced）
    source::add(
        &layout,
        SOURCE_ID,
        "ERB 工坊",
        "dir",
        &fixture.source_dir.to_string_lossy(),
        &hex::encode(signing_key().verifying_key().to_bytes()),
        "2026-12-09T02:00:00Z",
    )
    .expect("加源");
    let (bytes, signature) =
        index::read_dir_source(&fixture.source_dir.to_string_lossy()).expect("读本地索引");
    let source_dto = source::get(&layout, SOURCE_ID).expect("取源");
    let parsed = index::accept(&layout, &source_dto, &bytes, &signature).expect("索引过闸");
    assert_eq!(parsed.packages.len(), 1);

    // 2. 实例：overlay + 内容根 erb → ERB
    let game = fixture.dir.join("base");
    std::fs::create_dir_all(game.join("ERB")).expect("基座目录");
    content::install_test_instance(
        &layout,
        "inst-shop",
        &game,
        "overlay",
        vec![content_root_json("erb", "ERB")],
    )
    .expect("实例");
    let overlay = layout.overlay_dir("inst-shop").expect("overlay");
    std::fs::create_dir_all(overlay.join("ERB")).expect("overlay ERB");

    // 3. 装：返回任务，等它收口
    let task = install::enqueue_install(
        &fixture.host,
        "inst-shop",
        SOURCE_ID,
        vec![PACK_ID.to_string()],
    )
    .expect("装");
    let done = wait_task(&fixture.host, &task.id);
    assert_eq!(done.state, "succeeded", "{:?}", done.error);

    // 4. 盘上事实
    let landed = overlay.join("ERB").join("EXTRA").join("KOUJOU.ERB");
    assert_eq!(
        std::fs::read_to_string(&landed).expect("载荷落 overlay"),
        PAYLOAD
    );
    assert!(
        !game.join("ERB").join("EXTRA").join("KOUJOU.ERB").exists(),
        "基座不许被写"
    );
    let lock = super::resolve::read_lock(&layout, "inst-shop")
        .expect("读锁")
        .expect("有锁");
    assert_eq!(lock.packages.len(), 1);
    assert_eq!(lock.packages[0].id, PACK_ID);
    assert_eq!(lock.packages[0].version, "1.2.0");
    // 风险：锁丢了来源与签名者，事后无法回答"这个包谁签的、从哪来"
    assert_eq!(lock.packages[0].source_id, SOURCE_ID);
    assert_eq!(lock.packages[0].signer, SOURCE_ID);

    // 5. 更新检查：同版本不算更新
    let updates = install::updates(&layout, "inst-shop", &parsed.packages).expect("查更新");
    assert!(updates.is_empty());
}

/// 风险：多包安装中途失败时把已经装好的包一起丢掉——锁不写、任务不交代，
/// 玩家点了重试就得把装好的再装一遍，而且看不出装到了第几个。
#[test]
fn partial_failure_keeps_finished_packages_and_reports_them() {
    let fixture = setup_partial();
    let layout = fixture.host.layout.clone();
    source::add(
        &layout,
        SOURCE_ID,
        "ERB 工坊",
        "dir",
        &fixture.source_dir.to_string_lossy(),
        &hex::encode(signing_key().verifying_key().to_bytes()),
        "2026-12-09T02:00:00Z",
    )
    .expect("加源");
    let (bytes, signature) =
        index::read_dir_source(&fixture.source_dir.to_string_lossy()).expect("读索引");
    let dto = source::get(&layout, SOURCE_ID).expect("取源");
    index::accept(&layout, &dto, &bytes, &signature).expect("索引");

    let game = fixture.dir.join("base");
    std::fs::create_dir_all(game.join("ERB")).expect("基座目录");
    content::install_test_instance(
        &layout,
        "inst-part",
        &game,
        "overlay",
        vec![content_root_json("erb", "ERB")],
    )
    .expect("实例");
    let overlay = layout.overlay_dir("inst-part").expect("overlay");
    std::fs::create_dir_all(overlay.join("ERB")).expect("overlay ERB");

    let task = install::enqueue_install(
        &fixture.host,
        "inst-part",
        SOURCE_ID,
        vec![PACK_ID.to_string(), PACK_B.to_string()],
    )
    .expect("装");
    let done = wait_task(&fixture.host, &task.id);
    assert_eq!(done.state, "failed", "{:?}", done.result);

    // 第一个包真的落盘了。
    assert!(
        overlay
            .join("ERB")
            .join("EXTRA")
            .join("KOUJOU.ERB")
            .exists(),
        "先装好的包不该被半途失败抹掉"
    );
    // 锁只记装完的那个，第二个不许多出来。
    let lock = super::resolve::read_lock(&layout, "inst-part")
        .expect("读锁")
        .expect("半途失败也要落锁");
    assert_eq!(lock.packages.len(), 1);
    assert_eq!(lock.packages[0].id, PACK_ID);

    // 任务要交代进度：装了几个、卡在哪个。
    let result = done.result.expect("半途失败必须带部分进度");
    assert_eq!(result["installed"][0]["id"], PACK_ID);
    assert_eq!(result["failed"]["id"], PACK_B);
    assert_eq!(result["failed"]["code"], "LAUNCHER_ARCHIVE_INVALID");
}

/// 风险：索引里没有的包被"顺手"装上，锁文件与包来源脱钩。
#[test]
fn unknown_package_is_refused_without_creating_a_task() {
    let fixture = setup();
    let layout = fixture.host.layout.clone();
    source::add(
        &layout,
        SOURCE_ID,
        "ERB 工坊",
        "dir",
        &fixture.source_dir.to_string_lossy(),
        &hex::encode(signing_key().verifying_key().to_bytes()),
        "2026-12-09T02:00:00Z",
    )
    .expect("加源");
    let (bytes, signature) =
        index::read_dir_source(&fixture.source_dir.to_string_lossy()).expect("读索引");
    let dto = source::get(&layout, SOURCE_ID).expect("取源");
    index::accept(&layout, &dto, &bytes, &signature).expect("索引");

    let game = fixture.dir.join("base");
    std::fs::create_dir_all(game.join("ERB")).expect("基座目录");
    content::install_test_instance(
        &layout,
        "inst-miss",
        &game,
        "overlay",
        vec![content_root_json("erb", "ERB")],
    )
    .expect("实例");

    let err = install::enqueue_install(
        &fixture.host,
        "inst-miss",
        SOURCE_ID,
        vec!["not-in-index".to_string()],
    )
    .expect_err("索引里没有必须拒");
    assert_eq!(err.code, "LAUNCHER_PLUGIN_DEPENDENCY");
    assert!(
        fixture
            .host
            .tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty(),
        "拒绝发生在建任务之前"
    );
}

/// 风险：源被玩家删除后，全局更新检查仍走「全部刷新失败」分支保留旧的 update_available
/// 结论（stale=true），工坊 rail 红点与「N 个包可更新」在源已移除后继续亮；
/// 删源不是网络失败，应重算为中性 unknown（source_missing）。
#[test]
fn deleted_source_recomputes_unknown_instead_of_keeping_stale_update() {
    let fixture = setup();
    let layout = fixture.host.layout.clone();
    source::add(
        &layout,
        SOURCE_ID,
        "ERB 工坊",
        "dir",
        &fixture.source_dir.to_string_lossy(),
        &hex::encode(signing_key().verifying_key().to_bytes()),
        "2026-12-09T02:00:00Z",
    )
    .expect("加源");
    let (bytes, signature) =
        index::read_dir_source(&fixture.source_dir.to_string_lossy()).expect("读索引");
    let source_dto = source::get(&layout, SOURCE_ID).expect("取源");
    index::accept(&layout, &source_dto, &bytes, &signature).expect("索引过闸");

    let game = fixture.dir.join("base");
    std::fs::create_dir_all(game.join("ERB")).expect("基座目录");
    content::install_test_instance(
        &layout,
        "inst-del",
        &game,
        "overlay",
        vec![content_root_json("erb", "ERB")],
    )
    .expect("实例");
    let overlay = layout.overlay_dir("inst-del").expect("overlay");
    std::fs::create_dir_all(overlay.join("ERB")).expect("overlay ERB");
    let task = install::enqueue_install(
        &fixture.host,
        "inst-del",
        SOURCE_ID,
        vec![PACK_ID.to_string()],
    )
    .expect("装");
    let done = wait_task(&fixture.host, &task.id);
    assert_eq!(done.state, "succeeded", "{:?}", done.error);

    // 上一次检查留下的「1.0.0 → 1.2.0 可更新」旧结论。
    let old_state = json!({
        "schemaVersion": 1,
        "checkedAt": 123_456u64,
        "stale": false,
        "updates": [{
            "packageId": PACK_ID,
            "installedVersion": "1.0.0",
            "latestVersion": "1.2.0",
            "status": "update_available"
        }]
    });
    std::fs::write(
        layout.root().join("workshop-updates.json"),
        serde_json::to_vec_pretty(&old_state).expect("序列化旧结论"),
    )
    .expect("写旧结论");

    // 玩家删除源（已装内容不受影响，锁里仍记着 sourceId）。
    source::remove(&layout, SOURCE_ID).expect("删源");

    let state =
        tauri::async_runtime::block_on(super::updates_check::check_all(&layout, true, None))
            .expect("删源后检查");
    assert!(!state.stale, "删源重算成功，不该标 stale");
    assert_eq!(state.updates.len(), 1);
    assert_eq!(state.updates[0].package_id, PACK_ID);
    assert_eq!(
        state.updates[0].status,
        super::updates_check::STATUS_UNKNOWN,
        "源已删必须落 unknown，不能保留 update_available"
    );
    assert_eq!(state.updates[0].reason.as_deref(), Some("source_missing"));

    // 落盘结论同步刷新：前端红点只认 update_available，清空后不应再亮。
    let on_disk = super::updates_check::state(&layout)
        .expect("读盘")
        .expect("有结论");
    assert_eq!(
        on_disk.updates[0].status,
        super::updates_check::STATUS_UNKNOWN
    );
}
