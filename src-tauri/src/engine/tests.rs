//! 启动器宿主面的判据（`cargo test --lib`）。
//!
//! 进程类用例全部用**测试二进制自我重启**做夹具（手法照 `launcher_probe.rs`，PITFALLS 222）：
//! `current_exe() --exact --ignored engine::tests::fixture_entry` + 角色环境变量。
//! 不依赖任何外部 exe、不写仓库、不碰游戏目录；临时目录在 `temp_dir()` 下，`TestDir::drop`
//! 先停进程再删目录。

#![cfg(windows)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::paths::{self, LauncherLayout};
use super::store::{self, StoredExecutable, StoredInstance, StoredLock, StoredTrust};
use super::trust;
use super::{EmitFn, LauncherHost};
use crate::core::error::LauncherResult;
use crate::core::manifest::Manifest;
use crate::core::ports::process::STOP_EXIT_CODE;

const ROLE_ENV: &str = "KOJO_LAUNCHER_ROLE";
const DIR_ENV: &str = "KOJO_LAUNCHER_DIR";
const EXIT_ENV: &str = "KOJO_LAUNCHER_EXIT";
const FIXTURE_NAME: &str = "engine::tests::fixture_entry";

/* ------------------------------- 夹具 ------------------------------- */

static SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TestDir {
    path: PathBuf,
}

impl TestDir {
    pub(crate) fn new(tag: &str) -> Self {
        let unique = SEQ.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "kojo-launcher-{tag}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("测试临时目录必须能建");
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        for _ in 0..10 {
            match std::fs::remove_dir_all(&self.path) {
                Ok(()) => return,
                Err(_) => std::thread::sleep(Duration::from_millis(30)),
            }
        }
    }
}

fn test_host(app_data: &Path) -> (Arc<LauncherHost>, Arc<Mutex<Vec<(String, Value)>>>) {
    // 真实启动走 `RuntimeDriver`：组合根（`lib.rs` setup）会登记内置驱动，测试里替它登记一次。
    crate::games::register_drivers();
    let sink: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let writer = sink.clone();
    let emit: EmitFn = Arc::new(move |event: &str, payload: Value| {
        writer.lock().unwrap().push((event.to_string(), payload));
    });
    (
        LauncherHost::new(
            app_data,
            emit,
            crate::games::registry(),
            crate::platform::job::containment(),
        ),
        sink,
    )
}

fn wait_until(mut cond: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    cond()
}

/// 把测试二进制所在目录当"游戏根"：exe 就是测试二进制本身（零拷贝、零外部依赖）。
fn fixture_root() -> PathBuf {
    std::env::current_exe()
        .expect("测试二进制路径必须拿得到")
        .parent()
        .expect("测试二进制必有父目录")
        .to_path_buf()
}

fn fixture_exe_name() -> String {
    std::env::current_exe()
        .expect("current_exe")
        .file_name()
        .expect("file_name")
        .to_string_lossy()
        .to_string()
}

fn fixture_args() -> Vec<String> {
    vec![
        "--exact".to_string(),
        "--ignored".to_string(),
        FIXTURE_NAME.to_string(),
    ]
}

fn fixture_env(role: &str, dir: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert(ROLE_ENV.to_string(), role.to_string());
    env.insert(DIR_ENV.to_string(), dir.display().to_string());
    env
}

/// 记忆化的"已批准来源根"：同一个 deps 目录会被每个用例重复批准。
fn approve_once(host: &LauncherHost, root: &Path) {
    store::approve_source_root(&host.layout, root, "2026-01-01T00:00:00Z").expect("批准来源根");
}

/// 建一份可启动的实例（shared，exe = 测试二进制），并**直接写信任记录**。
///
/// 生产路径同样由宿主自动登记（`launcher_instance_create` 与启动前的复算），
/// 不存在向玩家弹确认框的步骤；这里直接构造同形状记录。
fn make_launch_instance(
    host: &Arc<LauncherHost>,
    id: &str,
    role: &str,
    witness: &Path,
) -> LauncherResult<()> {
    host.layout.ensure_root()?;
    let root = fixture_root();
    approve_once(host, &root);
    let mut instance = StoredInstance {
        schema_version: store::INSTANCE_SCHEMA_VERSION,
        id: id.to_string(),
        name: format!("测试实例 {id}"),
        adapter_id: "test-adapter".to_string(),
        game_id: "test-game".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        source_root: Some(root.to_string_lossy().to_string()),
        isolation: "shared".to_string(),
        state: "ready".to_string(),
        base_id: None,
        overlay_mode: "legacy".to_string(),
        save_policy: "legacy".to_string(),
        executable: StoredExecutable {
            relative_path: fixture_exe_name(),
            args: fixture_args(),
            env: fixture_env(role, witness),
            window_mode: "hidden".to_string(),
            sha256: None,
        },
        runtime: None,
        content: Default::default(),
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        executable_trust: None,
        launch_count: 0,
        last_launched_at: None,
        last_exit: None,
        notes: None,
        tags: None,
    };
    let game_root = instance.game_root(&host.layout)?;
    let target = super::process::resolve_executable(&instance, &game_root)?;
    let digest = trust::sha256_file(&target)?;
    instance.executable.sha256 = Some(digest.sha256.clone());
    instance.executable_trust = Some(trust::make_auto_trust(&digest, "2026-01-01T00:00:00Z"));
    host.layout.ensure_instance_dirs(id)?;
    store::save_instance(&host.layout, &instance)?;
    let mut registry = store::load_registry(&host.layout)?;
    registry.upsert(instance.registry_entry());
    store::save_registry(&host.layout, &mut registry)?;
    Ok(())
}

/// 夹具窗口：**真窗口 + 真消息循环**，`WM_CLOSE` 是宿主真的从另一个进程投过来的。
///
/// 为什么值得造：优雅停止最容易坏的那一段恰好是"宿主能不能在别的进程里找到窗口、
/// 把消息投进去"——用"假装投递成功"的桩，正好把这段遮掉。窗口取 `WS_POPUP|WS_VISIBLE`
/// 放在 (-2000, -2000)：可见（`IsWindowVisible` 为真，枚举器才认）、不抢焦点、
/// 也不出现在任务栏。就绪见证写在建窗之后、进消息循环之前，posted 的消息会先排队不丢。
mod window_fixture {
    use std::path::Path;
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        PostQuitMessage, RegisterClassW, TranslateMessage, MSG, WM_CLOSE, WM_DESTROY, WNDCLASSW,
        WS_POPUP, WS_VISIBLE,
    };

    /// 0 = 收到 WM_CLOSE 就关窗（优雅退出）；1 = 装作没听见（优雅期必然超时）
    static IGNORE_CLOSE: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CLOSE => {
                if IGNORE_CLOSE.load(Ordering::SeqCst) == 0 {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// 建窗 → 写就绪见证 → 进消息循环（循环退出 = 夹具进程正常退出）。
    pub fn run(ignore_close: bool, ready: &Path) {
        IGNORE_CLOSE.store(u32::from(ignore_close), Ordering::SeqCst);
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class_name: Vec<u16> = "KojoLauncherStopGraceFixture\0".encode_utf16().collect();
            let mut class: WNDCLASSW = std::mem::zeroed();
            class.lpfnWndProc = Some(wndproc);
            class.hInstance = instance;
            class.lpszClassName = class_name.as_ptr();
            assert!(RegisterClassW(&class) != 0, "注册夹具窗口类失败");
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_POPUP | WS_VISIBLE,
                -2000,
                -2000,
                120,
                80,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            assert!(!hwnd.is_null(), "创建夹具窗口失败");
            std::fs::write(ready, std::process::id().to_string()).ok();
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// **夹具入口**：只由测试以子进程身份拉起（`--exact --ignored`），单独跑没有任何断言。
#[test]
#[ignore = "夹具入口：只由测试以 current_exe() + --exact --ignored 拉起，不单独跑"]
fn fixture_entry() {
    let role = std::env::var(ROLE_ENV).unwrap_or_default();
    let dir = PathBuf::from(std::env::var_os(DIR_ENV).expect("夹具必须带见证目录"));
    match role.as_str() {
        "sleep" => {
            std::fs::write(dir.join("child.ready"), std::process::id().to_string()).ok();
            std::thread::sleep(Duration::from_secs(60));
        }
        // 有真窗口、收到 WM_CLOSE 就关窗（优雅停止的"会配合的游戏"）
        "window-quit" => window_fixture::run(false, &dir.join("window.ready")),
        // 有真窗口、但 WM_CLOSE 装作没听见（"卡在存档界面"的游戏）
        "window-stubborn" => window_fixture::run(true, &dir.join("window.ready")),
        "emit" => {
            use std::io::Write;
            // 一段可读标记 + 非法 UTF-8 字节：宿主必须逐字节保真
            let mut stdout = std::io::stdout();
            stdout.write_all(b"[launcher-test]hello\n").ok();
            stdout.write_all(&[0xFF, 0xFE, 0x80, b'\n']).ok();
            stdout.flush().ok();
            let mut stderr = std::io::stderr();
            stderr.write_all(b"[launcher-test]err\n").ok();
            stderr.flush().ok();
        }
        "exit-code" => {
            let code: i32 = std::env::var(EXIT_ENV)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(3);
            std::process::exit(code);
        }
        "spawn-child" => {
            std::fs::write(dir.join("child.ready"), std::process::id().to_string()).ok();
            let exe = std::env::current_exe().expect("current_exe");
            let mut command = std::process::Command::new(exe);
            command
                .args(fixture_args())
                .env(ROLE_ENV, "sleep")
                .env(DIR_ENV, dir.display().to_string())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut grandchild = command.spawn().expect("孙进程必须起得来");
            std::fs::write(dir.join("grandchild.pid"), grandchild.id().to_string()).ok();
            std::thread::sleep(Duration::from_secs(60));
            let _ = grandchild.kill();
        }
        other => panic!("未知夹具角色: {other}"),
    }
}

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse().ok())
}

/// 残留进程探针：**只认 signaled 态**（`process::pid_alive` = `WaitForSingleObject(0)`）。
///
/// 以前这里是 `process_start_ticks(pid).is_some()`，那是"能不能 OpenProcess"的判据，
/// 不是"还活着"的判据：进程退出后，只要还有句柄引用着它的进程对象（本文件留下的
/// `Child`、监视线程手上的句柄……），内核对象就还在，`OpenProcess` + `GetProcessTimes`
/// 照样成功 ⇒ `stop_blocking` 明明等到退出了，探针却报"有残留"（满载并行 cargo 下的
/// 假红）。分歧本身由
/// `terminated_process_still_reads_start_ticks_but_is_not_alive` 钉住。
fn pid_alive(pid: u32) -> bool {
    super::process::pid_alive(pid)
}

/// 钉住探针陷阱本身：**已终止但被引用的进程对象仍能 `OpenProcess` 成功**
/// ⇒ 存活判据只认 **signaled 态**，不许改回 `process_start_ticks(..).is_some()`。
///
/// 为什么值得单独一枚测试而不是留注释：本文件 11 处 `pid_alive` 断言全走上面那一个
/// shim。shim 用"能不能 OpenProcess"当存活判据时，进程退出后只要还有句柄引用着它的
/// 进程对象（监视线程手上那枚 `Child` 就够），对象就还在，`GetProcessTimes` 照样读得到
/// 创建时间 ⇒ `stop_blocking` 明明等到退出了，探针却报"有残留进程"。满载并行 cargo 时
/// 这段窗口就是 `stop_is_idempotent_and_announces_stopping_once` 的偶发红（实拍
/// 280/1、287/1 各一轮）。
///
/// 不靠时间运气：子进程用测试二进制自重启的 `exit-code` 夹具，退出由 **`child.wait()`
/// 的真信号**确定；`Child` 全程**不 drop**（std 的 `Child` 把进程句柄攥到 drop 为止，
/// 正好造出"已终止但被引用"），再额外 `OpenProcess` 一枚句柄攥着复核。
#[test]
fn terminated_process_still_reads_start_ticks_but_is_not_alive() {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    let dir = TestDir::new("probe-divergence");
    let mut child = std::process::Command::new(std::env::current_exe().expect("current_exe"))
        .args(fixture_args())
        .env(ROLE_ENV, "exit-code")
        .env(EXIT_ENV, "7")
        .env(DIR_ENV, dir.path().display().to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("探针分歧夹具的子进程必须起得来");
    let pid = child.id();

    // 真退出信号（不是"睡 200 ms 赌它退了"）；`child` 之后一直不 drop，
    // 它手上那枚进程句柄就是"被引用"的来源。
    let status = child.wait().expect("夹具子进程必须等得到退出信号");
    assert_eq!(status.code(), Some(7), "夹具应当以退出码 7 结束");

    // 已终止、对象仍被 `Child` 引用着 ⇒ 新开一枚句柄照样成功（旧判据过报的机制）
    let extra = unsafe { OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    assert!(
        !extra.is_null(),
        "已终止但被引用的进程对象本应仍能 OpenProcess 成功——旧 shim 过报就来自这里；\
         哪天这条不成立，`pid_alive` 的判据要与本断言一起重审，不许只删这行"
    );
    // 第三读数：攥着的句柄上进程对象已是 **signaled**（= 真的退了）
    let signaled = unsafe { WaitForSingleObject(extra, 0) } == WAIT_OBJECT_0;
    unsafe { CloseHandle(extra) };
    assert!(
        signaled,
        "退出后进程对象必须是 signaled 态，否则这枚测试的靶子没立住"
    );

    // 分歧就在这一对读数里：旧判据"还活着"，新探针"已经死了"
    let ticks = super::process::process_start_ticks(pid);
    let alive = super::process::pid_alive(pid);
    println!(
        "pid={pid} 退出后读数：process_start_ticks={ticks:?}（旧判据 ⇒ 说还有残留）\
         pid_alive={alive}（新判据 ⇒ 干净）"
    );
    assert!(
        ticks.is_some(),
        "钉住陷阱：已终止但被引用的进程对象仍能 OpenProcess + GetProcessTimes 成功\
         （读数 {ticks:?}）⇒ 残留进程绝不许用 process_start_ticks(..).is_some() 判活"
    );
    assert!(
        !alive,
        "新探针必须只认 signaled 态：pid={pid} 已真退出，却读出 alive={alive}"
    );
}

/* ------------------------------- 纯判据 ------------------------------- */

#[test]
fn iso_time_matches_known_epoch_and_round_trip() {
    assert_eq!(super::iso_from_unix_ms(0), "1970-01-01T00:00:00Z");
    // 2026-10-26T00:00:00Z = 1792972800 s
    assert_eq!(
        super::iso_from_unix_ms(1_792_972_800_000),
        "2026-10-26T00:00:00Z"
    );
    // 闰日：2024-02-29T12:34:56Z
    assert_eq!(
        super::iso_from_unix_ms(1_709_210_096_000),
        "2024-02-29T12:34:56Z"
    );
}

#[test]
fn relative_paths_reject_every_escape_shape() {
    let ok = |raw: &str| paths::normalize_relative(raw);
    assert_eq!(ok("game.exe").unwrap(), "game.exe");
    assert_eq!(ok("sub/dir/game.exe").unwrap(), "sub/dir/game.exe");
    for bad in [
        "",
        "/abs/game.exe",
        r"\abs\game.exe",
        r"sub\game.exe",
        "C:/game.exe",
        "C:game.exe",
        "../game.exe",
        "sub/../../game.exe",
        "sub/./game.exe",
        "sub//game.exe",
        "sub/game.exe/",
        "file.exe:stream",
        "dir./game.exe",
        "dir /game.exe",
        "CON/game.exe",
        "nul.txt",
        "COM1/x.exe",
    ] {
        assert!(
            ok(bad).is_err(),
            "这个形状必须被拒：{bad:?}（得 {:?}）",
            ok(bad)
        );
    }
}

#[test]
fn layout_paths_are_component_contained() {
    let app = TestDir::new("layout");
    let layout = LauncherLayout::new(app.path());
    let root = layout.instance_root("abc-123").unwrap();
    assert!(paths::path_has_prefix(&layout.instances_dir(), &root));
    assert!(layout.instance_root("../escape").is_err());
    assert!(layout.instance_root("a/b").is_err());
    assert!(layout.instance_root("").is_err());
    assert!(!paths::path_has_prefix(
        Path::new(r"C:\a\b"),
        Path::new(r"C:\a\bc\d.exe")
    ));
    assert!(paths::path_has_prefix(
        Path::new(r"C:\a\b"),
        Path::new(r"C:\A\B\c\d.exe")
    ));
}

#[test]
fn registry_roundtrip_and_fail_closed_on_corruption() {
    let app = TestDir::new("registry");
    let host = test_host(app.path()).0;
    let mut registry = store::load_registry(&host.layout).unwrap();
    assert_eq!(registry.rev, 0);
    registry.upsert(store::RegistryEntry {
        id: "id-1".to_string(),
        name: "一".to_string(),
        adapter_id: "a".to_string(),
        game_id: "g".to_string(),
        isolation: "shared".to_string(),
        state: "ready".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
    });
    store::save_registry(&host.layout, &mut registry).unwrap();
    let loaded = store::load_registry(&host.layout).unwrap();
    assert_eq!(loaded.instances.len(), 1);
    assert_eq!(loaded.rev, 1);

    // 半份 JSON ⇒ fail-closed（不是"当成空表"）
    std::fs::write(host.layout.registry_file(), b"{ this is not json").unwrap();
    let err = store::load_registry(&host.layout).unwrap_err();
    assert_eq!(err.code, "LAUNCHER_INTERNAL");
}

#[test]
fn registry_rebuilds_from_disk_when_index_file_is_lost() {
    // 风险：registry.json 丢了以后实例在盘上却永远隐身，玩家只能删库重装。
    let app = TestDir::new("registry-lost");
    let host = test_host(app.path()).0;
    let witness = TestDir::new("registry-lost-witness");
    make_launch_instance(&host, "id-lost", "sleep", &witness.path().join("w")).unwrap();

    std::fs::remove_file(host.layout.registry_file()).unwrap();
    assert!(store::load_all_instances(&host.layout).unwrap().is_empty());

    let adopted = store::reconcile_registry(&host.layout).unwrap();
    assert_eq!(adopted, 1);
    let listed = store::load_all_instances(&host.layout).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "id-lost");
    // 幂等：再对齐一次不该重复收养，也不该改写清单。
    assert_eq!(store::reconcile_registry(&host.layout).unwrap(), 0);
    assert_eq!(store::load_all_instances(&host.layout).unwrap().len(), 1);
}

#[test]
fn registry_drops_entries_whose_directory_is_gone() {
    // 风险：条目指向已删目录 ⇒ load_all_instances 整份失败，库视图直接空掉。
    let app = TestDir::new("registry-dangling");
    let host = test_host(app.path()).0;
    let witness = TestDir::new("registry-dangling-witness");
    make_launch_instance(&host, "id-gone", "sleep", &witness.path().join("w")).unwrap();

    std::fs::remove_dir_all(host.layout.instance_root("id-gone").unwrap()).unwrap();
    assert!(
        store::load_all_instances(&host.layout).is_err(),
        "前置：不摘除就该报错"
    );

    assert_eq!(store::reconcile_registry(&host.layout).unwrap(), 0);
    assert!(store::load_all_instances(&host.layout).unwrap().is_empty());
    assert!(
        store::load_registry(&host.layout)
            .unwrap()
            .instances
            .is_empty(),
        "悬空条目必须摘掉"
    );
}

#[test]
fn registry_does_not_adopt_when_index_still_exists() {
    // 风险：把"已删除但目录没删干净"的实例收养回来 —— remove 先删索引再删目录，
    // 索引存在却缺条目只可能来自那条已经提交过的删除。
    let app = TestDir::new("registry-no-adopt");
    let host = test_host(app.path()).0;
    let witness = TestDir::new("registry-no-adopt-witness");
    make_launch_instance(&host, "id-zombie", "sleep", &witness.path().join("w")).unwrap();

    let mut registry = store::load_registry(&host.layout).unwrap();
    registry.remove("id-zombie");
    store::save_registry(&host.layout, &mut registry).unwrap();

    assert_eq!(store::reconcile_registry(&host.layout).unwrap(), 0);
    assert!(store::load_all_instances(&host.layout).unwrap().is_empty());
    assert!(
        host.layout
            .instance_root("id-zombie")
            .unwrap()
            .join("instance.json")
            .exists(),
        "不收养 ≠ 删玩家文件"
    );
}

#[test]
fn instance_v1_migrates_on_load_and_writes_v2() {
    // 风险：v1 实例迁移时丢掉 runtime / content，或下一次保存仍写回 v1。
    let app = TestDir::new("instance-v1");
    let host = test_host(app.path()).0;
    host.layout.ensure_root().unwrap();
    host.layout.ensure_instance_dirs("id-v1").unwrap();

    let v1 = serde_json::json!({
        "schemaVersion": 1,
        "id": "id-v1",
        "name": "旧实例",
        "adapterId": "eratw",
        "gameId": "eratw",
        "createdAt": "2026-01-01T00:00:00Z",
        "updatedAt": "2026-01-01T00:00:00Z",
        "sourceRoot": "D:\\Game\\eratw",
        "isolation": "shared",
        "state": "ready",
        "executable": {
            "relativePath": "Emuera.exe",
            "args": [],
            "env": {},
            "windowMode": "auto"
        },
        "runtimeId": "emuera"
    });
    std::fs::write(
        host.layout.manifest_file("id-v1").unwrap(),
        serde_json::to_vec_pretty(&v1).unwrap(),
    )
    .unwrap();

    let loaded = store::load_instance(&host.layout, "id-v1").unwrap();
    assert_eq!(loaded.schema_version, store::INSTANCE_SCHEMA_VERSION);
    assert_eq!(loaded.runtime_id(), Some("emuera"));
    assert_eq!(loaded.base_id, None);
    assert_eq!(loaded.overlay_mode, "legacy");
    assert_eq!(loaded.save_policy, "legacy");
    assert_eq!(loaded.content, Default::default());

    store::save_instance(&host.layout, &loaded).unwrap();
    let written: Value = serde_json::from_slice(
        &std::fs::read(host.layout.manifest_file("id-v1").unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(written["schemaVersion"], 2);
    assert!(written.get("runtimeId").is_none());
    assert_eq!(
        written["runtime"],
        serde_json::json!({ "id": "emuera", "version": "", "channel": "bundled" })
    );
    assert_eq!(
        written["content"],
        serde_json::json!({ "packages": [], "loadOrder": [] })
    );
    assert!(written.get("baseId").is_some());
    assert_eq!(
        store::load_instance(&host.layout, "id-v1")
            .unwrap()
            .schema_version,
        2
    );
}

#[test]
fn overlay_create_keeps_source_read_only_and_saves_out_of_base() {
    // 风险：建实例时把 sav 抄进基座/overlay 硬链接，启动后写存档会改坏基座。
    let app = TestDir::new("overlay-create");
    let source = TestDir::new("overlay-create-src");
    std::fs::create_dir_all(source.join("ERB")).unwrap();
    std::fs::create_dir_all(source.join("sav")).unwrap();
    std::fs::write(source.join("ERB").join("main.ERB"), b"print 1").unwrap();
    std::fs::write(source.join("sav").join("slot1.dat"), b"save").unwrap();
    std::fs::write(source.join("Emuera.exe"), b"not-a-real-exe").unwrap();

    let host = test_host(app.path()).0;
    approve_once(&host, source.path());
    let request = crate::engine::request::CreateInstanceRequest {
        name: "overlay".to_string(),
        source_root: source.path().to_string_lossy().to_string(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: String::new(),
        isolation: "overlay".to_string(),
        include_saves: true,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: String::new(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "Emuera.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: vec![serde_json::json!({
            "id": "saves",
            "label": "sav",
            "relativePath": "sav",
            "format": "emuera",
            "writableInShared": false
        })],
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    let created =
        crate::engine::instance::create_instance(&host, request, profile).expect("建实例");
    let instance_id = created.instance.instance.id.clone();
    assert!(created.task.is_some(), "overlay 创建必须返回后台任务");
    assert!(wait_until(
        || store::load_instance(&host.layout, &instance_id)
            .map(|item| item.state == "ready")
            .unwrap_or(false),
        Duration::from_secs(15)
    ));
    let instance = store::load_instance(&host.layout, &instance_id).unwrap();

    assert_eq!(instance.isolation, "overlay");
    assert_eq!(instance.state, "ready");
    assert!(instance.base_id.is_some());
    assert_eq!(instance.overlay_mode, "hardlink");
    let base = store::load_base(
        &host.layout,
        &instance.game_id,
        instance.base_id.as_deref().unwrap(),
    )
    .unwrap();
    let base_files = host.layout.base_files_dir(&base.game_id, &base.id).unwrap();
    assert!(base_files.join("ERB").join("main.ERB").is_file());
    assert!(!base_files.join("sav").exists(), "存档根进了基座");

    let overlay = host.layout.overlay_dir(&instance.id).unwrap();
    assert!(overlay.join("ERB").join("main.ERB").is_file());
    // 风险：导入带 sav/ 时用了硬链接，游戏一存档就写穿源游戏目录（§1.4）。
    assert_eq!(
        std::fs::read(overlay.join("sav").join("slot1.dat")).unwrap(),
        b"save",
        "源存档没被带进 overlay"
    );
    std::fs::write(overlay.join("sav").join("slot1.dat"), b"played").unwrap();
    assert_eq!(
        std::fs::read(source.join("sav").join("slot1.dat")).unwrap(),
        b"save",
        "源根被写"
    );

    let dup = crate::engine::instance::duplicate_instance(&host, &instance.id, Some("副本".into()))
        .expect("复制 overlay 实例");
    assert_eq!(dup.instance.instance.base_id, instance.base_id);
    assert_eq!(dup.instance.instance.isolation, "overlay");
    assert_eq!(dup.instance.instance.state, "ready");
    assert!(host
        .layout
        .overlay_dir(&dup.instance.instance.id)
        .unwrap()
        .join("ERB")
        .join("main.ERB")
        .is_file());

    let report = crate::engine::instance::verify_instance(&host, &instance.id).expect("校验基座");
    assert!(report.ok, "{:?}", report.findings);
    assert!(report.identity_matches);
    assert!(
        host.layout
            .base_verify_cache_file(&base.game_id, &base.id)
            .unwrap()
            .is_file(),
        "通过校验后应留下热缓存"
    );

    std::fs::remove_file(base_files.join("ERB").join("main.ERB")).unwrap();
    let broken =
        crate::engine::instance::verify_instance(&host, &instance.id).expect("校验损坏基座");
    assert!(!broken.ok);
    assert!(broken
        .findings
        .iter()
        .any(|finding| finding.path == "ERB/main.ERB"));
    assert!(
        !base_files.join("ERB").join("main.ERB").exists(),
        "校验不得静默修复或覆盖"
    );

    // 基座回收：只剩一个引用时保留，最后一个引用移除后删目录。
    crate::engine::instance::remove_instance(&host, &instance.id, true, false).expect("移除原实例");
    assert!(
        host.layout
            .base_dir(&base.game_id, &base.id)
            .unwrap()
            .is_dir(),
        "副本还在引用基座"
    );
    crate::engine::instance::remove_instance(&host, &dup.instance.instance.id, true, false)
        .expect("移除副本");
    assert!(
        !host
            .layout
            .base_dir(&base.game_id, &base.id)
            .unwrap()
            .exists(),
        "无人引用的基座未回收"
    );
    assert!(
        !host
            .layout
            .base_verify_cache_file(&base.game_id, &base.id)
            .unwrap()
            .exists(),
        "回收基座时热缓存也要清掉"
    );
}

#[test]
fn task_history_survives_restart_and_never_resurrects_running() {
    // 风险：把「正在跑」的任务也落盘，重启后任务页永远停在进行中、取消按钮也没有执行体。
    let app = TestDir::new("task-history");
    let (host, _) = test_host(app.path());
    let handle = crate::engine::tasks::begin(&host, None, "instance-copy");
    crate::engine::tasks::succeed(&host, handle.dto, Value::Null, "done");
    let _running = crate::engine::tasks::enqueue(&host, None, "install");

    // 同一个应用目录再起一个 host = 进程重启。
    let (host2, _) = test_host(app.path());
    crate::engine::tasks::load_history(&host2);
    let list = crate::engine::tasks::list(&host2);
    assert_eq!(list.len(), 1, "只有终态任务该被接回：{list:?}");
    assert_eq!(list[0].state, "succeeded");
    assert!(list.iter().all(|task| task.state != "running"));
}

#[test]
fn task_history_without_intent_reads_clean_and_never_offers_replay() {
    // 风险：上一版写下的 task-history.json 没有 intent 这格。读取时整份解析失败，
    // 任务页变成「0 个任务」；或者更糟——被默认值解释成一条可重放的意图，
    // 重试时拿空参数去重装一遍。
    let app = TestDir::new("task-intent-old");
    let (host, _) = test_host(app.path());
    std::fs::create_dir_all(host.layout.root()).unwrap();
    let old = serde_json::json!([{
        "id": "task-old",
        "kind": "install",
        "instanceId": null,
        "state": "failed",
        "progress": null,
        "createdAt": "2026-01-01T00:00:00+08:00",
        "startedAt": null,
        "endedAt": null,
        "error": null,
        "result": null,
        "cancellable": true
    }]);
    std::fs::write(
        host.layout.root().join("task-history.json"),
        serde_json::to_vec(&old).unwrap(),
    )
    .unwrap();

    let (host2, _) = test_host(app.path());
    crate::engine::tasks::load_history(&host2);
    let list = crate::engine::tasks::list(&host2);
    assert_eq!(list.len(), 1, "旧账本必须还能读进来：{list:?}");
    assert!(list[0].intent.is_none(), "缺字段必须读成「没有意图」");
    assert!(
        crate::engine::tasks::retry_intent(&host2, "task-old").is_err(),
        "没有意图的任务不能重试"
    );
}

#[test]
fn install_intent_survives_history_and_replays_verbatim() {
    // 风险：重试按「当前清单默认值」重建参数。装出来的实例与第一次点安装时打算装的
    // 不是同一个（名字、隔离方式、启动目标都可能被悄悄换掉），而玩家看不出区别。
    let app = TestDir::new("task-intent-replay");
    let (host, _) = test_host(app.path());
    let intent = sample_install_intent();
    let mut handle = crate::engine::tasks::begin(&host, None, "install");
    handle.dto.intent = Some(intent.clone());
    let failed = crate::engine::tasks::fail(
        &host,
        handle.dto,
        crate::core::error::LauncherErrorDto::new(
            crate::core::error::ErrorCode::Internal,
            "模拟一次下载失败",
        ),
    );
    assert!(
        crate::engine::tasks::retry_intent(&host, &failed.id).is_ok(),
        "失败任务的重试必须先过宿主这一关"
    );

    // 同一个应用目录再起一个 host = 进程重启：意图跟着历史一起回来。
    let (host2, _) = test_host(app.path());
    crate::engine::tasks::load_history(&host2);
    assert_eq!(
        crate::engine::tasks::retry_intent(&host2, &failed.id).unwrap(),
        intent,
        "重放的参数必须一字不差"
    );

    // 还在跑的任务不能重来：同一暂存目录上排第二条安装，两条都会以为自己是唯一的主人。
    let running = crate::engine::tasks::enqueue(&host2, None, "install");
    assert!(
        crate::engine::tasks::retry_intent(&host2, &running.0.id).is_err(),
        "没结束的任务不该被重试"
    );
}

#[test]
fn task_dismiss_removes_terminal_persists_and_rejects_running() {
    // 风险：单行关闭只删内存不删历史，重启后失败行被 load_history 接回；
    // 或把仍在执行的槽位从表里抹掉，执行体收尾时找不到任务。
    let app = TestDir::new("task-dismiss");
    let (host, _) = test_host(app.path());
    let done = crate::engine::tasks::begin(&host, None, "instance-copy");
    crate::engine::tasks::succeed(&host, done.dto, Value::Null, "done");
    let running = crate::engine::tasks::enqueue(&host, None, "install");

    let done_id = crate::engine::tasks::list(&host)
        .into_iter()
        .find(|task| task.state == "succeeded")
        .unwrap()
        .id;
    crate::engine::tasks::dismiss(&host, &done_id).unwrap();
    assert!(
        crate::engine::tasks::list(&host)
            .iter()
            .all(|task| task.id != done_id),
        "终态任务必须从任务表摘除"
    );

    let (host2, _) = test_host(app.path());
    crate::engine::tasks::load_history(&host2);
    assert!(
        crate::engine::tasks::list(&host2)
            .iter()
            .all(|task| task.id != done_id),
        "关闭必须落盘，重启后不该复活"
    );

    assert!(
        crate::engine::tasks::dismiss(&host, &running.0.id).is_err(),
        "运行中的任务不能关闭"
    );
    crate::engine::tasks::dismiss(&host, "task-missing").unwrap();
}

fn sample_install_intent() -> super::tasks::TaskIntentDto {
    super::tasks::TaskIntentDto {
        kind: "catalogInstall".to_string(),
        entry_id: "gg-eratw".to_string(),
        label: "eraTW".to_string(),
        request: super::request::CreateInstanceRequest {
            name: "eraTW".to_string(),
            source_root: String::new(),
            adapter_id: "era".to_string(),
            game_id: "era".to_string(),
            candidate_id: "emuera".to_string(),
            isolation: "overlay".to_string(),
            include_saves: false,
            runtime_id: None,
            locale: None,
            encoding: None,
            notes: None,
        },
        profile: super::request::LaunchProfileDto {
            candidate_id: "emuera".to_string(),
            executable: super::request::ExecutableInputDto {
                relative_path: "Emuera.exe".to_string(),
                args: Vec::new(),
                env: std::collections::BTreeMap::new(),
                window_mode: "auto".to_string(),
            },
            cwd_relative: ".".to_string(),
            runtime: None,
            locale: None,
            encoding: None,
            save_roots: Vec::new(),
            content_roots: Vec::new(),
            warnings: Vec::new(),
        },
        channel: Some("stable".to_string()),
    }
}

#[test]
fn overlay_copies_top_level_config_so_game_writes_stay_local() {
    // 风险：emuera.config 这类顶层配置被硬链接进 overlay，游戏退出时原地写，
    // 把只读基座改坏——校验当场报差异，所有共用基座的实例一起串味。
    let app = TestDir::new("overlay-config");
    let source = TestDir::new("overlay-config-src");
    std::fs::create_dir_all(source.join("ERB")).unwrap();
    std::fs::write(source.join("ERB").join("main.ERB"), b"print 1").unwrap();
    std::fs::write(source.join("emuera.config"), b"font=default").unwrap();
    std::fs::write(source.join("Emuera.exe"), b"not-a-real-exe").unwrap();

    let host = test_host(app.path()).0;
    approve_once(&host, source.path());
    let request = crate::engine::request::CreateInstanceRequest {
        name: "config".to_string(),
        source_root: source.path().to_string_lossy().to_string(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: String::new(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: String::new(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "Emuera.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    let created =
        crate::engine::instance::create_instance(&host, request, profile).expect("建实例");
    let instance_id = created.instance.instance.id.clone();
    assert!(wait_until(
        || store::load_instance(&host.layout, &instance_id)
            .map(|item| item.state == "ready")
            .unwrap_or(false),
        Duration::from_secs(15)
    ));
    let instance = store::load_instance(&host.layout, &instance_id).unwrap();
    let base_files = host
        .layout
        .base_files_dir(&instance.game_id, instance.base_id.as_deref().unwrap())
        .unwrap();
    let overlay = host.layout.overlay_dir(&instance_id).unwrap();

    // 游戏改自己的配置：基座那份必须原样不动。
    std::fs::write(overlay.join("emuera.config"), b"font=large").unwrap();
    assert_eq!(
        std::fs::read(base_files.join("emuera.config")).unwrap(),
        b"font=default",
        "基座配置被就地写坏"
    );
    // 内容文件仍然零拷贝，只有配置被拆开。
    assert_eq!(instance.overlay_mode, "hardlink", "拆配置不算跨卷回退");
}

#[test]
fn overlay_copies_extensionless_top_level_file_so_game_writes_stay_local() {
    // 风险：Emuera 的 `profile` 没有扩展名，旧规则按扩展名白名单拆链，直接漏掉它；
    // 游戏每次退出原地写，把只读基座那份也改大，完整校验报 size_changed。
    let app = TestDir::new("overlay-profile");
    let source = TestDir::new("overlay-profile-src");
    std::fs::create_dir_all(source.join("ERB")).unwrap();
    std::fs::write(source.join("ERB").join("main.ERB"), b"print 1").unwrap();
    std::fs::write(source.join("profile"), b"slot=0").unwrap();
    std::fs::write(source.join("Emuera.exe"), b"not-a-real-exe").unwrap();

    let host = test_host(app.path()).0;
    approve_once(&host, source.path());
    let request = crate::engine::request::CreateInstanceRequest {
        name: "profile".to_string(),
        source_root: source.path().to_string_lossy().to_string(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: String::new(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: String::new(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "Emuera.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    let created =
        crate::engine::instance::create_instance(&host, request, profile).expect("建实例");
    let instance_id = created.instance.instance.id.clone();
    assert!(wait_until(
        || store::load_instance(&host.layout, &instance_id)
            .map(|item| item.state == "ready")
            .unwrap_or(false),
        Duration::from_secs(15)
    ));
    let instance = store::load_instance(&host.layout, &instance_id).unwrap();
    let base_files = host
        .layout
        .base_files_dir(&instance.game_id, instance.base_id.as_deref().unwrap())
        .unwrap();
    let overlay = host.layout.overlay_dir(&instance_id).unwrap();

    // 游戏写自己的 profile：基座那份必须原样不动，链接数保持 1。
    std::fs::write(overlay.join("profile"), b"slot=3\nname=player\n").unwrap();
    assert_eq!(
        std::fs::read(base_files.join("profile")).unwrap(),
        b"slot=0",
        "基座 profile 被就地写坏"
    );
    assert_eq!(
        crate::platform::fs::link_count(&overlay.join("profile")).unwrap(),
        1,
        "overlay 的 profile 还是链接，游戏会写穿基座"
    );
}

#[test]
fn adopt_source_saves_writes_instance_copy_and_never_touches_source() {
    // 风险：取回源存档时覆盖硬链接，把源目录 / 基座那份存档改坏。
    let app = TestDir::new("adopt-source");
    let source = TestDir::new("adopt-source-src");
    std::fs::create_dir_all(source.join("ERB")).unwrap();
    std::fs::create_dir_all(source.join("sav")).unwrap();
    std::fs::write(source.join("ERB").join("main.ERB"), b"print 1").unwrap();
    std::fs::write(source.join("sav").join("slot1.dat"), b"old").unwrap();
    std::fs::write(source.join("Emuera.exe"), b"not-a-real-exe").unwrap();

    let host = test_host(app.path()).0;
    approve_once(&host, source.path());
    let request = crate::engine::request::CreateInstanceRequest {
        name: "adopt".to_string(),
        source_root: source.path().to_string_lossy().to_string(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: String::new(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: String::new(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "Emuera.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: vec![serde_json::json!({
            "id": "saves",
            "label": "sav",
            "relativePath": "sav",
            "format": "emuera",
            "writableInShared": false
        })],
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    let created =
        crate::engine::instance::create_instance(&host, request, profile).expect("建实例");
    let instance_id = created.instance.instance.id.clone();
    assert!(wait_until(
        || store::load_instance(&host.layout, &instance_id)
            .map(|item| item.state == "ready")
            .unwrap_or(false),
        Duration::from_secs(15)
    ));
    let overlay = host.layout.overlay_dir(&instance_id).unwrap();
    assert!(!overlay.join("sav").exists(), "建实例不该带存档");

    let listing = crate::engine::saves::list(&host, &instance_id).unwrap();
    assert_eq!(listing.source_pending, 1, "源目录的存档要能被点名");

    let report = crate::engine::saves::adopt_source_saves(&host, &instance_id).expect("取回源存档");
    assert_eq!(report.adopted, 1);
    assert_eq!(report.skipped, 0);
    assert!(report.backup_id.is_none(), "实例本来没存档，不该白造备份");
    assert_eq!(
        std::fs::read(overlay.join("sav").join("slot1.dat")).unwrap(),
        b"old"
    );

    // 幂等：源没变过就不再写，也不再造备份。
    let before = crate::engine::saves::backups(&host, &instance_id)
        .unwrap()
        .len();
    let again = crate::engine::saves::adopt_source_saves(&host, &instance_id).unwrap();
    assert_eq!(again.adopted, 0);
    assert_eq!(again.skipped, 1);
    assert_eq!(
        crate::engine::saves::backups(&host, &instance_id)
            .unwrap()
            .len(),
        before
    );

    // 实例那份必须能独立写：写它不能改到源目录（覆盖前已 unlink）。
    std::fs::write(overlay.join("sav").join("slot1.dat"), b"played").unwrap();
    assert_eq!(
        std::fs::read(source.join("sav").join("slot1.dat")).unwrap(),
        b"old",
        "源目录被写"
    );
}

#[test]
fn overlay_duplicate_carries_instance_own_files() {
    // 风险：副本只铺基座，实例自己的 Mod / 工坊包 / 存档留在原实例里，
    // 「副本」跑起来是个干净实例；或者反过来，副本与原实例共用同一份文件。
    let app = TestDir::new("overlay-dup-own");
    let source = TestDir::new("overlay-dup-own-src");
    std::fs::create_dir_all(source.join("ERB")).unwrap();
    std::fs::write(source.join("ERB").join("main.ERB"), b"print 1").unwrap();
    std::fs::write(source.join("Emuera.exe"), b"not-a-real-exe").unwrap();

    let host = test_host(app.path()).0;
    approve_once(&host, source.path());
    let request = crate::engine::request::CreateInstanceRequest {
        name: "own".to_string(),
        source_root: source.path().to_string_lossy().to_string(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: String::new(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: String::new(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "Emuera.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: vec![serde_json::json!({
            "id": "saves",
            "label": "sav",
            "relativePath": "sav",
            "format": "emuera",
            "writableInShared": false
        })],
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    let created =
        crate::engine::instance::create_instance(&host, request, profile).expect("建实例");
    let id = created.instance.instance.id.clone();
    assert!(wait_until(
        || store::load_instance(&host.layout, &id)
            .map(|item| item.state == "ready")
            .unwrap_or(false),
        Duration::from_secs(15)
    ));

    // 模拟「实例自有」内容：一份 Mod 覆盖 + 一份存档（都只活在这个实例的 overlay 里）
    let overlay = host.layout.overlay_dir(&id).unwrap();
    std::fs::create_dir_all(overlay.join("ERB")).unwrap();
    std::fs::write(overlay.join("ERB").join("EXTRA.ERB"), b"extra mod").unwrap();
    std::fs::create_dir_all(overlay.join("sav")).unwrap();
    std::fs::write(overlay.join("sav").join("slot1.dat"), b"progress").unwrap();
    // content/ 是 overlay 的兄弟目录：漏带就会出现「副本显示装了包、文件却不存在」。
    let source_content = host.layout.content_dir(&id).unwrap();
    std::fs::create_dir_all(&source_content).unwrap();
    std::fs::write(
        source_content.join("content.lock.json"),
        b"{\"schemaVersion\":2}",
    )
    .unwrap();

    let dup = crate::engine::instance::duplicate_instance(&host, &id, Some("副本".into()))
        .expect("复制 overlay 实例");
    let dup_overlay = host.layout.overlay_dir(&dup.instance.instance.id).unwrap();
    assert_eq!(
        std::fs::read(dup_overlay.join("ERB").join("EXTRA.ERB")).unwrap(),
        b"extra mod",
        "副本没带上实例自有的 Mod 文件"
    );
    assert_eq!(
        std::fs::read(
            host.layout
                .content_dir(&dup.instance.instance.id)
                .unwrap()
                .join("content.lock.json")
        )
        .unwrap(),
        b"{\"schemaVersion\":2}",
        "副本没带上内容锁"
    );
    assert_eq!(
        std::fs::read(dup_overlay.join("sav").join("slot1.dat")).unwrap(),
        b"progress",
        "副本没带上存档"
    );

    // 真复制而不是共享：写副本不能影响原实例
    std::fs::write(dup_overlay.join("sav").join("slot1.dat"), b"copy-progress").unwrap();
    assert_eq!(
        std::fs::read(overlay.join("sav").join("slot1.dat")).unwrap(),
        b"progress",
        "副本与原实例共用同一份存档文件"
    );
}

#[test]
fn duplicate_cancel_discards_copy_and_keeps_base() {
    // 风险：副本取消/失败时把共用的基座一起删掉（源实例当场失效），
    // 或者留下一个指向空目录的索引条目（库视图报错）。
    let app = TestDir::new("dup-cancel");
    let source = TestDir::new("dup-cancel-src");
    std::fs::create_dir_all(source.join("ERB")).unwrap();
    std::fs::write(source.join("ERB").join("main.ERB"), b"print 1").unwrap();
    std::fs::write(source.join("Emuera.exe"), b"not-a-real-exe").unwrap();

    let host = test_host(app.path()).0;
    approve_once(&host, source.path());
    let request = crate::engine::request::CreateInstanceRequest {
        name: "src".to_string(),
        source_root: source.path().to_string_lossy().to_string(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: String::new(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: String::new(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "Emuera.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    let created =
        crate::engine::instance::create_instance(&host, request, profile).expect("建实例");
    let id = created.instance.instance.id.clone();
    assert!(wait_until(
        || store::load_instance(&host.layout, &id)
            .map(|item| item.state == "ready")
            .unwrap_or(false),
        Duration::from_secs(15)
    ));
    let instance = store::load_instance(&host.layout, &id).unwrap();
    let base_id = instance.base_id.clone().expect("overlay 实例必有基座");

    let (copy, spec) =
        crate::engine::instance::register_duplicate(&host, &instance, "副本".to_string())
            .expect("登记副本");
    let copy_id = copy.id.clone();
    let err = crate::engine::instance::finish_duplicate(&host, &copy_id, &spec, |_, _| {}, || true)
        .expect_err("取消后必须失败");
    assert_eq!(err.code, "LAUNCHER_TASK_CANCELLED");
    crate::engine::instance::discard_duplicate(&host.layout, &copy_id);

    assert!(
        !host.layout.instance_root(&copy_id).unwrap().exists(),
        "取消的副本目录必须收干净"
    );
    assert!(
        store::load_registry(&host.layout)
            .unwrap()
            .instances
            .iter()
            .all(|entry| entry.id != copy_id),
        "取消的副本不能留索引条目"
    );
    assert!(
        host.layout
            .base_files_dir("eratw", &base_id)
            .unwrap()
            .is_dir(),
        "基座是跟源实例共用的只读目录，不能被副本取消删掉"
    );
    assert_eq!(
        store::load_instance(&host.layout, &id).unwrap().state,
        "ready"
    );
}

#[test]
fn interrupted_preparing_is_marked_incomplete() {
    // 风险：大目录导入中途退出，实例永远停在「准备中」。
    let app = TestDir::new("recover");
    let witness = TestDir::new("recover-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-recover", "sleep", witness.path()).unwrap();
    let mut instance = store::load_instance(&host.layout, "id-recover").unwrap();
    instance.state = "preparing".to_string();
    store::save_instance(&host.layout, &instance).unwrap();

    let err =
        crate::engine::instance::remove_instance(&host, "id-recover", true, false).unwrap_err();
    assert_eq!(err.code, "LAUNCHER_INSTANCE_BUSY");

    host.recover_interrupted().unwrap();
    let recovered = store::load_instance(&host.layout, "id-recover").unwrap();
    assert_eq!(recovered.state, "incomplete");
}

#[test]
fn stale_lock_uses_pid_and_start_time() {
    let _dir = TestDir::new("lock");
    let pid = std::process::id();
    let ticks = super::process::process_start_ticks(pid).expect("本进程创建时间必须拿得到");
    let live = StoredLock {
        schema_version: store::SCHEMA_VERSION,
        instance_id: "id-1".to_string(),
        pid,
        session_id: "s-1".to_string(),
        started_at: "2026-01-01T00:00:00Z".to_string(),
        process_start_ticks: Some(ticks),
        written_at: "2026-01-01T00:00:00Z".to_string(),
    };
    assert!(!store::lock_is_stale(&live));

    // 同一 pid、创建时间不符 ⇒ pid 复用 ⇒ 陈旧
    let mut reused = live.clone();
    reused.process_start_ticks = Some(ticks ^ 0xFFFF);
    assert!(store::lock_is_stale(&reused));

    // 已消失的 pid ⇒ 陈旧
    let mut dead = live.clone();
    dead.pid = 0xFFFF_FFF0;
    dead.process_start_ticks = None;
    assert!(store::lock_is_stale(&dead));
}

#[test]
fn approvals_are_granular_and_persisted() {
    let app = TestDir::new("approvals");
    let host = test_host(app.path()).0;
    host.layout.ensure_root().unwrap();
    let source = TestDir::new("approvals-src");
    store::approve_source_root(&host.layout, source.path(), "2026-01-01T00:00:00Z").unwrap();
    assert!(store::is_source_approved(&host.layout, source.path()).unwrap());
    let other = TestDir::new("approvals-other");
    assert!(!store::is_source_approved(&host.layout, other.path()).unwrap());

    store::approve_write_root(
        &host.layout,
        "id-1",
        "saves",
        source.path(),
        "2026-01-01T00:00:00Z",
    )
    .unwrap();
    assert_eq!(
        store::approved_write_root(&host.layout, "id-1", "saves").unwrap(),
        Some(source.path().to_path_buf())
    );
    // 粒度是「实例 × rootId」：换一个 id 就不认
    assert_eq!(
        store::approved_write_root(&host.layout, "id-2", "saves").unwrap(),
        None
    );
    assert_eq!(
        store::approved_write_root(&host.layout, "id-1", "content").unwrap(),
        None
    );
}

#[test]
fn log_page_marks_truncation_and_keeps_raw_bytes() {
    let app = TestDir::new("logpage");
    let host = test_host(app.path()).0;
    host.layout.ensure_instance_dirs("id-log").unwrap();
    super::logs::begin_session(&host.layout, "id-log", "sess-1", "2026-01-01T00:00:00Z").unwrap();
    let path = host
        .layout
        .logs_dir("id-log")
        .unwrap()
        .join("sess-1.stdout.log");
    std::fs::write(&path, [b'a', b'b', 0xFF, b'c', b'd']).unwrap();

    let page = super::logs::tail(
        &host.layout,
        "id-log",
        &super::logs::LogQuery {
            max_bytes: Some(3),
            stream: Some("stdout".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(page.truncated, "超过 maxBytes 必须标截断");
    assert_eq!(page.chunks.len(), 1);
    let chunk = &page.chunks[0];
    assert_eq!(chunk.stream, "stdout");
    assert_eq!(
        chunk.text, "\u{FFFD}cd",
        "只回尾部；坏字节变替换符而不是丢行"
    );
    assert!(chunk.truncated);
}

/// 风险：日志页不设上限，两条流的 base64 会把单次 IPC 预算（256 KB）一次冲爆。
#[test]
fn log_page_stays_within_ipc_budget() {
    assert!(super::logs::DEFAULT_MAX_BYTES <= super::logs::MAX_PAGE_BYTES);
    // 宿主现在回文本：GBK 的 2 字节变成 UTF-8 的 3 字节，最坏放大 1.5 倍；
    // 两条流 × 每流上限 × 1.5 + JSON 外壳，仍要留在 256 KB 以内。
    let worst = super::logs::MAX_PAGE_BYTES * 2 * 3 / 2;
    assert!(
        worst < 256 * 1024,
        "最坏日志页 {worst} 字节，超过单次 IPC 预算"
    );
}

#[test]
fn log_tail_aligns_utf8_boundary_instead_of_falling_back_to_gbk() {
    // 风险：尾部切点落在 UTF-8 多字节字符中间时，strict UTF-8 失败后整段回退 GB18030，
    // 中文日志整页乱码；页首残缺字节只应替换占位，不能拖垮整页解码。
    let app = TestDir::new("log-utf8-cut");
    let host = test_host(app.path()).0;
    host.layout.ensure_instance_dirs("id-log-utf8").unwrap();
    super::logs::begin_session(
        &host.layout,
        "id-log-utf8",
        "sess-u",
        "2026-01-01T00:00:00Z",
    )
    .unwrap();
    let path = host
        .layout
        .logs_dir("id-log-utf8")
        .unwrap()
        .join("sess-u.stdout.log");
    let mut content = b"abc".to_vec();
    content.extend("中文".repeat(100).as_bytes());
    std::fs::write(&path, &content).unwrap();

    let page = super::logs::tail(
        &host.layout,
        "id-log-utf8",
        &super::logs::LogQuery {
            max_bytes: Some(10),
            stream: Some("stdout".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(page.chunks[0].truncated);
    assert_eq!(page.chunks[0].text, "\u{FFFD}文中文");
}

#[test]
fn log_export_bytes_carry_streams_and_hide_absolute_paths() {
    let app = TestDir::new("export");
    let host = test_host(app.path()).0;
    host.layout.ensure_instance_dirs("id-export").unwrap();
    super::logs::begin_session(&host.layout, "id-export", "sess-9", "2026-01-01T00:00:00Z")
        .unwrap();
    let logs_dir = host.layout.logs_dir("id-export").unwrap();
    std::fs::write(logs_dir.join("sess-9.stdout.log"), b"out\xff").unwrap();
    std::fs::write(logs_dir.join("sess-9.stderr.log"), b"err").unwrap();
    super::logs::finish_session(
        &host.layout,
        "id-export",
        "sess-9",
        "2026-01-01T00:01:00Z",
        Some(0),
        4,
        3,
    )
    .unwrap();

    let mut instance = store::StoredInstance {
        schema_version: store::INSTANCE_SCHEMA_VERSION,
        id: "id-export".to_string(),
        name: "导出".to_string(),
        adapter_id: "a".to_string(),
        game_id: "g".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        source_root: Some(app.path().to_string_lossy().to_string()),
        isolation: "shared".to_string(),
        state: "ready".to_string(),
        base_id: None,
        overlay_mode: "legacy".to_string(),
        save_policy: "legacy".to_string(),
        executable: StoredExecutable::default(),
        runtime: None,
        content: Default::default(),
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        executable_trust: None,
        launch_count: 0,
        last_launched_at: None,
        last_exit: None,
        notes: None,
        tags: None,
    };
    instance.executable.relative_path = "game.exe".to_string();

    let (suggested, bytes) =
        super::logs::export_bytes(&host.layout, &instance, None, true).unwrap();
    assert!(suggested.ends_with(".log"));
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("--- stdout ---") && text.contains("--- stderr ---"));
    assert!(text.contains("out") && text.contains("err"));
    assert!(text.contains("--- diagnostics ---"));
    assert!(
        !text.contains(&app.path().to_string_lossy().to_string()),
        "导出内容不许带绝对路径"
    );
    assert!(bytes.windows(4).any(|window| window == b"out\xff"));
}

#[test]
fn trust_change_is_detected_by_hash() {
    let app = TestDir::new("trust");
    let host = test_host(app.path()).0;
    host.layout.ensure_instance_dirs("id-trust").unwrap();
    let file = app.join("program.exe");
    std::fs::write(&file, b"first").unwrap();
    let digest = trust::sha256_file(&file).unwrap();
    let record = trust::make_auto_trust(&digest, "2026-01-01T00:00:00Z");
    assert_eq!(record.approved_by, "launcher-auto");
    trust::verify_trust(Some(&record), &digest).unwrap();

    std::fs::write(&file, b"second").unwrap();
    let changed = trust::sha256_file(&file).unwrap();
    let err = trust::verify_trust(Some(&record), &changed).unwrap_err();
    assert_eq!(err.code, "LAUNCHER_TRUST_CHANGED");
    let required = trust::verify_trust(None, &changed).unwrap_err();
    assert_eq!(required.code, "LAUNCHER_TRUST_REQUIRED");
}

#[test]
fn command_surface_never_takes_a_target_path() {
    for name in crate::host::commands::COMMAND_NAMES {
        assert!(name.starts_with("launcher_"), "{name}");
        for forbidden in ["_path", "spawn", "start_path", "exec_path"] {
            assert!(
                !name.contains(forbidden),
                "命令名里不许出现 {forbidden}：{name}"
            );
        }
    }
    // P9-3 口上反馈命令面：六条必须在册，且命令名不携带路径/URL 语义（参数面由类型与
    // 引擎校验共同保证：只认 instanceId/targetKey/tagIds/body/reviewId/reason）。
    for name in [
        "launcher_koujou_feedback_load",
        "launcher_koujou_feedback_set_tags",
        "launcher_koujou_feedback_submit_review",
        "launcher_koujou_feedback_edit_review",
        "launcher_koujou_feedback_delete_review",
        "launcher_koujou_feedback_report_review",
    ] {
        assert!(
            crate::host::commands::COMMAND_NAMES.contains(&name),
            "缺少命令 {name}"
        );
        assert!(
            !name.contains("path") && !name.contains("url"),
            "{name} 不得携带路径/URL 语义"
        );
    }
    // 注册表必须把上面每一条都登记进 invoke_handler（少一条就红）
    let lib_rs = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("lib.rs"),
    )
    .expect("读 lib.rs");
    for name in crate::host::commands::COMMAND_NAMES {
        assert!(
            lib_rs.contains(&format!("host::commands::{name}")),
            "lib.rs 的 invoke_handler 漏了 {name}"
        );
    }
    // 反向：注册表里的每一条都必须在清单里（多登记一条没人管，就会再漂一次）
    for line in lib_rs.lines() {
        let Some(rest) = line.split("host::commands::").nth(1) else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !crate::host::commands::COMMAND_NAMES.contains(&name.as_str()) {
            panic!("lib.rs 登记了清单外的命令：{name}");
        }
    }
}

/* ------------------------------- 运行时 ------------------------------- */

/// 风险：注册表查不到声明过的运行时却回退成直启 —— 会拿错误 exe 跑起来。
#[test]
fn unknown_runtime_fails_closed_and_direct_driver_is_the_only_fallback() {
    let unknown = crate::core::runtime::RuntimeRef::from_id("kotera");
    let err = match super::runtime::driver_for(Some(&unknown)) {
        Ok(driver) => panic!("未知运行时不降级：{}", driver.id()),
        Err(err) => err,
    };
    assert_eq!(err.code, "LAUNCHER_RUNTIME_MISSING");

    // 未声明运行时：直启驱动恒定可用（legacy 实例的唯一路径）
    let direct = super::runtime::driver_for(None).expect("直启驱动必须恒可用");
    assert_eq!(direct.id(), "direct");
}

/// 风险：驱动的 cwd 不是运行根 —— 存档 / `emuera.config` 会写到别处。
#[test]
fn emuera_driver_prepares_cwd_at_game_root() {
    use crate::core::runtime::{PrepareContext, RuntimeDriver};

    let dir = TestDir::new("emuera-driver");
    std::fs::write(dir.path().join("Emuera_LazyLoadingV3.0_x64.exe"), b"MZ").unwrap();
    std::fs::create_dir_all(dir.path().join("sav")).unwrap();

    let ctx = PrepareContext {
        instance_id: "id-driver".to_string(),
        game_root: dir.path().to_path_buf(),
        executable_relative_path: "Emuera_LazyLoadingV3.0_x64.exe".to_string(),
        executable_args: vec!["--window".to_string()],
        executable_env: Default::default(),
        window_mode: "auto".to_string(),
        save_roots: vec![dir.path().join("sav")],
        content_roots: Vec::new(),
        runtime: Some(crate::core::runtime::RuntimeRef::from_id("emuera")),
    };

    let driver = crate::games::era::EmueraDriver;
    assert!(driver
        .probe(&ctx)
        .iter()
        .all(|issue| issue.code != "save-root-missing"));
    let spec = driver.prepare(&ctx).expect("驱动必须给出启动描述");
    assert_eq!(spec.cwd, dir.path());
    assert_eq!(
        spec.program,
        dir.path().join("Emuera_LazyLoadingV3.0_x64.exe")
    );
    assert!(spec.kill_tree_on_close);
}

/* ------------------------------- 进程 ------------------------------- */

#[test]
fn start_stop_lifecycle_clears_lock_and_marks_user_stop() {
    let app = TestDir::new("lifecycle");
    let witness = TestDir::new("lifecycle-witness");
    let (host, events) = test_host(app.path());
    // 夹具用"配合关窗"的真窗口：用户 stop ⇒ `WM_CLOSE` ⇒ 游戏自己退出 ⇒ reason=`user`。
    // （无窗口的夹具会被判成强杀并记 `killed`——那是另一条路径的判据，见下方的
    // `stop_without_windows_skips_the_grace_period`。）
    make_launch_instance(&host, "id-life", "window-quit", witness.path()).unwrap();
    // 上次异常退出留下的陈旧锁（pid 已不存在）必须被就地清掉，而不是拦住本次启动
    store::write_lock(
        &host.layout,
        &StoredLock {
            schema_version: store::SCHEMA_VERSION,
            instance_id: "id-life".to_string(),
            pid: 0xFFFF_FFF0,
            session_id: "stale-session".to_string(),
            started_at: "2026-01-01T00:00:00Z".to_string(),
            process_start_ticks: None,
            written_at: "2026-01-01T00:00:00Z".to_string(),
        },
    )
    .unwrap();

    let status = super::process::start_blocking(&host, "id-life").unwrap();
    assert_eq!(status.state, "running");
    let pid = status.pid.expect("running 必须给 pid");
    assert!(pid_alive(pid));
    let session_id = status.session_id.clone().expect("running 必须有 sessionId");
    assert!(wait_until(
        || witness.join("window.ready").exists(),
        Duration::from_secs(10)
    ));
    assert!(
        store::read_lock(&host.layout, "id-life").unwrap().is_some(),
        "运行中必须有 running.lock"
    );

    // 日志会话文件三件齐
    let logs_dir = host.layout.logs_dir("id-life").unwrap();
    for suffix in ["stdout.log", "stderr.log", "json"] {
        assert!(
            logs_dir.join(format!("{session_id}.{suffix}")).exists(),
            "缺 {session_id}.{suffix}"
        );
    }
    // 每实例单进程：第二发 start 必须是 INSTANCE_BUSY（不是再拉一个）
    let busy = super::process::start_blocking(&host, "id-life").unwrap_err();
    assert_eq!(busy.code, "LAUNCHER_INSTANCE_BUSY");

    let stopped = super::process::stop_blocking(&host, "id-life", false, Some(10_000)).unwrap();
    assert!(
        matches!(stopped.state.as_str(), "exited" | "crashed"),
        "停完应是终态，得 {}",
        stopped.state
    );
    assert_eq!(stopped.exit_reason.as_deref(), Some("user"));
    assert!(wait_until(|| !pid_alive(pid), Duration::from_secs(5)));
    assert!(
        store::read_lock(&host.layout, "id-life").unwrap().is_none(),
        "退出后 running.lock 必须清掉"
    );

    // 退出记录落进清单
    let instance = store::load_instance(&host.layout, "id-life").unwrap();
    assert_eq!(instance.launch_count, 1);
    assert_eq!(
        instance.last_exit.as_ref().map(|exit| exit.reason.as_str()),
        Some("user")
    );

    // 事件序号严格递增
    let sink = events.lock().unwrap();
    let seqs: Vec<u64> = sink
        .iter()
        .filter_map(|(event, payload)| {
            if event.starts_with("baka:launcher-") {
                payload.get("seq").and_then(Value::as_u64)
            } else {
                None
            }
        })
        .collect();
    assert!(seqs.len() >= 3, "至少要有 starting / running / 终态三条");
    assert!(
        seqs.windows(2).all(|pair| pair[1] > pair[0]),
        "seq 必须严格递增：{seqs:?}"
    );
}

#[test]
fn log_pump_keeps_non_utf8_bytes_and_session_totals() {
    let app = TestDir::new("logs");
    let witness = TestDir::new("logs-witness");
    let (host, events) = test_host(app.path());
    make_launch_instance(&host, "id-log", "emit", witness.path()).unwrap();

    let started = super::process::start_blocking(&host, "id-log").unwrap();
    let session_id = started.session_id.clone().unwrap();
    assert!(wait_until(
        || {
            let status = super::process::status(&host, "id-log");
            status.state == "exited" || status.state == "crashed"
        },
        Duration::from_secs(20)
    ));

    let page = super::logs::read(
        &host.layout,
        &session_id,
        &super::logs::LogQuery {
            stream: Some("stdout".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page.chunks.len(), 1);
    let text = &page.chunks[0].text;
    assert!(
        text.contains("[launcher-test]hello"),
        "stdout 必须带上夹具标记"
    );
    assert!(
        text.contains('\u{FFFD}'),
        "非法 UTF-8 字节变成替换符，不能丢行"
    );

    // 事件通道同样发已解码文本（宿主单源解码）
    let sink = events.lock().unwrap();
    let log_events: Vec<&Value> = sink
        .iter()
        .filter(|(event, _)| event == super::EVENT_LOG)
        .map(|(_, payload)| payload)
        .collect();
    assert!(!log_events.is_empty(), "日志泵必须发 baka:launcher-log");
    assert!(
        log_events
            .iter()
            .all(|payload| payload.get("text").and_then(Value::as_str).is_some()),
        "日志事件载荷必须是已解码文本"
    );
    let emitted: String = log_events
        .iter()
        .filter(|payload| payload["sessionId"] == session_id.as_str())
        .filter_map(|payload| payload["text"].as_str())
        .collect();
    assert!(
        emitted.contains("[launcher-test]hello"),
        "事件流里也要能拼回同一段文本"
    );
    drop(sink);

    let sessions = super::logs::sessions(&host.layout, "id-log").unwrap();
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].ended_at.is_some(), "会话收尾必须写 endedAt");
    assert_eq!(sessions[0].exit_code, Some(0));
    assert!(sessions[0].stdout_bytes > 20);
}

#[test]
fn recover_open_sessions_closes_orphaned_sessions() {
    // 风险：强杀启动器后会话 JSON 永远 endedAt=null，重启后日志页仍显示「实时」幽灵药丸。
    let app = TestDir::new("logrecover");
    let host = test_host(app.path()).0;
    host.layout.ensure_instance_dirs("id-rec").unwrap();
    super::logs::begin_session(&host.layout, "id-rec", "sess-open", "2026-01-01T00:00:00Z")
        .unwrap();
    super::logs::begin_session(&host.layout, "id-rec", "sess-done", "2026-01-01T00:00:00Z")
        .unwrap();
    super::logs::finish_session(
        &host.layout,
        "id-rec",
        "sess-done",
        "2026-01-01T00:01:00Z",
        Some(0),
        3,
        0,
    )
    .unwrap();

    let closed = super::logs::recover_open_sessions(&host.layout);
    assert_eq!(closed, 1, "只闭合未结束的那一个");
    let sessions = super::logs::sessions(&host.layout, "id-rec").unwrap();
    let open = sessions.iter().find(|s| s.id == "sess-open").unwrap();
    assert!(open.ended_at.is_some(), "未闭合会话必须补结束时间");
    assert_eq!(
        open.exit_code, None,
        "强杀中断没有退出码，界面据此显示已中断"
    );
    let done = sessions.iter().find(|s| s.id == "sess-done").unwrap();
    assert_eq!(done.exit_code, Some(0), "正常会话不得被恢复逻辑改写");
}

#[test]
fn trust_missing_or_changed_is_repaired_on_start() {
    let app = TestDir::new("trustauto");
    let witness = TestDir::new("trustauto-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-gate", "sleep", witness.path()).unwrap();

    // 抹掉信任记录 ⇒ 启动时自动登记，不向玩家要确认
    {
        let mut instance = store::load_instance(&host.layout, "id-gate").unwrap();
        instance.executable_trust = None;
        store::save_instance(&host.layout, &instance).unwrap();
    }
    let status = super::process::start_blocking(&host, "id-gate").unwrap();
    assert_eq!(status.state, "running");
    super::process::stop_blocking(&host, "id-gate", false, Some(10_000)).unwrap();
    let instance = store::load_instance(&host.layout, "id-gate").unwrap();
    let repaired = instance.executable_trust.expect("启动后必须有自动登记");
    assert_eq!(repaired.approved_by, "launcher-auto");
    assert_eq!(Some(repaired.sha256.clone()), instance.executable.sha256);

    // 错哈希 ⇒ 启动时按现算结果重登记
    {
        let mut instance = store::load_instance(&host.layout, "id-gate").unwrap();
        instance.executable_trust = Some(StoredTrust {
            sha256: "0".repeat(64),
            size: 1,
            approved_at: "2026-01-01T00:00:00Z".to_string(),
            approved_by: "launcher-auto".to_string(),
        });
        store::save_instance(&host.layout, &instance).unwrap();
    }
    let status = super::process::start_blocking(&host, "id-gate").unwrap();
    assert_eq!(status.state, "running");
    super::process::stop_blocking(&host, "id-gate", false, Some(10_000)).unwrap();
    let instance = store::load_instance(&host.layout, "id-gate").unwrap();
    let repaired = instance.executable_trust.expect("启动后必须有自动登记");
    assert_eq!(repaired.approved_by, "launcher-auto");
    assert_eq!(Some(repaired.sha256.clone()), instance.executable.sha256);
    assert_ne!(repaired.sha256, "0".repeat(64));
}

#[test]
fn bad_executable_paths_are_rejected_before_spawn() {
    let app = TestDir::new("execheck");
    let witness = TestDir::new("execheck-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-exe", "sleep", witness.path()).unwrap();

    for (relative, expected) in [
        ("../evil.exe", "LAUNCHER_PATH_ESCAPE"),
        ("C:/Windows/system32/cmd.exe", "LAUNCHER_PATH_ESCAPE"),
        ("run.bat", "LAUNCHER_EXECUTABLE_INVALID"),
        ("missing.exe", "LAUNCHER_EXECUTABLE_INVALID"),
    ] {
        let mut instance = store::load_instance(&host.layout, "id-exe").unwrap();
        instance.executable.relative_path = relative.to_string();
        store::save_instance(&host.layout, &instance).unwrap();
        let err = super::process::start_blocking(&host, "id-exe").unwrap_err();
        assert_eq!(err.code, expected, "relativePath={relative}");
    }
}

#[test]
fn stop_kills_the_whole_tree() {
    let app = TestDir::new("tree");
    let witness = TestDir::new("tree-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-tree", "spawn-child", witness.path()).unwrap();

    let status = super::process::start_blocking(&host, "id-tree").unwrap();
    let parent = status.pid.expect("pid");
    assert!(
        wait_until(
            || read_pid(&witness.join("grandchild.pid")).is_some(),
            Duration::from_secs(20)
        ),
        "孙进程必须在时限内报到"
    );
    let grandchild = read_pid(&witness.join("grandchild.pid")).unwrap();
    assert!(pid_alive(grandchild), "孙进程应活着");

    super::process::stop_blocking(&host, "id-tree", true, Some(10_000)).unwrap();
    assert!(wait_until(|| !pid_alive(parent), Duration::from_secs(5)));
    assert!(
        wait_until(|| !pid_alive(grandchild), Duration::from_secs(5)),
        "Job 收尸必须连孙进程一起（pid={grandchild} 仍活着）"
    );
}

/* ------------------------------- 停止：优雅 / 强杀 ------------------------------- */

/// 起一个实例并等到夹具报到（`witness_name` 是夹具写的就绪见证文件），回 pid。
fn start_ready(host: &Arc<LauncherHost>, id: &str, witness: &Path, witness_name: &str) -> u32 {
    let status = super::process::start_blocking(host, id).expect("启动必须成功");
    assert!(
        wait_until(
            || witness.join(witness_name).exists(),
            Duration::from_secs(20)
        ),
        "夹具必须在时限内报到（{witness_name}）"
    );
    status.pid.expect("running 必须给 pid")
}

/// 一次 stop 的"读数 + 实测墙钟"：优雅期判据全靠这段耗时。
fn stop_timed(
    host: &Arc<LauncherHost>,
    id: &str,
    force: bool,
    timeout_ms: Option<u64>,
) -> (super::process::ProcessStatusDto, Duration) {
    let started = Instant::now();
    let status = super::process::stop_blocking(host, id, force, timeout_ms).expect("stop 必须成功");
    (status, started.elapsed())
}

#[test]
fn force_stop_kills_immediately_and_records_killed() {
    let app = TestDir::new("stop-force");
    let witness = TestDir::new("stop-force-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-force", "sleep", witness.path()).unwrap();
    let pid = start_ready(&host, "id-force", witness.path(), "child.ready");

    let (status, elapsed) = stop_timed(&host, "id-force", true, Some(10_000));
    assert_eq!(status.state, "exited", "被用户停掉的进程不该记 crash");
    assert_eq!(status.exit_reason.as_deref(), Some("killed"));
    assert_eq!(
        status.exit_code,
        Some(i64::from(STOP_EXIT_CODE as i32)),
        "强杀走的是 TerminateJobObject 的停止码"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "force=true 不许走优雅期，实测 {elapsed:?}"
    );
    assert!(wait_until(|| !pid_alive(pid), Duration::from_secs(5)));
    assert!(
        store::read_lock(&host.layout, "id-force")
            .unwrap()
            .is_none(),
        "退出后 running.lock 必须清掉"
    );
    let instance = store::load_instance(&host.layout, "id-force").unwrap();
    assert_eq!(
        instance.last_exit.as_ref().map(|exit| exit.reason.as_str()),
        Some("killed")
    );
}

#[test]
fn stop_without_windows_skips_the_grace_period() {
    // 夹具 `sleep` 一个窗口都不建 ⇒ 投递 0 发 ⇒ 立刻进强杀分支：
    // 缺省优雅期是 5 s，这里必须远早于此返回（"点结束却空转 5 s"正是要防的）。
    let app = TestDir::new("stop-nowin");
    let witness = TestDir::new("stop-nowin-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-nowin", "sleep", witness.path()).unwrap();
    let pid = start_ready(&host, "id-nowin", witness.path(), "child.ready");

    let (status, elapsed) = stop_timed(&host, "id-nowin", false, None);
    assert_eq!(status.exit_reason.as_deref(), Some("killed"));
    assert!(
        elapsed < Duration::from_secs(1),
        "零窗口时不许等满缺省 5 s 优雅期，实测 {elapsed:?}"
    );
    assert!(wait_until(|| !pid_alive(pid), Duration::from_secs(5)));

    // 显式短优雅期同样"不用等满"：命令层的 timeoutMs 一路传到这一层并生效
    let pid = start_ready(&host, "id-nowin", witness.path(), "child.ready");
    let (status, elapsed) = stop_timed(&host, "id-nowin", false, Some(200));
    assert_eq!(status.exit_reason.as_deref(), Some("killed"));
    assert!(
        elapsed < Duration::from_secs(1),
        "timeoutMs=200 时实测 {elapsed:?}"
    );
    assert!(wait_until(|| !pid_alive(pid), Duration::from_secs(5)));
}

#[test]
fn stop_waits_full_grace_then_kills_when_window_ignores_close() {
    // **没有模拟**：窗口是真窗口、`WM_CLOSE` 真从宿主进程投进子进程、超时也是真的；
    // 唯一"人为"的地方是夹具在 WndProc 里把 WM_CLOSE 丢掉（模拟卡在存档界面的游戏）。
    let app = TestDir::new("stop-stubborn");
    let witness = TestDir::new("stop-stubborn-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-stub", "window-stubborn", witness.path()).unwrap();
    let pid = start_ready(&host, "id-stub", witness.path(), "window.ready");

    let (windows, posted) = super::process::post_close_report_for_test(pid);
    assert_eq!(windows, 1, "枚举器必须找到夹具的那一枚可见顶层窗口");
    assert_eq!(posted, 1, "WM_CLOSE 必须真的投进去");

    let (status, elapsed) = stop_timed(&host, "id-stub", false, Some(1_200));
    assert_eq!(
        status.exit_reason.as_deref(),
        Some("killed"),
        "关不掉就必须记 killed，不许冒充 user"
    );
    assert!(
        elapsed >= Duration::from_millis(1_100),
        "投递成功却没人应答时必须等满优雅期，实测 {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "超时之后要立刻杀树，实测 {elapsed:?}"
    );
    assert_eq!(
        status.exit_code,
        Some(i64::from(STOP_EXIT_CODE as i32)),
        "走的是 TerminateJobObject"
    );
    assert!(wait_until(|| !pid_alive(pid), Duration::from_secs(5)));
}

#[test]
fn graceful_wm_close_exits_and_records_user() {
    let app = TestDir::new("stop-graceful");
    let witness = TestDir::new("stop-graceful-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-grace", "window-quit", witness.path()).unwrap();
    let pid = start_ready(&host, "id-grace", witness.path(), "window.ready");

    let (status, elapsed) = stop_timed(&host, "id-grace", false, Some(5_000));
    assert_eq!(
        status.exit_reason.as_deref(),
        Some("user"),
        "子进程自己关窗退出必须记 user"
    );
    assert_eq!(status.state, "exited");
    assert_eq!(status.exit_code, Some(0));
    assert!(
        elapsed < Duration::from_secs(3),
        "配合关窗的子进程不该等满 5 s 优雅期，实测 {elapsed:?}"
    );
    assert!(wait_until(|| !pid_alive(pid), Duration::from_secs(5)));
    assert!(
        store::read_lock(&host.layout, "id-grace")
            .unwrap()
            .is_none(),
        "优雅退出也要清锁"
    );
    let instance = store::load_instance(&host.layout, "id-grace").unwrap();
    assert_eq!(
        instance.last_exit.as_ref().map(|exit| exit.reason.as_str()),
        Some("user")
    );
}

#[test]
fn start_during_stopping_is_busy() {
    let app = TestDir::new("stop-busy");
    let witness = TestDir::new("stop-busy-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-busy", "window-stubborn", witness.path()).unwrap();
    let _pid = start_ready(&host, "id-busy", witness.path(), "window.ready");

    let host_for_stop = host.clone();
    let stopper = std::thread::spawn(move || {
        super::process::stop_blocking(&host_for_stop, "id-busy", false, Some(1_500))
    });
    // `stopping` 在投递 WM_CLOSE 之前就发出；从这里到进程退出之间运行表里还有它
    assert!(
        wait_until(
            || {
                host.last
                    .lock()
                    .unwrap()
                    .get("id-busy")
                    .map(|snapshot| snapshot.state == "stopping")
                    .unwrap_or(false)
            },
            Duration::from_secs(3)
        ),
        "stop 必须先把状态推进到 stopping"
    );
    let busy = super::process::start_blocking(&host, "id-busy").unwrap_err();
    assert_eq!(
        busy.code, "LAUNCHER_INSTANCE_BUSY",
        "stopping 期间不允许再起第二个进程"
    );

    let stopped = stopper
        .join()
        .expect("stop 线程不该 panic")
        .expect("stop 必须成功");
    assert!(matches!(stopped.state.as_str(), "exited" | "crashed"));
    assert_eq!(stopped.exit_reason.as_deref(), Some("killed"));
}

#[test]
fn stop_is_idempotent_and_announces_stopping_once() {
    let app = TestDir::new("stop-twice");
    let witness = TestDir::new("stop-twice-witness");
    let (host, events) = test_host(app.path());
    make_launch_instance(&host, "id-twice", "sleep", witness.path()).unwrap();
    let pid = start_ready(&host, "id-twice", witness.path(), "child.ready");

    let first = super::process::stop_blocking(&host, "id-twice", true, Some(10_000)).unwrap();
    assert_eq!(first.exit_reason.as_deref(), Some("killed"));
    // monitor 已收完尾：表里没有它，第二发只回答当前读数（不敲门、不杀、不塞记录回来）
    assert!(host.running_map().is_empty());
    let second = super::process::stop_blocking(&host, "id-twice", false, None).unwrap();
    assert_eq!(second.state, first.state);
    assert_eq!(second.exit_reason.as_deref(), Some("killed"));
    assert!(host.running_map().is_empty(), "第二发不许把记录塞回来");
    assert!(!pid_alive(pid), "停完不许有残留进程");

    let sink = events.lock().unwrap();
    let stopping = sink
        .iter()
        .filter(|(event, payload)| {
            event == super::EVENT_PROCESS
                && payload["instanceId"] == "id-twice"
                && payload["status"]["state"] == "stopping"
        })
        .count();
    assert_eq!(stopping, 1, "stopping 只许宣布一次（第二发 stop 不许再发）");
}

/// **窗口钉**：反复 start→stop，每次 stop 返回的读数只要是终态，就必须带 `exit_reason`。
///
/// 这里复现的是 `monitor_loop` 的收尾次序缺陷（实拍：满载并行下约 1/10 撞上）：
/// 旧次序是「摘运行表 → 组装终态 DTO → 写快照」——摘表正是 `stop_blocking` 的
/// `wait_turned_down` 等到的信号，它醒来后 `finishing_status` 见表里没它就去读 `last`，
/// 而 `last` 还是 stop 自己写的 `stopping`（`exit_reason: None`）⇒ stop 的返回值变成
/// `state:"stopping", exit_reason:None`。
///
/// 为什么用**多轮**而不是单轮：窗口只有"摘表放锁 → 写快照拿锁"这几微秒，单轮几乎撞不上。
/// **轮数为什么是 8 而不是 30**：每轮约 2.6 s（几乎全花在 debug 构建里对 19 MB 测试二进制
/// 做 sha256 校验，`start_blocking` 的信任复核，绕不过去），30 轮会把全队的
/// `cargo test --lib` 从 ~12 s 拉到 ~75 s。这条是**概率网**，而防回改的确定性防线是紧跟着的
/// 顺序钉 `terminal_snapshot_is_written_before_running_record_is_dropped`（它在旧代码上
/// 8/8 轮重载跑全红）；本机要加压就临时把 `ROUNDS` 改大再跑，**别把大数提交**。
/// 每一轮都等旧见证文件删掉再 `start_ready`，保证等的是**这一轮**的夹具报到。
#[test]
fn every_stop_result_that_is_terminal_carries_exit_reason() {
    const ROUNDS: usize = 8;
    let app = TestDir::new("stop-terminal");
    let witness = TestDir::new("stop-terminal-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-terminal", "sleep", witness.path()).unwrap();
    let ready = witness.join("child.ready");

    for round in 0..ROUNDS {
        let _ = std::fs::remove_file(&ready);
        let pid = start_ready(&host, "id-terminal", witness.path(), "child.ready");
        let status =
            super::process::stop_blocking(&host, "id-terminal", true, Some(10_000)).unwrap();
        assert!(
            matches!(status.state.as_str(), "exited" | "crashed"),
            "第 {round} 轮 stop 返回了非终态读数（窗口内读到了 stop 自己写的 stopping）：{status:?}"
        );
        assert_eq!(
            status.exit_reason.as_deref(),
            Some("killed"),
            "第 {round} 轮终态读数必须带 exit_reason（窗口内读到 None = 快照晚于摘表）：{status:?}"
        );
        assert!(
            wait_until(|| !pid_alive(pid), Duration::from_secs(5)),
            "第 {round} 轮停完不许有残留进程（pid={pid}）"
        );
    }
}

/// **顺序钉**（防回改）：`process.rs` 里终态快照必须写在摘运行表**之前**。
///
/// 行为钉（上面那枚）只有在满载并行时才偶尔红；这条是纯源码形状，任何时候跑都立刻红，
/// 专门防下一次"为了少写一行"把 `set_status` 挪回 `finish_running` 之后。
///
/// 为什么从 `fn monitor_loop(` 起算切片：`host.set_status(status.clone())` 在
/// `start_blocking` 里还有一处（running 快照），全局 `find` 会误认那一处而让钉子失效。
#[test]
fn terminal_snapshot_is_written_before_running_record_is_dropped() {
    let src = include_str!("process.rs");

    let monitor = src
        .find("fn monitor_loop(")
        .expect("process.rs 里必须有 monitor_loop（钉子失效 ⇒ 先重钉这条，别删）");
    let body = &src[monitor..];
    let finish = body
        .find("host.finish_running(&instance_id, &session_id)")
        .expect("monitor_loop 必须摘运行表：这句是 stop 等到的信号");
    let set = body[..finish]
        .rfind("host.set_status(status.clone())")
        .expect(
            "摘运行表之前必须先写终态快照 `host.set_status(status.clone())`：\
             摘表即 stop 醒来的信号，晚写一瞬 stop 就读到 stopping/None",
        );
    assert!(
        set < finish,
        "终态快照必须早于摘表（set={set}, finish={finish}）"
    );
    // 事件次序保持既有承诺：表已空才宣布终态 ⇒ emit_event 留在摘表之后（且仍在 monitor_loop 内）
    let fn_end = body
        .find("fn describe_exit_code(")
        .expect("monitor_loop 后面必须紧跟 describe_exit_code（切片边界）");
    assert!(
        body[finish..fn_end].contains("host.emit_event("),
        "monitor_loop 的 emit_event 必须留在摘表之后（表已空才宣布终态）"
    );

    // 同一形状的第二处：监视线程起不来时的清理路径（快照先落、再摘表）
    let cleanup = src
        .find("if let Err(err) = monitor {")
        .expect("process.rs 里必须有监视线程起不来时的清理分支");
    let tail = &src[cleanup..];
    let finish_cleanup = tail
        .find("host.finish_running(&cleanup_instance, &cleanup_session)")
        .expect("清理分支必须摘运行表");
    tail[..finish_cleanup]
        .rfind("host.set_status(failed)")
        .expect("清理分支同样要先把 failed 快照落进 last，再摘运行表");
}

#[test]
fn crash_exit_code_is_classified_as_crashed() {
    let app = TestDir::new("crash");
    let witness = TestDir::new("crash-witness");
    let (host, _events) = test_host(app.path());
    make_launch_instance(&host, "id-crash", "exit-code", witness.path()).unwrap();
    // 夹具从 env 读退出码：改清单里的 env
    {
        let mut instance = store::load_instance(&host.layout, "id-crash").unwrap();
        instance
            .executable
            .env
            .insert(EXIT_ENV.to_string(), "3".to_string());
        store::save_instance(&host.layout, &instance).unwrap();
    }

    let status = super::process::start_blocking(&host, "id-crash").unwrap();
    // 极短的进程可能在 start 返回前就已经退出：两种读数都合法
    assert!(matches!(
        status.state.as_str(),
        "running" | "exited" | "crashed"
    ));
    assert!(wait_until(
        || super::process::status(&host, "id-crash").state == "crashed",
        Duration::from_secs(20)
    ));
    let final_status = super::process::status(&host, "id-crash");
    assert_eq!(final_status.exit_code, Some(3));
    assert_eq!(final_status.exit_reason.as_deref(), Some("crash"));
    assert!(final_status.last_error.is_some(), "崩溃必须带人话解释");
}

/// 风险：自然退出只写清单、不发实例更新事件，前端库/详情/日志会一直停在启动前，
/// 直到窗口重新聚焦才对回来；跑一次普通退出必须同时收到终态与更新广播。
#[test]
fn natural_exit_emits_instance_updated_after_terminal_process() {
    let app = TestDir::new("natural-exit");
    let witness = TestDir::new("natural-exit-witness");
    let (host, events) = test_host(app.path());
    make_launch_instance(&host, "id-clean", "exit-code", witness.path()).unwrap();
    {
        let mut instance = store::load_instance(&host.layout, "id-clean").unwrap();
        instance
            .executable
            .env
            .insert(EXIT_ENV.to_string(), "0".to_string());
        store::save_instance(&host.layout, &instance).unwrap();
    }
    let _ = super::process::start_blocking(&host, "id-clean").unwrap();
    let updated_after_terminal = || {
        let sink = events.lock().unwrap_or_else(|e| e.into_inner());
        let Some(terminal) = sink.iter().rposition(|(event, payload)| {
            event == super::EVENT_PROCESS
                && payload["instanceId"] == "id-clean"
                && payload["status"]["state"] == "exited"
        }) else {
            return false;
        };
        sink.iter().skip(terminal + 1).any(|(event, payload)| {
            event == super::EVENT_INSTANCE
                && payload["instanceId"] == "id-clean"
                && payload["kind"] == "updated"
        })
    };
    assert!(
        wait_until(updated_after_terminal, Duration::from_secs(20)),
        "自然退出后必须在终态事件之后广播实例更新"
    );
    let instance = store::load_instance(&host.layout, "id-clean").unwrap();
    assert_eq!(instance.launch_count, 1);
    assert_eq!(
        instance.last_exit.as_ref().map(|exit| exit.reason.as_str()),
        Some("clean")
    );
}

/* ------------------------------- 实例复制 ------------------------------- */

/// 风险：「重新准备」对好实例也放行，会把玩家手工放进 overlay 的文件抹掉。
#[test]
fn repair_refuses_an_instance_that_is_not_incomplete() {
    let app = TestDir::new("repair-app");
    let source = TestDir::new("repair-src");
    let (host, _events) = test_host(app.path());
    host.layout.ensure_root().unwrap();
    std::fs::write(source.join("game.exe"), b"fake-exe").unwrap();
    approve_once(&host, source.path());
    let request = crate::engine::request::CreateInstanceRequest {
        name: "好好的实例".to_string(),
        source_root: source.path().to_string_lossy().to_string(),
        adapter_id: "test-adapter".to_string(),
        game_id: "test-game".to_string(),
        candidate_id: "c1".to_string(),
        isolation: "shared".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: "c1".to_string(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "game.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    let creation = crate::engine::instance::create_instance(&host, request, profile).unwrap();
    let id = creation.instance.instance.id.clone();
    let err = super::rollback::repair_incomplete(&host, &id, None).expect_err("ready 实例不许重修");
    assert_eq!(
        err.code,
        crate::core::error::ErrorCode::InstanceNotReady.as_str()
    );
    assert_eq!(
        store::load_instance(&host.layout, &id).unwrap().state,
        "ready",
        "拒绝时状态不许被改"
    );
}

#[test]
fn prune_trash_keeps_the_newest_twenty() {
    let app = TestDir::new("trash-app");
    let (host, _events) = test_host(app.path());
    host.layout.ensure_root().unwrap();
    let trash = host.layout.trash_dir();
    for index in 0..22u32 {
        let stamp = trash.join(format!("20261209T020{index:02}00.000"));
        std::fs::create_dir_all(stamp.join("instance")).unwrap();
    }
    crate::engine::instance::prune_trash(&host.layout);
    let left: Vec<String> = std::fs::read_dir(&trash)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(left.len(), 20, "回收目录只留最近 20 份");
    assert!(
        !left.iter().any(|name| name.contains("T020000")),
        "被删的必须是最旧的两份"
    );
}

#[test]
fn remove_instance_deletes_files_then_drops_registry_entry() {
    let app = TestDir::new("remove-app");
    let source = TestDir::new("remove-src");
    let (host, events) = test_host(app.path());
    host.layout.ensure_root().unwrap();
    std::fs::write(source.join("game.exe"), b"fake-exe").unwrap();
    approve_once(&host, source.path());

    let request = crate::engine::request::CreateInstanceRequest {
        name: "待删实例".to_string(),
        source_root: source.path().to_string_lossy().to_string(),
        adapter_id: "test-adapter".to_string(),
        game_id: "test-game".to_string(),
        candidate_id: "c1".to_string(),
        isolation: "shared".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: "c1".to_string(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "game.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    let creation = crate::engine::instance::create_instance(&host, request, profile).unwrap();
    let id = creation.instance.instance.id.clone();
    assert!(creation.task.is_none(), "shared 实例不产生复制任务");
    let root = host.layout.instance_root(&id).unwrap();
    assert!(root.is_dir());

    crate::engine::instance::remove_instance(&host, &id, true, false).unwrap();
    assert!(!root.exists(), "实例目录必须删掉");
    assert!(
        store::load_registry(&host.layout)
            .unwrap()
            .instances
            .is_empty(),
        "注册表条目必须摘掉"
    );
    let sink = events.lock().unwrap();
    assert!(
        sink.iter()
            .any(|(event, payload)| event == super::EVENT_INSTANCE && payload["kind"] == "removed"),
        "删除必须发 baka:launcher-instance(kind=removed)"
    );
}

#[test]
fn remove_instance_emits_scanning_stage_and_ends_at_full_progress() {
    // 风险：移除开头全量枚举实例树时不发阶段事件，任务行停在 0/0；
    // 阶段事件只换文案，不能把终态文件进度盖成非 100%。
    let app = TestDir::new("remove-stage-app");
    let source = TestDir::new("remove-stage-src");
    let (host, _events) = test_host(app.path());
    host.layout.ensure_root().unwrap();
    std::fs::write(source.join("game.exe"), b"fake-exe").unwrap();
    approve_once(&host, source.path());

    let request = crate::engine::request::CreateInstanceRequest {
        name: "待删实例".to_string(),
        source_root: source.path().to_string_lossy().to_string(),
        adapter_id: "test-adapter".to_string(),
        game_id: "test-game".to_string(),
        candidate_id: "c1".to_string(),
        isolation: "shared".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: "c1".to_string(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "game.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    let creation = crate::engine::instance::create_instance(&host, request, profile).unwrap();
    let id = creation.instance.instance.id.clone();

    let stages: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let progress: Arc<Mutex<Vec<(u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));
    let stage_cb = stages.clone();
    let progress_cb = progress.clone();
    crate::engine::instance::remove_instance_with_progress(
        &host,
        &id,
        true,
        false,
        Some(&|done, total| progress_cb.lock().unwrap().push((done, total))),
        Some(&|key, message| {
            stage_cb
                .lock()
                .unwrap()
                .push((key.to_string(), message.to_string()))
        }),
    )
    .unwrap();

    let stage_keys: Vec<String> = stages
        .lock()
        .unwrap()
        .iter()
        .map(|(key, _)| key.clone())
        .collect();
    assert!(
        stage_keys.contains(&"removeScanning".to_string()),
        "枚举阶段必须发出阶段事件：{stage_keys:?}"
    );
    let (done, total) = progress
        .lock()
        .unwrap()
        .last()
        .copied()
        .expect("删除过程必须报过文件进度");
    assert!(
        total > 0 && done == total,
        "终态进度必须是 100%：{done}/{total}"
    );
}

#[test]
fn copy_instance_task_completes_and_marks_ready() {
    let app = TestDir::new("copy-app");
    let source = TestDir::new("copy-src");
    let (host, _events) = test_host(app.path());
    host.layout.ensure_root().unwrap();
    std::fs::create_dir_all(source.join("sub")).unwrap();
    std::fs::write(source.join("game.exe"), b"fake-exe-bytes").unwrap();
    std::fs::write(source.join("sub").join("data.bin"), vec![7u8; 2048]).unwrap();
    std::fs::write(source.join("run.log"), b"skip me").unwrap();
    approve_once(&host, source.path());

    let request = crate::engine::request::CreateInstanceRequest {
        name: "复制实例".to_string(),
        source_root: source.path().to_string_lossy().to_string(),
        adapter_id: "test-adapter".to_string(),
        game_id: "test-game".to_string(),
        candidate_id: "c1".to_string(),
        isolation: "copy".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: "c1".to_string(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "game.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    let creation = crate::engine::instance::create_instance(&host, request, profile).unwrap();
    let task = creation.task.expect("copy 实例必须返回任务");
    assert_eq!(task.kind, "instance-copy");
    let id = creation.instance.instance.id.clone();

    let task_id = task.id.clone();
    assert!(
        wait_until(
            || {
                super::tasks::list(&host)
                    .into_iter()
                    .any(|current| current.id == task_id && current.state == "succeeded")
            },
            Duration::from_secs(20)
        ),
        "复制任务必须在时限内成功（当前：{:?}）",
        super::tasks::list(&host)
    );
    let instance = store::load_instance(&host.layout, &id).unwrap();
    assert_eq!(instance.state, "ready");
    let game = host.layout.game_dir(&id).unwrap();
    assert!(game.join("game.exe").exists());
    assert!(game.join("sub").join("data.bin").exists());
    assert!(!game.join("run.log").exists(), "*.log 默认跳过");
}

/* ---------------------------- 真实语料冒烟 ---------------------------- */

#[test]
#[ignore = "真实语料读盘基准：需设置 BAKA_SMOKE_GAME"]
fn perf_real_eratw_manifest() {
    let Ok(dir) = std::env::var("BAKA_SMOKE_GAME") else {
        return;
    };
    let game = PathBuf::from(dir);
    let start = Instant::now();
    let manifest = Manifest::build(&game).expect("建清单");
    eprintln!(
        "清单：{} 文件，{:.1} MB，耗时 {} ms",
        manifest.files.len(),
        manifest.files.iter().map(|f| f.size).sum::<u64>() as f64 / 1_048_576.0,
        start.elapsed().as_millis()
    );
    let start = Instant::now();
    let (findings, cache) = manifest.verify_with_cache(&game, None).expect("首次校验");
    eprintln!(
        "冷校验：{} 项差异，耗时 {} ms",
        findings.len(),
        start.elapsed().as_millis()
    );
    let start = Instant::now();
    let (findings, _) = manifest
        .verify_with_cache(&game, Some(&cache))
        .expect("热校验");
    eprintln!(
        "热校验：{} 项差异，耗时 {} ms",
        findings.len(),
        start.elapsed().as_millis()
    );
}

/// overlay 物化基准：`linked` 走硬链接，跨卷才回退 `copied`。
fn overlay_perf(count: usize, tag: &str) {
    let app = TestDir::new(tag);
    let base = TestDir::new(&format!("{tag}-base"));
    for i in 0..count {
        let dir = base.join(&format!("d{}", i % 50));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(&format!("f{i}.ERB")), b"print 1").unwrap();
    }
    let layout = LauncherLayout::new(app.path());
    layout.ensure_root().unwrap();
    let start = Instant::now();
    let report = super::overlay::materialize(&layout, "perf", base.path()).expect("物化");
    eprintln!(
        "{count} 文件：linked={} copied={} 耗时 {} ms",
        report.linked,
        report.copied,
        start.elapsed().as_millis()
    );
    assert_eq!(report.linked + report.copied, count as u64);
}

#[test]
#[ignore = "性能基准：5000 文件 overlay 物化"]
fn perf_overlay_materialize_5000_files() {
    overlay_perf(5000, "overlay-perf");
}

#[test]
#[ignore = "性能基准：16000 文件 overlay 物化（对真实语料量级）"]
fn perf_overlay_materialize_16000_files() {
    overlay_perf(16_000, "overlay-perf-16k");
}

/// 真机冒烟（默认忽略）：`BAKA_SMOKE_GAME` 指向 eraTW 根目录。
///
/// 走与 UI 相同的宿主路径：授权源根 → 探测候选 → 建共享实例 → 写信任 → 启动 → 停止。
/// 不经过原生对话框；信任记录由测试直接落盘（对话框那一层只能由人确认）。
#[test]
#[ignore = "真实语料冒烟：需设置 BAKA_SMOKE_GAME"]
fn smoke_real_eratw_launch() {
    let Ok(dir) = std::env::var("BAKA_SMOKE_GAME") else {
        eprintln!("跳过：未设置 BAKA_SMOKE_GAME");
        return;
    };
    let game = PathBuf::from(&dir);
    assert!(game.is_dir(), "语料目录不存在：{dir}");

    let app = TestDir::new("smoke");
    let (host, events) = test_host(app.path());
    store::approve_source_root(&host.layout, &game, "2026-12-07T00:00:00Z").unwrap();
    let source_before = Manifest::build(&game).expect("建源目录清单");

    let candidates = crate::games::era::probe_candidates(&dir).expect("探测失败");
    assert!(!candidates.is_empty(), "根层没有 Emuera*.exe");
    let candidate = &candidates[0];
    eprintln!(
        "候选：{}（推荐={}）",
        candidate.relative_path, candidate.recommended
    );

    let request = crate::engine::request::CreateInstanceRequest {
        name: "eratw-smoke".to_string(),
        source_root: dir.clone(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: candidate.id.clone(),
        isolation: "overlay".to_string(),
        include_saves: false,
        // 定义驱动后 UI 会把 `runtime.default` 传下来：真实语料必须能走驱动层起。
        runtime_id: Some("emuera".to_string()),
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: candidate.id.clone(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: candidate.relative_path.clone(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: vec![serde_json::json!({
            "id": "saves",
            "label": "sav",
            "relativePath": "sav",
            "format": "emuera",
            "writableInShared": false
        })],
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };

    let created =
        crate::engine::instance::create_instance(&host, request, profile).expect("建实例失败");
    let id = created.instance.instance.id.clone();
    assert!(created.task.is_some(), "overlay 创建必须返回后台任务");
    assert!(
        wait_until(
            || store::load_instance(&host.layout, &id)
                .map(|item| item.state == "ready")
                .unwrap_or(false),
            Duration::from_secs(600)
        ),
        "overlay 创建超时"
    );

    let instance = store::load_instance(&host.layout, &id).unwrap();
    assert_eq!(instance.isolation, "overlay");
    let root = instance.game_root(&host.layout).unwrap();
    let target = super::process::resolve_executable(&instance, &root).unwrap();
    let digest = trust::sha256_file(&target).unwrap();
    let mut instance = instance;
    instance.executable_trust = Some(trust::make_auto_trust(&digest, "2026-12-07T00:00:00Z"));
    store::save_instance(&host.layout, &instance).unwrap();

    let started = super::process::start_blocking(&host, &id).expect("启动失败");
    assert_eq!(started.state, "running", "{started:?}");
    std::thread::sleep(Duration::from_secs(4));
    let status = super::process::status(&host, &id);
    eprintln!(
        "运行读数：{} pid={:?} elapsed={}ms",
        status.state, status.pid, status.elapsed_ms
    );
    assert_eq!(status.state, "running", "{status:?}");

    let stopped = super::process::stop_blocking(&host, &id, false, Some(5000)).expect("停止失败");
    eprintln!(
        "停止读数：{} reason={:?}",
        stopped.state, stopped.exit_reason
    );
    assert!(!host.running_map().contains_key(&id), "进程表没有清空");
    let findings = source_before.verify(&game).expect("校验源目录");
    assert!(findings.is_empty(), "源目录被写：{findings:?}");
    eprintln!("事件条数：{}", events.lock().unwrap().len());
}

/// 真机 EraUma 全链冒烟（默认忽略）：需要 `BAKA_SMOKE_MEGA_HELPER_PKG`（签名助手包 ZIP）、
/// 真实网络（MEGA 游戏/资源 + GitHub Release 运行时包）以及桌面会话。
///
/// 判据全是盘上事实：7z 解密解包 + 资源合并进 `game/res`、运行时从官方 Release 验签安装、
/// 启动后引擎把 `ere.config.json` 只写进 overlay、基座清单逐条不变、存档根落在实例隔离区。
#[test]
#[ignore = "真实 EraUma 全链冒烟：需 BAKA_SMOKE_MEGA_HELPER_PKG 与真实网络"]
fn smoke_real_erauma_install_and_launch() {
    let Ok(helper_pkg) = std::env::var("BAKA_SMOKE_MEGA_HELPER_PKG") else {
        eprintln!("跳过：未设置 BAKA_SMOKE_MEGA_HELPER_PKG");
        return;
    };
    let app = TestDir::new("smoke-erauma");
    let (host, _events) = test_host(app.path());
    host.layout.ensure_root().unwrap();

    // 1. 安装签名 MEGA 助手：真实来源条目只通过助手取 MEGA 内容。
    let status = super::source::install_helper(&host.layout, Path::new(&helper_pkg))
        .expect("安装签名 MEGA 助手");
    assert!(
        status
            .helpers
            .iter()
            .any(|helper| helper.id == "mega" && helper.available),
        "MEGA 助手未就绪：{status:?}"
    );

    // 2. 用在线清单条目原样安装：游戏包（加密 7z）+ 资源包（ZIP）+ 运行时（官方 Release）。
    let entry = super::catalog::erauma_entries()
        .into_iter()
        .find(|item| item.id == "erauma")
        .expect("内置 EraUma 条目");
    let def = host.games.definition("erauma").expect("erauma 定义");
    let request = crate::engine::request::CreateInstanceRequest {
        name: String::new(),
        source_root: String::new(),
        adapter_id: "erauma".to_string(),
        game_id: "erauma".to_string(),
        candidate_id: "erauma".to_string(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: Some(def.runtime_id.clone()),
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: "erauma".to_string(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: def.save_roots.clone(),
        content_roots: def.content_roots.clone(),
        warnings: Vec::new(),
    };
    let task = super::tasks::enqueue_install(&host, entry, request, profile, "stable".to_string());

    let dump_tasks = || {
        for item in super::tasks::list(&host) {
            eprintln!(
                "任务 {} kind={} state={} progress={:?} error={:?}",
                item.id, item.kind, item.state, item.progress, item.error
            );
        }
    };
    let deadline = Instant::now() + Duration::from_secs(1800);
    let mut last_log = Instant::now() - Duration::from_secs(30);
    let ready = loop {
        let registry = store::load_registry(&host.layout).unwrap_or_default();
        if registry
            .instances
            .first()
            .map(|entry| entry.state == "ready")
            .unwrap_or(false)
        {
            break true;
        }
        // 安装任务失败时立刻收口，不再空等到超时。
        if super::tasks::list(&host)
            .iter()
            .any(|item| item.id == task.id && item.state == "failed")
        {
            break false;
        }
        if Instant::now() >= deadline {
            break false;
        }
        if last_log.elapsed() >= Duration::from_secs(30) {
            dump_tasks();
            last_log = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    if !ready {
        dump_tasks();
        if let Ok(entries) = std::fs::read_dir(host.layout.install_root()) {
            for entry in entries.flatten() {
                eprintln!("安装暂存残留：{}", entry.path().display());
                if let Ok(inner) = std::fs::read_dir(entry.path()) {
                    for child in inner.flatten() {
                        eprintln!("  {}", child.file_name().to_string_lossy());
                    }
                }
            }
        }
    }
    assert!(ready, "EraUma 安装没有把实例推进到 ready");

    let registry = store::load_registry(&host.layout).unwrap();
    let instance = store::load_instance(&host.layout, &registry.instances[0].id).unwrap();
    let root = instance.game_root(&host.layout).unwrap();
    let game = root.join("game");
    assert!(game.join("ere").join("main.js").is_file());
    assert!(game.join("ere").join("era-electron.js").is_file());
    assert!(game.join("csv").is_dir());
    assert!(game.join("res").join("audio").join("audio.csv").is_file());
    assert!(
        !game.join("res").join("res").exists(),
        "资源包多套了一层 res"
    );

    let runtime = super::runtime::package::probe(&host.layout, "era-electron", "5.1.0")
        .expect("官方运行时包必须已安装");
    assert!(runtime.available, "{runtime:?}");
    assert_eq!(runtime.signer, "baka-launcher-official");

    let base_id = instance.base_id.clone().expect("overlay 实例必须有基座");
    let base_files = host.layout.base_files_dir("erauma", &base_id).unwrap();
    let before = Manifest::build(&base_files).expect("建基座清单");

    // 3. 启动：驱动 cwd 是实例 overlay 根，引擎读 game/ 并只写实例自己的副本。
    let started = super::process::start_blocking(&host, &instance.id).expect("启动 EraUma");
    assert_eq!(started.state, "running", "{started:?}");
    let overlay_ready = wait_until(
        || {
            super::process::status(&host, &instance.id).state == "running"
                && game.join("ere.config.json").is_file()
        },
        Duration::from_secs(120),
    );
    let status = super::process::status(&host, &instance.id);
    assert!(
        overlay_ready,
        "引擎没有在 overlay 里写出 ere.config.json：{status:?}"
    );
    std::thread::sleep(Duration::from_secs(5));
    let status = super::process::status(&host, &instance.id);
    assert_eq!(status.state, "running", "启动后进程提前退出：{status:?}");

    let user_data = host
        .layout
        .instance_root(&instance.id)
        .unwrap()
        .join("compiled")
        .join("era-electron-userdata");
    let config =
        std::fs::read_to_string(user_data.join("config.json")).expect("隔离 userData 配置");
    let config: Value = serde_json::from_str(&config).expect("userData 配置必须是 JSON");
    assert_eq!(
        config.get("update-game").and_then(Value::as_bool),
        Some(false),
        "游戏内更新必须被关闭：{config}"
    );
    assert!(game.join("sav").is_dir(), "存档根必须落在实例隔离区内");

    let stopped =
        super::process::stop_blocking(&host, &instance.id, false, Some(5000)).expect("停止 EraUma");
    eprintln!(
        "停止读数：{} reason={:?}",
        stopped.state, stopped.exit_reason
    );
    assert!(!host.running_map().contains_key(&instance.id));

    let findings = before.verify(&base_files).expect("校验基座");
    assert!(findings.is_empty(), "基座被写：{findings:?}");
    assert!(
        !base_files.join("game").join("ere.config.json").exists(),
        "ere.config.json 被写穿到基座"
    );
}

/// 真机内容包 E2E（默认忽略）：`BAKA_SMOKE_GAME` 指向 eraTW 根目录。
///
/// 判据全是**盘上事实**：装包只动 overlay、源目录清单逐条不变、停用/启用可逆、卸载后干净。
/// 走与 UI 相同的宿主命令路径（探测 → 建 overlay 实例 → 预检 → 应用 → 启停 → 停用 → 卸载）。
#[test]
#[ignore = "真实语料 E2E：需设置 BAKA_SMOKE_GAME"]
fn smoke_real_eratw_content_pack() {
    use std::io::Write;

    let Ok(dir) = std::env::var("BAKA_SMOKE_GAME") else {
        eprintln!("跳过：未设置 BAKA_SMOKE_GAME");
        return;
    };
    let source = PathBuf::from(&dir);
    assert!(source.is_dir(), "语料目录不存在：{dir}");
    assert!(
        !source.join("ERB").join("BAKA_SMOKE.ERB").exists(),
        "源目录里已有同名文件，这只包不适合做冒烟"
    );

    let app = TestDir::new("smoke-pack");
    let (host, _events) = test_host(app.path());
    store::approve_source_root(&host.layout, &source, "2026-12-09T00:00:00Z").unwrap();
    let before = Manifest::build(&source).expect("建源目录清单");

    // 1. 建 overlay 实例：内容根与 `src/lib/era.ts` 的 eraProfile 一致
    let candidates = crate::games::era::probe_candidates(&dir).expect("探测失败");
    let candidate = candidates.first().expect("根层没有 Emuera*.exe").clone();
    let content_root = |id: &str, relative: &str| {
        serde_json::json!({
            "id": id,
            "label": id,
            "relativePath": relative,
            "accepts": ["script", "mod", "patch", "data", "resource", "plugin"],
            "writableInShared": false
        })
    };
    let request = crate::engine::request::CreateInstanceRequest {
        name: "eratw-pack".to_string(),
        source_root: dir.clone(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: candidate.id.clone(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: candidate.id.clone(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: candidate.relative_path.clone(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: vec![serde_json::json!({
            "id": "saves",
            "label": "sav",
            "relativePath": "sav",
            "format": "emuera",
            "writableInShared": false
        })],
        content_roots: vec![content_root("erb", "ERB"), content_root("csv", "CSV")],
        warnings: Vec::new(),
    };
    let created =
        crate::engine::instance::create_instance(&host, request, profile).expect("建实例失败");
    let id = created.instance.instance.id.clone();
    assert!(
        wait_until(
            || store::load_instance(&host.layout, &id)
                .map(|item| item.state == "ready")
                .unwrap_or(false),
            Duration::from_secs(600)
        ),
        "overlay 创建超时"
    );

    // 2. 造包：`pack.json` 清单口径与载荷条目名 = `{rootId}/{path}`
    let payload: [(&str, &[u8]); 2] = [
        ("erb/BAKA_SMOKE.ERB", b"PRINTL BAKA-SMOKE\n"),
        ("erb/sub/BAKA_SMOKE_2.ERB", b"PRINTL BAKA-SMOKE-2\n"),
    ];
    let files: Vec<Value> = payload
        .iter()
        .map(|(name, bytes)| {
            let path = name.strip_prefix("erb/").expect("载荷条目名");
            serde_json::json!({
                "rootId": "erb",
                "path": path,
                "sha256": trust::sha256_bytes(bytes),
                "size": bytes.len(),
            })
        })
        .collect();
    let manifest = serde_json::json!({
        "schemaVersion": 1,
        "id": "baka.smoke",
        "name": "冒烟测试包",
        "version": "1.0.0",
        "kind": "script",
        "gameId": "eratw",
        "files": files,
        "loadOrder": 0,
        "description": "真实语料 E2E",
    });
    let archive = app.join("baka-smoke-pack.zip");
    {
        let file = std::fs::File::create(&archive).expect("建 ZIP");
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("pack.json", options).expect("清单条目");
        writer
            .write_all(&serde_json::to_vec_pretty(&manifest).expect("序列化清单"))
            .expect("写清单");
        for (name, bytes) in payload {
            writer.start_file(name, options).expect("载荷条目");
            writer.write_all(bytes).expect("写载荷");
        }
        writer.finish().expect("收尾");
    }

    // 3. 预检 → 应用：新鲜 overlay 不应与基座冲突
    let plan = super::content::plan(&host, &id, &archive.to_string_lossy(), None).expect("预检");
    assert_eq!(plan.manifest.files.len(), 2, "{plan:?}");
    assert!(
        plan.conflicts.is_empty(),
        "新鲜实例不该有冲突：{:?}",
        plan.conflicts
    );
    let applied = super::content::apply(&host, &plan.plan_id, None).expect("应用失败");
    assert_eq!(applied.state, "succeeded", "{applied:?}");

    let root = store::load_instance(&host.layout, &id)
        .unwrap()
        .game_root(&host.layout)
        .unwrap();
    assert_eq!(
        std::fs::read(root.join("ERB").join("BAKA_SMOKE.ERB")).expect("overlay 落盘"),
        b"PRINTL BAKA-SMOKE\n"
    );
    assert!(root
        .join("ERB")
        .join("sub")
        .join("BAKA_SMOKE_2.ERB")
        .is_file());
    assert!(
        !source.join("ERB").join("BAKA_SMOKE.ERB").exists(),
        "内容包写穿了基座"
    );
    let packs = super::content::list(&host, &id).expect("列内容包");
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0].manifest.id, "baka.smoke");
    assert!(packs[0].enabled);
    eprintln!("内容包状态：{}", packs[0].status);

    // 4. 启停：装包后的实例必须仍能起
    let instance = store::load_instance(&host.layout, &id).unwrap();
    let target = super::process::resolve_executable(&instance, &root).unwrap();
    let digest = trust::sha256_file(&target).unwrap();
    let mut instance = instance;
    instance.executable_trust = Some(trust::make_auto_trust(&digest, "2026-12-09T00:00:00Z"));
    store::save_instance(&host.layout, &instance).unwrap();
    let started = super::process::start_blocking(&host, &id).expect("启动失败");
    assert_eq!(started.state, "running", "{started:?}");
    std::thread::sleep(Duration::from_secs(4));
    let stopped = super::process::stop_blocking(&host, &id, false, Some(5000)).expect("停止失败");
    eprintln!(
        "停止读数：{} reason={:?}",
        stopped.state, stopped.exit_reason
    );
    assert!(!host.running_map().contains_key(&id), "进程表没有清空");

    // 5. 停用 / 启用：撤下与重放都必须可逆，且不碰基座
    let disabled = super::content::set_enabled(&host, &id, "baka.smoke", false).expect("停用");
    assert_eq!(disabled.state, "succeeded", "{disabled:?}");
    assert!(
        !root.join("ERB").join("BAKA_SMOKE.ERB").exists(),
        "停用后文件必须撤下"
    );
    let enabled = super::content::set_enabled(&host, &id, "baka.smoke", true).expect("启用");
    assert_eq!(enabled.state, "succeeded", "{enabled:?}");
    assert_eq!(
        std::fs::read(root.join("ERB").join("BAKA_SMOKE.ERB")).expect("重放"),
        b"PRINTL BAKA-SMOKE\n"
    );

    // 6. 卸载：文件、包目录、ownership 全清
    let removed = super::content::uninstall(&host, &id, "baka.smoke", None).expect("卸载失败");
    assert_eq!(removed.state, "succeeded", "{removed:?}");
    assert!(
        !root.join("ERB").join("BAKA_SMOKE.ERB").exists(),
        "卸载残留"
    );
    assert!(!root
        .join("ERB")
        .join("sub")
        .join("BAKA_SMOKE_2.ERB")
        .exists());
    assert!(
        super::content::list(&host, &id)
            .expect("列内容包")
            .is_empty(),
        "包记录未清"
    );

    // 7. 源目录逐条不变（清单逐文件比对，含 size 与 BLAKE3）
    let after = Manifest::build(&source).expect("重建源目录清单");
    assert_eq!(before.files, after.files, "源目录被写坏了");
    eprintln!("源目录 {} 文件，E2E 全绿", after.files.len());
}

/// 风险：进度上报只写进度、不写状态，界面显示「排队中 6%」。
#[test]
fn progress_report_moves_queued_task_to_running() {
    let dir = TestDir::new("task-state-running");
    let (host, _events) = test_host(dir.path());
    let (task, _cancel) = super::tasks::enqueue(&host, Some("inst-1"), "workshop-install");
    assert_eq!(task.state, "queued");

    let mut dto = task.clone();
    dto.state = "running".to_string();
    dto.started_at = Some(super::iso_now());
    super::tasks::report_progress(&host, &mut dto, 0, 3, "正在安装");

    let listed = super::tasks::list(&host);
    let found = listed.iter().find(|item| item.id == task.id).unwrap();
    assert_eq!(found.state, "running", "报了进度就说明在跑，别再显示排队中");
}

/// 风险：取消之后 worker 又报一次进度，把 cancelled 盖回 running。
#[test]
fn cancelled_task_is_not_pushed_back_to_running() {
    let dir = TestDir::new("task-state-cancelled");
    let (host, _events) = test_host(dir.path());
    let (task, cancel) = super::tasks::enqueue(&host, Some("inst-1"), "workshop-install");
    cancel.store(true, std::sync::atomic::Ordering::SeqCst);

    let mut dto = task.clone();
    dto.state = "running".to_string();
    super::tasks::cancel_task(&host, dto.clone(), "已取消");
    super::tasks::report_progress(&host, &mut dto, 1, 3, "收尾");

    let listed = super::tasks::list(&host);
    let found = listed.iter().find(|item| item.id == task.id).unwrap();
    assert_eq!(found.state, "cancelled");
}

/// 风险：进度事件不合并，密集检查点把 IPC 与 React 渲染一起打满。
#[test]
fn progress_events_are_throttled_to_10hz() {
    let dir = TestDir::new("throttle");
    let (host, events) = test_host(dir.path());
    let mut handle = super::tasks::begin(&host, Some("inst-throttle"), "content-install");
    let id = handle.dto.id.clone();

    let count = |events: &Arc<Mutex<Vec<(String, Value)>>>| -> usize {
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|(event, payload)| event == super::EVENT_TASK && payload["task"]["id"] == id)
            .count()
    };

    for done in 0..50 {
        super::tasks::report_progress(&host, &mut handle.dto, done, 50, "写入中");
    }
    let burst = count(&events);
    assert!(burst <= 3, "50 次进度只该广播几次，实际 {burst}");

    // 合并不能把进度彻底吞掉：过了合并窗口必须再发一次。
    std::thread::sleep(Duration::from_millis(130));
    super::tasks::report_progress(&host, &mut handle.dto, 50, 50, "完成");
    assert!(count(&events) > burst, "过了合并窗口仍不广播，进度条会卡住");
}

fn zip_with_game() -> Vec<u8> {
    use std::io::Write;
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("eraTW/Emuera_LazyLoadingV3.0_x64.exe", options)
            .unwrap();
        zip.write_all(b"fake exe").unwrap();
        zip.add_directory("eraTW/sav/", options).unwrap();
        zip.start_file("eraTW/sav/keep.sav", options).unwrap();
        zip.write_all(b"sav").unwrap();
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

fn serve_zip(listener: std::net::TcpListener, bytes: Vec<u8>) {
    use std::io::{Read, Write};
    let (mut socket, _) = listener.accept().unwrap();
    let mut buffer = [0u8; 4096];
    let _ = socket.read(&mut buffer);
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    socket.write_all(header.as_bytes()).unwrap();
    socket.write_all(&bytes).unwrap();
}

/// 按顺序服务多个包：多部件安装会排着队来取。
fn serve_zips(listener: std::net::TcpListener, payloads: Vec<Vec<u8>>) {
    use std::io::{Read, Write};
    for bytes in payloads {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 4096];
        let _ = socket.read(&mut buffer);
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        );
        socket.write_all(header.as_bytes()).unwrap();
        socket.write_all(&bytes).unwrap();
    }
}

fn zip_with_assets() -> Vec<u8> {
    use std::io::Write;
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        // 真实素材仓归档的形状：单层 repo-sha 包装 + 多顶层目录；其中
        // `As06MARK-IV/TEST.ERB` 是上游真实存在的测试脚本，不能把整包当成游戏根。
        zip.start_file("eratw-resources-309aee/BGI.csv", options)
            .unwrap();
        zip.write_all(b"name,path").unwrap();
        zip.start_file("eratw-resources-309aee/00/bg.webp", options)
            .unwrap();
        zip.write_all(b"webp").unwrap();
        zip.start_file("eratw-resources-309aee/As06MARK-IV/TEST.ERB", options)
            .unwrap();
        zip.write_all(b"@TEST").unwrap();
        zip.start_file(
            "eratw-resources-309aee/As06MARK-IV/SCOM/SCOM_26_66.webp",
            options,
        )
        .unwrap();
        zip.write_all(b"webp").unwrap();
        zip.start_file("eratw-resources-309aee/背景图/BGI.csv", options)
            .unwrap();
        zip.write_all("通用浴室_0_0,通用/通用浴室_昼.webp".as_bytes())
            .unwrap();
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

#[test]
fn catalog_install_downloads_and_creates_ready_instance() {
    use sha1::{Digest, Sha1};

    let dir = TestDir::new("catalog-install");
    let app_data = dir.join("appdata");
    std::fs::create_dir_all(&app_data).unwrap();
    let (host, _events) = test_host(&app_data);
    host.layout.ensure_root().unwrap();

    let zip = zip_with_game();
    let mut hasher = Sha1::new();
    hasher.update(&zip);
    let sha1 = format!("{:x}", hasher.finalize());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let served = zip.clone();
    let server = std::thread::spawn(move || serve_zip(listener, served));

    let entry = super::catalog::CatalogEntryDto {
        id: "eratw".to_string(),
        name: "eraThe World".to_string(),
        version: None,
        author: None,
        description: String::new(),
        file_name: Some("eraTheWorld.zip".to_string()),
        size: Some("1 KB".to_string()),
        updated_at: None,
        download_url: Some(format!("http://{addr}/eraTheWorld.zip")),
        sha1: Some(sha1),
        commit_url: None,
        parts: Vec::new(),
        sources: Vec::new(),
        game_id: None,
        lang: None,
        dev: None,
        flags: Vec::new(),
        dead_reason: None,
    };
    let request = crate::engine::request::CreateInstanceRequest {
        name: String::new(),
        source_root: String::new(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: "eratw".to_string(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: "eratw".to_string(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "Emuera_LazyLoadingV3.0_x64.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: vec![serde_json::json!({
            "id": "saves",
            "label": "sav",
            "relativePath": "sav",
            "format": "emuera",
            "writableInShared": false
        })],
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };

    let task = super::tasks::enqueue_install(&host, entry, request, profile, "stable".to_string());
    assert_eq!(task.kind, "install");
    assert_eq!(task.instance_id, None);

    let ready = wait_until(
        || {
            let registry = store::load_registry(&host.layout).unwrap_or_default();
            registry
                .instances
                .first()
                .map(|entry| entry.state == "ready")
                .unwrap_or(false)
        },
        Duration::from_secs(20),
    );
    server.join().unwrap();
    assert!(ready, "下载安装没有把实例推进到 ready");

    let registry = store::load_registry(&host.layout).unwrap();
    assert_eq!(registry.instances.len(), 1);
    let instance = store::load_instance(&host.layout, &registry.instances[0].id).unwrap();
    assert_eq!(instance.name, "eraThe World");
    assert_eq!(
        instance.executable.relative_path,
        "Emuera_LazyLoadingV3.0_x64.exe"
    );
    let root = instance.game_root(&host.layout).unwrap();
    assert_eq!(
        std::fs::read(root.join("Emuera_LazyLoadingV3.0_x64.exe")).unwrap(),
        b"fake exe"
    );

    // overlay 成功后安装暂存必须消失，不能把 88 MB 包留在 launcher/install 下。
    let settled = wait_until(
        || {
            std::fs::read_dir(host.layout.install_root())
                .unwrap()
                .next()
                .is_none()
        },
        Duration::from_secs(5),
    );
    assert!(settled, "安装暂存没有被清理");
}

// 风险：画蛇添足是"代码 + 素材"两个包，部件顺序或落点错了会装出能启动但没立绘的实例，
// 而任务照样报成功。
#[test]
fn multi_part_install_merges_assets_into_resources() {
    let dir = TestDir::new("catalog-install-parts");
    let app_data = dir.join("appdata");
    std::fs::create_dir_all(&app_data).unwrap();
    let (host, _events) = test_host(&app_data);
    host.layout.ensure_root().unwrap();

    let code_zip = zip_with_game();
    let assets_zip = zip_with_assets();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || serve_zips(listener, vec![code_zip, assets_zip]));

    let entry = super::catalog::CatalogEntryDto {
        id: "eratw-snake-lite".to_string(),
        name: "eraTW 画蛇添足".to_string(),
        version: Some("蛇版 · 轻量立绘".to_string()),
        author: None,
        description: String::new(),
        file_name: None,
        size: Some("2 个包".to_string()),
        updated_at: None,
        download_url: None,
        sha1: None,
        commit_url: None,
        sources: Vec::new(),
        game_id: None,
        parts: vec![
            super::catalog::CatalogPartDto {
                url: format!("http://{addr}/code.zip"),
                sha1: None,
                into: None,
                label: Some("代码".to_string()),
            },
            super::catalog::CatalogPartDto {
                url: format!("http://{addr}/assets.zip"),
                sha1: None,
                into: Some("resources".to_string()),
                label: Some("BGI 立绘".to_string()),
            },
        ],
        lang: None,
        dev: None,
        flags: Vec::new(),
        dead_reason: None,
    };
    let request = crate::engine::request::CreateInstanceRequest {
        name: String::new(),
        source_root: String::new(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: "eratw".to_string(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: "eratw".to_string(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "Emuera_LazyLoadingV3.0_x64.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };

    super::tasks::enqueue_install(&host, entry, request, profile, "stable".to_string());

    let ready = wait_until(
        || {
            let registry = store::load_registry(&host.layout).unwrap_or_default();
            registry
                .instances
                .first()
                .map(|entry| entry.state == "ready")
                .unwrap_or(false)
        },
        Duration::from_secs(20),
    );
    server.join().unwrap();
    assert!(ready, "多部件安装没有把实例推进到 ready");

    let registry = store::load_registry(&host.layout).unwrap();
    let instance = store::load_instance(&host.layout, &registry.instances[0].id).unwrap();
    let root = instance.game_root(&host.layout).unwrap();
    assert!(root.join("Emuera_LazyLoadingV3.0_x64.exe").is_file());
    // 素材必须落在 `resources/` 下，且不能再套一层资源库名。
    assert!(root.join("resources").join("BGI.csv").is_file());
    assert!(root.join("resources").join("00").join("bg.webp").is_file());
    assert!(!root.join("assets").exists());
    // 素材树里的 `.erb` 不是游戏根信号：整棵素材树必须原样并进 `resources/`，
    // 不能被“找游戏根”启发式裁成 As06MARK-IV 一个目录、还剥掉它自己的目录层。
    assert!(root
        .join("resources")
        .join("As06MARK-IV")
        .join("TEST.ERB")
        .is_file());
    assert!(root
        .join("resources")
        .join("As06MARK-IV")
        .join("SCOM")
        .join("SCOM_26_66.webp")
        .is_file());
    assert!(root
        .join("resources")
        .join("背景图")
        .join("BGI.csv")
        .is_file());
    assert!(!root.join("resources").join("TEST.ERB").exists());

    let settled = wait_until(
        || {
            std::fs::read_dir(host.layout.install_root())
                .unwrap()
                .next()
                .is_none()
        },
        Duration::from_secs(5),
    );
    assert!(settled, "安装暂存没有被清理");
}

/// 风险：清单 v10 的 `sources[]` 没接进安装流水线（或素材包落错目录），
/// 网盘/MEGA 条目会下载成功却装出半截游戏。
#[test]
fn install_from_sources_merges_and_commits() {
    let app = TestDir::new("sources-install");
    let (host, _events) = test_host(app.path());
    host.layout.ensure_root().unwrap();

    let code_zip = zip_with_game();
    let assets_zip = zip_with_assets();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || serve_zips(listener, vec![code_zip, assets_zip]));

    let source = |id: &str, path: &str, into: Option<&str>| crate::core::source::SourceRef {
        schema_version: crate::core::source::SOURCE_SCHEMA_VERSION,
        id: id.to_string(),
        kind: crate::core::source::SourceKind::Http,
        provider: "http".to_string(),
        url: format!("http://{addr}/{path}"),
        passcode: None,
        file_id: None,
        sha1: None,
        into: into.map(str::to_string),
        label: None,
        size: None,
    };
    let entry = super::catalog::CatalogEntryDto {
        id: "sources-lite".to_string(),
        name: "来源测试包".to_string(),
        version: None,
        author: None,
        description: String::new(),
        file_name: None,
        size: None,
        updated_at: None,
        download_url: None,
        sha1: None,
        commit_url: None,
        parts: Vec::new(),
        sources: vec![
            source("code", "code.zip", None),
            source("assets", "assets.zip", Some("resources")),
        ],
        game_id: None,
        lang: None,
        dev: None,
        flags: Vec::new(),
        dead_reason: None,
    };
    let request = crate::engine::request::CreateInstanceRequest {
        name: String::new(),
        source_root: String::new(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: "eratw".to_string(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: "eratw".to_string(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "Emuera_LazyLoadingV3.0_x64.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };

    super::tasks::enqueue_install(&host, entry, request, profile, "stable".to_string());
    let ready = wait_until(
        || {
            let registry = store::load_registry(&host.layout).unwrap_or_default();
            registry
                .instances
                .first()
                .map(|entry| entry.state == "ready")
                .unwrap_or(false)
        },
        Duration::from_secs(20),
    );
    server.join().unwrap();
    assert!(ready, "sources 安装没有把实例推进到 ready");

    let registry = store::load_registry(&host.layout).unwrap();
    let instance = store::load_instance(&host.layout, &registry.instances[0].id).unwrap();
    let root = instance.game_root(&host.layout).unwrap();
    assert!(root.join("Emuera_LazyLoadingV3.0_x64.exe").is_file());
    assert!(root.join("resources").join("BGI.csv").is_file());
}

/// 按顺序为每个请求回固定状态：200 带 body，其它只回头。给来源失败路径用。
fn serve_statuses(listener: std::net::TcpListener, replies: Vec<(u16, Vec<u8>)>) {
    use std::io::{Read, Write};
    for (status, bytes) in replies {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 4096];
        let _ = socket.read(&mut buffer);
        let header = if status == 200 {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            )
        } else {
            format!("HTTP/1.1 {status} Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        };
        socket.write_all(header.as_bytes()).unwrap();
        if status == 200 {
            socket.write_all(&bytes).unwrap();
        }
    }
}

fn http_source(id: &str, url: String, into: Option<&str>) -> crate::core::source::SourceRef {
    crate::core::source::SourceRef {
        schema_version: crate::core::source::SOURCE_SCHEMA_VERSION,
        id: id.to_string(),
        kind: crate::core::source::SourceKind::Http,
        provider: "http".to_string(),
        url,
        passcode: None,
        file_id: None,
        sha1: None,
        into: into.map(str::to_string),
        label: None,
        size: None,
    }
}

fn sources_test_entry(
    id: &str,
    sources: Vec<crate::core::source::SourceRef>,
    download_url: Option<String>,
    sha1: Option<String>,
) -> super::catalog::CatalogEntryDto {
    super::catalog::CatalogEntryDto {
        id: id.to_string(),
        name: "来源失败路径测试".to_string(),
        version: None,
        author: None,
        description: String::new(),
        file_name: None,
        size: None,
        updated_at: None,
        download_url,
        sha1,
        commit_url: None,
        parts: Vec::new(),
        sources,
        game_id: None,
        lang: None,
        dev: None,
        flags: Vec::new(),
        dead_reason: None,
    }
}

fn sources_test_profile() -> (
    crate::engine::request::CreateInstanceRequest,
    crate::engine::request::LaunchProfileDto,
) {
    let request = crate::engine::request::CreateInstanceRequest {
        name: String::new(),
        source_root: String::new(),
        adapter_id: "eratw".to_string(),
        game_id: "eratw".to_string(),
        candidate_id: "eratw".to_string(),
        isolation: "overlay".to_string(),
        include_saves: false,
        runtime_id: None,
        locale: None,
        encoding: None,
        notes: None,
    };
    let profile = crate::engine::request::LaunchProfileDto {
        candidate_id: "eratw".to_string(),
        executable: crate::engine::request::ExecutableInputDto {
            relative_path: "Emuera_LazyLoadingV3.0_x64.exe".to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            window_mode: "auto".to_string(),
        },
        cwd_relative: ".".to_string(),
        runtime: None,
        locale: None,
        encoding: None,
        save_roots: Vec::new(),
        content_roots: Vec::new(),
        warnings: Vec::new(),
    };
    (request, profile)
}

fn wait_task_end(host: &Arc<LauncherHost>, task_id: &str) -> super::tasks::TaskDto {
    let _ = wait_until(
        || {
            super::tasks::list(host).iter().any(|task| {
                task.id == task_id && matches!(task.state.as_str(), "failed" | "succeeded")
            })
        },
        Duration::from_secs(20),
    );
    super::tasks::list(host)
        .into_iter()
        .find(|task| task.id == task_id)
        .expect("任务必须留下终态记录")
}

// 风险：`sources[]` 全挂后没有退回公开直链兜底（DESIGN §20.5），本来能装的条目被网盘拖死。
#[test]
fn sources_fall_back_to_direct_url_when_netdisk_sources_fail() {
    use sha1::{Digest, Sha1};
    let app = TestDir::new("sources-fallback");
    let (host, _events) = test_host(app.path());
    host.layout.ensure_root().unwrap();

    let zip = zip_with_game();
    let mut hasher = Sha1::new();
    hasher.update(&zip);
    let sha1 = format!("{:x}", hasher.finalize());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server =
        std::thread::spawn(move || serve_statuses(listener, vec![(404, Vec::new()), (200, zip)]));

    let entry = sources_test_entry(
        "sources-fallback",
        vec![http_source("dead", format!("http://{addr}/dead.zip"), None)],
        Some(format!("http://{addr}/direct.zip")),
        Some(sha1),
    );
    let (request, profile) = sources_test_profile();
    let task = super::tasks::enqueue_install(&host, entry, request, profile, "stable".to_string());
    let done = wait_task_end(&host, &task.id);
    server.join().unwrap();
    assert_eq!(
        done.state, "succeeded",
        "公开直链兜底必须接管：{:?}",
        done.error
    );
    // 安装任务成功只代表包已落盘；实例要等 overlay 任务提交完才到 ready。
    let ready = wait_until(
        || {
            store::load_registry(&host.layout)
                .unwrap_or_default()
                .instances
                .first()
                .map(|item| item.state == "ready")
                .unwrap_or(false)
        },
        Duration::from_secs(20),
    );
    assert!(ready, "直链兜底安装没有推进到 ready");
    let registry = store::load_registry(&host.layout).unwrap();
    let instance = store::load_instance(&host.layout, &registry.instances[0].id).unwrap();
    let root = instance.game_root(&host.layout).unwrap();
    assert!(root.join("Emuera_LazyLoadingV3.0_x64.exe").is_file());
}

// 风险：一条来源 404、另一条只是 403/网络失败时，取第一条错误把条目判成死链 ——
// 断网/限流的条目会被永久污名化，玩家再也看不到它。
#[test]
fn sources_non_gone_failure_outranks_gone_and_does_not_mark_dead() {
    let app = TestDir::new("sources-not-dead");
    let (host, _events) = test_host(app.path());
    host.layout.ensure_root().unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        serve_statuses(listener, vec![(404, Vec::new()), (403, Vec::new())])
    });

    let entry = sources_test_entry(
        "sources-not-dead",
        vec![
            http_source("primary", format!("http://{addr}/gone.zip"), None),
            http_source("backup", format!("http://{addr}/forbidden.zip"), None),
        ],
        None,
        None,
    );
    let (request, profile) = sources_test_profile();
    let task = super::tasks::enqueue_install(&host, entry, request, profile, "stable".to_string());
    let done = wait_task_end(&host, &task.id);
    server.join().unwrap();
    assert_eq!(done.state, "failed");
    let error = done.error.expect("失败任务必须带错误");
    assert_ne!(
        error.code, "LAUNCHER_SOURCE_GONE",
        "还有非死链失败时不能按死链回报"
    );
    let detail = error.detail.unwrap_or_default();
    assert!(
        detail.contains("primary") && detail.contains("backup"),
        "详情要列出每条来源：{detail}"
    );
    let ledger = host.layout.root().join("catalog").join("dead.json");
    assert!(!ledger.exists(), "非确定死链不许进死链台账");
}

// 风险：所有候选都 404 后既不报死链也不记台账，界面会劝玩家对一个永远 404 的条目反复重试。
#[test]
fn sources_all_gone_reports_dead_and_writes_ledger() {
    let app = TestDir::new("sources-all-gone");
    let (host, _events) = test_host(app.path());
    host.layout.ensure_root().unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        serve_statuses(listener, vec![(404, Vec::new()), (404, Vec::new())])
    });

    let entry = sources_test_entry(
        "sources-all-gone",
        vec![http_source(
            "primary",
            format!("http://{addr}/gone.zip"),
            None,
        )],
        Some(format!("http://{addr}/also-gone.zip")),
        None,
    );
    let (request, profile) = sources_test_profile();
    let task = super::tasks::enqueue_install(&host, entry, request, profile, "stable".to_string());
    let done = wait_task_end(&host, &task.id);
    server.join().unwrap();
    assert_eq!(done.state, "failed");
    assert_eq!(done.error.unwrap().code, "LAUNCHER_SOURCE_GONE");
    let ledger = host.layout.root().join("catalog").join("dead.json");
    let content = std::fs::read_to_string(&ledger).expect("死链台账必须写出");
    assert!(content.contains("sources-all-gone"), "{content}");
}

/// 风险：注入兜底引擎时把游戏自带的引擎换掉 —— `EraSQN.exe` / `eraQueenA+.exe` 这类
/// 改名引擎就是被这一条坑过的：包里明明有引擎，启动的却是外来的那份。
#[test]
fn inject_keeps_game_own_engine() {
    let app = TestDir::new("inject-keep");
    let (host, _events) = test_host(app.path());
    let root = app.join("game");
    std::fs::create_dir_all(&root).unwrap();
    let asset = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/engine/Emuera1824+v24.exe");
    std::fs::copy(&asset, root.join("EraSQN.exe")).expect("拷一份引擎当自带引擎");

    let name = super::runtime_pack::inject_silent(&host.layout, &root).expect("注入必须成功");
    assert_eq!(name, "EraSQN.exe", "自带引擎优先");
    assert!(
        !root.join("Emuera.exe").exists(),
        "不该再往游戏根塞第二份引擎"
    );
}

/// 风险：CLR 2 引擎（`eraQueenA+.exe`）在未启用 .NET Framework 3.5 的机器上仍被当可用引擎
/// 原样返回 —— 启动即被 CLR 拒绝、系统提示随 Job 一起被回收，玩家只看到 crashed。
#[test]
fn legacy_clr2_engine_falls_back_to_bundled_when_framework35_missing() {
    let app = TestDir::new("legacy-fallback");
    let (host, _events) = test_host(app.path());
    let root = app.join("game");
    std::fs::create_dir_all(&root).unwrap();
    let asset = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/engine/Emuera1824+v24.exe");
    let mut bytes = std::fs::read(&asset).expect("读内置引擎");
    // 同长度替换元数据版本串：造一份 CLR 2 画像的引擎（内容取证标记仍在）。
    let modern = b"v4.0.30319";
    let legacy = b"v2.0.50727";
    let pos = bytes
        .windows(modern.len())
        .position(|window| window == modern)
        .expect("内置引擎应有 CLR 版本串");
    bytes[pos..pos + legacy.len()].copy_from_slice(legacy);
    std::fs::write(root.join("eraQueenA+.exe"), &bytes).unwrap();

    let image = crate::platform::pe::inspect(&root.join("eraQueenA+.exe")).unwrap();
    assert!(image.needs_legacy_framework(), "夹具必须被读成 CLR 2");

    let name = super::runtime_pack::inject_silent(&host.layout, &root).expect("注入必须成功");
    if crate::platform::dotnet::framework35_present() {
        assert_eq!(name, "eraQueenA+.exe", "本机有 3.5 时保留自带引擎");
    } else {
        assert_eq!(name, "Emuera.exe", "缺 3.5 时必须换内置引擎");
        assert!(root.join("Emuera.exe").is_file());
        assert!(
            root.join("eraQueenA+.exe").is_file(),
            "游戏自带 exe 原样保留"
        );
    }
}
