//! 游戏发行包解压引擎：格式嗅探、加密回退、嵌套包装与整包限额。
//!
//! 与 `engine::archive`（插件 ZIP 容器守卫，针对 `.baka` 内容包契约）分开：
//! 网盘发行的游戏包不遵守插件容器契约，可能是任意格式、任意包装层数、带密码、
//! 分卷或 base64 文本。这里只负责把压缩包安全地落成目录，不认识具体游戏；
//! 游戏根与可执行文件的判定留在 `engine::install` / `games/*`。

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::read::DecoderReader;
use base64::Engine as _;

use super::paths;
use crate::core::error::{io_failure, ErrorCode, LauncherErrorDto, LauncherResult};

/// 游戏发行包比插件包大：eraTW 包内已有 5679 条目；整包（含嵌套层）共用同一份预算。
const MAX_GAME_ENTRIES: usize = 120_000;
const MAX_GAME_DEPTH: usize = 64;
const MAX_GAME_UNPACKED_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// 外层包装里还能再套几层压缩包（网盘资源常见的「zip 里套 rar」）。
const MAX_NESTED_ARCHIVE_DEPTH: usize = 4;
/// 单层最多尝试多少个嵌套压缩包，避免把游戏素材里的杂项压缩包全拆了。
const MAX_NESTED_CANDIDATES: usize = 32;
const COPY_BUFFER: usize = 128 * 1024;
const RAR4_MAGIC: &[u8] = b"Rar!\x1a\x07\x00";
const RAR5_MAGIC: &[u8] = b"Rar!\x1a\x07\x01\x00";
const SEVENZ_MAGIC: &[u8] = &[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    SevenZ,
    Rar,
    Tar,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

impl ArchiveFormat {
    pub fn label(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::SevenZ => "7z",
            ArchiveFormat::Rar => "rar",
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::Gzip => "gz",
            ArchiveFormat::Bzip2 => "bz2",
            ArchiveFormat::Xz => "xz",
            ArchiveFormat::Zstd => "zst",
        }
    }
}

#[derive(Clone, Default)]
struct ExtractBudget {
    entries: usize,
    bytes: u64,
}

impl ExtractBudget {
    fn add_entry(&mut self) -> LauncherResult<()> {
        self.entries += 1;
        if self.entries > MAX_GAME_ENTRIES {
            return Err(
                LauncherErrorDto::new(ErrorCode::ArchiveLimit, "安装包文件数量超出限制")
                    .detail(format!("超过 {MAX_GAME_ENTRIES} 个条目")),
            );
        }
        Ok(())
    }

    fn add_bytes(&mut self, count: u64) -> LauncherResult<()> {
        if self.bytes.saturating_add(count) > MAX_GAME_UNPACKED_BYTES {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveLimit,
                "安装包解压后超出大小限制",
            ));
        }
        self.bytes = self.bytes.saturating_add(count);
        Ok(())
    }
}

fn cancelled_error() -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消")
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel
        .map(|flag| flag.load(Ordering::SeqCst))
        .unwrap_or(false)
}

fn invalid(message: &str, detail: impl Into<String>) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::ArchiveInvalid, message).detail(detail.into())
}

fn check_cancel(cancel: Option<&AtomicBool>) -> LauncherResult<()> {
    if is_cancelled(cancel) {
        Err(cancelled_error())
    } else {
        Ok(())
    }
}

fn has_zip_magic(head: &[u8]) -> bool {
    head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"PK\x05\x06")
        || head.starts_with(b"PK\x07\x08")
}

fn is_tar_header(head: &[u8]) -> bool {
    if head.len() < 512 {
        return false;
    }
    if &head[257..262] == b"ustar" {
        return true;
    }
    // 老式 v7 tar 没有 ustar 魔数：校验 148..156 的八进制 checksum。
    let raw = &head[148..156];
    let text = std::str::from_utf8(raw).ok().map(str::trim).unwrap_or("");
    let Ok(stored) = u64::from_str_radix(text.trim_matches('\0').trim(), 8) else {
        return false;
    };
    let sum: u64 = head
        .iter()
        .enumerate()
        .map(|(index, byte)| {
            if (148..156).contains(&index) {
                b' ' as u64
            } else {
                u64::from(*byte)
            }
        })
        .sum();
    sum == stored
}

fn sniff_bytes(head: &[u8]) -> Option<ArchiveFormat> {
    if has_zip_magic(head) {
        return Some(ArchiveFormat::Zip);
    }
    if head.starts_with(SEVENZ_MAGIC) {
        return Some(ArchiveFormat::SevenZ);
    }
    if head.starts_with(RAR4_MAGIC) || head.starts_with(RAR5_MAGIC) {
        return Some(ArchiveFormat::Rar);
    }
    if head.starts_with(&[0x1F, 0x8B]) {
        return Some(ArchiveFormat::Gzip);
    }
    if head.starts_with(b"BZh") {
        return Some(ArchiveFormat::Bzip2);
    }
    if head.starts_with(&[0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00]) {
        return Some(ArchiveFormat::Xz);
    }
    if head.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        return Some(ArchiveFormat::Zstd);
    }
    if is_tar_header(head) {
        return Some(ArchiveFormat::Tar);
    }
    None
}

pub fn sniff_format(path: &Path) -> Option<ArchiveFormat> {
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 512];
    let mut filled = 0usize;
    while filled < head.len() {
        match file.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    sniff_bytes(&head[..filled])
}

fn first_volume_name_lower(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    // .part2.rar / .r01 之后的卷不是起点；.part01.rar / .part1.rar / .r00 才可能是第一卷。
    if let Some(index) = lower.rfind(".part") {
        let rest = &lower[index + 5..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && rest[digits.len()..].starts_with(".rar") {
            if digits.parse::<u32>().unwrap_or(0) > 1 {
                return false;
            }
        }
    }
    if lower.ends_with(".001") {
        return true;
    }
    if let Some(index) = lower.rfind(".r") {
        let rest = &lower[index + 2..];
        if rest.len() == 2 && rest.chars().all(|c| c.is_ascii_digit()) {
            // 老式 .rar + .r00 分卷：.rNN 是后续卷。
            return false;
        }
    }
    true
}

fn base64_looks_like_archive(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut head = [0u8; 128];
    let Ok(read) = file.read(&mut head) else {
        return false;
    };
    let bytes = &head[..read];
    let mut start = 0usize;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        start = 3;
    }
    let mut text = Vec::with_capacity(96);
    for &byte in &bytes[start..] {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/' || byte == b'=' {
            text.push(byte);
        } else {
            break;
        }
        if text.len() >= 64 {
            break;
        }
    }
    let usable = text.len() / 4 * 4;
    if usable < 4 {
        return false;
    }
    text.truncate(usable);
    BASE64_STANDARD
        .decode(&text)
        .map(|decoded| sniff_bytes(&decoded).is_some())
        .unwrap_or(false)
}

/// 该文件是否像一个待展开的发行压缩包（按内容嗅探，不信任扩展名）。
fn is_candidate_archive_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_default();
    if !first_volume_name_lower(&name) {
        return false;
    }
    if sniff_format(path).is_some() {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".tar") {
        return false; // 没有 tar 头的 .tar 大概率不是 tar，交给外部兜底
    }
    base64_looks_like_archive(path)
}

fn safe_relative_str(raw: &str, is_dir: bool, max_depth: usize) -> LauncherResult<PathBuf> {
    if raw.contains('\0') {
        return Err(invalid("安装包路径非法", raw));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(invalid("安装包路径非法", raw));
    }
    // 旧式 Windows 压缩包会用反斜杠分隔目录；统一成 "/" 后再过安全闸，
    // 既兼容这类包，也不会让反斜杠绕过 `..` 检查。
    let replaced = raw.replace('\\', "/");
    if !is_dir && replaced.ends_with('/') {
        return Err(invalid("安装包路径非法", raw));
    }
    let trimmed = replaced.trim_end_matches('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        segments.push(segment);
    }
    if segments.is_empty() {
        if is_dir {
            // tar 经常带一个根目录条目 "./"；落到 target 即可，不算错误。
            return Ok(PathBuf::new());
        }
        return Err(invalid("安装包路径非法", raw));
    }
    if segments.contains(&"..") {
        return Err(invalid("安装包路径非法", raw));
    }
    let cleaned = segments.join("/");
    let normalized =
        paths::normalize_relative(&cleaned).map_err(|_| invalid("安装包路径非法", raw))?;
    if normalized.split('/').count() > max_depth {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveLimit,
            "安装包目录层级超出限制",
        ));
    }
    let mut relative = PathBuf::new();
    for segment in normalized.split('/') {
        relative.push(segment);
    }
    Ok(relative)
}

fn safe_relative_path(raw: &Path, is_dir: bool, max_depth: usize) -> LauncherResult<PathBuf> {
    let text = raw
        .to_str()
        .ok_or_else(|| invalid("安装包路径非法", raw.to_string_lossy().to_string()))?;
    safe_relative_str(text, is_dir, max_depth)
}

fn relative_to_target(target: &Path, relative: &Path) -> LauncherResult<PathBuf> {
    for part in relative.components() {
        match part {
            Component::Normal(_) => {}
            _ => return Err(invalid("安装包路径非法", relative.display().to_string())),
        }
    }
    Ok(target.join(relative))
}

fn copy_limited<R: Read>(
    input: &mut R,
    out_path: &Path,
    budget: &mut ExtractBudget,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<u64> {
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| io_failure("创建解压目录", parent, &err))?;
    }
    let mut output =
        File::create(out_path).map_err(|err| io_failure("创建解压文件", out_path, &err))?;
    let mut buffer = vec![0u8; COPY_BUFFER];
    let mut written = 0u64;
    loop {
        check_cancel(cancel)?;
        let read = input
            .read(&mut buffer)
            .map_err(|err| invalid("安装包无法解压", err.to_string()))?;
        if read == 0 {
            break;
        }
        budget.add_bytes(read as u64)?;
        output
            .write_all(&buffer[..read])
            .map_err(|err| io_failure("写入解压文件", out_path, &err))?;
        written = written.saturating_add(read as u64);
    }
    Ok(written)
}

fn extract_zip_once(
    archive_path: &Path,
    target: &Path,
    password: Option<&str>,
    budget: &mut ExtractBudget,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    let file =
        File::open(archive_path).map_err(|err| io_failure("打开安装包", archive_path, &err))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|err| invalid("安装包无法解压", format!("zip: {err}")))?;
    if archive.len() > MAX_GAME_ENTRIES {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveLimit, "安装包文件数量超出限制")
                .detail(format!("{} > {MAX_GAME_ENTRIES}", archive.len())),
        );
    }
    std::fs::create_dir_all(target).map_err(|err| io_failure("创建解压目录", target, &err))?;
    for index in 0..archive.len() {
        if index % 64 == 0 {
            check_cancel(cancel)?;
        }
        budget.add_entry()?;
        let mut entry = match password {
            Some(pw) => archive
                .by_index_decrypt(index, pw.as_bytes())
                .map_err(|err| invalid("安装包无法解压", format!("zip: {err}")))?,
            None => archive
                .by_index(index)
                .map_err(map_zip_password_error)?,
        };
        let raw_name = entry.name().to_string();
        let is_dir = entry.is_dir();
        let relative = safe_relative_str(&raw_name, is_dir, MAX_GAME_DEPTH)?;
        let out_path = relative_to_target(target, &relative)?;
        if is_dir {
            std::fs::create_dir_all(&out_path)
                .map_err(|err| io_failure("创建解压目录", &out_path, &err))?;
            continue;
        }
        if let Some(mode) = entry.unix_mode() {
            let kind = mode & 0o170000;
            // 部分 Unix 打包器只写权限位（如 0o644）不带类型位，类型位为 0 时按普通文件处理；
            // 非零且非普通文件的 symlink / 设备 / FIFO 一律不落盘。
            if kind != 0 && kind != 0o100000 {
                continue;
            }
        }
        budget.add_bytes(entry.size())?;
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| io_failure("创建解压目录", parent, &err))?;
        }
        let mut out =
            File::create(&out_path).map_err(|err| io_failure("创建解压文件", &out_path, &err))?;
        let mut buffer = vec![0u8; COPY_BUFFER];
        let expected = entry.size();
        let mut written = 0u64;
        loop {
            check_cancel(cancel)?;
            let read = entry
                .read(&mut buffer)
                .map_err(|err| map_zip_read_error(err, password.is_some()))?;
            if read == 0 {
                break;
            }
            written = written.saturating_add(read as u64);
            if written > expected {
                return Err(invalid("安装包数据异常", raw_name));
            }
            out.write_all(&buffer[..read])
                .map_err(|err| io_failure("写入解压文件", &out_path, &err))?;
        }
    }
    Ok(())
}

fn map_zip_password_error(err: zip::result::ZipError) -> LauncherErrorDto {
    match err {
        zip::result::ZipError::UnsupportedArchive(message)
            if message.to_ascii_lowercase().contains("password") =>
        {
            invalid("安装包需要解压密码", message)
        }
        other => invalid("安装包无法解压", format!("zip: {other}")),
    }
}

fn map_zip_read_error(err: io::Error, had_password: bool) -> LauncherErrorDto {
    if had_password {
        invalid(
            "安装包无法解压",
            format!("zip: {err}（密码错误或数据损坏）"),
        )
    } else {
        invalid("安装包无法解压", format!("zip: {err}"))
    }
}

fn map_sevenz_error(err: sevenz_rust::Error) -> LauncherErrorDto {
    match err {
        sevenz_rust::Error::PasswordRequired => invalid("安装包需要解压密码", "缺少密码"),
        sevenz_rust::Error::ChecksumVerificationFailed
        | sevenz_rust::Error::MaybeBadPassword(_) => invalid(
            "安装包无法解压",
            format!("7z: {err:?}（密码错误或数据损坏）"),
        ),
        sevenz_rust::Error::UnsupportedCompressionMethod(method) => {
            invalid("安装包无法解压", format!("不支持的压缩方式：{method}"))
        }
        other => invalid("安装包无法解压", format!("7z: {other:?}")),
    }
}

fn extract_sevenz_once(
    archive_path: &Path,
    target: &Path,
    password: Option<&str>,
    budget: &mut ExtractBudget,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    let file =
        File::open(archive_path).map_err(|err| io_failure("打开安装包", archive_path, &err))?;
    let len = file
        .metadata()
        .map_err(|err| io_failure("读取安装包信息", archive_path, &err))?
        .len();
    let password = sevenz_rust::Password::from(password.unwrap_or(""));
    let mut reader =
        sevenz_rust::SevenZReader::new(file, len, password).map_err(map_sevenz_error)?;
    std::fs::create_dir_all(target).map_err(|err| io_failure("创建解压目录", target, &err))?;

    let mut failure: Option<LauncherErrorDto> = None;
    let mut attempt_budget = budget.clone();
    let outcome =
        reader.for_each_entries(&mut |entry: &sevenz_rust::SevenZArchiveEntry,
                                      input: &mut dyn Read| {
            if let Err(err) = check_cancel(cancel) {
                failure = Some(err);
                return Err(sevenz_rust::Error::other("cancelled"));
            }
            if let Err(err) = attempt_budget.add_entry() {
                failure = Some(err);
                return Err(sevenz_rust::Error::other("entry limit"));
            }
            let raw = entry.name();
            let relative = match safe_relative_str(raw, entry.is_directory(), MAX_GAME_DEPTH) {
                Ok(relative) => relative,
                Err(err) => {
                    failure = Some(err);
                    return Err(sevenz_rust::Error::other("bad entry path"));
                }
            };
            let out_path = match relative_to_target(target, &relative) {
                Ok(path) => path,
                Err(err) => {
                    failure = Some(err);
                    return Err(sevenz_rust::Error::other("bad entry path"));
                }
            };
            if entry.is_directory() {
                if let Err(err) = std::fs::create_dir_all(&out_path) {
                    failure = Some(io_failure("创建解压目录", &out_path, &err));
                    return Err(sevenz_rust::Error::other("mkdir failed"));
                }
                return Ok(true);
            }
            if let Some(parent) = out_path.parent() {
                if let Err(err) = std::fs::create_dir_all(parent) {
                    failure = Some(io_failure("创建解压目录", parent, &err));
                    return Err(sevenz_rust::Error::other("mkdir failed"));
                }
            }
            let mut output = match File::create(&out_path) {
                Ok(file) => file,
                Err(err) => {
                    failure = Some(io_failure("创建解压文件", &out_path, &err));
                    return Err(sevenz_rust::Error::other("create failed"));
                }
            };
            let mut buffer = vec![0u8; COPY_BUFFER];
            loop {
                if let Err(err) = check_cancel(cancel) {
                    failure = Some(err);
                    return Err(sevenz_rust::Error::other("cancelled"));
                }
                let read = match input.read(&mut buffer) {
                    Ok(read) => read,
                    Err(err) => {
                        failure = Some(invalid("安装包无法解压", err.to_string()));
                        return Err(sevenz_rust::Error::other("read failed"));
                    }
                };
                if read == 0 {
                    break;
                }
                if let Err(err) = attempt_budget.add_bytes(read as u64) {
                    failure = Some(err);
                    return Err(sevenz_rust::Error::other("unpacked limit"));
                }
                if let Err(err) = output.write_all(&buffer[..read]) {
                    failure = Some(io_failure("写入解压文件", &out_path, &err));
                    return Err(sevenz_rust::Error::other("write failed"));
                }
            }
            Ok(true)
        });
    if let Some(err) = failure {
        return Err(err);
    }
    outcome.map_err(map_sevenz_error)?;
    *budget = attempt_budget;
    Ok(())
}

fn extract_rar_once(
    archive_path: &Path,
    target: &Path,
    password: Option<&str>,
    budget: &mut ExtractBudget,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    use unrar_ng::Archive;

    // 单遍逐条处理：不先 listing 再 extract_all，避免二次读取不一致、链接条目逃逸与预算外写盘。
    let mut open = match password {
        Some(pw) => Archive::with_password(archive_path, pw).open_for_processing(),
        None => Archive::new(archive_path).open_for_processing(),
    }
    .map_err(|err| invalid("安装包无法解压", format!("rar: {err}")))?;
    if open.has_encrypted_headers() && password.is_none() {
        return Err(invalid("安装包需要解压密码", "rar 加密头部缺少密码"));
    }

    std::fs::create_dir_all(target).map_err(|err| io_failure("创建解压目录", target, &err))?;
    let mut attempt_budget = budget.clone();
    let mut entries_seen = 0usize;
    loop {
        if entries_seen % 16 == 0 {
            check_cancel(cancel)?;
        }
        let Some(next) = open
            .read_header()
            .map_err(|err| invalid("安装包无法解压", format!("rar: {err}")))?
        else {
            break;
        };
        let (raw, is_dir, encrypted, file_attr, unpacked_size) = {
            let header = next.entry();
            (
                header.filename.to_string_lossy().to_string(),
                header.is_directory(),
                header.is_encrypted(),
                header.file_attr,
                header.unpacked_size,
            )
        };
        attempt_budget.add_entry()?;
        entries_seen += 1;
        if encrypted && password.is_none() {
            return Err(invalid("安装包需要解压密码", "rar 加密条目缺少密码"));
        }
        let relative = safe_relative_str(&raw, is_dir, MAX_GAME_DEPTH)
            .map_err(|_| invalid("安装包路径非法", raw.clone()))?;
        let out_path = relative_to_target(target, &relative)?;
        let kind = file_attr & 0o170000;
        let link_like = file_attr & 0x400 != 0 || (kind != 0 && kind != 0o100000 && kind != 0o040000);
        let skip_entry = link_like || (!is_dir && kind != 0 && kind != 0o100000);
        if skip_entry {
            open = next
                .skip()
                .map_err(|err| invalid("安装包无法解压", format!("rar: {err}")))?;
            continue;
        }
        if is_dir {
            std::fs::create_dir_all(&out_path)
                .map_err(|err| io_failure("创建解压目录", &out_path, &err))?;
            open = next
                .skip()
                .map_err(|err| invalid("安装包无法解压", format!("rar: {err}")))?;
            continue;
        }
        attempt_budget.add_bytes(unpacked_size)?;
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| io_failure("创建解压目录", parent, &err))?;
        }
        if out_path.exists() || out_path.is_symlink() {
            crate::platform::fs::remove_path_force(&out_path)
                .map_err(|err| io_failure("替换解压残留文件", &out_path, &err))?;
        }
        open = next
            .extract_to(&out_path)
            .map_err(|err| invalid("安装包无法解压", format!("rar: {err}")))?;
    }
    check_cancel(cancel)?;
    *budget = attempt_budget;
    Ok(())
}

struct ChainReader<R> {
    head: io::Cursor<Vec<u8>>,
    rest: R,
}

impl<R: Read> Read for ChainReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.head.read(buf)?;
        if read > 0 {
            return Ok(read);
        }
        self.rest.read(buf)
    }
}

fn read_prefix<R: Read>(reader: &mut R, max: usize) -> io::Result<Vec<u8>> {
    let mut head = vec![0u8; max];
    let mut filled = 0usize;
    while filled < max {
        let read = reader.read(&mut head[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    head.truncate(filled);
    Ok(head)
}

fn extract_tar_stream<R: Read>(
    reader: R,
    target: &Path,
    budget: &mut ExtractBudget,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    std::fs::create_dir_all(target).map_err(|err| io_failure("创建解压目录", target, &err))?;
    let mut archive = tar::Archive::new(reader);
    let entries = archive
        .entries()
        .map_err(|err| invalid("安装包无法解压", format!("tar: {err}")))?;
    for entry in entries {
        check_cancel(cancel)?;
        budget.add_entry()?;
        let mut entry = entry.map_err(|err| invalid("安装包无法解压", format!("tar: {err}")))?;
        let entry_type = entry.header().entry_type();
        let is_dir = entry_type.is_dir();
        if !is_dir && !entry_type.is_file() && !entry_type.is_contiguous() {
            // 硬链接 / 符号链接 / 设备 / FIFO 一律不落盘。
            continue;
        }
        let raw_path = entry
            .path()
            .map_err(|err| invalid("安装包路径非法", err.to_string()))?
            .to_path_buf();
        let relative = safe_relative_path(&raw_path, is_dir, MAX_GAME_DEPTH)?;
        let out_path = relative_to_target(target, &relative)?;
        if is_dir {
            std::fs::create_dir_all(&out_path)
                .map_err(|err| io_failure("创建解压目录", &out_path, &err))?;
            continue;
        }
        copy_limited(&mut entry, &out_path, budget, cancel)?;
    }
    Ok(())
}

fn strip_compound_extension(name: &str) -> String {
    let mut current = name.to_string();
    // base64 资源常被存成 `xxx.gz.txt`：先剥文本壳，再认压缩流后缀。
    loop {
        let lower = current.to_ascii_lowercase();
        let mut stripped = false;
        for suffix in [".txt", ".md"] {
            if lower.ends_with(suffix) && current.len() > suffix.len() {
                current.truncate(current.len() - suffix.len());
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    let lower = current.to_ascii_lowercase();
    for suffix in [
        ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tgz", ".tbz2", ".txz", ".tzst",
    ] {
        if lower.ends_with(suffix) && current.len() > suffix.len() {
            return current[..current.len() - suffix.len()].to_string();
        }
    }
    Path::new(&current)
        .file_stem()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "unpacked".to_string())
}

fn extract_compressed_stream(
    archive_path: &Path,
    display_name: &Path,
    format: ArchiveFormat,
    target: &Path,
    budget: &mut ExtractBudget,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    let file =
        File::open(archive_path).map_err(|err| io_failure("打开安装包", archive_path, &err))?;
    let reader: Box<dyn Read> = match format {
        ArchiveFormat::Gzip => Box::new(flate2::read::MultiGzDecoder::new(BufReader::new(file))),
        ArchiveFormat::Bzip2 => Box::new(bzip2::read::BzDecoder::new(BufReader::new(file))),
        ArchiveFormat::Xz => Box::new(liblzma::read::XzDecoder::new(BufReader::new(file))),
        ArchiveFormat::Zstd => Box::new(
            zstd::stream::read::Decoder::new(BufReader::new(file))
                .map_err(|err| invalid("安装包无法解压", format!("zstd: {err}")))?,
        ),
        _ => return Err(invalid("安装包无法解压", "不是压缩流格式")),
    };
    let mut reader = BufReader::with_capacity(COPY_BUFFER, reader);
    let head =
        read_prefix(&mut reader, 512).map_err(|err| invalid("安装包无法解压", err.to_string()))?;
    if head.len() == 512 && is_tar_header(&head) {
        let mut chained = ChainReader {
            head: io::Cursor::new(head),
            rest: reader,
        };
        return extract_tar_stream(&mut chained, target, budget, cancel);
    }
    let mut chained = ChainReader {
        head: io::Cursor::new(head),
        rest: reader,
    };
    let file_name = display_name
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "unpacked".to_string());
    let stem = strip_compound_extension(&file_name);
    let relative = safe_relative_str(&stem, false, MAX_GAME_DEPTH)
        .unwrap_or_else(|_| PathBuf::from("unpacked"));
    let out_path = relative_to_target(target, &relative)?;
    budget.add_entry()?;
    copy_limited(&mut chained, &out_path, budget, cancel)?;
    Ok(())
}

fn extract_tar_file(
    archive_path: &Path,
    target: &Path,
    budget: &mut ExtractBudget,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    let file =
        File::open(archive_path).map_err(|err| io_failure("打开安装包", archive_path, &err))?;
    extract_tar_stream(BufReader::new(file), target, budget, cancel)
}

fn password_candidates(passwords: &[String]) -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = Vec::new();
    for password in passwords {
        let trimmed = password.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|item| item.as_deref() == Some(trimmed)) {
            out.push(Some(trimmed.to_string()));
        }
    }
    out.push(None);
    out
}

/// 把 base64 文本流过滤掉空白后交给 base64 解码器。
struct CleanBase64<R: Read> {
    inner: R,
    pending: Vec<u8>,
    offset: usize,
    started: bool,
}

impl<R: Read> CleanBase64<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            pending: Vec::new(),
            offset: 0,
            started: false,
        }
    }
}

impl<R: Read> Read for CleanBase64<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.offset < self.pending.len() {
                let count = (self.pending.len() - self.offset).min(buf.len());
                buf[..count].copy_from_slice(&self.pending[self.offset..self.offset + count]);
                self.offset += count;
                return Ok(count);
            }
            let mut raw = [0u8; 8192];
            let read = self.inner.read(&mut raw)?;
            if read == 0 {
                return Ok(0);
            }
            self.pending.clear();
            self.offset = 0;
            self.pending.extend(
                raw[..read]
                    .iter()
                    .copied()
                    .filter(|byte| !byte.is_ascii_whitespace()),
            );
            if !self.started {
                self.started = true;
                if self.pending.starts_with(&[0xEF, 0xBB, 0xBF]) {
                    self.pending.drain(..3);
                }
            }
        }
    }
}

fn concat_numeric_split(
    path: &Path,
    work_dir: &Path,
    cancel: Option<&AtomicBool>,
) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy().to_string();
    if !name.to_ascii_lowercase().ends_with(".001") {
        return None;
    }
    let base = &name[..name.len() - 4];
    let parent = path.parent()?;
    let mut parts: Vec<(u32, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(parent).ok()?.flatten() {
        let candidate = entry.file_name().to_string_lossy().to_string();
        let Some(rest) = candidate.strip_prefix(base) else {
            continue;
        };
        if let Some(suffix) = rest.strip_prefix('.') {
            if suffix.len() == 3 && suffix.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(index) = suffix.parse::<u32>() {
                    parts.push((index, entry.path()));
                }
            }
        }
    }
    parts.sort_by_key(|(index, _)| *index);
    if parts.len() < 2 {
        return None;
    }
    // 必须从 .001 开始连续分卷，缺卷时拼接只会得到损坏文件。
    for (expected, (index, _)) in parts.iter().enumerate() {
        if *index != (expected + 1) as u32 {
            return None;
        }
    }
    let target = work_dir.join(format!(
        "split-{}-{}.bin",
        clean_temp_key(path),
        parts.len()
    ));
    let mut output = File::create(&target).ok()?;
    let mut buffer = vec![0u8; COPY_BUFFER];
    for (_, part) in &parts {
        if is_cancelled(cancel) {
            let _ = std::fs::remove_file(&target);
            return None;
        }
        let mut input = BufReader::new(File::open(part).ok()?);
        loop {
            let read = input.read(&mut buffer).ok()?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read]).ok()?;
        }
    }
    Some(target)
}

fn clean_temp_key(path: &Path) -> String {
    let digest = blake3::hash(path.to_string_lossy().as_bytes());
    digest.to_hex()[..12].to_string()
}

fn materialize_archive(
    archive_path: &Path,
    work_dir: &Path,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<PathBuf> {
    if let Some(joined) = concat_numeric_split(archive_path, work_dir, cancel) {
        return Ok(joined);
    }
    if sniff_format(archive_path).is_some() {
        return Ok(archive_path.to_path_buf());
    }
    if !base64_looks_like_archive(archive_path) {
        return Ok(archive_path.to_path_buf());
    }
    let decoded_path = work_dir.join(format!("decoded-{}.bin", clean_temp_key(archive_path)));
    let file =
        File::open(archive_path).map_err(|err| io_failure("打开安装包", archive_path, &err))?;
    let mut clean = CleanBase64::new(BufReader::new(file));
    let mut decoder = DecoderReader::new(&mut clean, &BASE64_STANDARD);
    let mut output = File::create(&decoded_path)
        .map_err(|err| io_failure("创建临时解压文件", &decoded_path, &err))?;
    let mut buffer = vec![0u8; COPY_BUFFER];
    loop {
        check_cancel(cancel)?;
        let read = decoder
            .read(&mut buffer)
            .map_err(|err| invalid("base64 资源无法解码", err.to_string()))?;
        if read == 0 {
            break;
        }
        output
            .write_all(&buffer[..read])
            .map_err(|err| io_failure("写入临时解压文件", &decoded_path, &err))?;
    }
    Ok(decoded_path)
}

fn extract_detected_into(
    archive_path: &Path,
    display_name: &Path,
    format: ArchiveFormat,
    target: &Path,
    password: Option<&str>,
    budget: &mut ExtractBudget,
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    match format {
        ArchiveFormat::Zip => extract_zip_once(archive_path, target, password, budget, cancel),
        ArchiveFormat::SevenZ => {
            extract_sevenz_once(archive_path, target, password, budget, cancel)
        }
        ArchiveFormat::Rar => extract_rar_once(archive_path, target, password, budget, cancel),
        ArchiveFormat::Tar => extract_tar_file(archive_path, target, budget, cancel),
        ArchiveFormat::Gzip | ArchiveFormat::Bzip2 | ArchiveFormat::Xz | ArchiveFormat::Zstd => {
            extract_compressed_stream(archive_path, display_name, format, target, budget, cancel)
        }
    }
}

fn folder_has_game_markers(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if matches!(name.as_str(), "erb" | "ere" | "csv" | "sav") {
                return true;
            }
            if name == "game" && folder_has_game_markers(&entry.path()) {
                return true;
            }
            continue;
        }
        let lower = name.as_str();
        if lower.ends_with(".exe")
            && !lower.starts_with("unins")
            && !lower.starts_with("uninstall")
            && !lower.starts_with("setup")
            && !lower.starts_with("install")
            && !lower.starts_with("vcredist")
            && !lower.starts_with("dxsetup")
            && !lower.starts_with("emuera")
        {
            return true;
        }
        if lower.ends_with(".erb") || lower.ends_with(".pfs") || lower == "data.win" {
            return true;
        }
    }
    false
}

fn tree_has_playable_signals(root: &Path) -> bool {
    fn walk(dir: &Path, depth: usize) -> bool {
        if depth > 6 {
            return false;
        }
        if folder_has_game_markers(dir) {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name == "__macosx" || name.starts_with('.') {
                continue;
            }
            if walk(&entry.path(), depth + 1) {
                return true;
            }
        }
        false
    }
    walk(root, 0)
}

fn collect_nested_candidates(root: &Path, attempted: &HashSet<PathBuf>) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>, attempted: &HashSet<PathBuf>) {
        if depth > 8 || out.len() >= MAX_NESTED_CANDIDATES * 4 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name == "__macosx" || name == ".ds_store" || name == "thumbs.db" {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(&path, depth + 1, out, attempted);
                continue;
            }
            if !kind.is_file() || attempted.contains(&path) {
                continue;
            }
            if is_candidate_archive_file(&path) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, 0, &mut out, attempted);
    out.truncate(MAX_NESTED_CANDIDATES);
    out
}

fn unique_extract_dir(parent: &Path, archive: &Path) -> PathBuf {
    let stem = archive
        .file_stem()
        .map(|value| value.to_string_lossy().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unpacked".to_string());
    let cleaned: String = stem
        .chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let cleaned = cleaned.trim_end_matches('.').trim();
    let base = if cleaned.is_empty() {
        "unpacked"
    } else {
        cleaned
    };
    let mut candidate = parent.join(base);
    let mut index = 2usize;
    while candidate.exists() {
        candidate = parent.join(format!("{base}-{index}"));
        index += 1;
    }
    candidate
}

fn remove_extracted_archive_family(archive: &Path) {
    let _ = std::fs::remove_file(archive);
    let Some(name) = archive
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
    else {
        return;
    };
    let lower = name.to_ascii_lowercase();
    let Some(parent) = archive.parent() else {
        return;
    };
    if lower.ends_with(".001") {
        let base = &name[..name.len() - 4];
        if let Ok(entries) = std::fs::read_dir(parent) {
            for entry in entries.flatten() {
                let candidate = entry.file_name().to_string_lossy().to_string();
                let Some(rest) = candidate.strip_prefix(base) else {
                    continue;
                };
                if let Some(suffix) = rest.strip_prefix('.') {
                    if suffix.len() == 3 && suffix.chars().all(|c| c.is_ascii_digit()) {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
        }
        return;
    }
    if let Some(index) = lower.rfind(".part") {
        let rest = &lower[index + 5..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && rest[digits.len()..].starts_with(".rar") {
            let prefix = &name[..index];
            if let Ok(entries) = std::fs::read_dir(parent) {
                for entry in entries.flatten() {
                    let candidate = entry.file_name().to_string_lossy().to_string();
                    let candidate_lower = candidate.to_ascii_lowercase();
                    if candidate_lower.starts_with(&format!("{prefix}.part").to_ascii_lowercase())
                        && candidate_lower.ends_with(".rar")
                    {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
            return;
        }
    }
    if lower.ends_with(".rar") {
        let prefix = &name[..name.len() - 4];
        if let Ok(entries) = std::fs::read_dir(parent) {
            for entry in entries.flatten() {
                let candidate = entry.file_name().to_string_lossy().to_string();
                let candidate_lower = candidate.to_ascii_lowercase();
                let Some(rest) = candidate_lower.strip_prefix(&prefix.to_ascii_lowercase()) else {
                    continue;
                };
                if rest.len() == 4
                    && rest.starts_with(".r")
                    && rest[2..].chars().all(|c| c.is_ascii_digit())
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

fn expand_nested_archives(
    root: &Path,
    passwords: &[String],
    budget: &mut ExtractBudget,
    cancel: Option<&AtomicBool>,
    work_dir: &Path,
) -> LauncherResult<()> {
    let mut attempted: HashSet<PathBuf> = HashSet::new();
    let mut last_error: Option<LauncherErrorDto> = None;
    let mut rounds = 0usize;
    while rounds < MAX_NESTED_ARCHIVE_DEPTH {
        if is_cancelled(cancel) {
            return Err(cancelled_error());
        }
        if tree_has_playable_signals(root) {
            break;
        }
        let candidates = collect_nested_candidates(root, &attempted);
        if candidates.is_empty() {
            break;
        }
        rounds += 1;
        let mut succeeded = 0usize;
        let mut round_error = None;
        for archive in candidates {
            if is_cancelled(cancel) {
                return Err(cancelled_error());
            }
            attempted.insert(archive.clone());
            let Some(parent) = archive.parent() else {
                continue;
            };
            let target = unique_extract_dir(parent, &archive);
            match extract_archive_to(
                &archive, &target, passwords, budget, cancel, work_dir, false,
            ) {
                Ok(()) => {
                    succeeded += 1;
                    remove_extracted_archive_family(&archive);
                }
                Err(err) if err.code == ErrorCode::TaskCancelled.as_str() => return Err(err),
                Err(err) => {
                    let _ = std::fs::remove_dir_all(&target);
                    round_error = Some(err);
                }
            }
        }
        if succeeded > 0 {
            last_error = None;
            round_error = None;
        }
        if let Some(err) = round_error {
            last_error = Some(err);
            if succeeded == 0 {
                break;
            }
        }
    }
    if let Some(err) = last_error {
        if !tree_has_playable_signals(root) {
            return Err(err);
        }
    }
    Ok(())
}

fn extract_archive_to(
    archive_path: &Path,
    target: &Path,
    passwords: &[String],
    budget: &mut ExtractBudget,
    cancel: Option<&AtomicBool>,
    work_dir: &Path,
    expand_nested: bool,
) -> LauncherResult<()> {
    let physical = materialize_archive(archive_path, work_dir, cancel)?;
    let format = match sniff_format(&physical) {
        Some(format) => format,
        None => {
            // 最后兜底：扩展名明确是 `.tar` 的旧式 tar。
            let lower = archive_path
                .file_name()
                .map(|value| value.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if lower.ends_with(".tar") {
                ArchiveFormat::Tar
            } else {
                return Err(invalid(
                    "安装包格式无法识别",
                    format!("文件不是受支持的压缩格式：{}", archive_path.display()),
                ));
            }
        }
    };

    let candidates = password_candidates(passwords);
    let mut last_error: Option<LauncherErrorDto> = None;
    for password in &candidates {
        check_cancel(cancel)?;
        let _ = std::fs::remove_dir_all(target);
        let mut attempt_budget = budget.clone();
        match extract_detected_into(
            &physical,
            archive_path,
            format,
            target,
            password.as_deref(),
            &mut attempt_budget,
            cancel,
        ) {
            Ok(()) => {
                *budget = attempt_budget;
                if expand_nested {
                    expand_nested_archives(target, passwords, budget, cancel, work_dir)?;
                }
                return Ok(());
            }
            Err(err) if err.code == ErrorCode::TaskCancelled.as_str() => {
                let _ = std::fs::remove_dir_all(target);
                return Err(err);
            }
            Err(err) => {
                last_error = Some(err);
            }
        }
    }
    let _ = std::fs::remove_dir_all(target);
    Err(last_error.unwrap_or_else(|| invalid("安装包无法解压", format!("格式 {}", format.label()))))
}

/// 安装阶段解压入口：自动识别格式（ZIP / 7z / RAR / tar / gz / bz2 / xz / zst）、
/// base64 文本、分卷，按候选密码逐个尝试，并在解出来的只是外层包装时继续展开内层压缩包。
///
/// 任何失败都会清掉 `target`，不留下半棵树。
pub fn extract_into(
    archive_path: &Path,
    target: &Path,
    passwords: &[String],
    cancel: Option<&AtomicBool>,
) -> LauncherResult<()> {
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|err| io_failure("创建暂存目录", parent, &err))?;
    let work_dir = tempfile::Builder::new()
        .prefix(".baka-unpack-")
        .tempdir_in(parent)
        .map_err(|err| io_failure("创建解压临时目录", parent, &err))?;
    let mut budget = ExtractBudget::default();
    let result = extract_archive_to(
        archive_path,
        target,
        passwords,
        &mut budget,
        cancel,
        work_dir.path(),
        true,
    );
    if result.is_err() {
        let _ = std::fs::remove_dir_all(target);
    }
    result
}

#[cfg(test)]
fn validate_entry_path_for_test(raw: &str, is_dir: bool, depth: usize) -> LauncherResult<PathBuf> {
    safe_relative_str(raw, is_dir, depth)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "baka-game-archive-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_tar_gz(path: &Path, files: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let enc = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut builder = tar::Builder::new(enc);
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, *data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn validates_entry_paths_and_depth() {
        for bad in [
            "../evil.txt",
            "a/../../evil",
            "..\\evil.txt",
            "C:/Windows/x",
            "C:\\Windows\\x",
            "/abs",
            "\\abs",
        ] {
            assert!(
                validate_entry_path_for_test(bad, false, MAX_GAME_DEPTH).is_err(),
                "应拒绝 {bad:?}"
            );
        }
        let legacy = validate_entry_path_for_test("a\\b.txt", false, MAX_GAME_DEPTH).unwrap();
        assert_eq!(legacy, PathBuf::from("a").join("b.txt"));
        let ok = validate_entry_path_for_test("./erauma-3.304//csv/a.csv", false, MAX_GAME_DEPTH)
            .unwrap();
        assert_eq!(ok, PathBuf::from("erauma-3.304").join("csv").join("a.csv"));
        assert!(validate_entry_path_for_test("a/b/c", false, 2).is_err());
    }

    // 风险：单文件 .gz 经 base64/分卷落到临时文件后，输出名跟着临时文件走，解出 `decoded-xxx.bin`。
    #[test]
    fn single_gz_keeps_original_stem_even_when_encoded_as_base64() {
        let base = temp_dir("gz-name");
        let gz_path = base.join("inner.gz");
        {
            let file = File::create(&gz_path).unwrap();
            let mut enc = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            enc.write_all(b"hello").unwrap();
            enc.finish().unwrap();
        }
        let bytes = std::fs::read(&gz_path).unwrap();
        let b64 = BASE64_STANDARD.encode(&bytes);
        let b64_path = base.join("script.erb.gz.txt");
        std::fs::write(&b64_path, format!("\u{feff}{b64}\n")).unwrap();
        let target = base.join("out");
        extract_into(&b64_path, &target, &[], None).unwrap();
        assert_eq!(std::fs::read(target.join("script.erb")).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：tar.gz 被识别成单个 .gz 文件直接落盘，游戏目录只剩一层压缩数据。
    #[test]
    fn extracts_tar_gz_and_nested_zip_through_wrapper() {
        let base = temp_dir("nested");
        let inner_src = base.join("inner-src");
        std::fs::create_dir_all(inner_src.join("eraTW").join("ERB")).unwrap();
        std::fs::write(inner_src.join("eraTW").join("Emuera_x64.exe"), b"exe").unwrap();
        std::fs::write(inner_src.join("eraTW").join("ERB").join("a.erb"), b"erb").unwrap();
        let inner_zip = base.join("inner.zip");
        {
            let file = File::create(&inner_zip).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zip.add_directory("eraTW/", options).unwrap();
            zip.start_file("eraTW/Emuera_x64.exe", options).unwrap();
            zip.write_all(b"exe").unwrap();
            zip.start_file("eraTW/ERB/a.erb", options).unwrap();
            zip.write_all(b"erb").unwrap();
            zip.finish().unwrap();
        }
        let tar_path = base.join("outer.tar.gz");
        let inner_bytes = std::fs::read(&inner_zip).unwrap();
        write_tar_gz(&tar_path, &[("游戏/game.zip", &inner_bytes)]);
        let target = base.join("out");
        extract_into(&tar_path, &target, &[], None).unwrap();
        assert!(target
            .join("游戏")
            .join("game")
            .join("eraTW")
            .join("ERB")
            .join("a.erb")
            .is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：嵌套压缩包用错密码重试时把整解压预算算两次，正常包被误判超过 8GB。
    #[test]
    fn wrong_password_does_not_consume_nested_budget() {
        let base = temp_dir("retry");
        let src = base.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), b"abc").unwrap();
        let zip_path = base.join("pkg.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("a.txt", options).unwrap();
            zip.write_all(b"abc").unwrap();
            zip.finish().unwrap();
        }
        let target = base.join("out");
        extract_into(&zip_path, &target, &["wrong-code".to_string()], None).unwrap();
        assert_eq!(std::fs::read(target.join("a.txt")).unwrap(), b"abc");
        let _ = std::fs::remove_dir_all(&base);
    }

    // 风险：Unix 打包器只写权限位 0o644 不带 S_IFREG 类型位时，条目被静默跳过解出空包。
    #[test]
    fn zip_permissions_only_mode_extracts_regular_file() {
        let base = temp_dir("zip-perm-only");
        let zip_path = base.join("perm.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("readme.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"permissions-only").unwrap();
            writer.finish().unwrap();
        }
        let mut bytes = std::fs::read(&zip_path).unwrap();
        let pos = bytes
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("中央目录头");
        bytes[pos + 5] = 3; // version_made_by 高字节：Unix
        bytes[pos + 38..pos + 42].copy_from_slice(&0o644u32.to_le_bytes());
        std::fs::write(&zip_path, &bytes).unwrap();

        let target = base.join("out");
        let mut budget = ExtractBudget { entries: 0, bytes: 0 };
        extract_zip_once(&zip_path, &target, None, &mut budget, None).unwrap();
        assert_eq!(std::fs::read(target.join("readme.txt")).unwrap(), b"permissions-only");
        let _ = std::fs::remove_dir_all(&base);
    }
}
