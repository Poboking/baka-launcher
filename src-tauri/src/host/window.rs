//! 窗口几何记忆：只存数字，不碰 Tauri 类型，落盘走「临时文件 + 换名」。
//!
//! 玩家把启动器拉到副屏、缩到角落，下次开就该在原地。但显示器可能拔了、DPI 可能变了，
//! 所以读回来时数值要过一遍 `sane`：宁可回落到默认尺寸居中，也不能把窗口开到看不见的地方。

use std::cmp::Ordering;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// 与 `tauri.conf.json` 的最小尺寸保持一致；小于它的一律当作坏数据。
pub const MIN_WIDTH: f64 = 880.0;
pub const MIN_HEIGHT: f64 = 560.0;

/// `window.json` 的 schema 版本。旧文件没有该字段时按 v1 处理；
/// 高于本版本的文件不猜测字段含义，回默认几何并留日志。
pub const SCHEMA_VERSION: u32 = 1;

/// 显示器逻辑矩形（host 层 DTO，不依赖 tauri；平台事实由 bootstrap 转换后传入）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorArea {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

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
    /// 最小尺寸与「顶满整块屏 = 最大化捕获」判定。恢复收敛现由 [`converge`] 负责，
    /// 本谓词保留为独立校验原语，其口径仍由既有单测锁定。
    #[allow(dead_code)]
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
        // 顶满整块屏 = 记的其实是"最大化时的屏幕"，不是窗口尺寸。早期版本就这么写过
        // （最大化时 `inner_size()` 回的是整屏），读回来会让窗口再也缩不回去，
        // 而且看着像"还原了但还是最大化"。留 8 px 余量，避开边框/阴影那点差。
        if self.width >= max_width - 8.0 && self.height >= max_height - 8.0 {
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
    // 持久化对象带 schemaVersion：旧版读侧忽略未知字段，新版写侧每次落当前版本。
    let mut value = match serde_json::to_value(geometry) {
        Ok(value) => value,
        Err(_) => return,
    };
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "schemaVersion".to_string(),
            serde_json::Value::from(SCHEMA_VERSION),
        );
    }
    let Ok(bytes) = serde_json::to_vec_pretty(&value) else {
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

/// 解析失败的原因，供启动侧决定日志措辞；不 panic、不吞成"文件不存在"。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeometryError {
    InvalidJson,
    MissingFields,
    UnknownSchema(u32),
}

/// 纯解析：先认 schemaVersion，再反序列化几何。
///
/// 旧文件缺 `schemaVersion` 时按 v1 处理（迁移幂等）；高于当前版本不猜字段含义。
pub fn parse_geometry(bytes: &[u8]) -> Result<WindowGeometry, GeometryError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| GeometryError::InvalidJson)?;
    let version = value
        .get("schemaVersion")
        .or_else(|| value.get("schema_version"))
        .and_then(|v| v.as_u64())
        .unwrap_or(SCHEMA_VERSION as u64) as u32;
    if version > SCHEMA_VERSION {
        return Err(GeometryError::UnknownSchema(version));
    }
    serde_json::from_value(value).map_err(|_| GeometryError::MissingFields)
}

/// 启动期读取：文件不存在是正常首启（静默）；损坏/缺字段/未来版本回默认并留一条日志。
pub fn load(path: &Path) -> Option<WindowGeometry> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            crate::blog!(
                "[window] 读取 window.json 失败（{err}），回默认几何：{}",
                path.display()
            );
            return None;
        }
    };
    match parse_geometry(&bytes) {
        Ok(geometry) => Some(geometry),
        Err(GeometryError::InvalidJson) => {
            crate::blog!(
                "[window] window.json 不是合法 JSON，回默认几何：{}",
                path.display()
            );
            None
        }
        Err(GeometryError::MissingFields) => {
            crate::blog!(
                "[window] window.json 字段缺失或类型错误，回默认几何：{}",
                path.display()
            );
            None
        }
        Err(GeometryError::UnknownSchema(version)) => {
            crate::blog!(
                "[window] window.json schemaVersion={version} 高于当前 {SCHEMA_VERSION}，回默认几何：{}",
                path.display()
            );
            None
        }
    }
}

/// 把保存的几何收敛到当前显示器集合，返回可直接应用的几何。
///
/// 换显示器/拔外接屏后最容易踩的两类：位置在屏外（含"只剩一条边"的半屏外）、
/// 尺寸大于当前屏。这里选一块目标屏（优先包含窗口中心，否则取最近的一块），
/// 尺寸夹到屏内、位置整窗夹进屏内；没有显示器信息或数值非有限时返回 `None`，
/// 由调用方保留 tauri.conf 的默认居中窗口。
pub fn converge(stored: WindowGeometry, monitors: &[MonitorArea]) -> Option<WindowGeometry> {
    let finite = [stored.width, stored.height, stored.x, stored.y]
        .iter()
        .all(|value| value.is_finite());
    if !finite || monitors.is_empty() {
        return None;
    }
    let center_x = stored.x + stored.width / 2.0;
    let center_y = stored.y + stored.height / 2.0;
    let target = monitors
        .iter()
        .find(|monitor| {
            center_x >= monitor.x
                && center_x <= monitor.x + monitor.width
                && center_y >= monitor.y
                && center_y <= monitor.y + monitor.height
        })
        .or_else(|| {
            monitors.iter().min_by(|a, b| {
                let da = (a.x + a.width / 2.0 - center_x).powi(2)
                    + (a.y + a.height / 2.0 - center_y).powi(2);
                let db = (b.x + b.width / 2.0 - center_x).powi(2)
                    + (b.y + b.height / 2.0 - center_y).powi(2);
                da.partial_cmp(&db).unwrap_or(Ordering::Equal)
            })
        })?;

    // 屏比最小窗还小时退到屏尺寸：可见优先于最小尺寸约束。
    let width = stored
        .width
        .clamp(MIN_WIDTH.min(target.width), target.width);
    let height = stored
        .height
        .clamp(MIN_HEIGHT.min(target.height), target.height);
    // 整窗落进目标屏；窗比屏大时贴左上角（尺寸已夹到 ≤ 屏，正常不会走到这）。
    let x = if width <= target.width {
        stored.x.clamp(target.x, target.x + target.width - width)
    } else {
        target.x
    };
    let y = if height <= target.height {
        stored.y.clamp(target.y, target.y + target.height - height)
    } else {
        target.y
    };
    Some(WindowGeometry {
        width,
        height,
        x,
        y,
        maximized: stored.maximized,
    })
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
        assert!(
            too_small.sane(2560.0, 1440.0).is_none(),
            "小于最小尺寸的要丢掉"
        );
    }

    /// 风险：最大化时抓到的整屏尺寸被当成"窗口尺寸"存下来，还原再也回不到 1080×720，
    /// 玩家看到的是"取消了最大化，窗口还是满屏"。
    #[test]
    fn sane_rejects_geometry_captured_while_maximized() {
        let fullscreen = WindowGeometry {
            width: 2576.0,
            height: 1456.0,
            x: -8.0,
            y: -8.0,
            maximized: true,
        };
        assert!(
            fullscreen.sane(2560.0, 1440.0).is_none(),
            "顶满屏幕的尺寸要丢掉，回落到默认窗口"
        );

        // 差一点点没顶满（比如 2560 宽的屏上记了 2520）仍算真窗口，不能误杀。
        let nearly = WindowGeometry {
            width: 2380.0,
            height: 1320.0,
            ..fullscreen
        };
        assert!(nearly.sane(2560.0, 1440.0).is_some(), "没顶满的还是真窗口");
    }

    /// 风险：保存的位置在屏外（换显示器/拔外接屏），起壳后窗口完全不可见或只剩一条边。
    #[test]
    fn converge_pulls_offscreen_position_back_into_monitor() {
        let monitor = MonitorArea {
            x: 0.0,
            y: 0.0,
            width: 2560.0,
            height: 1440.0,
        };
        let base = WindowGeometry {
            width: 1084.0,
            height: 751.0,
            x: 0.0,
            y: 0.0,
            maximized: false,
        };

        let far_right = converge(WindowGeometry { x: 99999.0, ..base }, &[monitor]).unwrap();
        assert!(
            far_right.x >= monitor.x && far_right.x + far_right.width <= monitor.x + monitor.width,
            "x=99999 要整窗进屏：{far_right:?}"
        );

        let far_left = converge(
            WindowGeometry {
                x: -99999.0,
                ..base
            },
            &[monitor],
        )
        .unwrap();
        assert!(
            far_left.x >= monitor.x && far_left.x + far_left.width <= monitor.x + monitor.width,
            "x=-99999 要整窗进屏：{far_left:?}"
        );

        // 只露 160px 的"半屏外"也必须整窗收回，不能沿用 128px 阈值放行。
        let partial = converge(WindowGeometry { x: 2400.0, ..base }, &[monitor]).unwrap();
        assert!(
            partial.x >= monitor.x && partial.x + partial.width <= monitor.x + monitor.width,
            "x=2400 不能只剩一条边：{partial:?}"
        );
    }

    /// 风险：保存尺寸大于当前屏（换了小显示器），窗口开成比屏幕还大、标题栏在屏外。
    #[test]
    fn converge_clamps_oversized_size_to_monitor() {
        let monitor = MonitorArea {
            x: 0.0,
            y: 0.0,
            width: 1366.0,
            height: 768.0,
        };
        let stored = WindowGeometry {
            width: 3200.0,
            height: 1800.0,
            x: 100.0,
            y: 100.0,
            maximized: false,
        };
        let out = converge(stored, &[monitor]).unwrap();
        assert!(
            out.width <= monitor.width && out.height <= monitor.height,
            "尺寸要夹到屏内：{out:?}"
        );
        assert!(out.x >= monitor.x && out.x + out.width <= monitor.x + monitor.width);
        assert!(out.y >= monitor.y && out.y + out.height <= monitor.y + monitor.height);
    }

    /// 风险：正常几何被收敛函数误改，或最大化标志丢失导致还原不成最大化。
    #[test]
    fn converge_keeps_normal_geometry_and_maximized_flag() {
        let monitor = MonitorArea {
            x: 0.0,
            y: 0.0,
            width: 2560.0,
            height: 1440.0,
        };
        let stored = WindowGeometry {
            width: 1084.0,
            height: 751.0,
            x: 150.0,
            y: 120.0,
            maximized: true,
        };
        let out = converge(stored, &[monitor]).unwrap();
        assert_eq!(out.width, stored.width);
        assert_eq!(out.height, stored.height);
        assert_eq!(out.x, stored.x);
        assert_eq!(out.y, stored.y);
        assert!(out.maximized);
    }

    /// 风险：没有显示器信息（枚举失败）或数值非有限时不能硬摆窗口。
    #[test]
    fn converge_returns_none_without_monitors_or_non_finite() {
        let monitor = MonitorArea {
            x: 0.0,
            y: 0.0,
            width: 2560.0,
            height: 1440.0,
        };
        let base = WindowGeometry {
            width: 1084.0,
            height: 751.0,
            x: 10.0,
            y: 10.0,
            maximized: false,
        };
        assert!(converge(base, &[]).is_none());
        assert!(converge(
            WindowGeometry {
                x: f64::NAN,
                ..base
            },
            &[monitor]
        )
        .is_none());
        assert!(converge(
            WindowGeometry {
                width: f64::INFINITY,
                ..base
            },
            &[monitor]
        )
        .is_none());
    }

    /// 风险：损坏 JSON / 缺字段 / 未来 schema 版本都不能 panic，且要能区分原因留日志。
    #[test]
    fn parse_geometry_handles_corrupt_missing_and_unknown_schema() {
        // 旧文件没有 schemaVersion：按 v1 正常解析（迁移幂等）。
        let legacy = br#"{"width":1084.0,"height":751.0,"x":150.0,"y":120.0,"maximized":false}"#;
        assert!(parse_geometry(legacy).is_ok());

        // 当前版本带 schemaVersion。
        let current = br#"{"schemaVersion":1,"width":1084.0,"height":751.0,"x":150.0,"y":120.0,"maximized":true}"#;
        assert!(parse_geometry(current).is_ok());

        // 非法 JSON。
        assert_eq!(
            parse_geometry(b"{not json"),
            Err(GeometryError::InvalidJson)
        );
        // 字段缺失。
        assert_eq!(
            parse_geometry(br#"{"width":1084.0}"#),
            Err(GeometryError::MissingFields)
        );
        // 未来版本：不猜字段含义，回默认。
        assert_eq!(
            parse_geometry(
                br#"{"schemaVersion":99,"width":1084.0,"height":751.0,"x":0.0,"y":0.0,"maximized":false}"#
            ),
            Err(GeometryError::UnknownSchema(99))
        );
    }
}
