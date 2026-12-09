//! 后台任务的并发闸与优先级（`DESIGN.md` §12）。
//!
//! 存在的理由：`spawn_blocking` 的池子默认几百条线程，连开几个安装就能把磁盘打到排队，
//! 还把玩家的"启动"排在这些写盘后面。这里给「写盘」和「安装」各一条有上限的闸，
//! 并让高优先级先过闸。
//!
//! 不做：自建线程池。Tauri 已有阻塞池，重造会把 panic 传播、关闭时机、`JoinHandle`
//! 生命周期一起重写；闸只控**同时进行数**，线程归属仍交给宿主。
//!
//! 暂不设闸的资源：网络（现在只有目录抓取，单次、命令内）、快照、哈希（走
//! `core::parallel` 的池，宽度已按核数封顶）。等生产者出现再加，不空转占位。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

/// 后台面的优先级。`Ord` 越小越急，闸门按这个顺序放行。
///
/// 「启动 / 停止」这类 Interactive 活**不进闸**：它们走命令面同步执行，
/// 排队只会让玩家多等——需要排队的从来不是它。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// 安装 / 更新 / 切换基座 / 复制实例：看得见进度，可以等，但不该排在后台活后面。
    UserVisible,
    /// 启动 GC / 校验 / 快照：没人在等。
    Background,
}

impl Priority {
    fn index(self) -> usize {
        self as usize
    }
}

/// 资源闸。上限只表达"同时进行几件事"，不表达线程数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// 磁盘写：复制实例、物化 overlay、切基座。上限 2（DESIGN §12）。
    Io,
    /// 安装：下载 + 解压 + 物化一条龙。上限 1——解压是 CPU 与磁盘双热点。
    Install,
}

impl Lane {
    fn cap(self) -> usize {
        match self {
            Lane::Io => 2,
            Lane::Install => 1,
        }
    }

    fn slot(self) -> usize {
        match self {
            Lane::Io => 0,
            Lane::Install => 1,
        }
    }
}

/// 队列上限：超过就明确拒绝，不悄悄排到几百条然后把内存和磁盘一起打穿。
const MAX_ACTIVE: usize = 32;

struct Counters {
    in_use: usize,
    waiting: [usize; 2],
}

struct Gate {
    cap: usize,
    counters: Mutex<Counters>,
    cv: Condvar,
}

impl Gate {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            counters: Mutex::new(Counters {
                in_use: 0,
                waiting: [0, 0],
            }),
            cv: Condvar::new(),
        }
    }

    /// 等一个位子。**更高优先级的等待者先走**：低优先级只在没有更急的人排队时进。
    fn acquire(&self, priority: Priority) -> Permit<'_> {
        let index = priority.index();
        let mut counters = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        counters.waiting[index] += 1;
        loop {
            let higher: usize = counters.waiting[..index].iter().sum();
            if counters.in_use < self.cap && higher == 0 {
                counters.in_use += 1;
                counters.waiting[index] -= 1;
                return Permit { gate: self };
            }
            counters = self.cv.wait(counters).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn release(&self) {
        let mut counters = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        counters.in_use = counters.in_use.saturating_sub(1);
        drop(counters);
        self.cv.notify_all();
    }
}

/// 位子守卫：丢手就还位子（执行体 panic 时同样成立）。
struct Permit<'a> {
    gate: &'a Gate,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.gate.release();
    }
}

static GATES: OnceLock<[Gate; 2]> = OnceLock::new();

fn gates() -> &'static [Gate; 2] {
    GATES.get_or_init(|| [Gate::new(Lane::Io.cap()), Gate::new(Lane::Install.cap())])
}

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

struct ActiveGuard;

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 当前在闸内 + 在排队 + 在跑的条目数（测试与诊断用）。
#[cfg(test)]
pub fn active() -> usize {
    ACTIVE.load(Ordering::SeqCst)
}

/// 提交一件后台活：先在闸外排队等位子，拿到位子才真正跑。
///
/// 返回的是"已受理"，不是"已完成"；终态仍由任务表（`tasks`）收口。
pub fn submit<F>(lane: Lane, priority: Priority, work: F) -> LauncherResult<()>
where
    F: FnOnce() + Send + 'static,
{
    let previous = ACTIVE.fetch_add(1, Ordering::SeqCst);
    if previous >= MAX_ACTIVE {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        return Err(LauncherErrorDto::new(
            ErrorCode::TaskBusy,
            "后台任务已排满，请等当前任务结束",
        )
        .detail(format!("active={previous}")));
    }
    let gate = &gates()[lane.slot()];
    drop(tauri::async_runtime::spawn_blocking(move || {
        let _active = ActiveGuard;
        let _permit = gate.acquire(priority);
        work();
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// 风险：闸没生效，连开几个安装把磁盘打穿。
    #[test]
    fn lane_cap_limits_concurrency() {
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        for _ in 0..4 {
            let running = running.clone();
            let peak = peak.clone();
            submit(Lane::Io, Priority::UserVisible, move || {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(80));
                running.fetch_sub(1, Ordering::SeqCst);
            })
            .expect("进闸");
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while active() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(active(), 0, "闸内条目没有收干净");
        assert!(
            peak.load(Ordering::SeqCst) <= Lane::Io.cap(),
            "写盘并发超过上限：{}",
            peak.load(Ordering::SeqCst)
        );
        assert!(peak.load(Ordering::SeqCst) >= 1, "一件都没跑");
    }

    /// 风险：没人管优先级，后台校验排到"启动"前面。
    #[test]
    fn higher_priority_goes_first() {
        let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        // 占住 Install 闸（上限 1）：先跑一条长任务，等它真的拿到位子。
        let occupied = Arc::new(AtomicUsize::new(0));
        let release = Arc::new((Mutex::new(false), Condvar::new()));

        let held = occupied.clone();
        let wait = release.clone();
        submit(Lane::Install, Priority::UserVisible, move || {
            held.fetch_add(1, Ordering::SeqCst);
            let (lock, cv) = &*wait;
            let mut done = lock.lock().unwrap();
            while !*done {
                done = cv.wait(done).unwrap();
            }
        })
        .expect("占位");

        let deadline = Instant::now() + Duration::from_secs(5);
        while occupied.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(occupied.load(Ordering::SeqCst), 1, "占位任务没跑起来");

        let push = |tag: &'static str, list: Arc<Mutex<Vec<&'static str>>>| {
            submit(Lane::Install, Priority::Background, move || {
                list.lock().unwrap().push(tag);
            })
            .expect("进闸");
        };
        // 后台先到，用户可见后到；放行顺序必须与到达顺序相反的选择相反。
        push("background", order.clone());
        std::thread::sleep(Duration::from_millis(60));
        submit(Lane::Install, Priority::UserVisible, {
            let list = order.clone();
            move || list.lock().unwrap().push("user")
        })
        .expect("进闸");

        std::thread::sleep(Duration::from_millis(80));
        {
            let (lock, cv) = &*release;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while active() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            order.lock().unwrap().clone(),
            vec!["user", "background"],
            "高优先级没有先过闸"
        );
    }
}
