//! 传输层的纯数据契约：`engine/fetch` 对外交换的输入词汇。
//!
//! 这里没有任何 I/O：只把"可以被运输的外来地址"表达成类型，让非法形状在构造期被拒绝，
//! 而不是进到 gix / reqwest 里才翻车。

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

/// 已校验的 `https://` git 仓库地址。
///
/// 只认 `https://`：`ssh://` / `git@host:` 需要本机密钥与交互确认，而同步发生在后台任务里，
/// 卡在密码提示上比直接拒绝更糟；以 `-` 开头的串会被下游当成选项（旧实现外挂 git 时的坑），一并拒。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpsRepo(String);

impl HttpsRepo {
    pub fn parse(location: &str) -> LauncherResult<Self> {
        let location = location.trim();
        if location.is_empty() || location.starts_with('-') {
            return Err(rejected(location));
        }
        if location
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err(
                LauncherErrorDto::new(ErrorCode::SourceNotApproved, "git 源地址不合法")
                    .detail("地址含空白或控制字符".to_string()),
            );
        }
        if !location.starts_with("https://") {
            return Err(LauncherErrorDto::new(
                ErrorCode::SourceNotApproved,
                "git 源只接受 https:// 仓库地址",
            )
            .detail(location.to_string()));
        }
        Ok(Self(location.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn rejected(location: &str) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::SourceNotApproved, "git 源地址不合法")
        .detail(location.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 风险：把 `git@host:` 或 `--upload-pack=...` 之类的串当地址塞进运输层，
    /// 轻则卡在密码提示上，重则让下游执行别的协议/命令。
    #[test]
    fn only_https_repo_urls_are_accepted() {
        assert!(HttpsRepo::parse("https://github.com/owner/repo.git").is_ok());
        for bad in [
            "git@github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo.git",
            "--upload-pack=calc",
            "http://example.com/repo.git",
            "https://example.com/a b",
            "",
        ] {
            assert!(HttpsRepo::parse(bad).is_err(), "必须拒：{bad}");
        }
    }
}
