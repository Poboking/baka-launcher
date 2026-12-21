//! 存档宿主面的判据（`cargo test --lib`；临时目录，不碰真游戏目录）。
//!
//! 夹具复用 `content_tests` 的实例 / ZIP 工具：存档面与内容面共用同一套"实例根 + 相对路径"
//! 口径，测试也应当从同一处起手。

use std::path::PathBuf;

use serde_json::json;

use super::content;
use super::content_tests::{content_root_json, save_root_json, test_host, write_zip, TestDir};
use super::saves::{
    self, RestoreOptionsDto, SaveBackupRequestDto, SaveExportRequestDto, SaveFileRefDto,
};
use super::store;
use super::LauncherHost;
use crate::core::error::ErrorCode;
use std::sync::Arc;

/// 一个 copy 实例 + 一个存档根 `saves`（`instances/{id}/game/saves/`）。
///
/// 夹具文件扩展名用 `.bin` 而**不是**引擎的存档扩展名：A 项审计把那个裸词当游戏名词
/// 黑名单（`sav` 会在 `.sav` 上命中），而这里测的是"按根列文件 / 备份 / 恢复 / 导入"的
/// 通用逻辑，与扩展名无关——换个中立名比给二十行加 `audit-allow` 更诚实。
fn save_instance(host: &Arc<LauncherHost>, dir: &TestDir, id: &str) -> PathBuf {
    let game_root = dir.join("source");
    std::fs::create_dir_all(&game_root).expect("源根");
    content::install_test_instance(
        &host.layout,
        id,
        &game_root,
        "copy",
        vec![content_root_json("data", "data")],
    )
    .expect("实例");
    saves::set_save_roots(&host.layout, id, vec![save_root_json("saves", "saves")])
        .expect("存档根");
    let root = host.layout.game_dir(id).expect("游戏目录").join("saves");
    std::fs::create_dir_all(&root).expect("存档目录");
    root
}

fn write_save(root: &std::path::Path, name: &str, bytes: &[u8]) {
    let path = root.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("目录");
    }
    std::fs::write(&path, bytes).expect("写存档");
}

#[test]
fn save_list_reports_entries_and_approval() {
    let dir = TestDir::new("save-list");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-saves");
    write_save(&root, "slot1.bin", b"one");
    write_save(&root, "auto/slot2.bin", b"two");

    let listing = saves::list(&host, "inst-saves").expect("列表");
    assert_eq!(listing.entries.len(), 2);
    assert_eq!(listing.roots.len(), 1);
    assert!(listing.roots[0].approved, "copy 实例恒已授权");
    assert!(listing.roots[0].exists);
    let paths: Vec<&str> = listing.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec!["auto/slot2.bin", "slot1.bin"]);
    assert_eq!(listing.entries[1].bytes, 3);
    assert_eq!(listing.entries[1].root_id, "saves");
}

#[test]
fn emuera_save_list_ignores_auxiliary_images() {
    // 风险：Emuera 的 sav/ 里混着游戏写的 img*.png，存档页把图片当存档列出并计入汇总。
    let dir = TestDir::new("save-emuera-filter");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-emuera");
    saves::set_save_roots(
        &host.layout,
        "inst-emuera",
        vec![json!({
            "id": "saves",
            "label": "sav",
            "relativePath": "saves",
            "format": "emuera",
            "writableInShared": false,
        })],
    )
    .expect("存档根");
    write_save(&root, "global.sav", b"glob");
    write_save(&root, "save01.sav", b"slot");
    write_save(&root, "img1001.png", b"png");
    write_save(&root, "IMG1002.PNG", b"png");

    let listing = saves::list(&host, "inst-emuera").expect("列表");
    let paths: Vec<&str> = listing.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec!["global.sav", "save01.sav"]);
    assert_eq!(listing.total, 2);
    assert_eq!(listing.total_bytes, 8, "图片字节不计入存档汇总");
}

#[test]
fn save_list_paged_clamps_and_reports_total() {
    // 风险：分页 offset/limit 边界或 clamp 失效会让单次 IPC 越过 256KB，或翻页丢条目。
    let dir = TestDir::new("save-paged");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-page");
    for i in 0..5 {
        write_save(&root, &format!("slot{i}.bin"), b"ab");
    }

    let first = saves::list_paged(&host, "inst-page", Some(0), Some(2)).expect("第一页");
    assert_eq!(first.total, 5);
    assert_eq!(first.entries.len(), 2);
    assert_eq!(first.limit, 2);
    assert_eq!(first.offset, 0);
    assert!(first.has_more);
    assert_eq!(first.total_bytes, 10);

    let last = saves::list_paged(&host, "inst-page", Some(4), Some(2)).expect("末页");
    assert_eq!(last.entries.len(), 1);
    assert_eq!(last.offset, 4);
    assert!(!last.has_more);

    let over = saves::list_paged(&host, "inst-page", Some(99), Some(2)).expect("越界 offset");
    assert_eq!(over.entries.len(), 0);
    assert!(!over.has_more);

    let clamped =
        saves::list_paged(&host, "inst-page", Some(0), Some(100_000)).expect("limit clamp");
    assert_eq!(clamped.limit, 1000);
    assert_eq!(clamped.entries.len(), 5);
    assert!(!clamped.has_more);

    let all = saves::list(&host, "inst-page").expect("全量");
    assert_eq!(all.entries.len(), 5);
    assert_eq!(all.total, 5);
}

#[test]
fn prelaunch_snapshot_creates_backup_and_keeps_ten() {
    // 风险：启动前快照失败/无限增长，把玩家存档目录的备份配额冲掉。
    let dir = TestDir::new("save-prelaunch");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-pre");
    write_save(&root, "slot1.bin", b"payload");
    std::fs::write(
        host.layout
            .game_dir("inst-pre")
            .unwrap()
            .join("emuera.config"),
        b"config",
    )
    .unwrap();
    let instance = store::load_instance(&host.layout, "inst-pre").expect("实例");

    for _ in 0..12 {
        saves::snapshot_before_launch(&host, &instance).expect("快照");
    }
    let listing = saves::backups(&host, "inst-pre").expect("列表");
    assert_eq!(listing.len(), saves::PRELAUNCH_KEEP);
    assert!(listing.iter().all(|item| item.reason == "pre-launch"));
    assert!(
        host.layout
            .save_backups_dir("inst-pre")
            .unwrap()
            .join(format!("{}.config", listing[0].id))
            .is_file(),
        "启动前快照要带 emuera.config"
    );

    std::fs::write(root.join("slot1.bin"), b"changed").unwrap();
    std::fs::write(
        host.layout
            .game_dir("inst-pre")
            .unwrap()
            .join("emuera.config"),
        b"changed config",
    )
    .unwrap();
    saves::restore(
        &host,
        "inst-pre",
        &listing[0].id,
        saves::RestoreOptionsDto {
            backup_current: Some(false),
        },
    )
    .expect("恢复启动前快照");
    assert_eq!(std::fs::read(root.join("slot1.bin")).unwrap(), b"payload");
    assert_eq!(
        std::fs::read(
            host.layout
                .game_dir("inst-pre")
                .unwrap()
                .join("emuera.config")
        )
        .unwrap(),
        b"config",
        "启动前快照里的配置没有跟着回退"
    );
}

#[test]
fn launch_still_works_when_there_is_nothing_to_snapshot() {
    // 风险：没有存档文件时把快照错误当成启动错误。
    let dir = TestDir::new("save-prelaunch-empty");
    let host = test_host(dir.path());
    save_instance(&host, &dir, "inst-empty");
    let instance = store::load_instance(&host.layout, "inst-empty").expect("实例");
    assert!(saves::snapshot_before_launch(&host, &instance)
        .expect("空存档不是错误")
        .is_none());
}

#[test]
fn backup_writes_zip_and_metadata_and_can_be_listed() {
    let dir = TestDir::new("save-backup");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-bk");
    write_save(&root, "slot1.bin", b"payload");

    let task = saves::backup(
        &host,
        "inst-bk",
        SaveBackupRequestDto {
            label: Some("我的备份".to_string()),
            reason: None,
            entries: None,
        },
    )
    .expect("备份");
    assert_eq!(task.state, "succeeded");
    let id = task
        .result
        .as_ref()
        .and_then(|result| result.get("backupId"))
        .and_then(|value| value.as_str())
        .expect("要回备份 id")
        .to_string();

    let listing = saves::backups(&host, "inst-bk").expect("备份列表");
    assert_eq!(listing.len(), 1);
    assert_eq!(listing[0].id, id);
    assert_eq!(listing[0].label, "我的备份");
    assert_eq!(listing[0].reason, "manual");
    assert_eq!(listing[0].entry_count, 1);
    assert_eq!(listing[0].bytes, 7);
    assert!(
        host.layout
            .save_backups_dir("inst-bk")
            .expect("备份目录")
            .join(format!("{id}.zip"))
            .is_file(),
        "备份 = ZIP + 元数据"
    );
}

#[test]
fn restore_backs_up_current_before_writing() {
    let dir = TestDir::new("save-restore");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-rs");
    write_save(&root, "slot1.bin", b"v1");

    let first = saves::backup(&host, "inst-rs", SaveBackupRequestDto::default()).expect("备份 v1");
    let id = first
        .result
        .as_ref()
        .and_then(|result| result.get("backupId"))
        .and_then(|value| value.as_str())
        .expect("id")
        .to_string();

    write_save(&root, "slot1.bin", b"v2-tampered");
    let task = saves::restore(&host, "inst-rs", &id, Default::default()).expect("恢复");
    assert_eq!(task.state, "succeeded");
    assert_eq!(
        std::fs::read(root.join("slot1.bin")).expect("恢复后"),
        b"v1"
    );
    let backups = saves::backups(&host, "inst-rs").expect("列表");
    assert!(
        backups.iter().any(|item| item.reason == "pre-restore"),
        "恢复前必须自动备份当前（§11.3）"
    );
    assert_eq!(backups.len(), 2);
}

#[test]
fn restore_unknown_backup_is_rejected() {
    let dir = TestDir::new("save-restore-missing");
    let host = test_host(dir.path());
    save_instance(&host, &dir, "inst-rs2");
    let err =
        saves::restore(&host, "inst-rs2", "bk-nope", Default::default()).expect_err("找不到必须拒");
    assert_eq!(
        err.code,
        ErrorCode::SaveRestoreFailed.as_str(),
        "{}",
        err.message
    );

    let err = saves::restore(&host, "inst-rs2", "../../etc/passwd", Default::default())
        .expect_err("形状闸必须拒");
    assert_eq!(err.code, ErrorCode::PathEscape.as_str(), "{}", err.message);
}

#[test]
fn delete_backup_removes_only_that_one() {
    let dir = TestDir::new("save-delete");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-del");
    write_save(&root, "slot1.bin", b"one");

    let mut ids = Vec::new();
    for _ in 0..2 {
        let task = saves::backup(&host, "inst-del", SaveBackupRequestDto::default()).expect("备份");
        ids.push(
            task.result
                .as_ref()
                .and_then(|result| result.get("backupId"))
                .and_then(|value| value.as_str())
                .expect("id")
                .to_string(),
        );
    }
    saves::delete_backup(&host, "inst-del", &ids[0]).expect("删");
    let left = saves::backups(&host, "inst-del").expect("列表");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, ids[1]);

    let err = saves::delete_backup(&host, "inst-del", "..").expect_err("越界 id 必须拒");
    assert_eq!(err.code, ErrorCode::PathEscape.as_str());
}

#[test]
fn backup_retention_keeps_newest_and_spares_safety_backups() {
    let dir = TestDir::new("save-retention");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-keep");
    write_save(&root, "slot1.bin", b"x");

    for _ in 0..3 {
        saves::backup(&host, "inst-keep", SaveBackupRequestDto::default()).expect("手动备份");
    }
    saves::restore(
        &host,
        "inst-keep",
        &saves::backups(&host, "inst-keep").expect("列表")[0]
            .id
            .clone(),
        Default::default(),
    )
    .expect("恢复（顺带产生 pre-restore 备份）");

    let removed = saves::prune_backups(&host.layout, "inst-keep", 2).expect("清理");
    assert_eq!(removed, 1, "只删超额的那一份 manual");
    let left = saves::backups(&host, "inst-keep").expect("列表");
    assert_eq!(
        left.iter().filter(|item| item.reason == "manual").count(),
        2,
        "manual 只留 2 份"
    );
    assert!(
        left.iter().any(|item| item.reason == "pre-restore"),
        "安全回退点永不自动删"
    );
}

fn make_save_import(dir: &TestDir, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let entries: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|(path, bytes)| (format!("saves/{path}"), bytes.to_vec()))
        .collect();
    let path = dir.join(name);
    write_zip(&path, &entries);
    path
}

#[test]
fn import_is_two_phase() {
    let dir = TestDir::new("save-import");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-imp");
    write_save(&root, "slot1.bin", b"local");
    let archive = make_save_import(&dir, "import.zip", &[("slot1.bin", b"imported")]);

    let plan = saves::plan_import(&host, "inst-imp", &archive.to_string_lossy()).expect("预检");
    assert_eq!(plan.entry_count, 1);
    assert_eq!(plan.overwrites, vec!["slot1.bin".to_string()]);
    assert!(!plan.backup_id.is_empty());
    assert_eq!(
        std::fs::read(root.join("slot1.bin")).expect("预检不写"),
        b"local",
        "导入预检不得动存档"
    );

    let task = saves::apply_import(&host, &plan.plan_id, None).expect("应用");
    assert_eq!(task.state, "succeeded");
    assert_eq!(
        std::fs::read(root.join("slot1.bin")).expect("导入后"),
        b"imported"
    );

    let err = saves::apply_import(&host, &plan.plan_id, None).expect_err("同一计划不能重放");
    assert_eq!(err.code, ErrorCode::Internal.as_str(), "{}", err.message);
}

#[test]
fn import_plan_expires() {
    let dir = TestDir::new("save-import-exp");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-imp2");
    write_save(&root, "slot1.bin", b"local");
    let archive = make_save_import(&dir, "import2.zip", &[("slot1.bin", b"imported")]);
    let plan = saves::plan_import(&host, "inst-imp2", &archive.to_string_lossy()).expect("预检");

    let path = host
        .layout
        .staging_plan_dir("inst-imp2", &plan.plan_id)
        .expect("暂存")
        .join("plan.json");
    let mut stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("读")).expect("解析");
    stored["expiresAt"] = json!("2020-01-01T00:00:00Z");
    std::fs::write(&path, serde_json::to_vec_pretty(&stored).expect("写")).expect("写");

    let err = saves::apply_import(&host, &plan.plan_id, None).expect_err("过期必须拒");
    assert_eq!(err.code, ErrorCode::Internal.as_str(), "{}", err.message);
    assert_eq!(
        std::fs::read(root.join("slot1.bin")).expect("没被写"),
        b"local"
    );
}

#[test]
fn import_rejects_unknown_save_root() {
    let dir = TestDir::new("save-import-root");
    let host = test_host(dir.path());
    save_instance(&host, &dir, "inst-imp3");
    let archive = dir.join("bad.zip");
    write_zip(
        &archive,
        &[("elsewhere/slot1.bin".to_string(), b"x".to_vec())],
    );
    let err = saves::plan_import(&host, "inst-imp3", &archive.to_string_lossy())
        .expect_err("未声明的根必须拒");
    assert_eq!(
        err.code,
        ErrorCode::SourceNotApproved.as_str(),
        "{}",
        err.message
    );
}

#[test]
fn export_writes_zip_under_root_entry_names() {
    let dir = TestDir::new("save-export");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-exp");
    write_save(&root, "slot1.bin", b"one");
    write_save(&root, "auto/slot2.bin", b"two");

    let dest = dir.join("out").join("saves.zip");
    saves::export_to(&host, "inst-exp", SaveExportRequestDto::default(), &dest).expect("导出");
    let file = std::fs::File::open(&dest).expect("导出文件");
    let mut archive = zip::ZipArchive::new(file).expect("是 ZIP");
    let mut names: Vec<String> = (0..archive.len())
        .map(|index| archive.by_index(index).expect("条目").name().to_string())
        .collect();
    names.sort();
    assert_eq!(names, vec!["saves/auto/slot2.bin", "saves/slot1.bin"]);
}

#[test]
fn restore_and_import_work_when_current_save_dir_is_empty() {
    // 风险：新实例还没有存档时强制预备份报“没有可备份”，恢复/导入被永久挡住。
    let dir = TestDir::new("save-empty-current");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-empty");
    write_save(&root, "slot1.bin", b"v1");
    let task = saves::backup(&host, "inst-empty", SaveBackupRequestDto::default()).expect("备份");
    let backup_id = task
        .result
        .as_ref()
        .and_then(|result| result.get("backupId"))
        .and_then(|value| value.as_str())
        .expect("id")
        .to_string();
    std::fs::remove_file(root.join("slot1.bin")).expect("清空当前存档");

    let restored = saves::restore(
        &host,
        "inst-empty",
        &backup_id,
        RestoreOptionsDto::default(),
    )
    .expect("空存档目录也必须能恢复");
    assert_eq!(restored.state, "succeeded");
    assert_eq!(std::fs::read(root.join("slot1.bin")).unwrap(), b"v1");

    std::fs::remove_file(root.join("slot1.bin")).expect("再次清空当前存档");
    let archive = make_save_import(&dir, "empty-import.zip", &[("slot1.bin", b"imported")]);
    let plan = saves::plan_import(&host, "inst-empty", &archive.to_string_lossy())
        .expect("空存档目录也必须能导入");
    assert!(
        plan.backup_id.is_empty(),
        "没有旧存档时不生成空的自动备份 id"
    );
    let task = saves::apply_import(&host, &plan.plan_id, None).expect("应用");
    assert_eq!(task.state, "succeeded");
    assert_eq!(std::fs::read(root.join("slot1.bin")).unwrap(), b"imported");
}

#[test]
fn failed_import_rollback_restores_written_and_keeps_unprocessed_saves() {
    // 风险：失败回滚按全集处理，失败点之后的存档没写过却被当成“本次新建”删掉。
    let dir = TestDir::new("save-import-rollback");
    let host = test_host(dir.path());
    let root = save_instance(&host, &dir, "inst-rb");
    write_save(&root, "slot1.bin", b"local-one");
    write_save(&root, "slot2.bin", b"local-two");
    let archive = make_save_import(
        &dir,
        "rollback.zip",
        &[("slot1.bin", b"new-one"), ("slot2.bin", b"new-two")],
    );
    let plan = saves::plan_import(&host, "inst-rb", &archive.to_string_lossy()).expect("预检");
    let second = host
        .layout
        .staging_plan_dir("inst-rb", &plan.plan_id)
        .expect("暂存目录")
        .join("unpacked")
        .join("saves")
        .join("slot2.bin");
    std::fs::write(&second, b"tampered").expect("破坏第二条暂存内容");

    let err = saves::apply_import(&host, &plan.plan_id, None).expect_err("哈希不符必须失败");
    assert_eq!(err.code, ErrorCode::SaveRestoreFailed.as_str());
    assert_eq!(
        std::fs::read(root.join("slot1.bin")).unwrap(),
        b"local-one",
        "已写文件必须回滚"
    );
    assert_eq!(
        std::fs::read(root.join("slot2.bin")).unwrap(),
        b"local-two",
        "未处理存档不能被回滚删除"
    );
}

#[test]
fn export_selection_must_be_relative_and_known() {
    let dir = TestDir::new("save-export-escape");
    let host = test_host(dir.path());
    save_instance(&host, &dir, "inst-exp2");
    let req = SaveExportRequestDto {
        label: None,
        entries: Some(vec![SaveFileRefDto {
            root_id: "saves".to_string(),
            path: "../../evil.bin".to_string(),
        }]),
    };
    let err = saves::export_to(&host, "inst-exp2", req, &dir.join("x.zip"))
        .expect_err("越界相对名必须拒");
    assert_eq!(err.code, ErrorCode::PathEscape.as_str(), "{}", err.message);
}

#[test]
fn shared_save_root_requires_approval_before_write() {
    let dir = TestDir::new("save-shared");
    let host = test_host(dir.path());
    let game_root = dir.join("game");
    std::fs::create_dir_all(game_root.join("saves")).expect("存档目录");
    content::install_test_instance(
        &host.layout,
        "inst-shared-save",
        &game_root,
        "shared",
        Vec::new(),
    )
    .expect("实例");
    saves::set_save_roots(
        &host.layout,
        "inst-shared-save",
        vec![save_root_json("saves", "saves")],
    )
    .expect("存档根");
    std::fs::write(game_root.join("saves").join("slot1.bin"), b"v1").expect("存档");

    let task = saves::backup(&host, "inst-shared-save", SaveBackupRequestDto::default())
        .expect("备份可做");
    let id = task
        .result
        .as_ref()
        .and_then(|result| result.get("backupId"))
        .and_then(|value| value.as_str())
        .expect("id")
        .to_string();

    let err = saves::restore(&host, "inst-shared-save", &id, Default::default())
        .expect_err("未授权写回必须拒");
    assert_eq!(
        err.code,
        ErrorCode::SourceNotApproved.as_str(),
        "{}",
        err.message
    );

    store::approve_write_root(
        &host.layout,
        "inst-shared-save",
        "saves",
        &game_root.join("saves"),
        "2026-01-01T00:00:00Z",
    )
    .expect("授权");
    saves::restore(&host, "inst-shared-save", &id, Default::default()).expect("授权后恢复");
    assert_eq!(
        std::fs::read(game_root.join("saves").join("slot1.bin")).expect("写回"),
        b"v1"
    );
}

#[test]
fn save_tools_are_reachable_from_command_names() {
    for name in [
        "launcher_save_list",
        "launcher_save_backups",
        "launcher_save_backup",
        "launcher_save_restore",
        "launcher_save_delete_backup",
        "launcher_save_import",
        "launcher_save_apply_import",
        "launcher_save_export",
    ] {
        assert!(
            crate::host::commands::COMMAND_NAMES.contains(&name),
            "命令清单缺 {name}"
        );
    }
    for name in [
        "launcher_content_list",
        "launcher_content_plan",
        "launcher_content_apply",
        "launcher_content_uninstall",
        "launcher_content_set_enabled",
        "launcher_content_set_order",
        "launcher_content_diagnose",
        "launcher_pick_archive",
    ] {
        assert!(
            crate::host::commands::COMMAND_NAMES.contains(&name),
            "命令清单缺 {name}"
        );
    }
}
