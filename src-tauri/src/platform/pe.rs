//! PE 头像只读解析：这个 exe 是不是托管程序集、CLR 是哪一代、机器位是什么。
//!
//! 为什么需要它：era 系的启动文件识别原先只看文件名是不是 `emuera*`。改名引擎
//! （`eraQueenA+.exe`、`EraSQN.exe`）因此永远判不出来，被当成"包里没有引擎"，
//! 于是被塞了一份外来的兜底引擎。判"是不是 era 引擎"需要事实，而不是命名习惯。
//!
//! 口径：只读 PE 头 + 节表 + CLR 头 + 元数据版本串，几十 KB 级随机读，**不扫全文件**。
//! 平台事实留在 `platform/`（`DESIGN.md` §19），"哪些算 era 引擎"的取舍在 `games/`。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// 托管程序集的画像。`clr_version` 是元数据版本串（`v4.0.30319` / `v2.0.50727`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedImage {
    /// `IMAGE_FILE_HEADER.Machine`：0x014C = i386，0x8664 = x64，0xAA64 = arm64。
    pub machine: u16,
    pub clr_version: Option<String>,
}

impl ManagedImage {
    /// 机器位的展示名。CLR 的 AnyCPU 程序集也常报 0x014C，这里只作展示与排序，
    /// 不做"能不能跑"的判断（那由系统执行时决定）。
    pub fn arch(&self) -> &'static str {
        match self.machine {
            0x8664 => "x64",
            0xAA64 => "arm64",
            0x01C4 => "arm",
            _ => "x86",
        }
    }

    /// 需要 .NET Framework 3.5（CLR 1.x / 2.x）。Win10/11 默认未启用这一可选功能，
    /// 不能拿「有 .NET Framework 4.x」来代替。
    pub fn needs_legacy_framework(&self) -> bool {
        matches!(
            self.clr_version.as_deref(),
            Some(version) if version.starts_with("v1.") || version.starts_with("v2.")
        )
    }

    /// 需要 .NET Framework 4.x（CLR 4）。
    pub fn needs_framework4(&self) -> bool {
        self.clr_version.as_deref() == Some("v4.0.30319")
    }

    /// 这个镜像能不能在当前系统架构上启动（x86 程序可在 x64/ARM64 上跑）。
    pub fn runnable_on_host(&self) -> bool {
        arch_runs_on(host_arch(), self.machine)
    }
}

/// 宿主真实 OS 架构（不是启动器进程的位数）：32 位进程跑在 64 位系统上时，
/// `PROCESSOR_ARCHITEW6432` 才是 OS 架构，`PROCESSOR_ARCHITECTURE` 仍是 x86。
pub fn host_arch() -> &'static str {
    #[cfg(windows)]
    {
        let raw = std::env::var("PROCESSOR_ARCHITEW6432")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| std::env::var("PROCESSOR_ARCHITECTURE").ok())
            .unwrap_or_default();
        match raw.trim().to_ascii_lowercase().as_str() {
            "amd64" | "x64" => "amd64",
            "arm64" => "arm64",
            "x86" | "i386" | "i686" => "x86",
            _ => "unknown",
        }
    }
    #[cfg(not(windows))]
    {
        "unknown"
    }
}

/// 纯判据：PE `Machine` 能否在指定系统架构上运行。
/// 未知架构一律放行（宁可让系统自己报错，也不误拦能跑的程序）。
pub fn arch_runs_on(host: &str, machine: u16) -> bool {
    if host == "unknown" {
        return true;
    }
    match machine {
        0x014C => matches!(host, "x86" | "amd64" | "arm64"),
        0x8664 => matches!(host, "amd64" | "arm64"),
        0xAA64 => host == "arm64",
        0x01C4 => matches!(host, "arm" | "arm64"),
        _ => true,
    }
}

const DOS_SIGNATURE: u16 = 0x5A4D; // MZ
const PE_SIGNATURE: u32 = 0x0000_4550; // "PE\0\0"
const MAGIC_PE32: u16 = 0x010B;
const MAGIC_PE32_PLUS: u16 = 0x020B;
/// 可选头 data directory 里 CLR 运行时头的位置（COM descriptor）。
const DIR_CLR: usize = 14;

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 读文件的一段；越界 / 读失败一律 `None`（外部输入不进 panic 路径）。
fn read_at(file: &mut File, offset: u64, len: usize) -> Option<Vec<u8>> {
    let mut buffer = vec![0u8; len];
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut buffer).ok()?;
    Some(buffer)
}

/// 解析一个 exe。不是 PE、被截断、节表越界都返回 `None`——那不是我们能启动的东西。
pub fn inspect(path: &Path) -> Option<ManagedImage> {
    let mut file = File::open(path).ok()?;
    // 头部不需要整个文件：1 KiB 足够覆盖 DOS 头 + 签名 + COFF 头 + 可选头前段。
    let head = read_at(&mut file, 0, 1024)?;
    if u16_at(&head, 0)? != DOS_SIGNATURE {
        return None;
    }
    let pe_offset = u32_at(&head, 0x3C)? as usize;
    // PE 头 + 签名 + 20 字节 COFF 头 + 可选头前缀，必须在首个 1 KiB 里读得完；
    // 读不完说明 e_lfanew 有病，直接当非 PE。
    let nt = read_at(&mut file, pe_offset as u64, 24 + 2)?;
    if u32_at(&nt, 0)? != PE_SIGNATURE {
        return None;
    }
    let machine = u16_at(&nt, 4)?;
    let section_count = u16_at(&nt, 6)? as usize;
    let optional_size = u16_at(&nt, 20)? as usize;
    let optional_offset = pe_offset + 24;
    // 可选头最多 240 字节（PE32+ 含数据目录 16 项），按声明长度读但不无限读。
    let optional_len = optional_size.min(512);
    let optional = read_at(&mut file, optional_offset as u64, optional_len)?;
    let magic = u16_at(&optional, 0)?;
    let (dir_base, declared_dirs) = match magic {
        MAGIC_PE32 => (96usize, u32_at(&optional, 92)? as usize),
        MAGIC_PE32_PLUS => (112usize, u32_at(&optional, 108)? as usize),
        _ => return None,
    };
    if declared_dirs <= DIR_CLR {
        // 没有第 15 项 = 没有 CLR 头 = 原生程序。
        return Some(ManagedImage {
            machine,
            clr_version: None,
        });
    }
    let clr_rva = u32_at(&optional, dir_base + DIR_CLR * 8)? as usize;
    let clr_size = u32_at(&optional, dir_base + DIR_CLR * 8 + 4)? as usize;
    if clr_rva == 0 || clr_size == 0 {
        return Some(ManagedImage {
            machine,
            clr_version: None,
        });
    }
    // 节表紧跟可选头：一节点 40 字节。
    let section_offset = optional_offset + optional_size;
    let section_bytes = read_at(&mut file, section_offset as u64, section_count * 40)?;
    let clr_offset = rva_to_offset(&section_bytes, section_count, clr_rva)?;
    // IMAGE_COR20_HEADER：cb / Major / Minor / MetaData(RVA,Size) —— 24 字节够走到元数据。
    let cor = read_at(&mut file, clr_offset as u64, 24)?;
    let meta_rva = u32_at(&cor, 8)? as usize;
    if meta_rva == 0 {
        return Some(ManagedImage {
            machine,
            clr_version: None,
        });
    }
    let meta_offset = rva_to_offset(&section_bytes, section_count, meta_rva)?;
    // 元数据根：Signature(4) Major(2) Minor(2) Reserved(4) VersionLength(4) Version。
    let root = read_at(&mut file, meta_offset as u64, 16)?;
    if u32_at(&root, 0)? != 0x424A_5342 {
        // "BSJB"：不是托管元数据根，别猜。
        return Some(ManagedImage {
            machine,
            clr_version: None,
        });
    }
    let version_len = (u32_at(&root, 12)? as usize).min(64);
    let version = read_at(&mut file, meta_offset as u64 + 16, version_len)?;
    let end = version
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(version.len());
    let clr_version = String::from_utf8_lossy(&version[..end]).trim().to_string();
    Some(ManagedImage {
        machine,
        clr_version: if clr_version.is_empty() {
            None
        } else {
            Some(clr_version)
        },
    })
}

/// 这个 exe 是不是「框架依赖的 .NET 6+」apphost：本身是原生程序，但会把宿主
/// `hostfxr.dll` 拉起来。这类程序缺运行时时不回报错误，只弹个框就退出。
///
/// 优先看 PE 导入表里有没有 `hostfxr.dll`（自包含单文件也常带 `hostfxr` 字符串，
/// 只扫字节会把不需要共享运行时的程序误拦）；导入表看不到时，仅在同目录存在
/// `<stem>.runtimeconfig.json` 的前提下才回退到字节探查（延迟加载的 apphost）。
pub fn needs_core_runtime(path: &Path) -> bool {
    if imports_dll(path, "hostfxr.dll") {
        return true;
    }
    if !path.with_extension("runtimeconfig.json").is_file() {
        return false;
    }
    const NEEDLE: &[u8] = b"hostfxr";
    const LIMIT: usize = 2 * 1024 * 1024;
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut buffer = vec![0u8; LIMIT];
    let read = file.read(&mut buffer).unwrap_or(0);
    buffer[..read]
        .windows(NEEDLE.len())
        .any(|window| window == NEEDLE)
}

/// PE 导入表里是否引用了指定 DLL（大小写不敏感）。
fn imports_dll(path: &Path, wanted: &str) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let Some(head) = read_at(&mut file, 0, 1024) else {
        return false;
    };
    if u16_at(&head, 0) != Some(DOS_SIGNATURE) {
        return false;
    }
    let Some(pe_offset) = u32_at(&head, 0x3C).map(|value| value as usize) else {
        return false;
    };
    let Some(nt) = read_at(&mut file, pe_offset as u64, 24) else {
        return false;
    };
    if u32_at(&nt, 0) != Some(PE_SIGNATURE) {
        return false;
    }
    let Some(section_count) = u16_at(&nt, 6).map(|value| value as usize) else {
        return false;
    };
    let Some(optional_size) = u16_at(&nt, 20).map(|value| value as usize) else {
        return false;
    };
    let optional_offset = pe_offset + 24;
    let optional_len = optional_size.min(512);
    let Some(optional) = read_at(&mut file, optional_offset as u64, optional_len) else {
        return false;
    };
    let Some(magic) = u16_at(&optional, 0) else {
        return false;
    };
    let (dir_base, declared_dirs) = match magic {
        MAGIC_PE32 => (96usize, u32_at(&optional, 92).unwrap_or(0) as usize),
        MAGIC_PE32_PLUS => (112usize, u32_at(&optional, 108).unwrap_or(0) as usize),
        _ => return false,
    };
    if declared_dirs <= 1 {
        return false;
    }
    let Some(import_rva) = u32_at(&optional, dir_base + 8).map(|value| value as usize) else {
        return false;
    };
    if import_rva == 0 {
        return false;
    }
    let Some(section_bytes) = read_at(
        &mut file,
        (optional_offset + optional_size) as u64,
        section_count.saturating_mul(40),
    ) else {
        return false;
    };
    let Some(import_offset) = rva_to_offset(&section_bytes, section_count, import_rva) else {
        return false;
    };
    // 导入表描述符最多看 512 项：正常程序远小于这个数，坏文件也不会读爆。
    for index in 0..512 {
        let Some(desc) = read_at(&mut file, import_offset as u64 + (index * 20) as u64, 20) else {
            return false;
        };
        if desc.iter().all(|byte| *byte == 0) {
            break;
        }
        let Some(name_rva) = u32_at(&desc, 12).map(|value| value as usize) else {
            continue;
        };
        if name_rva == 0 {
            continue;
        }
        let Some(name_offset) = rva_to_offset(&section_bytes, section_count, name_rva) else {
            continue;
        };
        let Some(name) = read_cstr_at(&mut file, name_offset as u64, 256) else {
            continue;
        };
        if name.eq_ignore_ascii_case(wanted) {
            return true;
        }
    }
    false
}

fn read_cstr_at(file: &mut File, offset: u64, max: usize) -> Option<String> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buffer = vec![0u8; max];
    let read = file.read(&mut buffer).ok()?;
    let end = buffer[..read].iter().position(|byte| *byte == 0)?;
    std::str::from_utf8(&buffer[..end]).ok().map(str::to_string)
}

/// RVA → 文件偏移。落在哪个节就减去节起点；越界即 `None`。
fn rva_to_offset(sections: &[u8], count: usize, rva: usize) -> Option<usize> {
    for index in 0..count {
        let base = index * 40;
        let virtual_size = u32_at(sections, base + 8)? as usize;
        let virtual_address = u32_at(sections, base + 12)? as usize;
        let raw_size = u32_at(sections, base + 16)? as usize;
        let raw_pointer = u32_at(sections, base + 20)? as usize;
        let span = virtual_size.max(raw_size);
        if rva >= virtual_address && rva < virtual_address.saturating_add(span) {
            let delta = rva - virtual_address;
            if delta >= raw_size {
                // 落在节的未初始化区（.bss）：文件里没有对应字节。
                return None;
            }
            return Some(raw_pointer + delta);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/engine/Emuera1824+v24.exe")
    }

    /// 风险：PE 解析把 .NET Framework 的引擎认成原生程序（或反过来），
    /// `.NET` 预检随之失灵，玩家看到"点了没反应"。
    #[test]
    fn reads_clr_version_of_a_real_engine() {
        let image = inspect(&asset()).expect("内置引擎必须可解析");
        assert!(image.needs_framework4(), "{image:?}");
        assert!(!image.needs_legacy_framework(), "{image:?}");
        assert_eq!(image.clr_version.as_deref(), Some("v4.0.30319"));
        assert_eq!(image.arch(), "x86");
        assert!(
            !needs_core_runtime(&asset()),
            "Framework 引擎不是 core apphost"
        );
    }

    /// 风险：把 CLR 1.x 当成未知/原生程序放过，缺 3.5 的机器上仍然启动即失败。
    #[test]
    fn treats_all_legacy_clr_versions_as_framework35() {
        for version in ["v1.0.3705", "v1.1.4322", "v2.0.50727"] {
            let image = ManagedImage {
                machine: 0x014C,
                clr_version: Some(version.to_string()),
            };
            assert!(image.needs_legacy_framework(), "{version}");
            assert!(!image.needs_framework4(), "{version}");
        }
    }

    /// 风险：把 x64/ARM64 exe 放到不支持的 Windows 上直接拉起，CreateProcess 失败；
    /// 或把 x86 程序在 32 位系统上误拦。
    #[test]
    fn maps_pe_machine_to_host_support() {
        assert!(arch_runs_on("x86", 0x014C));
        assert!(!arch_runs_on("x86", 0x8664));
        assert!(!arch_runs_on("x86", 0xAA64));
        assert!(arch_runs_on("amd64", 0x014C));
        assert!(arch_runs_on("amd64", 0x8664));
        assert!(!arch_runs_on("amd64", 0xAA64));
        assert!(arch_runs_on("arm64", 0x014C));
        assert!(arch_runs_on("arm64", 0x8664));
        assert!(arch_runs_on("arm64", 0xAA64));
        assert!(arch_runs_on("unknown", 0x8664), "未知宿主不误拦");
    }

    fn synthetic_import_pe(import_name: &str) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x600];
        bytes[0..2].copy_from_slice(b"MZ");
        bytes[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        // COFF：machine / section count / optional size
        bytes[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes());
        bytes[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        bytes[0x94..0x96].copy_from_slice(&224u16.to_le_bytes());
        // PE32 optional header
        let optional = 0x98usize;
        bytes[optional..optional + 2].copy_from_slice(&MAGIC_PE32.to_le_bytes());
        bytes[optional + 92..optional + 96].copy_from_slice(&16u32.to_le_bytes());
        // Import directory entry（data directory 下标 1）
        let import_entry = optional + 96 + 8;
        bytes[import_entry..import_entry + 4].copy_from_slice(&0x1010u32.to_le_bytes());
        bytes[import_entry + 4..import_entry + 8].copy_from_slice(&40u32.to_le_bytes());
        // 一个节：RVA 0x1000 -> 文件偏移 0x400
        let section = optional + 224;
        bytes[section + 8..section + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        bytes[section + 12..section + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        bytes[section + 16..section + 20].copy_from_slice(&0x200u32.to_le_bytes());
        bytes[section + 20..section + 24].copy_from_slice(&0x400u32.to_le_bytes());
        // IMAGE_IMPORT_DESCRIPTOR.Name -> RVA 0x1030（偏移 0x430）
        bytes[0x410 + 12..0x410 + 16].copy_from_slice(&0x1030u32.to_le_bytes());
        let name = import_name.as_bytes();
        bytes[0x430..0x430 + name.len()].copy_from_slice(name);
        bytes
    }

    /// 风险：只按 `hostfxr` 字符串判 core apphost，会把自包含单文件误判成缺 .NET 运行时。
    #[test]
    fn detects_core_apphost_from_import_table() {
        let dir = std::env::temp_dir().join(format!("baka-pe-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("app.exe");
        std::fs::write(&exe, synthetic_import_pe("hostfxr.dll")).unwrap();
        assert!(imports_dll(&exe, "HOSTFXR.DLL"));
        assert!(needs_core_runtime(&exe));

        // 只有字符串、没有导入表也没有 runtimeconfig：自包含单文件，不能算框架依赖。
        let self_contained = dir.join("self.exe");
        std::fs::write(&self_contained, b"MZ self-contained hostfxr.dll").unwrap();
        assert!(!needs_core_runtime(&self_contained));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：把 CLR 2 和 CLR 4 混成同一档 → 只查了 .NET Framework 4.x 就放行，
    /// 缺 .NET Framework 3.5 的机器上 v2 引擎直接启动失败（玩家只看到 crashed）。
    #[test]
    fn separates_clr2_from_clr4() {
        let legacy = ManagedImage {
            machine: 0x014C,
            clr_version: Some("v2.0.50727".to_string()),
        };
        assert!(legacy.needs_legacy_framework());
        assert!(!legacy.needs_framework4());
        let modern = ManagedImage {
            machine: 0x014C,
            clr_version: Some("v4.0.30319".to_string()),
        };
        assert!(!modern.needs_legacy_framework());
        assert!(modern.needs_framework4());
    }

    /// 风险：把任意文件当 PE 读，越界 panic 或误判为托管程序集。
    #[test]
    fn rejects_non_pe_input() {
        let dir = std::env::temp_dir().join(format!("baka-pe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let junk = dir.join("junk.exe");
        std::fs::write(&junk, b"MZ\x00\x00not a pe").unwrap();
        assert!(inspect(&junk).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
