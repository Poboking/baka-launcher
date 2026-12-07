//! 只读游戏基座：版本化、可被多个实例共享。
//!
//! `root` 是相对 `data/` 的 posix 路径；绝对落点只由 `paths::LauncherLayout` 拼。

use serde::{Deserialize, Serialize};

fn default_source_kind() -> String {
    "import".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaseSource {
    #[serde(default = "default_source_kind")]
    pub kind: String,
    #[serde(default)]
    pub url: Option<String>,
}

impl BaseSource {
    pub fn imported() -> Self {
        Self {
            kind: default_source_kind(),
            url: None,
        }
    }
}

/// `base.json`。`identity` 由 P2 清单填充；P1 允许为空，但字段必须存在。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaseInstall {
    pub schema_version: u32,
    pub id: String,
    pub game_id: String,
    pub version: String,
    pub root: String,
    pub identity: String,
    pub source: BaseSource,
    pub created_at: String,
}

impl BaseInstall {
    pub fn imported(
        id: impl Into<String>,
        game_id: impl Into<String>,
        root: impl Into<String>,
        created_at: impl Into<String>,
    ) -> Self {
        Self {
            schema_version: 2,
            id: id.into(),
            game_id: game_id.into(),
            version: "imported".to_string(),
            root: root.into(),
            identity: String::new(),
            source: BaseSource::imported(),
            created_at: created_at.into(),
        }
    }

    /// 清单身份形如 `blake3:<tree>`；空字符串表示尚未建立清单。
    pub fn with_identity(mut self, identity: impl Into<String>) -> Self {
        self.identity = identity.into();
        self
    }
}
