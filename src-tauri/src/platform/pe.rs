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

    /// 是不是 .NET Framework 那一代（CLR 2 / CLR 4）。两者的运行时由系统组件提供，
    /// 与 `dotnet/shared` 下的 .NET 6+ 完全无关——判错就会把能跑的拦下来。
    pub fn is_net_framework(&self) -> bool {
        matches!(
            self.clr_version.as_deref(),
            Some("v2.0.50727") | Some("v4.0.30319")
        )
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
    let end = version.iter().position(|b| *b == 0).unwrap_or(version.len());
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
/// 只看文件头 2 MiB：apphost 的导入信息就在这几页里，不需要读完整包。
pub fn needs_core_runtime(path: &Path) -> bool {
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
        assert!(image.is_net_framework(), "{image:?}");
        assert_eq!(image.clr_version.as_deref(), Some("v4.0.30319"));
        assert_eq!(image.arch(), "x86");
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