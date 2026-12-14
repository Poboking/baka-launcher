//! 文件 I/O 专用 Rayon 池。
//!
//! NTFS 的目录/硬链接元数据在几十个线程同时打时会明显退化；这里固定一个
//! 小池子，避免跟随逻辑核数无限扩张。哈希与硬链接共用同一条上限。

use std::sync::OnceLock;

use rayon::{ThreadPool, ThreadPoolBuilder};

const MAX_IO_THREADS: usize = 8;
/// 纯元数据/硬链接的并发上限。实测 16k 硬链接在 24 线程时最快（6.6s），
/// 再高会被 NTFS 目录锁与 Defender 反噬；与哈希池分开，避免争用。
const MAX_BULK_THREADS: usize = 24;

fn io_threads() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get().min(MAX_IO_THREADS))
        .unwrap_or(4)
        .max(1)
}

fn bulk_threads() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get().min(MAX_BULK_THREADS))
        .unwrap_or(4)
        .max(1)
}

pub fn io_pool() -> &'static ThreadPool {
    static POOL: OnceLock<ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        ThreadPoolBuilder::new()
            .num_threads(io_threads())
            .thread_name(|index| format!("baka-io-{index}"))
            .build()
            .expect("创建 I/O 线程池")
    })
}

/// 硬链接、目录遍历与元数据采集专用池。
pub fn bulk_pool() -> &'static ThreadPool {
    static POOL: OnceLock<ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        ThreadPoolBuilder::new()
            .num_threads(bulk_threads())
            .thread_name(|index| format!("baka-bulk-{index}"))
            .build()
            .expect("创建批量 I/O 线程池")
    })
}

/// 最小化动画的逐行合成池：**只借一半核**。
///
/// 一次动画 440 ms、十几帧、每帧几十万像素；走全局池就是在这半秒里把逻辑核吃满，
/// 而这半秒完全可能落在"游戏正开着"的时候——玩家点一下启动器最小化，游戏掉几帧。
/// 一半核已经够 60 fps（每帧绘制只有 2–3 ms 量级），另一半留给游戏。
const MAX_RENDER_THREADS: usize = 6;
const MIN_RENDER_THREADS: usize = 2;

fn render_threads() -> usize {
    std::thread::available_parallelism()
        .map(|count| (count.get() / 2).clamp(MIN_RENDER_THREADS, MAX_RENDER_THREADS))
        .unwrap_or(MIN_RENDER_THREADS)
}

pub fn render_pool() -> &'static ThreadPool {
    static POOL: OnceLock<ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        ThreadPoolBuilder::new()
            .num_threads(render_threads())
            .thread_name(|index| format!("baka-render-{index}"))
            .build()
            .expect("创建渲染线程池")
    })
}
