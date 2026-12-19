//! 日志采集与读取（§12.1）。
//!
//! 口径：
//! - **宿主单源解码**：泵线程逐块读、**原样写会话文件**（导出诊断包要字节），发给界面的一律是
//!   已解码文本；顺序是 实例声明的编码 → 严格 UTF-8 → GB18030（DESIGN §12，X-7 已裁定）；
//! - **按启动分文件**：`{sessionId}.stdout.log` / `.stderr.log` / `.json`，不覆盖历史；
//! - **节流**：≥64 KiB 或 ≥100 ms 合并一次事件（10k 行/秒的进程不会把 UI 打爆）；
//! - **读有上限**：`launcher_log_tail` / `launcher_log_read` 只回尾部一段（默认 1 MiB / 路），
//!   被截断时 `truncated=true`——UI 拿到的永远是"最近的一段字节"，不是整份文件。

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::paths::{self, LauncherLayout};
use super::store::{self, StoredInstance};
use super::{iso_now, unix_ms, LauncherHost, EVENT_LOG};
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};

/// 事件合并阈值（契约常量）。
pub const LOG_EMIT_BYTES: usize = 64 * 1024;
pub const LOG_EMIT_INTERVAL: Duration = Duration::from_millis(100);
/// 单条流单次读取的默认页（与实时推送同量级：64 KB 文本）。
pub const DEFAULT_MAX_BYTES: u64 = 64 * 1024;
/// 硬上限：宿主回的是文本，GBK 的 2 字节会变成 UTF-8 的 3 字节（最坏 1.5 倍），
/// 两条流各 64 KB 原始字节 ⇒ 最坏 192 KB 文本，仍留在单次 IPC 256 KB 的预算里。
pub const MAX_PAGE_BYTES: u64 = 64 * 1024;

/// 两条流的累计字节数（泵线程写、监视线程在会话收尾时读）。
#[derive(Debug, Default)]
pub struct StreamCounters {
    stdout: AtomicU64,
    stderr: AtomicU64,
}

impl StreamCounters {
    fn add(&self, stream: &str, bytes: usize) {
        let slot = if stream == "stderr" {
            &self.stderr
        } else {
            &self.stdout
        };
        slot.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.stdout.load(Ordering::SeqCst),
            self.stderr.load(Ordering::SeqCst),
        )
    }
}

/// 会话记录（与 `LogSession` 同形）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LogSessionDto {
    pub id: String,
    pub instance_id: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub exit_code: Option<i64>,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
}

/// 一块**已解码文本**：解码单源在宿主，界面拿到的就是能直接画的字符串。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LogChunkDto {
    pub stream: String,
    pub ts: u64,
    pub text: String,
    pub truncated: bool,
}

/// 读日志时的编码输入。摘要读不到就当没声明：日志页不该因为摘要坏了而打不开。
fn encoding_of_instance(layout: &LauncherLayout, instance_id: &str) -> Option<String> {
    store::load_instance(layout, instance_id)
        .ok()
        .and_then(|instance| encoding_hint_of(&instance))
}

/// 实例声明的编码（`encoding` 是自由形状：字符串，或对象里带 `name`/`label` 之类）。
pub(crate) fn encoding_hint_of(instance: &StoredInstance) -> Option<String> {
    match instance.encoding.as_ref()? {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Object(map) => map
            .values()
            .find_map(|value| value.as_str())
            .map(str::to_string),
        _ => None,
    }
}

/// 编码名 → encoding_rs 句柄。认不出来就当没声明，走探测。
fn encoding_of(hint: Option<&str>) -> Option<&'static encoding_rs::Encoding> {
    let hint = hint?.trim().to_ascii_lowercase();
    if hint.is_empty() {
        return None;
    }
    if hint.contains("shift")
        || hint.contains("sjis")
        || hint.contains("cp932")
        || hint.contains("jis")
    {
        return Some(encoding_rs::SHIFT_JIS);
    }
    if hint.contains("gb") || hint.contains("18030") || hint.contains("936") {
        return Some(encoding_rs::GB18030);
    }
    if hint.contains("utf") {
        return Some(encoding_rs::UTF_8);
    }
    None
}

/// 字节 → 文本。宿主不再把原始字节丢给前端：era 游戏的日志是 UTF-8 与 GBK 混着长的。
///
/// 顺序（DESIGN §12）：实例声明 → 严格 UTF-8 → GB18030。声明只 win 在"玩家明确选过"，
/// 探测只对未声明的实例生效；坏字节一律替换符，不抛错、不吞行。
pub(crate) fn decode_text(bytes: &[u8], hint: Option<&str>) -> String {
    if let Some(encoding) = encoding_of(hint) {
        let (text, _, _) = encoding.decode(bytes);
        return text.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => {
            let (text, _, _) = encoding_rs::GB18030.decode(bytes);
            text.into_owned()
        }
    }
}

/// 无声明编码时，尝试把字节当 UTF-8 解码，只修补**页首/页尾**被切点或截断撕开的
/// 多字节残片；内部仍有非法字节（GBK/SJIS 混合编码、坏字节）时返回 `None`，交给
/// GB18030 回退。
///
/// 为什么必须同时修页尾：日志在进程运行中被持续追加，尾读瞬间文件可能正停在半个
/// 多字节字符上（或游戏崩溃截断）。旧实现只修页首，页尾残片会让 strict UTF-8 失败后
/// 整页回退 GB18030，玩家看到整页乱码而不是一个替换符。
fn decode_utf8_edges(bytes: &[u8]) -> Option<String> {
    match std::str::from_utf8(bytes) {
        Ok(text) => return Some(text.to_string()),
        Err(err) => {
            // 页尾是未完成序列（追加写一半 / 崩溃截断）：valid_up_to 之前是合法 UTF-8，
            // 残片只替换为一个 U+FFFD。注意 error_len=None 才是“末尾没长齐”，
            // 内部非法字节（GBK/SJIS）是 Some，不能在这里误修。
            if err.error_len().is_none() {
                let up = err.valid_up_to();
                if let Ok(prefix) = std::str::from_utf8(&bytes[..up]) {
                    let mut out = prefix.to_string();
                    out.push('\u{FFFD}');
                    return Some(out);
                }
            }
        }
    }
    // 页首残片（尾读切点落在多字节字符中间）：跳过 1–3 个页首字节后剩余必须是合法 UTF-8。
    for head in 1..=3usize {
        if head >= bytes.len() {
            continue;
        }
        if let Ok(text) = std::str::from_utf8(&bytes[head..]) {
            let mut out = String::from("\u{FFFD}");
            out.push_str(text);
            return Some(out);
        }
    }
    None
}

/// 尾部页解码：切点由 `len - max_bytes` 决定，可能落在多字节字符中间。
///
/// 无显式编码时先严格 UTF-8；若只是**页首**残缺了 1–3 个 UTF-8 续字节，跳过残片后
/// 剩余部分仍是合法 UTF-8——不能因为页首半个字符就把整页回退 GB18030（那样整页乱码）。
/// **页尾**残片（追加写一半 / 崩溃截断）同样只替换为一个替换符，保留前面的 UTF-8 正文。
/// 真非法字节（混合编码 / 坏字节）仍走 GB18030 回退，坏字节替换符，不抛错、不吞行。
pub(crate) fn decode_tail(bytes: &[u8], hint: Option<&str>) -> String {
    if let Some(encoding) = encoding_of(hint) {
        let (text, _, _) = encoding.decode(bytes);
        return text.into_owned();
    }
    if let Some(text) = decode_utf8_edges(bytes) {
        return text;
    }
    let (text, _, _) = encoding_rs::GB18030.decode(bytes);
    text.into_owned()
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LogPageDto {
    pub session: LogSessionDto,
    pub chunks: Vec<LogChunkDto>,
    pub truncated: bool,
}

/// 前端查询（`LogQuery` 的宿主侧子集）。
///
/// `maxLines` 收而不解：宿主不做行切分（解码在 TS 侧），只按 `maxBytes` 截断；
/// 契约里 `maxLines` 的语义由 TS 侧在已解码的缓冲上执行。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LogQuery {
    pub session_id: Option<String>,
    pub max_bytes: Option<u64>,
    pub stream: Option<String>,
    pub max_lines: Option<u64>,
}

fn session_file(layout: &LauncherLayout, instance_id: &str, session_id: &str) -> Option<PathBuf> {
    layout
        .logs_dir(instance_id)
        .ok()
        .map(|dir| dir.join(format!("{session_id}.json")))
}

/// 当前活跃会话的指针（每实例一个）。启动恢复只读它，不再逐份解析历史会话 JSON。
const OPEN_SESSION_MARKER: &str = ".open-session";
/// 一次性迁移标记：首次启用指针方案时仍按旧口径扫一遍历史未闭合会话。
const SESSION_SWEEP_SENTINEL: &str = ".logs-open-swept";

fn open_marker_path(layout: &LauncherLayout, instance_id: &str) -> Option<PathBuf> {
    layout
        .logs_dir(instance_id)
        .ok()
        .map(|dir| dir.join(OPEN_SESSION_MARKER))
}

fn session_sweep_sentinel(layout: &LauncherLayout) -> PathBuf {
    layout
        .root()
        .join(paths::CACHE_DIR)
        .join(SESSION_SWEEP_SENTINEL)
}

fn clear_open_marker(dir: &Path, session_id: &str) {
    let marker = dir.join(OPEN_SESSION_MARKER);
    let matches = std::fs::read_to_string(&marker)
        .map(|raw| raw.trim() == session_id)
        .unwrap_or(false);
    if matches {
        let _ = std::fs::remove_file(&marker);
    }
}

fn close_session_file(layout: &LauncherLayout, instance_id: &str, path: &Path) -> bool {
    let Ok(Some(mut session)) = store::read_json::<LogSessionDto>(path, "日志会话") else {
        return false;
    };
    if session.ended_at.is_some() {
        return false;
    }
    session.ended_at = Some(iso_now());
    // 泵线程随强杀消失，字节计数停在 0；用落盘日志文件大小补齐台账。
    let Some(dir) = layout.logs_dir(instance_id).ok() else {
        return false;
    };
    for (suffix, counter) in [
        ("stdout", &mut session.stdout_bytes),
        ("stderr", &mut session.stderr_bytes),
    ] {
        let log_path = dir.join(format!("{}.{suffix}.log", session.id));
        if let Ok(meta) = std::fs::metadata(&log_path) {
            *counter = meta.len();
        }
    }
    store::write_json(path, &session).is_ok()
}

/// 游戏自己写的日志（Emuera 的 `emuera.log` 那类：**在游戏目录里，不在会话里**）。
///
/// eratw 的报错全落在这里，而它从不往 stdout 写一个字——只看会话日志会以为「什么都没发生」。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameLogDto {
    pub name: String,
    pub bytes: u64,
    /// 已解码文本（尾部一段；坏字节按替换符处理，不做第二套编码探测）。
    pub text: String,
    pub truncated: bool,
}

/// 游戏日志只回尾部这么多原始字节：单次 IPC 预算 256 KB，留足余量。
const GAME_LOG_MAX_BYTES: u64 = 192 * 1024;
/// 解码后文本的 UTF-8 字节上限。GBK/SJIS 双字节解码会膨胀到 3 字节/字符，
/// 只按原始字节截断会让 JSON 响应越过 256 KB IPC 预算（实测 192 KB GBK → 295 KB）。
const GAME_LOG_MAX_TEXT_BYTES: usize = 192 * 1024;

/// 保留尾部（最新日志）并在字符边界截断；返回 `(文本, 是否被截)`。
fn cap_tail_text(text: String, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    (text[start..].to_string(), true)
}

/// 读实例游戏根下**最近改动**的那个顶层 `*.log`。没有就 `None`（不报错）。
pub fn game_log(host: &Arc<LauncherHost>, instance_id: &str) -> LauncherResult<Option<GameLogDto>> {
    let layout = host.layout.clone();
    let instance = store::load_instance(&layout, instance_id)?;
    let root = instance.game_root(&layout)?;
    let mut best: Option<(PathBuf, u64, u64)> = None;
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Ok(None);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_log = path
            .extension()
            .map(|ext| ext.to_string_lossy().eq_ignore_ascii_case("log"))
            .unwrap_or(false);
        if !is_log {
            continue;
        }
        // DirEntry 已在枚举时拿过类型与元数据，别再按路径多 stat 两次。
        if !entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let bytes = meta.len();
        if bytes == 0 {
            continue;
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or_else(|| unix_ms() as u64);
        let better = match &best {
            Some((_, _, best_mtime)) => mtime >= *best_mtime,
            None => true,
        };
        if better {
            best = Some((path, bytes, mtime));
        }
    }
    let Some((path, bytes, _)) = best else {
        return Ok(None);
    };
    let (raw, truncated) = read_tail(&path, GAME_LOG_MAX_BYTES)?;
    // 游戏日志与会话日志走同一套单源解码（实例声明 → 严格 UTF-8 → GB18030），
    // 否则 eratw 的 GBK/SJIS 战报在面板里全是替换符。
    let hint = encoding_hint_of(&instance);
    let decoded = decode_tail(&raw, hint.as_deref());
    let (text, decoded_truncated) = cap_tail_text(decoded, GAME_LOG_MAX_TEXT_BYTES);
    Ok(Some(GameLogDto {
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default(),
        bytes,
        text,
        truncated: truncated || decoded_truncated,
    }))
}

/// 会话 id 与实例 id 同形（ASCII 字母数字 + `-`）：它同时是文件名，必须先过形状闸。
pub fn valid_session_id(raw: &str) -> bool {
    paths::valid_instance_id(raw)
}

pub fn begin_session(
    layout: &LauncherLayout,
    instance_id: &str,
    session_id: &str,
    started_at: &str,
) -> LauncherResult<()> {
    if !valid_session_id(session_id) {
        return Err(internal("会话 id 形状非法").detail(session_id.to_string()));
    }
    let dir = layout.logs_dir(instance_id)?;
    std::fs::create_dir_all(&dir).map_err(|e| io_failure("创建日志目录", &dir, &e))?;
    // 先各建一份空文件：泵线程只以 append 打开，不做"文件不存在时创建"的分支
    for suffix in ["stdout", "stderr"] {
        let path = dir.join(format!("{session_id}.{suffix}.log"));
        std::fs::File::create(&path).map_err(|e| io_failure("创建日志文件", &path, &e))?;
    }
    let session = LogSessionDto {
        id: session_id.to_string(),
        instance_id: instance_id.to_string(),
        started_at: started_at.to_string(),
        ended_at: None,
        exit_code: None,
        stdout_bytes: 0,
        stderr_bytes: 0,
    };
    let path =
        session_file(layout, instance_id, session_id).ok_or_else(|| internal("日志目录不可用"))?;
    // 指针先于会话 JSON 落盘：中途被杀时恢复逻辑知道该去查这份会话；若会话 JSON
    // 根本没写成，恢复会清掉悬空指针。普通 write 不做 fsync，避免拖慢点击启动。
    let marker = dir.join(OPEN_SESSION_MARKER);
    std::fs::write(&marker, session_id.as_bytes())
        .map_err(|e| io_failure("记录当前日志会话", &marker, &e))?;
    store::write_json(&path, &session)
}

pub fn finish_session(
    layout: &LauncherLayout,
    instance_id: &str,
    session_id: &str,
    ended_at: &str,
    exit_code: Option<i64>,
    stdout_bytes: u64,
    stderr_bytes: u64,
) -> LauncherResult<()> {
    let path =
        session_file(layout, instance_id, session_id).ok_or_else(|| internal("日志目录不可用"))?;
    let mut session =
        store::read_json::<LogSessionDto>(&path, "日志会话")?.unwrap_or(LogSessionDto {
            id: session_id.to_string(),
            instance_id: instance_id.to_string(),
            started_at: ended_at.to_string(),
            ended_at: None,
            exit_code: None,
            stdout_bytes: 0,
            stderr_bytes: 0,
        });
    session.ended_at = Some(ended_at.to_string());
    session.exit_code = exit_code;
    session.stdout_bytes = stdout_bytes;
    session.stderr_bytes = stderr_bytes;
    store::write_json(&path, &session)?;
    if let Ok(dir) = layout.logs_dir(instance_id) {
        clear_open_marker(&dir, session_id);
    }
    Ok(())
}

/// 启动恢复：闭合上一任进程被强杀/异常退出时没来得及收尾的会话。
///
/// 风险：强杀启动器时监视线程随进程消失，会话 JSON 永远 `ended_at=null`，
/// 重启后日志页会把它当「实时」会话显示（幽灵运行中）。recover 只在单实例
/// Primary 的 setup 阶段运行，此时没有任何游戏进程（Secondary 直接退出），
/// 所以所有未闭合会话都属于死掉的上一任。退出码保持 `null`：界面据此显示
/// 「已中断」，与正常退出（必有退出码）区分。
///
/// 启动路径只读每实例的 `.open-session` 指针（O(实例数)），不再枚举并解析全部
/// 历史会话 JSON（O(历史会话数)，会随使用无限增长）。升级后首次运行按旧口径
/// 全量扫一遍并写一次性哨兵，兼容旧版本留下的未闭合会话。
pub fn recover_open_sessions(layout: &LauncherLayout) -> usize {
    let instances_dir = layout.instances_dir();
    let Ok(entries) = std::fs::read_dir(&instances_dir) else {
        return 0;
    };
    let mut instances: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let id = entry.file_name().to_string_lossy().to_string();
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
            && paths::valid_instance_id(&id)
        {
            instances.push(id);
        }
    }
    let sentinel = session_sweep_sentinel(layout);
    let mut closed = 0usize;
    if !sentinel.exists() {
        for id in &instances {
            let Ok(dir) = layout.logs_dir(id) else {
                continue;
            };
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if close_session_file(layout, id, &path) {
                    closed += 1;
                }
            }
        }
        if let Some(parent) = sentinel.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&sentinel, b"1");
        for id in &instances {
            if let Some(marker) = open_marker_path(layout, id) {
                let _ = std::fs::remove_file(marker);
            }
        }
        return closed;
    }
    for id in &instances {
        let Some(marker) = open_marker_path(layout, id) else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(&marker) else {
            continue;
        };
        let session_id = raw.trim();
        if paths::valid_instance_id(session_id) {
            let Some(path) = session_file(layout, id, session_id) else {
                continue;
            };
            if close_session_file(layout, id, &path) {
                closed += 1;
            }
        }
        let _ = std::fs::remove_file(&marker);
    }
    closed
}

/// 某实例的全部会话（按开始时间倒序；损坏的会话文件跳过并在宿主日志出声）。
pub fn sessions(layout: &LauncherLayout, instance_id: &str) -> LauncherResult<Vec<LogSessionDto>> {
    let dir = layout.logs_dir(instance_id)?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(io_failure("读取日志目录", &dir, &err)),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        match store::read_json::<LogSessionDto>(&path, "日志会话") {
            Ok(Some(session)) => out.push(session),
            Ok(None) => {}
            Err(err) => eprintln!(
                "[launcher] 日志会话文件不可读，已跳过：{}（{}）",
                path.display(),
                err.message
            ),
        }
    }
    out.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    Ok(out)
}

/// 会话 id → (实例 id, 会话记录)。`sessionId` 必须真属于某个实例（契约 §7.2）。
pub fn find_session(
    layout: &LauncherLayout,
    session_id: &str,
) -> LauncherResult<(String, LogSessionDto)> {
    if !valid_session_id(session_id) {
        return Err(internal("会话 id 形状非法").detail(session_id.to_string()));
    }
    let entries = std::fs::read_dir(layout.instances_dir())
        .map_err(|e| io_failure("读取实例目录", &layout.instances_dir(), &e))?;
    for entry in entries.flatten() {
        let instance_id = entry.file_name().to_string_lossy().to_string();
        if !paths::valid_instance_id(&instance_id) {
            continue;
        }
        let Some(path) = session_file(layout, &instance_id, session_id) else {
            continue;
        };
        if let Ok(Some(session)) = store::read_json::<LogSessionDto>(&path, "日志会话") {
            return Ok((instance_id, session));
        }
    }
    Err(
        LauncherErrorDto::new(ErrorCode::InstanceNotFound, "找不到这个日志会话")
            .detail(format!("sessionId={session_id}")),
    )
}

/// 读文件尾部（最多 `max_bytes`）；返回 (字节, 是否被截断)。
fn read_tail(path: &Path, max_bytes: u64) -> LauncherResult<(Vec<u8>, bool)> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), false)),
        Err(err) => return Err(io_failure("打开日志文件", path, &err)),
    };
    let len = file
        .metadata()
        .map_err(|e| io_failure("读日志文件大小", path, &e))?
        .len();
    let truncated = len > max_bytes;
    if truncated {
        file.seek(SeekFrom::Start(len - max_bytes))
            .map_err(|e| io_failure("定位日志尾部", path, &e))?;
    }
    let mut buf = Vec::with_capacity(len.min(max_bytes) as usize);
    file.read_to_end(&mut buf)
        .map_err(|e| io_failure("读取日志", path, &e))?;
    Ok((buf, truncated))
}

fn file_ts_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or_else(|| unix_ms() as u64)
}

fn page_of(
    layout: &LauncherLayout,
    instance_id: &str,
    encoding: Option<&str>,
    session: LogSessionDto,
    query: &LogQuery,
) -> LauncherResult<LogPageDto> {
    let max_bytes = query
        .max_bytes
        .unwrap_or(DEFAULT_MAX_BYTES)
        .clamp(1, MAX_PAGE_BYTES);
    let wanted: Vec<&str> = match query.stream.as_deref() {
        Some("stdout") => vec!["stdout"],
        Some("stderr") => vec!["stderr"],
        _ => vec!["stdout", "stderr"],
    };
    let dir = layout.logs_dir(instance_id)?;
    let mut chunks = Vec::new();
    let mut truncated = false;
    for stream in wanted {
        let path = dir.join(format!("{}.{stream}.log", session.id));
        let (bytes, cut) = read_tail(&path, max_bytes)?;
        truncated = truncated || cut;
        if bytes.is_empty() {
            continue;
        }
        chunks.push(LogChunkDto {
            stream: stream.to_string(),
            ts: file_ts_ms(&path),
            text: decode_tail(&bytes, encoding),
            truncated: cut,
        });
    }
    Ok(LogPageDto {
        session,
        chunks,
        truncated,
    })
}

/// 最新一场会话的尾部（`launcher_log_tail`）。
pub fn tail(
    layout: &LauncherLayout,
    instance_id: &str,
    query: &LogQuery,
) -> LauncherResult<LogPageDto> {
    let list = sessions(layout, instance_id)?;
    let session = match query.session_id.as_deref() {
        Some(id) => list
            .into_iter()
            .find(|session| session.id == id)
            .ok_or_else(|| {
                LauncherErrorDto::new(ErrorCode::InstanceNotFound, "找不到这个日志会话")
                    .detail(format!("sessionId={id}"))
            })?,
        None => match list.into_iter().next() {
            Some(session) => session,
            None => {
                return Err(LauncherErrorDto::new(
                    ErrorCode::InstanceNotFound,
                    "这个实例还没有运行日志",
                )
                .detail(format!("instance={instance_id}")))
            }
        },
    };
    page_of(
        layout,
        instance_id,
        encoding_of_instance(layout, instance_id).as_deref(),
        session,
        query,
    )
}

/// 按 `sessionId` 读（`launcher_log_read`）：会话必须属于某个实例。
pub fn read(
    layout: &LauncherLayout,
    session_id: &str,
    query: &LogQuery,
) -> LauncherResult<LogPageDto> {
    let (instance_id, session) = find_session(layout, session_id)?;
    page_of(
        layout,
        &instance_id,
        encoding_of_instance(layout, &instance_id).as_deref(),
        session,
        query,
    )
}

/// 导出用的字节块（原生保存对话框由命令层弹，**写盘与对话框同一命令**）。
///
/// 首版是单文件 `.log`：ASCII 分隔头 + 两路原始字节；`includeDiagnostics=true` 时在末尾
/// 追加实例概况（**只含 id / 名称 / 类型，不含任何绝对路径**——诊断包默认路径脱敏）。
pub fn export_bytes(
    layout: &LauncherLayout,
    instance: &StoredInstance,
    session_id: Option<&str>,
    include_diagnostics: bool,
) -> LauncherResult<(String, Vec<u8>)> {
    let list = sessions(layout, &instance.id)?;
    let session = match session_id {
        Some(id) => list
            .into_iter()
            .find(|session| session.id == id)
            .ok_or_else(|| {
                LauncherErrorDto::new(ErrorCode::InstanceNotFound, "找不到这个日志会话")
                    .detail(format!("sessionId={id}"))
            })?,
        None => list.into_iter().next().ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::InstanceNotFound, "这个实例还没有运行日志")
        })?,
    };
    let dir = layout.logs_dir(&instance.id)?;
    let mut body: Vec<u8> = Vec::new();
    let header = format!(
        "# launcher log export\n# instance: {}\n# session: {}\n# startedAt: {}\n# endedAt: {}\n",
        instance.id,
        session.id,
        session.started_at,
        session.ended_at.clone().unwrap_or_default()
    );
    body.extend_from_slice(header.as_bytes());
    for stream in ["stdout", "stderr"] {
        let path = dir.join(format!("{}.{stream}.log", session.id));
        let (bytes, _) = read_tail(&path, u64::MAX / 2)?;
        body.extend_from_slice(format!("\n--- {stream} ---\n").as_bytes());
        body.extend_from_slice(&bytes);
        body.push(b'\n');
    }
    if include_diagnostics {
        // 诊断段只挑**不含绝对路径**的字段：sourceRoot / 目录都不写
        let diagnostics = json!({
            "instanceId": instance.id,
            "name": instance.name,
            "adapterId": instance.adapter_id,
            "gameId": instance.game_id,
            "isolation": instance.isolation,
            "state": instance.state,
            "executableRelativePath": instance.executable.relative_path,
            "executableSha256": instance.executable.sha256,
            "runtimeId": instance.runtime_id(),
            "launchCount": instance.launch_count,
            "exit": session.exit_code,
            "stdoutBytes": session.stdout_bytes,
            "stderrBytes": session.stderr_bytes,
        });
        body.extend_from_slice(b"\n--- diagnostics ---\n");
        body.extend_from_slice(
            serde_json::to_vec_pretty(&diagnostics)
                .map_err(|e| internal("诊断段序列化失败").detail(e.to_string()))?
                .as_slice(),
        );
        body.push(b'\n');
    }
    let suggested = format!("launcher-{}-{}.log", instance.id, session.id);
    Ok((suggested, body))
}

/* ------------------------------- 日志泵 ------------------------------- */

/// 写盘队列上限（块）：8 KiB × 64 = 512 KiB 纯内存缓冲。
///
/// 为什么必须有界且**允许丢**：泵线程一旦阻塞在磁盘上（满盘、杀软扫、机械盘排队），
/// 管道 64 KiB 一满就把写阻塞反压到游戏进程自己的线程上——这是启动器唯一能凭空
/// 给游戏造出卡顿的通道。日志缺一块可以重开一局，游戏卡一下不行。
const LOG_QUEUE_BLOCKS: usize = 64;
/// 丢弃时最多这么频繁地出声：一次会话每秒丢几百块也只留一句。
const DROP_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// 起一条泵线程：逐块读 → 有界队列 → 写会话文件、节流发事件（**已解码文本**）。
///
/// 读侧只做 `read` + `try_send`：它**永不**等磁盘、永不因写盘慢而停止读管道，
/// 于是游戏侧的 `Write` 永远不会被我们的文件系统状况挡住。
/// 文件里仍是原始字节（导出的诊断包要字节原样）；解码只发生在发给界面这一层。
pub fn spawn_pump(
    host: Arc<LauncherHost>,
    instance_id: String,
    session_id: String,
    stream: &'static str,
    path: PathBuf,
    mut reader: Box<dyn Read + Send>,
    counters: Arc<StreamCounters>,
    encoding: Option<String>,
) -> std::thread::JoinHandle<()> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(LOG_QUEUE_BLOCKS);

    let sink_instance = instance_id.clone();
    let sink_session = session_id.clone();
    let sink = std::thread::Builder::new()
        .name(format!("launcher-log-sink-{stream}-{instance_id}"))
        .spawn(move || {
            let mut file = match std::fs::OpenOptions::new().append(true).open(&path) {
                Ok(file) => file,
                Err(err) => {
                    eprintln!("[launcher] 日志文件打不开（{}）：{err}", path.display());
                    return;
                }
            };
            let mut pending: Vec<u8> = Vec::new();
            // 块边界可能切在多字节字符中间：UTF-8 路径下把不完整的尾字节留到下一块。
            let mut carry: Vec<u8> = Vec::new();
            let mut last_emit = Instant::now();
            while let Ok(chunk) = rx.recv() {
                let _ = file.write_all(&chunk);
                pending.extend_from_slice(&chunk);
                if pending.len() >= LOG_EMIT_BYTES || last_emit.elapsed() >= LOG_EMIT_INTERVAL {
                    emit_chunk(
                        &host,
                        &sink_instance,
                        &sink_session,
                        stream,
                        &pending,
                        encoding.as_deref(),
                        &mut carry,
                        false,
                    );
                    pending.clear();
                    last_emit = Instant::now();
                }
            }
            if !pending.is_empty() {
                emit_chunk(
                    &host,
                    &sink_instance,
                    &sink_session,
                    stream,
                    &pending,
                    encoding.as_deref(),
                    &mut carry,
                    true,
                );
            }
            let _ = file.flush();
        })
        .expect("日志写线程必须起得来");

    std::thread::Builder::new()
        .name(format!("launcher-log-{stream}-{instance_id}"))
        .spawn(move || {
            let mut buf = vec![0u8; 8 * 1024];
            let mut last_drop: Option<Instant> = None;
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(read) => {
                        // 字节数记的是"游戏输出了多少"，与丢没丢无关。
                        counters.add(stream, read);
                        // 队列满 = 写盘跟不上。丢这一块换游戏不卡，绝不在这里等。
                        if tx.try_send(buf[..read].to_vec()).is_err() {
                            let now = Instant::now();
                            let due = last_drop
                                .map_or(true, |at| now.duration_since(at) >= DROP_LOG_INTERVAL);
                            if due {
                                eprintln!(
                                    "[launcher] 日志写入跟不上，已丢弃部分输出（{stream}，instance={instance_id}）：游戏不受影响"
                                );
                                last_drop = Some(now);
                            }
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            // 关队列 → 写线程把余量落盘、flush 完才退出；monitor 之后才读计数与收尾。
            drop(tx);
            let _ = sink.join();
        })
        .expect("日志泵线程必须起得来")
}

#[allow(clippy::too_many_arguments)]
fn emit_chunk(
    host: &LauncherHost,
    instance_id: &str,
    session_id: &str,
    stream: &str,
    bytes: &[u8],
    encoding: Option<&str>,
    carry: &mut Vec<u8>,
    flush: bool,
) {
    let mut all = std::mem::take(carry);
    all.extend_from_slice(bytes);
    // 只有"没声明编码、且按 UTF-8 只是尾巴没长齐"时才留 carry；真非法字节整块交给探测。
    let cut = if flush || encoding.is_some() {
        all.len()
    } else {
        match std::str::from_utf8(&all) {
            Ok(_) => all.len(),
            Err(err) if err.error_len().is_none() => err.valid_up_to(),
            Err(_) => all.len(),
        }
    };
    if cut < all.len() {
        *carry = all[cut..].to_vec();
    }
    let text = decode_text(&all[..cut], encoding);
    if text.is_empty() {
        return;
    }
    host.emit_event(
        EVENT_LOG,
        json!({
            "instanceId": instance_id,
            "sessionId": session_id,
            "stream": stream,
            "text": text,
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::{cap_tail_text, decode_tail, read_tail};

    // 风险：GBK 解码膨胀后按字节硬切会落在多字节字符中间，panic 或产出乱码；
    // 截断必须保留尾部（最新日志）并落在字符边界。
    #[test]
    fn cap_tail_text_keeps_tail_on_char_boundary() {
        let full = "测试日志".repeat(100); // 每字符 3 字节 UTF-8
        let (text, truncated) = cap_tail_text(full.clone(), 100);
        assert!(truncated);
        assert!(text.len() <= 100 + 3);
        assert!(text.is_char_boundary(text.len()));
        assert!(full.ends_with(&text));

        let (same, flagged) = cap_tail_text("短文本".to_string(), 1024);
        assert_eq!(same, "短文本");
        assert!(!flagged);
    }

    // 风险：文件尾停在半个 UTF-8 字符（运行中追加写一半 / 游戏崩溃截断）时，strict UTF-8
    // 失败后整页回退 GB18030，玩家看到整页乱码；尾端残片应只替换为一个 U+FFFD，前缀保持 UTF-8。
    #[test]
    fn decode_tail_repairs_trailing_incomplete_utf8_instead_of_gbk_fallback() {
        let mut bytes = "中文日志\n".as_bytes().to_vec();
        bytes.extend_from_slice(&[0xF0, 0x9F, 0x98]); // 截断的 😀（缺第 4 字节）
        let text = decode_tail(&bytes, None);
        assert_eq!(text, "中文日志\n\u{FFFD}");
        assert!(text.is_char_boundary(text.len()));
    }

    // 风险：页首切点落在多字节字符中间时，不能因页首残片把整页回退 GB18030。
    #[test]
    fn decode_tail_repairs_head_fragment() {
        let full = "中文日志".as_bytes();
        let cut = &full[1..]; // 丢掉首字节，页首是残片
        let text = decode_tail(cut, None);
        assert!(text.starts_with('\u{FFFD}'));
        assert!(text.contains("文日志"));
    }

    // 风险：真 GBK 字节（内部非法 UTF-8）不能被边缘修补误判成 UTF-8，仍走 GB18030 回退。
    #[test]
    fn decode_tail_keeps_gbk_fallback_for_internal_invalid_bytes() {
        let gbk = b"\xc4\xe3\xba\xc3"; // “你好”的 GBK 字节
        assert_eq!(decode_tail(gbk, None), "你好");
    }

    // 声明编码优先：Shift-JIS 声明下按 CP932 解码，不被 UTF-8 探测干扰。
    #[test]
    fn decode_tail_uses_declared_shift_jis() {
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode("日本語ログ");
        assert_eq!(decode_tail(&sjis, Some("shift_jis")), "日本語ログ");
    }

    // 风险：日志恢复退化为逐份解析全部历史会话（随会话数增长拖慢启动），或指针方案
    // 漏掉未结束会话 / 结束会话后残留指针，导致幽灵会话被反复处理。
    #[test]
    fn recover_open_sessions_tracks_active_marker_and_clears_it() {
        use super::{
            begin_session, finish_session, recover_open_sessions, session_sweep_sentinel, sessions,
            OPEN_SESSION_MARKER,
        };
        use crate::engine::paths::LauncherLayout;
        let root = std::env::temp_dir().join(format!(
            "baka-w-log-marker-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        let layout = LauncherLayout::new(&root);
        layout.ensure_instance_dirs("id-rec").unwrap();
        let dir = layout.logs_dir("id-rec").unwrap();

        // 旧版数据没有指针也没有哨兵：首次恢复必须按旧口径闭合遗留的未结束会话。
        begin_session(&layout, "id-rec", "sess-legacy", "2026-01-01T00:00:00Z").unwrap();
        std::fs::remove_file(dir.join(OPEN_SESSION_MARKER)).unwrap();
        assert_eq!(recover_open_sessions(&layout), 1);
        assert!(
            session_sweep_sentinel(&layout).exists(),
            "首次全量扫过后应落哨兵"
        );
        let legacy = sessions(&layout, "id-rec").unwrap();
        assert!(
            legacy
                .iter()
                .any(|session| session.id == "sess-legacy" && session.ended_at.is_some()),
            "旧版遗留未结束会话必须被恢复闭合"
        );

        begin_session(&layout, "id-rec", "sess-open", "2026-01-01T00:01:00Z").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(OPEN_SESSION_MARKER)).unwrap(),
            "sess-open"
        );
        assert_eq!(recover_open_sessions(&layout), 1);
        assert!(!dir.join(OPEN_SESSION_MARKER).exists());
        let listed = sessions(&layout, "id-rec").unwrap();
        assert!(
            listed
                .iter()
                .any(|session| session.id == "sess-open" && session.ended_at.is_some()),
            "未闭合会话必须被指针恢复闭合"
        );

        begin_session(&layout, "id-rec", "sess-done", "2026-01-01T00:02:00Z").unwrap();
        finish_session(
            &layout,
            "id-rec",
            "sess-done",
            "2026-01-01T00:03:00Z",
            Some(0),
            1,
            0,
        )
        .unwrap();
        assert!(
            !dir.join(OPEN_SESSION_MARKER).exists(),
            "正常结束必须清掉指针"
        );
        let before = std::fs::read(dir.join("sess-done.json")).unwrap();
        assert_eq!(recover_open_sessions(&layout), 0);
        assert_eq!(
            std::fs::read(dir.join("sess-done.json")).unwrap(),
            before,
            "已完成的会话不得被恢复逻辑改写"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // 风险：日志文件被删 / 会话轮转后读旧会话，read_tail 必须返回空而不是报错。
    #[test]
    fn read_tail_missing_file_returns_empty_not_error() {
        let path = std::env::temp_dir().join(format!("w73-missing-{}.log", std::process::id()));
        let (bytes, truncated) = read_tail(&path, 65536).expect("缺失文件按空尾读处理");
        assert!(bytes.is_empty());
        assert!(!truncated);
    }
}
