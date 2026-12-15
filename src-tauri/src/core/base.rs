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
    /// `stable` / `dev`：在线安装记下自己装的是哪条渠道。
    ///
    /// 这一位必须在基座里而不是只在实例里 —— 基座是玩家在「版本」里挑来切去的那一层，
    /// 切回稳定版时他得看得出哪一份是抢先体验版。外部导入没有这个概念（`None`）。
    #[serde(default)]
    pub channel: Option<String>,
    /// 装的时候钉住的那颗 commit（分支归档才有）。开发版靠它认「我装的是哪一天的」。
    #[serde(default)]
    pub sha: Option<String>,
}

impl BaseSource {
    pub fn imported() -> Self {
        Self {
            kind: default_source_kind(),
            url: None,
            channel: None,
            sha: None,
        }
    }

    /// 在线安装的来源标签：渠道 + commit 一起记，缺一个都不算「知道自己是哪一版」。
    pub fn catalog(url: Option<String>, channel: &str, sha: Option<String>) -> Self {
        Self {
            kind: "catalog".to_string(),
            url,
            channel: Some(channel.to_string()),
            sha,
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
