//! 文件 I/O 专用 Rayon 池。
//!
//! NTFS 的目录/硬链接元数据在几十个线程同时打时会明显退化；这里固定一个
//! 小池子，避免跟随逻辑核数无限扩张。哈希与硬链接共用同一条上限。

use std::sync::OnceLock;

use rayon::{ThreadPool, ThreadPoolBuilder};

const MAX_IO_THREADS: usize = 8;

fn io_threads() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get().min(MAX_IO_THREADS))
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
