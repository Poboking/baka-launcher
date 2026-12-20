//! **引擎运行时**：实例/基座/内容/存档的实际动作与运行时协调器（`LauncherHost`）。
//!
//! 这一层不认识 Tauri 命令面，只接受已解析的请求与根路径；Tauri 适配在 `host/`。
//! 三条边界不变：
//! 1. **只认 `instanceId`**：没有任何动作接受“目标程序路径”，exe 是实例清单里的
//!    `executable.relativePath`（相对游戏根），拼绝对路径后逐段校验（见 `paths`）；
//! 2. **写落点全由 `paths::LauncherLayout` 拼**：动作不接受任意目标路径；
//! 3. **非 Windows 明确不支持**：没有 Job Object 就没有杀树保证，不做 shell 兜底。
//!
//! 线程模型（`process.rs`）：宿主命令把阻塞活放进 Tauri 阻塞池；进程拉起后由
//! 两条日志泵线程 + 一条监视线程接管，命令立即返回。

pub mod about;
pub mod archive;
pub mod assets;
pub mod assets_autoupdate;
pub mod base;
pub mod catalog;
pub mod changelog;
pub mod content;
pub mod display;
pub mod download;
pub mod era_games;
pub mod execprobe;
pub mod font_fallback;
pub mod game_archive;
pub mod gc;
pub mod http;
pub mod install;
pub mod instance;
pub mod koujou;
pub mod koujou_feedback;
pub mod koujou_install;
pub(crate) mod koujou_layout;
pub mod lease;
pub mod logs;
pub mod origin;
pub mod overlay;
pub mod patch_layout;
pub mod paths;
pub mod process;
pub mod request;
pub mod rollback;
pub mod runtime;
pub mod runtime_pack;
pub mod saves;
pub mod sched;
pub(crate) mod signed;
pub mod source;
pub mod storage;
pub mod store;
pub mod tasks;
pub mod transaction;
pub mod trust;
pub mod update;
pub mod window;
pub mod workshop;

#[cfg(test)]
mod content_tests;
#[cfg(test)]
mod save_tests;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use self::paths::LauncherLayout;
use self::process::{ProcessStatusDto, RunningProc};
use self::tasks::TaskSlot;
use crate::core::error::LauncherResult;
use crate::core::ports::games::GameCatalog;
use crate::core::ports::process::ContainmentFactory;

/* ------------------------------- 事件 ------------------------------- */

pub const EVENT_PROCESS: &str = "baka:launcher-process";
pub const EVENT_LOG: &str = "baka:launcher-log";
pub const EVENT_TASK: &str = "baka:launcher-task";
pub const EVENT_INSTANCE: &str = "baka:launcher-instance";
/// 清单后台刷新完成/失败通知（stale-while-revalidate）。payload 带 `fetchedAt`/`stale`/`entryCount`，
/// 失败时带 `errorCode`/`error`/`detail`；前端下次拉取自然读到新缓存。
pub const EVENT_CATALOG: &str = "baka:catalog";
/// 口上目录后台刷新完成/失败通知。payload 带 `ok` / `stale` / `generatedAt` / `count`；
/// 前端据此重新读取目录，不做轮询。
pub const EVENT_KOUJOU: &str = "baka:koujou";
/// Era 网盘游戏目录后台刷新完成/失败通知（与口上目录独立，payload 同形）。
pub const EVENT_ERA_GAMES: &str = "baka:era-games";
/// 口上反馈（标签/评价）同步成功通知。失败只更新本地状态，不发事件，避免 UI 重读循环。
pub const EVENT_KOUJOU_FEEDBACK: &str = "baka:koujou-feedback";
/// 工坊包更新检查完成/失败通知。payload 带 `count`（可更新包数）/`checkedAt`/`stale`；
/// 前端据此刷新通知计数，不做轮询。
pub const EVENT_WORKSHOP_UPDATES: &str = "baka:workshop-updates";
/// 来源助手下载进度与终态（单个助手一条 `HelperDownloadDto`）。关掉对话框不中断下载。
pub const EVENT_HELPER_DOWNLOAD: &str = "baka:helper-download";

/// 事件发射器：生产环境由宿主适配层包 `AppHandle::emit`，测试里换成记录器。
///
/// 线程安全 + 不返回错误：事件是"通知"，发不出去不该拖垮进程托管（前端会靠
/// `launcher_process_list` / `launcher_log_read` 重新对齐）。
pub type EmitFn = Arc<dyn Fn(&str, Value) + Send + Sync>;

/* ------------------------------- 时钟 ------------------------------- */

/// 当前 Unix 毫秒。
pub(crate) fn unix_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// ISO-8601（UTC，秒精度，`Z` 结尾）——与契约里的 `createdAt` / `startedAt` 同形。
pub(crate) fn iso_now() -> String {
    iso_from_unix_ms(unix_ms())
}

pub(crate) fn iso_from_unix_ms(ms: u128) -> String {
    let secs = (ms / 1000) as u64;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant 的 civil_from_days：Unix 天数 → (年, 月, 日)，无第三方依赖。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// 文件名安全的会话时间戳（`YYYYMMDDTHHMMSSmmm`）：日志文件名用它，不用 ISO 里的冒号。
pub(crate) fn session_stamp() -> String {
    iso_from_unix_ms(unix_ms())
        .replace(['-', ':'], "")
        .replace('Z', "")
}

/// 实例 id：UUID 形态（由时间 + pid + 计数器混合，`splitmix64` 打散）。
pub(crate) fn new_instance_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    fn splitmix(mut x: u64) -> u64 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seed = nanos
        ^ (std::process::id() as u64).rotate_left(17)
        ^ COUNTER
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let high = splitmix(seed);
    let low = splitmix(high ^ seed);
    let hex = format!("{high:016x}{low:016x}");
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/* ------------------------------- 宿主状态 ------------------------------- */

/// 命令层共享的宿主状态（`Arc` 交给 Tauri `manage`，线程各自克隆）。
pub struct LauncherHost {
    pub layout: LauncherLayout,
    emit: EmitFn,
    seq: AtomicU64,
    /// 正在跑的实例（内存表；`running.lock` 是跨宿主进程的第二道保险）。
    pub(crate) running: Mutex<HashMap<String, RunningProc>>,
    /// 正在启动（尚未进入 running 表、可能正在补引擎/自愈）的实例：挡住双击/连点并发拉起两份进程。
    pub(crate) launching: Mutex<HashSet<String>>,
    /// 每个实例的"最近一次状态快照"（退出后 `process_status` 仍要有读数）。
    pub(crate) last: Mutex<HashMap<String, ProcessStatusDto>>,
    /// 后台任务（P0：只有实例复制 / 复制实例两类）。
    pub(crate) tasks: Mutex<BTreeMap<String, TaskSlot>>,
    /// 清单读-改-写的串行闸：启动次数、退出记录会从不同线程写同一份 `instance.json`。
    pub(crate) manifest_io: Mutex<()>,
    /// 清单后台刷新并发闸：过期缓存的 stale-while-refresh 同一时刻只放一个后台任务。
    pub(crate) catalog_refresh: Arc<AtomicBool>,
    /// 口上目录后台刷新并发闸（与主清单互不阻塞）。
    pub(crate) koujou_refresh: Arc<AtomicBool>,
    /// Era 网盘游戏目录后台刷新并发闸（与口上目录互不阻塞）。
    pub(crate) era_games_refresh: Arc<AtomicBool>,
    /// 口上反馈：快照刷新闸 + outbox 补发闸 + 本机文件读改写锁。
    pub(crate) koujou_feedback: Arc<koujou_feedback::FeedbackRuntime>,
    /// 启动时排出的 exe 哈希后台重算：每实例至多一个在途（去重），结束经 Condvar 通知。
    pub(crate) exe_recheck: Mutex<HashSet<String>>,
    pub(crate) exe_recheck_cv: Condvar,
    /// 详情页反复读取同一可执行文件摘要：按路径 + 大小 + mtime 复用上次结果。
    #[allow(clippy::type_complexity)]
    pub(crate) exe_digest_cache:
        Mutex<HashMap<std::path::PathBuf, (u64, Option<std::time::SystemTime>, trust::FileDigest)>>,
    /// 游戏定义注册表：Host 只按 id 取定义，不认识具体游戏。
    pub games: Arc<dyn GameCatalog>,
    /// 进程容器工厂：Engine 只认端口，不知道 Job Object。
    pub containment: Arc<dyn ContainmentFactory>,
    /// 启动器自更新状态机（多源拉取 / 下载 / 验签 / 安装闸门 / 回滚）。
    pub update: Arc<update::UpdateManager>,
    /// 本次进程启动时实际加载的前端资源版本（热更导航版本；内嵌 dist 为 `None`）。
    /// 启动期写一次；命令面据此判断后台下载的版本是否仍待重启生效。
    pub(crate) boot_assets_version: std::sync::OnceLock<Option<String>>,
}

impl LauncherHost {
    /// 测试与老布局用：`<appData>/launcher` 既是配置根也是数据根。
    #[cfg(test)]
    pub fn new(
        app_data_dir: &std::path::Path,
        emit: EmitFn,
        games: Arc<dyn GameCatalog>,
        containment: Arc<dyn ContainmentFactory>,
    ) -> Arc<Self> {
        Self::with_layout(LauncherLayout::new(app_data_dir), emit, games, containment)
    }

    pub fn with_layout(
        layout: LauncherLayout,
        emit: EmitFn,
        games: Arc<dyn GameCatalog>,
        containment: Arc<dyn ContainmentFactory>,
    ) -> Arc<Self> {
        let update = update::UpdateManager::new(layout.clone(), emit.clone());
        Arc::new(Self {
            layout,
            emit,
            seq: AtomicU64::new(0),
            running: Mutex::new(HashMap::new()),
            launching: Mutex::new(HashSet::new()),
            last: Mutex::new(HashMap::new()),
            tasks: Mutex::new(BTreeMap::new()),
            manifest_io: Mutex::new(()),
            catalog_refresh: Arc::new(AtomicBool::new(false)),
            koujou_refresh: Arc::new(AtomicBool::new(false)),
            era_games_refresh: Arc::new(AtomicBool::new(false)),
            koujou_feedback: Arc::new(koujou_feedback::FeedbackRuntime::new()),
            exe_recheck: Mutex::new(HashSet::new()),
            exe_recheck_cv: Condvar::new(),
            exe_digest_cache: Mutex::new(HashMap::new()),
            games,
            containment,
            update,
            boot_assets_version: std::sync::OnceLock::new(),
        })
    }

    /// 启动期登记本次进程实际加载的前端资源版本（只写一次，重复登记忽略）。
    pub(crate) fn set_boot_assets_version(&self, version: Option<String>) {
        let _ = self.boot_assets_version.set(version);
    }

    /// 本次进程启动时加载的前端资源版本；未登记（测试 / 老装配）时为 `None`。
    pub(crate) fn boot_assets_version(&self) -> Option<&str> {
        self.boot_assets_version
            .get()
            .and_then(|version| version.as_deref())
    }

    /// 启动时收口上次中断的「准备中」实例：没有任务线程能跨进程存活，状态必须落地。
    ///
    /// 只改状态，不删文件；基座/overlay 的清理交给用户移除实例或后续 GC。
    pub fn recover_interrupted(&self) -> LauncherResult<()> {
        // 上一轮的终态任务接回任务中心：任务页不该一重启就变成「0 个任务」。
        tasks::load_history(self);
        // 先收未提交事务：它们可能把游戏根改到一半，必须在读实例清单之前恢复。
        transaction::recover_all(&self.layout);
        // 索引对齐：一次 read_dir（+ 索引丢了才读清单），把"目录没了"的条目摘掉，
        // 否则 `load_all_instances` 会整份失败，玩家看到空库。
        match store::reconcile_registry(&self.layout) {
            Ok(0) => {}
            Ok(adopted) => eprintln!("[launcher] 索引重建：收养 {adopted} 个实例"),
            Err(err) => eprintln!(
                "[launcher] 索引对齐失败：{}（{:?}）",
                err.message, err.detail
            ),
        }
        let mut instances = store::load_all_instances(&self.layout)?;
        let mut changed = false;
        for instance in &mut instances {
            if instance.state == "preparing" {
                instance.state = "incomplete".to_string();
                instance.updated_at = iso_now();
                store::save_instance(&self.layout, instance)?;
                changed = true;
            }
        }
        if changed {
            let mut registry = store::load_registry(&self.layout)?;
            for instance in &instances {
                registry.upsert(instance.registry_entry());
            }
            store::save_registry(&self.layout, &mut registry)?;
        }
        // 强杀/异常退出时监视线程来不及收尾日志会话：启动时把 ended_at=null 的
        // 会话闭合，否则日志页会把死会话当「实时」显示。
        let closed_sessions = logs::recover_open_sessions(&self.layout);
        if closed_sessions > 0 {
            eprintln!("[launcher] 启动恢复：闭合未结束日志会话 {closed_sessions} 个");
        }
        // 启动 GC 走后台闸：清暂存要遍历 install/、games/、instances/，
        // 放在首帧前会把"打开启动器"拖成一次扫盘（§13 启动预算）。
        let layout = self.layout.clone();
        if let Err(err) = sched::submit(sched::Lane::Io, sched::Priority::Background, move || {
            gc::gc_at_startup(&layout);
        }) {
            eprintln!("[launcher] 启动 GC 未受理：{}", err.message);
        }
        // 运行时清单远端刷新挂同一条后台空闲通道（紧随 GC）：TTL 内零网络，失败只记日志。
        // 这里只 submit 入阻塞池队列，真正联网不在 setup 首帧线程上（bootstrap 到可交互之间不联网）。
        let runtime_layout = self.layout.clone();
        if let Err(err) = sched::submit(sched::Lane::Io, sched::Priority::Background, move || {
            let cancel = AtomicBool::new(false);
            let _ = crate::engine::runtime_pack::refresh_if_due(&runtime_layout, &cancel, false);
        }) {
            eprintln!("[launcher] 运行时清单后台刷新未受理：{}", err.message);
        }
        // 自更新残留归档回收：只枚举 updates/ 顶层（通常个位数条目），挂后台 Io 闸；
        // 清理内部逐项容错，失败只记日志，不拖首帧、不阻断启动。
        let update_manager = self.update.clone();
        if let Err(err) = sched::submit(sched::Lane::Io, sched::Priority::Background, move || {
            update_manager.sweep_orphan_archives();
        }) {
            eprintln!("[launcher] 更新残留回收未受理：{}", err.message);
        }
        Ok(())
    }

    /// 严格递增的事件序号（UI 去重用；每个事件都自带）。
    pub fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn emit_event(&self, event: &str, mut payload: Value) {
        if let Some(object) = payload.as_object_mut() {
            object.insert("seq".to_string(), json!(self.next_seq()));
        }
        (self.emit)(event, payload);
    }

    /// 脱离 `&self` 生命周期的后台任务用的事件发射器（线程拿走 `Arc`，宿主不跟着活）。
    pub fn emit_handle(&self) -> EmitFn {
        self.emit.clone()
    }

    pub fn emit_instance_change(&self, kind: &str, instance_id: &str) {
        self.emit_event(
            EVENT_INSTANCE,
            json!({ "kind": kind, "instanceId": instance_id }),
        );
    }

    pub(crate) fn running_map(&self) -> MutexGuard<'_, HashMap<String, RunningProc>> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn set_status(&self, status: ProcessStatusDto) {
        self.last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(status.instance_id.clone(), status);
    }

    /// 只有"仍是这一场会话"才摘掉运行记录（防快速重启时误摘新会话）。
    pub(crate) fn finish_running(&self, instance_id: &str, session_id: &str) -> bool {
        let mut map = self.running_map();
        let matches = map
            .get(instance_id)
            .map(|proc| proc.session_id == session_id)
            .unwrap_or(false);
        if matches {
            map.remove(instance_id);
        }
        matches
    }

    /// 尝试占用该实例的启动名额；已在启动中则返回 false（每实例至多一条启动链）。
    pub(crate) fn try_begin_launch(&self, instance_id: &str) -> bool {
        let mut set = self.launching.lock().unwrap_or_else(|e| e.into_inner());
        set.insert(instance_id.to_string())
    }

    pub(crate) fn finish_launch(&self, instance_id: &str) {
        self.launching
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(instance_id);
    }

    /// 尝试占用该实例的 exe 哈希后台重算名额；已在途则返回 false（每实例至多一个）。
    pub(crate) fn try_begin_exe_recheck(&self, instance_id: &str) -> bool {
        let mut set = self.exe_recheck.lock().unwrap_or_else(|e| e.into_inner());
        if set.contains(instance_id) {
            return false;
        }
        set.insert(instance_id.to_string());
        true
    }

    /// 释放名额并唤醒等待者（后台任务结束 / 提交失败都必须调用）。
    pub(crate) fn end_exe_recheck(&self, instance_id: &str) {
        let mut set = self.exe_recheck.lock().unwrap_or_else(|e| e.into_inner());
        if set.remove(instance_id) {
            self.exe_recheck_cv.notify_all();
        }
    }

    /// 有界等待该实例的后台 exe 重算收尾（进程退出收尾用）；超时即放行，不阻塞退出。
    ///
    /// 事件驱动（Condvar），不是轮询定时器：后台任务结束时 `end_exe_recheck` 唤醒。
    pub(crate) fn wait_exe_recheck_settled(&self, instance_id: &str, budget: Duration) {
        let guard = self.exe_recheck.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + budget;
        let mut guard = guard;
        while guard.contains(instance_id) && Instant::now() < deadline {
            let (next, _) = self
                .exe_recheck_cv
                .wait_timeout(guard, Duration::from_millis(20))
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
    }

    /// 清单读-改-写（持锁调用本函数，别在锁里做长 IO 之外的事）。
    pub(crate) fn with_manifest<T>(
        &self,
        f: impl FnOnce(&LauncherLayout) -> LauncherResult<T>,
    ) -> LauncherResult<T> {
        let _guard = self.manifest_io.lock().unwrap_or_else(|e| e.into_inner());
        f(&self.layout)
    }
}
