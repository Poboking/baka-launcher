//! .NET 运行时存在性（只读、不联网）。
//!
//! 为什么需要它：era 系引擎用到三代互不相干的运行时，判错哪一边都是「点了没反应」：
//!
//! - **.NET Framework 3.5**（CLR `v1.x` / `v2.0.50727`，旧版 Emuera、`eraQueenA+.exe` 这类改名引擎）：
//!   由 Windows 可选功能「.NET Framework 3.5」提供。Win10/11 默认未启用，直接拉起进程会
//!   被 CLR 拒绝，系统弹出的安装提示又随进程树一起被回收，玩家只看到 `crashed`。
//!   判据是注册表 `NDP\v3.5\Install == 1`——**不能**拿装着的 .NET Framework 4.x 顶替。
//! - **.NET Framework 4.x**（CLR `v4.0.30319`，本家 Emuera 1824 系、`Emuera1824+v24`）：
//!   Win10/11 自带；判据是 `NDP\v4\Full\Install == 1` 或 `Release` 存在（4.0+）。
//! - **.NET 6+**（框架依赖的 apphost，如某些 skia 魔改分支）：读取 exe 同目录的
//!   `<stem>.runtimeconfig.json`，按框架名、版本与 `rollForward` 逐一核对 `dotnet/shared/`；
//!   读不到配置时才退回「有任一共享框架目录」的粗判，宁可漏判也不误拦。
//!
//! 判据都只看本机状态：宁可漏判，也不要在玩家的机器上把能跑的游戏拦下来。

use std::path::{Path, PathBuf};

use super::pe::ManagedImage;

/// 启动前能确定的一类「缺 .NET」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingRuntime {
    Framework35,
    Framework4,
    /// 已是可直接展示给排障的细节串（含缺的框架名与版本）。
    Core(String),
}

/// 按二进制画像与本机状态判断缺哪一代 .NET（`None` = 本机能跑）。
pub fn missing_runtime(program: &Path, image: &ManagedImage) -> Option<MissingRuntime> {
    if image.needs_legacy_framework() && !framework35_present() {
        return Some(MissingRuntime::Framework35);
    }
    if image.needs_framework4() && !framework4_present() {
        return Some(MissingRuntime::Framework4);
    }
    if image.clr_version.is_none() && super::pe::needs_core_runtime(program) {
        if let Some(detail) = core_runtime_issue(program) {
            return Some(MissingRuntime::Core(detail));
        }
    }
    None
}

/// 框架依赖的 .NET 6+ 程序在本机缺什么（`None` = 满足或无法判定）。
///
/// 优先读 `<stem>.runtimeconfig.json`：自包含（`includedFrameworks`）直接放行；
/// 框架依赖则按 `frameworks[]` / `framework` 的框架名、版本下限与 `rollForward` 校验；
/// 配置缺失或无法解析时退回「`dotnet/shared` 下有任一共享框架」的粗判。
pub fn core_runtime_issue(program: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        windows_core_runtime_issue(program)
    }
    #[cfg(not(windows))]
    {
        let _ = program;
        None
    }
}

/// 本机有没有 .NET Framework 3.5（CLR 1/2 引擎的运行时，Win10/11 上是可选功能）。
///
/// 判据只认 `NDP\v3.5\Install == 1`：有些机器上 4.x 齐全但 3.5 没启用，
/// 只查 4.x 会把 v2 引擎放过去，随后进程被 CLR 拒绝退出。
pub fn framework35_present() -> bool {
    #[cfg(windows)]
    {
        registry_dword(
            "SOFTWARE\\Microsoft\\NET Framework Setup\\NDP\\v3.5",
            "Install",
        ) == Some(1)
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// 本机有没有 .NET Framework 4.x（本家 Emuera / 内置 v24 引擎的运行时）。
///
/// Win10/11 都自带 4.8；判据认 `NDP\v4\Full\Install == 1` 或 `Release >= 378389`（4.5+），
/// 不拿 .NET 6+ 目录顶替，也不跑 `dotnet --list-runtimes`。
pub fn framework4_present() -> bool {
    #[cfg(windows)]
    {
        const SUBKEY: &str = "SOFTWARE\\Microsoft\\NET Framework Setup\\NDP\\v4\\Full";
        registry_dword(SUBKEY, "Install") == Some(1)
            || registry_dword(SUBKEY, "Release")
                .map(|release| release >= 378_389)
                .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// 读 `HKLM\<subkey>` 下的一个 DWORD。
///
/// .NET 安装键在 64 位与 32 位注册表视图里可能只有一份（32 位进程默认读到
/// WOW6432Node），三种视图依次试：默认视图、显式 32 位、显式 64 位。
#[cfg(windows)]
fn registry_dword(subkey: &str, name: &str) -> Option<u32> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        KEY_WOW64_32KEY, KEY_WOW64_64KEY, RRF_RT_REG_DWORD,
    };

    let subkey: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let value: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

    for view in [0, KEY_WOW64_32KEY, KEY_WOW64_64KEY] {
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: 两个字符串都以 NUL 结尾且在整个调用期间存活；`key` 只在成功时被写入。
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                subkey.as_ptr(),
                0,
                KEY_READ | view,
                &mut key,
            )
        };
        if opened != ERROR_SUCCESS {
            continue;
        }
        let mut data: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: `data`/`size` 指向本函数的栈上变量，类型与 `RRF_RT_REG_DWORD` 一致。
        let read = unsafe {
            RegGetValueW(
                key,
                std::ptr::null(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast(),
                &mut size,
            )
        };
        // SAFETY: `key` 由上面成功的 `RegOpenKeyExW` 打开，只关一次。
        unsafe { RegCloseKey(key) };
        if read == ERROR_SUCCESS && size == 4 {
            return Some(data);
        }
    }
    None
}

#[cfg(windows)]
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeConfig {
    runtime_options: Option<RuntimeOptions>,
}

#[cfg(windows)]
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeOptions {
    framework: Option<FrameworkRef>,
    frameworks: Option<Vec<FrameworkRef>>,
    included_frameworks: Option<Vec<FrameworkRef>>,
    roll_forward: Option<String>,
}

#[cfg(windows)]
#[derive(Debug, serde::Deserialize)]
struct FrameworkRef {
    name: Option<String>,
    version: Option<String>,
}

#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum Requirements {
    SelfContained,
    Shared {
        frameworks: Vec<(String, String)>,
        roll_forward: Option<String>,
    },
}

#[cfg(windows)]
fn parse_requirements(bytes: &[u8]) -> Option<Requirements> {
    let config: RuntimeConfig = serde_json::from_slice(bytes).ok()?;
    let options = config.runtime_options?;
    if options
        .included_frameworks
        .as_ref()
        .map(|list| !list.is_empty())
        .unwrap_or(false)
    {
        return Some(Requirements::SelfContained);
    }
    let mut frameworks = Vec::new();
    let mut push = |entry: FrameworkRef| {
        if let (Some(name), Some(version)) = (entry.name, entry.version) {
            if !name.is_empty() && !version.is_empty() {
                frameworks.push((name, version));
            }
        }
    };
    if let Some(list) = options.frameworks {
        for entry in list {
            push(entry);
        }
    }
    if let Some(single) = options.framework {
        push(single);
    }
    if frameworks.is_empty() {
        return None;
    }
    Some(Requirements::Shared {
        frameworks,
        roll_forward: options.roll_forward,
    })
}

#[cfg(windows)]
fn windows_core_runtime_issue(program: &Path) -> Option<String> {
    let config_path = program.with_extension("runtimeconfig.json");
    if let Ok(bytes) = std::fs::read(&config_path) {
        if let Some(requirements) = parse_requirements(&bytes) {
            match requirements {
                Requirements::SelfContained => return None,
                Requirements::Shared {
                    frameworks,
                    roll_forward,
                } => {
                    let roots = shared_roots();
                    for (name, version) in frameworks {
                        if !framework_satisfied(&name, &version, roll_forward.as_deref(), &roots) {
                            return Some(format!(
                                "未找到 {name} {version} 或兼容版本（dotnet/shared）"
                            ));
                        }
                    }
                    return None;
                }
            }
        }
    }
    if windows_runtime_present() {
        None
    } else {
        Some(
            "未找到 dotnet/shared 下的 Microsoft.WindowsDesktop.App 或 Microsoft.NETCore.App"
                .to_string(),
        )
    }
}

#[cfg(windows)]
fn framework_satisfied(
    name: &str,
    required: &str,
    roll_forward: Option<&str>,
    roots: &[PathBuf],
) -> bool {
    // 清单来自游戏目录，框架名不能带路径分隔符穿越出 shared。
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return true;
    }
    roots.iter().any(|root| {
        let Ok(entries) = std::fs::read_dir(root.join(name)) else {
            return false;
        };
        entries.flatten().any(|entry| {
            entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
                && entry
                    .file_name()
                    .to_str()
                    .map(|installed| framework_version_satisfied(required, installed, roll_forward))
                    .unwrap_or(false)
        })
    })
}

#[cfg(windows)]
fn framework_version_satisfied(
    required: &str,
    installed: &str,
    roll_forward: Option<&str>,
) -> bool {
    let Some(req) = version_tuple(required) else {
        return true;
    };
    let Some(ins) = version_tuple(installed) else {
        return false;
    };
    match roll_forward.unwrap_or("Minor") {
        "Disable" => ins == req,
        "Patch" | "LatestPatch" => ins.0 == req.0 && ins.1 == req.1 && ins >= req,
        "Minor" | "LatestMinor" => ins.0 == req.0 && ins >= req,
        "Major" => ins.0 > req.0 || (ins.0 == req.0 && ins >= req),
        "LatestMajor" => ins >= req,
        _ => ins.0 == req.0 && ins >= req,
    }
}

#[cfg(windows)]
fn version_tuple(raw: &str) -> Option<(u32, u32, u32)> {
    let core = raw.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

#[cfg(windows)]
fn windows_runtime_present() -> bool {
    shared_roots()
        .iter()
        .any(|root| shared_runtime_present(root))
}

/// `dotnet/shared` 的候选落点：64 位、32 位、玩家级安装（`dotnet-install.ps1`
/// 与部分整合包都装在这一档）。
#[cfg(windows)]
fn shared_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(dir) = std::env::var_os(var) {
            roots.push(PathBuf::from(dir).join("dotnet").join("shared"));
        }
    }
    for var in ["DOTNET_ROOT", "DOTNET_ROOT(x86)"] {
        if let Some(dir) = std::env::var_os(var) {
            roots.push(PathBuf::from(dir).join("shared"));
        }
    }
    if let Some(home) = std::env::var_os("LOCALAPPDATA") {
        roots.push(
            PathBuf::from(home)
                .join("Microsoft")
                .join("dotnet")
                .join("shared"),
        );
    }
    roots
}

/// 一个 `shared` 目录里有没有可用的框架版本。
fn shared_runtime_present(shared: &Path) -> bool {
    ["Microsoft.WindowsDesktop.App", "Microsoft.NETCore.App"]
        .iter()
        .any(|framework| any_version(&shared.join(framework)))
}

/// 目录里有任意一个版本子目录 = 装过。空目录或只有文件不算。
fn any_version(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：把「有 Microsoft.WindowsDesktop.App 这个目录」当成装了运行时 ——
    // 空目录（安装失败残留）会让预检放行，玩家仍然点不亮。
    #[test]
    fn empty_runtime_folder_is_not_a_runtime() {
        let root = std::env::temp_dir().join(format!("baka-dotnet-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let desktop = root.join("Microsoft.WindowsDesktop.App");
        std::fs::create_dir_all(&desktop).expect("建临时目录");
        assert!(!shared_runtime_present(&root), "空目录不算装过");
        std::fs::create_dir_all(desktop.join("8.0.27")).expect("建版本目录");
        assert!(shared_runtime_present(&root), "有版本目录才算装过");
        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：只判「装过任意 .NET 6+」就放行 —— 只装了 6.0 的机器上跑 8.0 程序，
    // apphost 弹框退出，玩家又只看到 crashed。
    #[cfg(windows)]
    #[test]
    fn core_runtime_requires_compatible_framework_version() {
        let root = std::env::temp_dir().join(format!("baka-dotnet-ver-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Microsoft.NETCore.App").join("8.0.27")).unwrap();
        std::fs::create_dir_all(root.join("Microsoft.NETCore.App").join("9.0.1")).unwrap();
        let roots = [root.clone()];
        assert!(framework_satisfied(
            "Microsoft.NETCore.App",
            "8.0.0",
            None,
            &roots
        ));
        assert!(!framework_satisfied(
            "Microsoft.NETCore.App",
            "7.0.0",
            None,
            &roots
        ));
        assert!(framework_satisfied(
            "Microsoft.NETCore.App",
            "9.0.0",
            None,
            &roots
        ));
        assert!(!framework_satisfied(
            "Microsoft.NETCore.App",
            "10.0.0",
            None,
            &roots
        ));
        assert!(framework_satisfied(
            "Microsoft.NETCore.App",
            "9.0.0",
            Some("LatestMajor"),
            &roots
        ));
        assert!(!framework_satisfied(
            "Microsoft.NETCore.App",
            "8.0.0",
            Some("Disable"),
            &roots
        ));
        assert!(framework_satisfied(
            "Microsoft.NETCore.App",
            "8.0.27",
            Some("Disable"),
            &roots
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：rollForward 策略把低版本运行时放行（Patch 跨次版本 / Major 同主版本低次版本），
    // 预检通过后 apphost 仍会弹框退出，玩家只看到 crashed。
    #[cfg(windows)]
    #[test]
    fn roll_forward_policies_do_not_accept_lower_or_wrong_minor() {
        assert!(!framework_version_satisfied(
            "6.1.0",
            "6.0.5",
            Some("Patch")
        ));
        assert!(!framework_version_satisfied(
            "6.1.0",
            "6.0.5",
            Some("LatestPatch")
        ));
        assert!(!framework_version_satisfied(
            "8.1.0",
            "8.0.27",
            Some("LatestPatch")
        ));
        assert!(framework_version_satisfied(
            "8.1.5",
            "8.1.9",
            Some("LatestPatch")
        ));
        assert!(framework_version_satisfied("8.1.0", "8.2.0", Some("Minor")));
        assert!(!framework_version_satisfied(
            "6.1.0",
            "6.0.5",
            Some("Major")
        ));
        assert!(framework_version_satisfied("6.1.0", "7.0.0", Some("Major")));
        assert!(!framework_version_satisfied(
            "8.1.0",
            "8.0.27",
            Some("LatestMajor")
        ));
        assert!(framework_version_satisfied(
            "8.1.0",
            "9.0.1",
            Some("LatestMajor")
        ));
    }

    // 风险：自包含程序（includedFrameworks）被当成框架依赖，在没有共享运行时的机器上被误拦。
    #[cfg(windows)]
    #[test]
    fn runtimeconfig_included_frameworks_means_self_contained() {
        let config = br#"{
            "runtimeOptions": {
                "tfm": "net8.0",
                "includedFrameworks": [
                    {"name": "Microsoft.NETCore.App", "version": "8.0.0"}
                ]
            }
        }"#;
        assert_eq!(
            parse_requirements(config),
            Some(Requirements::SelfContained)
        );
        let framework_dependent = br#"{
            "runtimeOptions": {
                "tfm": "net8.0",
                "framework": {"name": "Microsoft.NETCore.App", "version": "8.0.0"},
                "rollForward": "LatestMinor"
            }
        }"#;
        let parsed = parse_requirements(framework_dependent).expect("必须解析出框架要求");
        match parsed {
            Requirements::Shared {
                frameworks,
                roll_forward,
            } => {
                assert_eq!(
                    frameworks,
                    vec![("Microsoft.NETCore.App".to_string(), "8.0.0".to_string())]
                );
                assert_eq!(roll_forward.as_deref(), Some("LatestMinor"));
            }
            other => panic!("应判为共享框架依赖：{other:?}"),
        }
    }
}
