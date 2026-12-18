//! 游戏目录与定义的端口。
//!
//! Host 只该问两件事："这个目录里有什么能启动的"、"这个游戏的定义是什么"。
//! 至于 era 还是别的分支、规则写在哪、JSON 还是代码——都不进 Host。

use serde::Serialize;

/// 目录探测结果：一个可启动候选（wire 形状由存量的 `launcher_game_probe` 契约固定）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameCandidate {
    pub id: String,
    /// 相对探测目录的 exe 路径，包装目录前缀也在里面（保持旧契约）。
    pub relative_path: String,
    /// 游戏根相对探测目录的路径（解压多套一层时非空；空 = 探测目录即游戏根）。
    pub root_relative_path: String,
    pub arch: Option<String>,
    pub recommended: bool,
}

/// 定义里声明的已知可执行体。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownExecutable {
    pub id: String,
    pub file: String,
    pub arch: Option<String>,
    pub recommended: bool,
}

/// 建实例所需的全部静态信息（不含探测结果）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameDefinitionView {
    pub id: String,
    pub name: String,
    pub runtime_id: String,
    pub save_roots: Vec<serde_json::Value>,
    pub content_roots: Vec<serde_json::Value>,
    pub executables: Vec<KnownExecutable>,
    pub catalog_entry_id: Option<String>,
    /// 安装期封套前缀（EraUma = `game`）；`None` = 游戏根就是解包根。
    pub install_prefix: Option<String>,
    /// 可执行体由运行时包提供，安装期不探测/注入内置引擎。
    pub executable_from_runtime: bool,
    /// 运行时钉死版本（`None` = 不钉）。
    pub runtime_version: Option<String>,
    /// 官方发行包是加密 7z 时的解压密码（公开口令）。
    pub archive_password: Option<String>,
}

/// 游戏注册表：定义由组合根登记，调用方按 id 取。
pub trait GameCatalog: Send + Sync {
    /// 列出目录里的可启动候选。
    fn probe(&self, dir: &str) -> Result<Vec<GameCandidate>, String>;

    /// 取游戏定义；未知 id 是错误，不给默认值。
    fn definition(&self, id: &str) -> Result<GameDefinitionView, String>;

    /// 安装流水线装完运行时后回调：把该目录里的专用驱动登记进引擎注册表。
    /// 默认空实现（测试替身不需要）；内置实现会覆盖 EraElectron 这类不吃通用模板的驱动。
    fn register_runtime_drivers(&self, _runtime_root: &std::path::Path) {}
}
