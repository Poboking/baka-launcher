//! 直启驱动：没有声明运行时的实例走这里，行为与 P1 以来完全一致。
//!
//! 它也是所有"跑一个本机 exe"的运行时驱动的基准实现：exe 校验链、argv 白名单、
//! 环境变量白名单三条规则只写在这里一次。

use crate::core::runtime::{
    LaunchSpec, PrepareContext, PrepareError, ProbeIssue, RuntimeCapabilities, RuntimeDriver,
};
use crate::engine::process::{build_env, resolve_executable_in, validate_argv};

pub struct DirectExecutableDriver;

impl RuntimeDriver for DirectExecutableDriver {
    fn id(&self) -> &'static str {
        "direct"
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities::default()
    }

    fn probe(&self, ctx: &PrepareContext) -> Vec<ProbeIssue> {
        let mut issues = Vec::new();
        if let Err(err) = resolve_executable_in(&ctx.game_root, &ctx.executable_relative_path) {
            issues.push(ProbeIssue {
                code: "executable-missing".to_string(),
                message: err.message,
                detail: err.detail,
            });
        }
        issues
    }

    fn prepare(&self, ctx: &PrepareContext) -> Result<LaunchSpec, PrepareError> {
        let program = resolve_executable_in(&ctx.game_root, &ctx.executable_relative_path)
            .map_err(|err| {
                PrepareError::new(err.message).detail(
                    err.detail.unwrap_or_else(|| {
                        format!("relativePath={}", ctx.executable_relative_path)
                    }),
                )
            })?;
        validate_argv(&ctx.executable_args)
            .map_err(|err| PrepareError::new(err.message).detail(err.detail.unwrap_or_default()))?;
        let env = build_env(&ctx.executable_env)
            .map_err(|err| PrepareError::new(err.message).detail(err.detail.unwrap_or_default()))?;
        Ok(LaunchSpec {
            program,
            args: ctx.executable_args.clone(),
            cwd: ctx.game_root.clone(),
            env,
            window_mode: ctx.window_mode.clone(),
            kill_tree_on_close: true,
        })
    }
}
