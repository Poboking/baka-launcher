//! 第三方签名运行时驱动（`DESIGN.md` §9.3）：**只按模板拼参**，不接受任意 shell。
//!
//! 安全边界：
//! - 程序路径 = 运行时目录 + 清单里的 `entry`，且必须落在运行时目录内（`resolve_relative` 已复核）；
//! - 参数 = 清单里的模板逐字替换 `{entry}` / `{gameRoot}` / `{runtimeDir}` / `{instanceId}`，
//!   不做字符串拼接、不经过 shell、不做变量展开；
//! - 模板里的未知占位符在安装期就被拒（`runtime::package::manifest_problem`），到这里只会是已校验的模板。
//!
//! 能力位来自清单：第三方运行时可以声明 `nativeMods` 等，UI 只读能力位，不猜身份。

use std::collections::BTreeMap;

use crate::core::runtime::{
    InProcessSpec, LaunchSpec, PrepareContext, PrepareError, ProbeIssue, RuntimeCapabilities,
    RuntimeDriver, RuntimePlan, INPROCESS_ENTRY_SYMBOL,
};
use crate::core::runtime_pkg::{RuntimeHostKind, RuntimePackage};
use crate::engine::paths;
use crate::engine::process::{build_env, validate_argv};

use std::path::{Path, PathBuf};

pub struct ExternalRuntimeDriver {
    package: RuntimePackage,
    /// `launcher/runtime/<id>/<version>/`
    root: PathBuf,
}

impl ExternalRuntimeDriver {
    pub fn new(package: RuntimePackage, root: PathBuf) -> Self {
        Self { package, root }
    }

    fn entry_path(&self) -> Result<PathBuf, PrepareError> {
        let entry =
            paths::resolve_relative(&self.root, self.package.entry_relative()).map_err(|err| {
                PrepareError::new("运行时入口路径不可用").detail(err.detail.unwrap_or(err.message))
            })?;
        if !entry.is_file() {
            return Err(PrepareError::new("运行时入口文件缺失").detail(entry.display().to_string()));
        }
        Ok(entry)
    }

    fn expand(&self, ctx: &PrepareContext, entry: &Path) -> Result<Vec<String>, PrepareError> {
        if self.package.args.is_empty() {
            return Err(PrepareError::new("运行时包没有声明参数模板").detail(self.package.tag()));
        }
        let runtime_dir = self.root.to_string_lossy().to_string();
        let game_root = ctx.game_root.to_string_lossy().to_string();
        let entry_text = entry.to_string_lossy().to_string();
        let args: Vec<String> = self
            .package
            .args
            .iter()
            .map(|arg| {
                arg.replace("{entry}", &entry_text)
                    .replace("{gameRoot}", &game_root)
                    .replace("{runtimeDir}", &runtime_dir)
                    .replace("{instanceId}", &ctx.instance_id)
            })
            .collect();
        Ok(args)
    }
}

impl RuntimeDriver for ExternalRuntimeDriver {
    fn id(&self) -> &str {
        &self.package.id
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        self.package.capabilities
    }

    fn probe(&self, ctx: &PrepareContext) -> Vec<ProbeIssue> {
        let mut issues = Vec::new();
        match self.entry_path() {
            Ok(_) => {}
            Err(err) => issues.push(ProbeIssue {
                code: "runtime-entry-missing".to_string(),
                message: err.message,
                detail: err.detail,
            }),
        }
        if self.package.kind == "jar" && !crate::engine::runtime::package::jdk_present() {
            issues.push(ProbeIssue {
                code: "runtime-jdk-missing".to_string(),
                message: match self.package.requires.jdk.as_deref() {
                    Some(min) => format!("需要 JDK {min} 或更高版本（本机没找到 java）"),
                    None => "需要 JDK（本机没找到 java）".to_string(),
                },
                detail: Some(self.package.tag()),
            });
        }
        if !ctx.game_root.is_dir() {
            issues.push(ProbeIssue {
                code: "game-root-missing".to_string(),
                message: "游戏目录不存在".to_string(),
                detail: Some(ctx.game_root.display().to_string()),
            });
        }
        issues
    }

    fn prepare(&self, ctx: &PrepareContext) -> Result<LaunchSpec, PrepareError> {
        let entry = self.entry_path()?;
        let args = self.expand(ctx, &entry)?;
        validate_argv(&args)
            .map_err(|err| PrepareError::new(err.message).detail(err.detail.unwrap_or_default()))?;
        let mut env: BTreeMap<String, String> = build_env(&ctx.executable_env)
            .map_err(|err| PrepareError::new(err.message).detail(err.detail.unwrap_or_default()))?;
        env.insert(
            "BAKA_RUNTIME_DIR".to_string(),
            self.root.to_string_lossy().to_string(),
        );
        Ok(LaunchSpec {
            program: entry,
            args,
            // 运行时进程的工作目录恒为游戏根：第三方运行时不许要求"在它自己目录里跑"，
            // 否则相对路径会落进启动器数据目录。
            cwd: ctx.game_root.clone(),
            env,
            window_mode: ctx.window_mode.clone(),
            kill_tree_on_close: true,
        })
    }

    /// 进程内形态：`kind=lib/framework` 的包**只能**走这里。
    ///
    /// 三处与进程形态不同，都是形态本身决定的，不是妥协：
    /// - 没有 argv 模板也能跑（`args` 为空就是空表），所以不套 `expand` 的非空闸；
    /// - 没有 cwd / env 的概念，运行根直接给 `data_root`；
    /// - 入口符号是宿主的 C ABI，包清单改不了（改了就是隐式加载任意符号）。
    fn plan(&self, ctx: &PrepareContext) -> Result<RuntimePlan, PrepareError> {
        match self.package.host_kind() {
            RuntimeHostKind::Process => self.prepare(ctx).map(RuntimePlan::Process),
            RuntimeHostKind::InProcess => {
                let entry = self.entry_path()?;
                let args = if self.package.args.is_empty() {
                    Vec::new()
                } else {
                    self.expand(ctx, &entry)?
                };
                validate_argv(&args).map_err(|err| {
                    PrepareError::new(err.message).detail(err.detail.unwrap_or_default())
                })?;
                Ok(RuntimePlan::InProcess(InProcessSpec {
                    data_root: ctx.game_root.clone(),
                    library: entry,
                    symbol: INPROCESS_ENTRY_SYMBOL.to_string(),
                    args,
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(game_root: PathBuf) -> PrepareContext {
        PrepareContext {
            instance_id: "inst-1".to_string(),
            game_root,
            executable_relative_path: String::new(),
            executable_args: Vec::new(),
            executable_env: BTreeMap::new(),
            window_mode: "auto".to_string(),
            save_roots: Vec::new(),
            content_roots: Vec::new(),
            runtime: None,
        }
    }

    fn package(args: Vec<&str>) -> RuntimePackage {
        RuntimePackage {
            schema_version: 1,
            id: "kotera".to_string(),
            version: "0.4.2".to_string(),
            kind: "jar".to_string(),
            entry: "kotera-host.jar".to_string(),
            args: args.into_iter().map(str::to_string).collect(),
            capabilities: RuntimeCapabilities {
                native_mods: true,
                ..Default::default()
            },
            files: Vec::new(),
            requires: Default::default(),
        }
    }

    /// 风险：运行时入口被拼到运行时目录外，等于允许包执行任意路径。
    #[test]
    fn entry_must_stay_inside_runtime_dir() {
        let root = std::env::temp_dir().join(format!("baka-ext-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let game = root.join("game");
        std::fs::create_dir_all(&game).unwrap();

        let mut bad = package(vec!["-jar", "{entry}"]);
        bad.entry = "../outside.jar".to_string();
        let driver = ExternalRuntimeDriver::new(bad, root.clone());
        let err = driver
            .prepare(&context(game.clone()))
            .expect_err("逃逸入口必须拒");
        assert!(err.message.contains("入口"), "{}", err.message);

        let good = package(vec!["-jar", "{entry}", "{gameRoot}", "{instanceId}"]);
        std::fs::write(root.join("kotera-host.jar"), b"fake").unwrap();
        let driver = ExternalRuntimeDriver::new(good, root.clone());
        let spec = driver.prepare(&context(game.clone())).expect("正常模板");
        assert_eq!(spec.program, root.join("kotera-host.jar"));
        assert_eq!(
            spec.args,
            vec![
                "-jar".to_string(),
                root.join("kotera-host.jar").to_string_lossy().to_string(),
                game.to_string_lossy().to_string(),
                "inst-1".to_string(),
            ]
        );
        assert_eq!(spec.cwd, game);
        assert_eq!(driver.capabilities().native_mods, true);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 风险：没有参数模板就硬跑，等于让第三方运行时拿到一个它不认识的 argv。
    #[test]
    fn missing_template_is_refused() {
        let root = std::env::temp_dir().join(format!("baka-ext-empty-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("kotera-host.jar"), b"fake").unwrap();
        let driver = ExternalRuntimeDriver::new(package(Vec::new()), root.clone());
        let err = driver
            .prepare(&context(root.clone()))
            .expect_err("空模板必须拒");
        assert!(err.message.contains("参数模板"), "{}", err.message);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 风险：进程内运行时（`kind=lib`）被当成进程起——在禁止 `execve` 的平台上是假成功，
    /// 在桌面上则会拿 `.so`/`.dylib` 去 `Command::new`，报一句和玩家无关的 OS 错。
    #[test]
    fn in_process_package_plans_in_process_not_a_process() {
        let root = std::env::temp_dir().join(format!("baka-ext-lib-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("libera.so"), b"fake").unwrap();
        let mut lib = package(Vec::new());
        lib.kind = "lib".to_string();
        lib.entry = "libera.so".to_string();
        let driver = ExternalRuntimeDriver::new(lib, root.clone());
        let plan = driver
            .plan(&context(root.clone()))
            .expect("进程内包必须能出计划");
        match plan {
            RuntimePlan::InProcess(spec) => {
                assert_eq!(spec.data_root, root);
                assert_eq!(spec.library, root.join("libera.so"));
                assert_eq!(spec.symbol, INPROCESS_ENTRY_SYMBOL);
                assert!(spec.args.is_empty(), "没写模板就是空参数，不是错误");
            }
            other => panic!("进程内包不许变成进程形态：{}", other.host_kind()),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 风险：老包（`kind=jar`）走 `plan` 时形态变了，Kotera 桌面链路被静默改道。
    #[test]
    fn process_package_plans_as_process() {
        let root = std::env::temp_dir().join(format!("baka-ext-proc-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("kotera-host.jar"), b"fake").unwrap();
        let driver = ExternalRuntimeDriver::new(package(vec!["-jar", "{entry}"]), root.clone());
        let plan = driver
            .plan(&context(root.clone()))
            .expect("进程包必须能出计划");
        assert_eq!(plan.host_kind(), "process");
        let _ = std::fs::remove_dir_all(&root);
    }
}
