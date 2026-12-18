//! 运行时注册表（`DESIGN.md` §9.3）：id → 驱动。
//!
//! 只有两条路：
//! 1. 实例**没有**声明运行时 ⇒ 直启驱动（`DirectExecutableDriver`）：跑 `executable.relativePath`，
//!    cwd = 运行根。这是 P0/P1 以来既有行为，也是 legacy 实例的唯一路径。
//! 2. 实例声明了运行时 ⇒ 注册表里必须真有这个 id；查不到就 **fail-closed**（`LAUNCHER_RUNTIME_MISSING`），
//!    绝不"猜一个 exe 跑起来"。
//!
//! 注册发生在组合根（`lib.rs` → `games::register_drivers`）：`engine` 不 import `games`，
//! 游戏知识留在 `games/`。

mod direct;
mod external;
pub mod package;

pub use direct::DirectExecutableDriver;
pub use external::ExternalRuntimeDriver;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::runtime::{RuntimeCapabilities, RuntimeDriver, RuntimeRef};

fn registry() -> &'static Mutex<BTreeMap<String, Arc<dyn RuntimeDriver>>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<String, Arc<dyn RuntimeDriver>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// 登记一个驱动；同 id 重复登记以后来者为准（测试与热更新都不需要报错面）。
pub fn register(driver: Arc<dyn RuntimeDriver>) {
    let id = driver.id().to_string();
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, driver);
}

/// 已登记的驱动 id（诊断与测试用）。
pub fn registered_ids() -> Vec<String> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect()
}

pub fn capabilities_of(runtime: &RuntimeRef) -> Option<RuntimeCapabilities> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(runtime.id.as_str())
        .map(|driver| driver.capabilities())
}

/// 实例 → 驱动。`None` 走直启；未知运行时不降级。
pub fn driver_for(runtime: Option<&RuntimeRef>) -> LauncherResult<Arc<dyn RuntimeDriver>> {
    let Some(runtime) = runtime else {
        return Ok(Arc::new(DirectExecutableDriver));
    };
    if let Some(driver) = registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(runtime.id.as_str())
        .cloned()
    {
        return Ok(driver);
    }
    Err(
        LauncherErrorDto::new(ErrorCode::RuntimeMissing, "实例声明的运行时在本机不可用").detail(
            format!(
                "runtimeId={} version={} channel={}（已登记：{}）",
                runtime.id,
                runtime.version,
                runtime.channel,
                {
                    let ids = registered_ids();
                    if ids.is_empty() {
                        "无".to_string()
                    } else {
                        ids.join("、")
                    }
                }
            ),
        ),
    )
}
