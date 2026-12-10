//! 宿主能力位：**这台机器上启动器自己能做什么**。
//!
//! 与 `core::runtime::RuntimeCapabilities` 严格分开，两者回答的不是同一个问题：
//! - `RuntimeCapabilities`：某个运行时**声明**自己能做什么（随包清单走）；
//! - `PlatformCaps`：当前宿主**实际**能不能承载（随平台实现走）。
//!
//! UI 与安装器只读这两组位，不读平台名、不猜运行时身份。任何一个位为假都必须
//! 走"确定的不可用"，不许拿 shell 或别名兜底（铁律 7 / §9）。

use serde::Serialize;

/// 宿主能力位。新增位只加字段，不改旧字段含义（前端按 `?? false` 读）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformCaps {
    /// 能从实例目录起一个子进程（桌面三平台）。
    pub process_launch: bool,
    /// 有进程内承载器：加载运行时库 + 画面面 + 输入转发，三件套齐了才为真。
    pub inprocess_host: bool,
    /// 文件系统支持硬链接：overlay 零拷贝的前提；为假时物化退化为复制。
    pub hardlink: bool,
    /// 能在系统文件管理器里定位一个文件。
    pub reveal_in_folder: bool,
    /// 有原生目录 / 文件选择框。
    pub native_dialog: bool,
    /// 能给窗口摆位置（移动端没有窗口几何）。
    pub window_geometry: bool,
    /// 有多盘概念，可以替玩家选数据根（只有 Windows 桌面有意义）。
    pub drive_selection: bool,
}

/// 当前平台的读数。**这里是全仓唯一**回答"本机能不能"的地方。
#[cfg(windows)]
pub fn current() -> PlatformCaps {
    PlatformCaps {
        process_launch: true,
        // 进程内承载器还没落地：加载器 / 画面面 / 输入转发都缺，如实说 false。
        inprocess_host: false,
        hardlink: true,
        reveal_in_folder: true,
        native_dialog: true,
        window_geometry: true,
        drive_selection: true,
    }
}

/// 非 Windows：平台层只有形状，没有实现，能力位一律如实报"没有"。
#[cfg(not(windows))]
pub fn current() -> PlatformCaps {
    PlatformCaps {
        process_launch: false,
        inprocess_host: false,
        hardlink: cfg!(unix),
        reveal_in_folder: false,
        native_dialog: false,
        window_geometry: true,
        drive_selection: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 风险：能力位与实现不一致——UI 以为能起进程、宿主实际拒绝，玩家点了没反应。
    #[test]
    fn inprocess_host_is_not_claimed_without_a_carrier() {
        let caps = current();
        assert!(
            !caps.inprocess_host,
            "本机没有加载器/画面面/输入转发，不许对外声称能承载进程内运行时"
        );
    }

    /// 风险：硬链接位为真但 overlay 实际回退复制——性能预算被悄悄突破。
    #[test]
    fn hardlink_bit_matches_platform_family() {
        let expected = cfg!(windows) || cfg!(unix);
        assert_eq!(current().hardlink, expected);
    }
}
