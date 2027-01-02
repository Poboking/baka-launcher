//! 启动器的结构化错误（`LauncherErrorDto`）。
//!
//! 三条口径（`docs/LAUNCHER-ARCHITECTURE.md` §5.6 / §7.1）：
//! - **码是契约字面量**：本枚举只抄 §5.6 里宿主这一批命令真会用到的那些，一个自造同义词都
//!   不许有（`LauncherErrorCode` 在 `plugin-api/src/launcher.ts` 是同一份清单）；
//! - **`message` 是中文人话**，不把 OS 英文错误串直接透传（详情进 `detail`，UI 可折叠）；
//! - **`retryable` 恒有**：契约里它不是可选字段（`LauncherError.retryable: boolean`），
//!   这里只给宿主侧默认值，消费方可以覆盖，UI 只按它决定是否给「重试」按钮。

use serde::{Deserialize, Serialize};

/// 宿主会用到的错误码。字面量逐字对齐 §5.6，**不得新增契约里没有的码**。
///
/// L3a 只点亮其中一部分；L3b（内容包 / 存档）点亮归档 / 内容 / 插件依赖 / 存档回写那几个。
/// 新增码必须先在 `plugin-api` 的 `LauncherErrorCode` 里出现——下面每一条都能在
/// `launcher.ts:496` 的并集里逐字找到。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    InstanceNotFound,
    InstanceBusy,
    InstanceNotReady,
    TrustRequired,
    TrustChanged,
    ExecutableInvalid,
    RuntimeMissing,
    /// 本机没有 .NET 运行时：era 系的启动程序是框架依赖型 .NET 程序，
    /// 缺它时 apphost 自己弹框退出，启动器看到的只是"窗口没了"。
    ///
    /// 和 `RuntimeMissing` 分开是因为玩家要做的事不同：这一档他能自己去装，
    /// 所以错误面上要挂一个下载入口；运行时包缺失只能走工坊/安装流程。
    DotnetMissing,
    SourceNotApproved,
    PathEscape,
    ArchiveInvalid,
    ArchiveLimit,
    ContentConflict,
    ContentBroken,
    PluginDependency,
    SaveRestoreFailed,
    TaskBusy,
    TaskCancelled,
    SchemaUnsupported,
    PlatformUnsupported,
    /// 工坊索引超过保鲜期：远端源连着没同步成功，缓存里的清单已经不配当安装依据。
    ///
    /// （地址/公钥不成立）不是一回事，混用会让玩家看到"目录不可用"这种答非所问的话。
    /// 码必须与 `src/copy/zh-CN.json` 的 `errors` 同步出现。
    WorkshopIndexStale,
    /// 清单里已经没有这条游戏（条目下线、或清单换版后 id 变了）。
    ///
    CatalogMissing,
    /// 清单条目的下载地址已经不存在（HTTP 404 / 410）。
    ///
    /// 2026-12-15 新增：这条原先落 `Internal`，玩家看到「操作未能完成」+ 一串 URL，
    /// 而真相是**上游删了包**——他无论如何重试都不会成功。单列一档，界面才能给
    /// 「已失效」标签并停止再劝他重试。
    SourceGone,
    /// 网盘来源一族的稳定码（`DESIGN.md` §20.2 / §21.1）。网盘失败要能被玩家区分成
    /// 「没登录」「分享失效」「被限流」而不是笼统的「操作失败」。
    NetdiskUnsupported,
    NetdiskAuthRequired,
    NetdiskShareExpired,
    NetdiskRateLimited,
    NetdiskParseFailed,
    NetdiskSidecarUnavailable,
    NetdiskSidecarVersion,
    /// 网盘接口明确拒绝下载文件（如百度返回 9013 / hit black uid file）。
    /// 这类响应是 HTTP 200 的 JSON 错误体，必须与「压缩包损坏」区分开。
    NetdiskDownloadBlocked,
    /// 下载来源返回 HTTP 429：请求过频/并发过高，退避与降并发后仍失败。
    SourceRateLimited,
    SourceHelperUnavailable,
    SourceHelperVersion,
    SourceLinkInvalid,
    SourceQuotaExceeded,
    /// 补丁结构无法安全识别：安装器已把压缩包与解压内容保留到手动安装目录，等待玩家自己放置。
    PatchManualRequired,
    SourceNetwork,
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InstanceNotFound => "LAUNCHER_INSTANCE_NOT_FOUND",
            Self::InstanceBusy => "LAUNCHER_INSTANCE_BUSY",
            Self::InstanceNotReady => "LAUNCHER_INSTANCE_NOT_READY",
            Self::TrustRequired => "LAUNCHER_TRUST_REQUIRED",
            Self::TrustChanged => "LAUNCHER_TRUST_CHANGED",
            Self::ExecutableInvalid => "LAUNCHER_EXECUTABLE_INVALID",
            Self::RuntimeMissing => "LAUNCHER_RUNTIME_MISSING",
            Self::DotnetMissing => "LAUNCHER_DOTNET_MISSING",
            Self::SourceNotApproved => "LAUNCHER_SOURCE_NOT_APPROVED",
            Self::PathEscape => "LAUNCHER_PATH_ESCAPE",
            Self::ArchiveInvalid => "LAUNCHER_ARCHIVE_INVALID",
            Self::ArchiveLimit => "LAUNCHER_ARCHIVE_LIMIT",
            Self::ContentConflict => "LAUNCHER_CONTENT_CONFLICT",
            Self::ContentBroken => "LAUNCHER_CONTENT_BROKEN",
            Self::PluginDependency => "LAUNCHER_PLUGIN_DEPENDENCY",
            Self::SaveRestoreFailed => "LAUNCHER_SAVE_RESTORE_FAILED",
            Self::TaskBusy => "LAUNCHER_TASK_BUSY",
            Self::TaskCancelled => "LAUNCHER_TASK_CANCELLED",
            Self::SchemaUnsupported => "LAUNCHER_SCHEMA_UNSUPPORTED",
            Self::PlatformUnsupported => "LAUNCHER_PLATFORM_UNSUPPORTED",
            Self::WorkshopIndexStale => "LAUNCHER_WORKSHOP_INDEX_STALE",
            Self::CatalogMissing => "LAUNCHER_CATALOG_MISSING",
            Self::SourceGone => "LAUNCHER_SOURCE_GONE",
            Self::NetdiskUnsupported => "LAUNCHER_NETDISK_UNSUPPORTED",
            Self::NetdiskAuthRequired => "LAUNCHER_NETDISK_AUTH_REQUIRED",
            Self::NetdiskShareExpired => "LAUNCHER_NETDISK_SHARE_EXPIRED",
            Self::NetdiskRateLimited => "LAUNCHER_NETDISK_RATE_LIMITED",
            Self::NetdiskParseFailed => "LAUNCHER_NETDISK_PARSE_FAILED",
            Self::NetdiskSidecarUnavailable => "LAUNCHER_NETDISK_SIDECAR_UNAVAILABLE",
            Self::NetdiskSidecarVersion => "LAUNCHER_NETDISK_SIDECAR_VERSION",
            Self::NetdiskDownloadBlocked => "LAUNCHER_NETDISK_DOWNLOAD_BLOCKED",
            Self::SourceRateLimited => "LAUNCHER_SOURCE_RATE_LIMITED",
            Self::SourceHelperUnavailable => "LAUNCHER_SOURCE_HELPER_UNAVAILABLE",
            Self::SourceHelperVersion => "LAUNCHER_SOURCE_HELPER_VERSION",
            Self::SourceLinkInvalid => "LAUNCHER_SOURCE_LINK_INVALID",
            Self::SourceQuotaExceeded => "LAUNCHER_SOURCE_QUOTA_EXCEEDED",
            Self::PatchManualRequired => "LAUNCHER_PATCH_MANUAL_REQUIRED",
            Self::SourceNetwork => "LAUNCHER_SOURCE_NETWORK",
            Self::Internal => "LAUNCHER_INTERNAL",
        }
    }

    /// 宿主侧默认的「可重试」判定：用户能自己再走一遍的才给重试。
    ///
    /// 例：`INSTANCE_BUSY`（等它停）、`TRUST_REQUIRED` / `TRUST_CHANGED`（重新确认）、
    /// `SOURCE_NOT_APPROVED`（重新授权）、`RUNTIME_MISSING`（补运行时）、
    /// `CONTENT_CONFLICT`（改决议后重装）、`ARCHIVE_LIMIT`（换一个小一点的包）；
    /// `PATH_ESCAPE` / `EXECUTABLE_INVALID` / `SCHEMA_UNSUPPORTED` 重试没有意义。
    pub fn retryable(self) -> bool {
        matches!(
            self,
            Self::InstanceBusy
                | Self::TaskBusy
                | Self::TrustRequired
                | Self::TrustChanged
                | Self::SourceNotApproved
                | Self::RuntimeMissing
                | Self::DotnetMissing
                | Self::ContentConflict
                | Self::ArchiveLimit
                | Self::PluginDependency
                | Self::SaveRestoreFailed
                | Self::WorkshopIndexStale
                | Self::CatalogMissing
                | Self::NetdiskAuthRequired
                | Self::NetdiskRateLimited
                | Self::NetdiskSidecarUnavailable
                | Self::NetdiskSidecarVersion
                | Self::NetdiskDownloadBlocked
                | Self::SourceRateLimited
                | Self::SourceHelperUnavailable
                | Self::SourceHelperVersion
                | Self::SourceQuotaExceeded
                | Self::SourceNetwork
        )
    }

    /// 从契约字面量反解（伴随进程回传稳定码时用）。
    pub fn from_contract(code: &str) -> Option<Self> {
        let all = [
            Self::InstanceNotFound,
            Self::InstanceBusy,
            Self::InstanceNotReady,
            Self::TrustRequired,
            Self::TrustChanged,
            Self::ExecutableInvalid,
            Self::RuntimeMissing,
            Self::DotnetMissing,
            Self::SourceNotApproved,
            Self::PathEscape,
            Self::ArchiveInvalid,
            Self::ArchiveLimit,
            Self::ContentConflict,
            Self::ContentBroken,
            Self::PluginDependency,
            Self::SaveRestoreFailed,
            Self::TaskBusy,
            Self::TaskCancelled,
            Self::SchemaUnsupported,
            Self::PlatformUnsupported,
            Self::WorkshopIndexStale,
            Self::CatalogMissing,
            Self::SourceGone,
            Self::NetdiskUnsupported,
            Self::NetdiskAuthRequired,
            Self::NetdiskShareExpired,
            Self::NetdiskRateLimited,
            Self::NetdiskParseFailed,
            Self::NetdiskSidecarUnavailable,
            Self::NetdiskSidecarVersion,
            Self::NetdiskDownloadBlocked,
            Self::SourceRateLimited,
            Self::SourceHelperUnavailable,
            Self::SourceHelperVersion,
            Self::SourceLinkInvalid,
            Self::SourceQuotaExceeded,
            Self::PatchManualRequired,
            Self::SourceNetwork,
            Self::Internal,
        ];
        all.into_iter().find(|item| item.as_str() == code)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LauncherErrorDto {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub retryable: bool,
}

impl LauncherErrorDto {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code: code.as_str().to_string(),
            message: message.into(),
            detail: None,
            retryable: code.retryable(),
        }
    }

    /// 排障细节（路径、退出码、条目名）。**只进 `detail`**，不进 `message`。
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        let text = detail.into();
        if !text.is_empty() {
            self.detail = Some(text);
        }
        self
    }

    /// 显式覆盖可重试判定（少数码在具体上下文里要翻面）。
    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }
}

pub type LauncherResult<T> = Result<T, LauncherErrorDto>;

/// 内部错（读失败 / 解析失败 / 线程池失败…）：一律 `LAUNCHER_INTERNAL` + 细节。
pub fn internal(message: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::Internal, message)
}

/// 常见磁盘/文件系统错误的可执行提示与可重试判定。
///
/// 契约里没有独立的 IO 错误码，仍落 `LAUNCHER_INTERNAL`，但把 OS 错误号归成明确中文原因，
/// 前端按 message 关键字映射玩家文案；无法识别的错误保留 `{what}失败`，仍允许重试。
fn io_reason(code: Option<i32>) -> Option<(&'static str, bool)> {
    // Windows 错误号与 Linux errno 在少量值上重叠，但以下分组各自语义一致：
    // 2/3 = 找不到文件/路径；5 = Windows 拒绝访问，13 = Linux EACCES；32/33 = 占用/锁定；
    // 19/30 = 写保护/只读；21 = 驱动器未就绪；28/39/112 = 磁盘满；
    // 123 = 文件名无效；206/36 = 路径过长；17 = 跨磁盘 rename。
    match code {
        Some(28 | 39 | 112) => Some(("磁盘空间不足", true)),
        Some(32 | 33) => Some(("文件被其他程序占用", true)),
        Some(5 | 13) => Some(("没有访问权限", true)),
        Some(2 | 3) => Some(("找不到文件或目录", true)),
        Some(19 | 30) => Some(("磁盘为只读", true)),
        Some(21) => Some(("磁盘不可用", true)),
        Some(206 | 36) => Some(("文件路径过长", false)),
        Some(123) => Some(("文件名或路径无效", false)),
        Some(17) => Some(("源目录与目标目录不在同一磁盘", false)),
        _ => None,
    }
}

/// 写盘 / 读盘失败的统一包装：人话在前面，OS 串进 `detail`。
pub fn io_failure(what: &str, path: &std::path::Path, err: &std::io::Error) -> LauncherErrorDto {
    let (message, retryable) = match io_reason(err.raw_os_error()) {
        Some((reason, retryable)) => (format!("{what}失败：{reason}"), retryable),
        None => (format!("{what}失败"), true),
    };
    LauncherErrorDto::new(ErrorCode::Internal, message)
        .detail(format!("{}：{err}", path.display()))
        .with_retryable(retryable)
}

/// 平台闸：非 Windows 一律 `LAUNCHER_PLATFORM_UNSUPPORTED`，不做 shell 兜底。
pub fn platform_unsupported(what: &str) -> LauncherErrorDto {
    LauncherErrorDto::new(
        ErrorCode::PlatformUnsupported,
        format!("{what}当前平台不支持"),
    )
    .detail("启动进程只做 Windows 实现（Job Object 杀树）；其它平台明确不提供，不做 shell 兜底。")
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：下载/解压助手时磁盘写满只显示「写入失败」，玩家不知道清空间；前端靠 message 关键字映射。
    #[test]
    fn io_failure_maps_disk_full_to_actionable_message() {
        for code in [28, 39, 112] {
            let err = io_failure(
                "写入助手",
                std::path::Path::new("X:\\baka"),
                &std::io::Error::from_raw_os_error(code),
            );
            assert_eq!(err.code, ErrorCode::Internal.as_str());
            assert!(err.message.contains("磁盘空间不足"), "{err:?}");
        }
        let other = io_failure(
            "写入助手",
            std::path::Path::new("X:\\baka"),
            &std::io::Error::from_raw_os_error(5),
        );
        assert!(!other.message.contains("磁盘空间不足"));
    }

    // 风险：占用/权限/路径过长等常见落盘错误都退化成「写入失败」，前端与玩家都无从处理。
    #[test]
    fn io_failure_classifies_common_os_errors() {
        let cases = [
            (32, "文件被其他程序占用", true),
            (33, "文件被其他程序占用", true),
            (5, "没有访问权限", true),
            (13, "没有访问权限", true),
            (2, "找不到文件或目录", true),
            (19, "磁盘为只读", true),
            (30, "磁盘为只读", true),
            (21, "磁盘不可用", true),
            (206, "文件路径过长", false),
            (36, "文件路径过长", false),
            (17, "不在同一磁盘", false),
        ];
        for (code, reason, retryable) in cases {
            let err = io_failure(
                "解压文件",
                std::path::Path::new("X:\\baka"),
                &std::io::Error::from_raw_os_error(code),
            );
            assert_eq!(err.code, ErrorCode::Internal.as_str());
            assert!(err.message.contains(reason), "code={code} {err:?}");
            assert_eq!(err.retryable, retryable, "code={code} {err:?}");
        }
        // 未知 IO 错误保留可重试，避免任务失败后玩家没有重试入口。
        let unknown = io_failure(
            "解压文件",
            std::path::Path::new("X:\\baka"),
            &std::io::Error::other("unexpected"),
        );
        assert_eq!(unknown.message, "解压文件失败");
        assert!(unknown.retryable);
    }

    #[test]
    fn retryable_covers_update_helper_and_blocked_download() {
        for code in [
            ErrorCode::SourceHelperVersion,
            ErrorCode::NetdiskSidecarVersion,
            ErrorCode::NetdiskDownloadBlocked,
        ] {
            assert!(code.retryable(), "{code:?} 应允许更新/稍后重试");
        }
    }
}
