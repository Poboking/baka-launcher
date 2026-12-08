//! 窗口几何记忆：只存数字，不碰 Tauri 类型，落盘走「临时文件 + 换名」。
//!
//! 玩家把启动器拉到副屏、缩到角落，下次开就该在原地。但显示器可能拔了、DPI 可能变了，
//! 所以读回来时数值要过一遍 `sane`：宁可回落到默认尺寸居中，也不能把窗口开到看不见的地方。

use std::path::Path;

use serde::{Deserialize, Serialize};

/// 与 `tauri.conf.json` 的最小尺寸保持一致；小于它的一律当作坏数据。
pub const MIN_WIDTH: f64 = 880.0;
pub const MIN_HEIGHT: f64 = 560.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowGeometry {
    pub width: f64,
    pub height: f64,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub maximized: bool,
}

impl WindowGeometry {
    /// 尺寸与位置必须在屏幕范围内；位置由调用方按「可见显示器并集」判断。
    pub fn sane(self, max_width: f64, max_height: f64) -> Option<Self> {
        let finite = [self.width, self.height, self.x, self.y]
            .iter()
            .all(|value| value.is_finite());
        if !finite {
            return None;
        }
        if self.width < MIN_WIDTH || self.height < MIN_HEIGHT {
            return None;
        }
        // 超出当前桌面太多 = 记的是另一台机器的窗口，位置不可信，尺寸仍可用。
        if self.width > max_width || self.height > max_height {
            return None;
        }
        Some(self)
    }
}

pub fn read(path: &Path) -> Option<WindowGeometry> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// 写失败只丢一次记忆，不打断退出流程。
pub fn write(path: &Path, geometry: &WindowGeometry) {
    let Ok(bytes) = serde_json::to_vec_pretty(geometry) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &bytes).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 风险：记下的是另一台机器（或拔掉的副屏）的几何，读回来把窗口摆到看不见的地方。
    #[test]
    fn sane_rejects_geometry_that_does_not_fit_this_screen() {
        let fits = WindowGeometry {
            width: 1096.0,
            height: 759.0,
            x: 200.0,
            y: 120.0,
            maximized: false,
        };
        assert!(fits.sane(2560.0, 1440.0).is_some(), "屏内尺寸该放行");

        let too_wide = WindowGeometry {
            width: 3200.0,
            ..fits
        };
        assert!(too_wide.sane(2560.0, 1440.0).is_none(), "比屏还宽的要丢掉");

        let too_small = WindowGeometry {
            width: MIN_WIDTH - 1.0,
            ..fits
        };
        assert!(too_small.sane(2560.0, 1440.0).is_none(), "小于最小尺寸的要丢掉");
    }
}
