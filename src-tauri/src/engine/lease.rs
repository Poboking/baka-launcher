//! 数据目录租约：把「正在读/写数据」和「准备删数据」分成共享与独占两种持锁方式。
//!
//! 为什么需要它：`storage::clean` 会删暂存、无主事务目录和回收站；这些目录正是
//! 安装、切基座、复制实例正在写的东西。判据（"一小时内的目录不动"）只能挡住
//! 慢速路径，挡不住"清理按钮和安装任务同一秒被点"。OS 级文件锁是唯一不靠猜的办法：
//! 每个写数据目录的任务持共享锁，清理/迁移必须拿独占锁才能动手，抢不到就明确拒绝。
//!
//! 两个刻意的取舍：
//! - 锁文件放**配置根**（`<config>/.metadata-use.lock`）而不是数据根：数据根会被
//!   迁移换掉，锁的地址必须稳定，否则迁移前后的两个进程锁的不是同一个文件。
//! - 共享侧拿不到锁（只读盘、权限、网络盘）时**降级为无锁**并继续。租约是安全网，
//!   不是新的启动失败源；让"锁文件建不出来"升级成"游戏打不开"是更坏的交易。
//!   独占侧相反，必须严格：拿不到就拒绝删。

use std::fs::{File, OpenOptions};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::paths::LauncherLayout;

/// 锁文件名。以 `.` 开头，且不参与任何清单/校验。
const LEASE_FILE: &str = ".metadata-use.lock";

/// 共享租约：活到 drop 为止。锁由文件句柄持有，句柄一关就释放，不需要显式解锁。
pub struct DataLease {
    _file: Option<File>,
}

impl DataLease {
    /// 是否真的持锁（`false` = 建不出锁文件，已降级）。只在测试里区分真假。
    #[cfg(test)]
    pub fn held(&self) -> bool {
        self._file.is_some()
    }

    fn degraded() -> Self {
        Self { _file: None }
    }

    fn from(file: File) -> Self {
        Self { _file: Some(file) }
    }
}

fn open(layout: &LauncherLayout) -> std::io::Result<File> {
    let path = layout.config_root().join(LEASE_FILE);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
}

/// 读/写数据目录的任务用这个：等独占方结束再进，拿不到锁文件就降级。
///
/// 会阻塞：独占方是清理与迁移，都是有限时长的批处理；让任务排队比让清理
/// 在写入中途动手更便宜。
pub fn shared(layout: &LauncherLayout) -> DataLease {
    let Ok(file) = open(layout) else {
        return DataLease::degraded();
    };
    if file.lock_shared().is_ok() {
        DataLease::from(file)
    } else {
        DataLease::degraded()
    }
}

/// 删除/搬移数据目录的操作用这个：拿不到就返回 `Ok(None)`，由调用方决定文案。
///
/// 不阻塞、不降级：清理的整个意义就是"此刻没人用"，等不到就必须说出来。
pub fn exclusive(layout: &LauncherLayout) -> LauncherResult<Option<DataLease>> {
    let file = open(layout).map_err(|err| {
        LauncherErrorDto::new(ErrorCode::Internal, "无法建立数据目录租约")
            .detail(format!("{}：{err}", layout.config_root().display()))
    })?;
    match file.try_lock() {
        Ok(()) => Ok(Some(DataLease::from(file))),
        // 被别人持着：这是正常竞争，不是错误。
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => Err(LauncherErrorDto::new(
            ErrorCode::Internal,
            "无法建立数据目录租约",
        )
        .detail(format!("{}：{err}", layout.config_root().display()))),
    }
}

/// 清理/迁移拿不到独占时的统一拒绝：给玩家一句人话，给排障一句原因。
pub fn busy() -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::TaskBusy, "数据目录正在被任务使用")
        .detail("安装、切换版本或复制实例尚未结束，结束后再清理")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::TestDir;

    /// 风险：清理在安装持共享锁时仍然动手，删掉正在写入的暂存目录。
    #[test]
    fn exclusive_is_refused_while_a_shared_lease_is_alive() {
        let app = TestDir::new("lease-shared");
        let config = app.join("cfg");
        std::fs::create_dir_all(&config).expect("建配置根");
        let layout = LauncherLayout::new(&config);

        let shared_lease = shared(&layout);
        assert!(shared_lease.held(), "共享侧应真的持锁");
        assert!(
            exclusive(&layout).expect("查询独占").is_none(),
            "有人共享持锁时独占必须被拒"
        );

        drop(shared_lease);
        assert!(
            exclusive(&layout).expect("释放后查询独占").is_some(),
            "共享释放后独占必须能拿到"
        );
    }
}
