//! 伴随进程协议 v1（`DESIGN.md` §20.4 / §21.2）：**stdio JSON Lines**，不开端口。
//!
//! 请求：`{"id":1,"op":"hello"}`（参数平铺进同一对象）
//! 响应：`{"id":1,"ok":true,...}` / `{"id":1,"ok":false,"code":"SOURCE_QUOTA_EXCEEDED","message":"...","detail":"..."}`
//! 进度：`{"id":1,"event":"progress","done":123,"total":456}`
//!
//! 进程管理是本文件的事：隐藏窗口启动、挂进 Job Object（宿主退出/取消即收树）、
//! 读线程 + 超时、退出时兜底收尸。调用方只关心业务 `op`。

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::ports::process::ProcessContainment;

pub const PROTOCOL_VERSION: u32 = 1;
/// 仅向伴随进程透传的代理环境变量（不改配置文件、不读其它环境）。
const PROXY_ENV_KEYS: [&str; 8] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];
/// 伴随进程在宿主退出/取消时的退出码（与 `STOP_EXIT_CODE` 同源语义）。
const KILL_EXIT_CODE: u32 = 0x4C41_554E;
const STDERR_TAIL_LIMIT: usize = 20;

pub struct SidecarClient {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<Result<String, String>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    job: Arc<dyn ProcessContainment>,
    next_id: u64,
    timeout: Duration,
    unavailable_code: ErrorCode,
    kinds: Vec<String>,
    label: String,
}

impl SidecarClient {
    /// 启动并握手。`verify_kind` 是调用方要求的业务族（`mega` / `yunx`），
    /// 助手 `hello.kinds` 没声明它就按版本不匹配拒绝。
    pub fn spawn(
        program: &Path,
        args: &[String],
        label: &str,
        verify_kind: &str,
        unavailable_code: ErrorCode,
        version_code: ErrorCode,
        timeout: Duration,
    ) -> LauncherResult<Self> {
        if !program.is_file() {
            return Err(
                LauncherErrorDto::new(unavailable_code, format!("{label}不可用"))
                    .detail(format!("helper={}", program.display())),
            );
        }
        // 伴随进程不继承宿主全部环境（避免令牌/私有变量外泄），只留最低需要 + 代理变量：
        // 助手自己发 HTTPS 请求，用户经 Clash 等代理访问 MEGA/YunX 时需要沿用当前进程的代理。
        let mut env = crate::engine::process::build_env(&Default::default())?;
        for key in PROXY_ENV_KEYS {
            if let Ok(value) = std::env::var(key) {
                if !value.is_empty() {
                    env.insert(key.to_string(), value);
                }
            }
        }
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::platform::process::configure_spawn(&mut command, "hidden");
        let job = crate::platform::job::containment().create()?;
        let mut child = command.spawn().map_err(|err| {
            LauncherErrorDto::new(unavailable_code, format!("{label}启动失败"))
                .detail(format!("{}：{err}", program.display()))
        })?;
        let pid = child.id();
        crate::platform::process::adopt(&*job, &mut child, pid)?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| crate::core::error::internal("伴随进程标准输入不可用"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| crate::core::error::internal("伴随进程标准输出不可用"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| crate::core::error::internal("伴随进程标准错误不可用"))?;

        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        thread::Builder::new()
            .name(format!("{label}-stdout"))
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    match line {
                        Ok(text) => {
                            if tx.send(Ok(text)).is_err() {
                                return;
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Err(err.to_string()));
                            return;
                        }
                    }
                }
                let _ = tx.send(Err("eof".to_string()));
            })
            .map_err(|err| {
                crate::core::error::internal("伴随进程读线程启动失败").detail(err.to_string())
            })?;

        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_sink = stderr_tail.clone();
        let _ = thread::Builder::new()
            .name(format!("{label}-stderr"))
            .spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    let mut guard = stderr_sink.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.len() == STDERR_TAIL_LIMIT {
                        guard.pop_front();
                    }
                    guard.push_back(line);
                }
            });

        let mut client = Self {
            child,
            stdin,
            lines: rx,
            stderr_tail,
            job,
            next_id: 0,
            timeout,
            unavailable_code,
            kinds: Vec::new(),
            label: label.to_string(),
        };

        let hello = client.call("hello", json!({}), None, None, None)?;
        let version = hello.get("v").and_then(Value::as_u64).unwrap_or(0) as u32;
        if version != PROTOCOL_VERSION {
            return Err(
                LauncherErrorDto::new(version_code, format!("{label}版本不匹配"))
                    .detail(format!("protocol={version}（本机支持 {PROTOCOL_VERSION}）")),
            );
        }
        let kinds: Vec<String> = hello
            .get("kinds")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if !verify_kind.is_empty() && !kinds.iter().any(|kind| kind == verify_kind) {
            return Err(
                LauncherErrorDto::new(version_code, format!("{label}不支持所需功能"))
                    .detail(format!("kinds={kinds:?} required={verify_kind}")),
            );
        }
        client.kinds = kinds;
        Ok(client)
    }

    #[allow(dead_code)]
    pub fn kinds(&self) -> &[String] {
        &self.kinds
    }

    /// 发一条业务请求并等最终响应；`event: progress` 会回调并重置超时。
    pub fn call(
        &mut self,
        op: &str,
        params: Value,
        cancel: Option<&AtomicBool>,
        mut progress: Option<&mut dyn FnMut(u64, u64)>,
        timeout: Option<Duration>,
    ) -> LauncherResult<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let mut payload = match params {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        payload.insert("id".to_string(), json!(id));
        payload.insert("op".to_string(), json!(op));
        let line = serde_json::to_string(&Value::Object(payload)).map_err(|err| {
            crate::core::error::internal("伴随进程请求序列化失败").detail(err.to_string())
        })?;
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.write_all(b"\n"))
            .and_then(|_| self.stdin.flush())
            .map_err(|err| {
                LauncherErrorDto::new(self.unavailable_code, format!("{}连接中断", self.label))
                    .detail(err.to_string())
            })?;

        let budget = timeout.unwrap_or(self.timeout);
        let mut deadline = Instant::now() + budget;
        loop {
            if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                self.terminate();
                return Err(LauncherErrorDto::new(
                    ErrorCode::TaskCancelled,
                    "操作已取消",
                ));
            }
            let slice = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(100));
            match self.lines.recv_timeout(slice) {
                Ok(Ok(text)) => {
                    if text.trim().is_empty() {
                        continue;
                    }
                    let message: Value = serde_json::from_str(&text).map_err(|err| {
                        LauncherErrorDto::new(
                            self.unavailable_code,
                            format!("{}输出无法解析", self.label),
                        )
                        .detail(format!("{err}：{}", truncate(&text, 200)))
                    })?;
                    let message_id = message.get("id").and_then(Value::as_u64);
                    if message_id != Some(id) {
                        continue;
                    }
                    if let Some(event) = message.get("event").and_then(Value::as_str) {
                        if event == "progress" {
                            let done = message.get("done").and_then(Value::as_u64).unwrap_or(0);
                            let total = message.get("total").and_then(Value::as_u64).unwrap_or(0);
                            if let Some(callback) = progress.as_deref_mut() {
                                callback(done, total);
                            }
                            deadline = Instant::now() + budget;
                            continue;
                        }
                    }
                    let ok = message.get("ok").and_then(Value::as_bool).unwrap_or(false);
                    if ok {
                        return Ok(message);
                    }
                    return Err(self.helper_error(&message));
                }
                Ok(Err(reason)) => {
                    return Err(self.process_gone(reason));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if Instant::now() >= deadline {
                        self.terminate();
                        return Err(LauncherErrorDto::new(
                            ErrorCode::SourceNetwork,
                            format!("{}响应超时", self.label),
                        )
                        .detail(format!("op={op} timeout={}ms", budget.as_millis())));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.process_gone("disconnected".to_string()));
                }
            }
        }
    }

    fn helper_error(&self, message: &Value) -> LauncherErrorDto {
        let raw_code = message.get("code").and_then(Value::as_str).unwrap_or("");
        let mapped = map_helper_code(raw_code);
        let text = message
            .get("message")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{}操作失败", self.label));
        let detail = message
            .get("detail")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| self.stderr_snapshot());
        let mut dto = LauncherErrorDto::new(mapped, text).detail(detail);
        if !raw_code.is_empty() {
            dto.detail = Some(format!(
                "{}（helperCode={raw_code}）",
                dto.detail.unwrap_or_default()
            ));
        }
        dto
    }

    fn process_gone(&self, reason: String) -> LauncherErrorDto {
        let tail = self.stderr_snapshot();
        LauncherErrorDto::new(self.unavailable_code, format!("{}已退出", self.label)).detail(
            if tail.is_empty() {
                reason
            } else {
                format!("{reason}：{tail}")
            },
        )
    }

    fn stderr_snapshot(&self) -> String {
        let guard = self.stderr_tail.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().cloned().collect::<Vec<_>>().join(" | ")
    }

    fn terminate(&mut self) {
        let _ = self.job.terminate(KILL_EXIT_CODE);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for SidecarClient {
    fn drop(&mut self) {
        let _ = self.job.terminate(KILL_EXIT_CODE);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 助手回传码可以是 `SOURCE_QUOTA_EXCEEDED` 或完整 `LAUNCHER_...`；未知一律落内部错，
/// 不把未知字符串直接透给前端当契约码。
pub fn map_helper_code(code: &str) -> ErrorCode {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return ErrorCode::Internal;
    }
    if let Some(found) = ErrorCode::from_contract(trimmed) {
        return found;
    }
    let prefixed = format!("LAUNCHER_{trimmed}");
    ErrorCode::from_contract(&prefixed).unwrap_or(ErrorCode::Internal)
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect::<String>() + "…"
}

#[cfg(test)]
mod tests {
    use super::*;

    // 风险：助手回传的稳定码没映射到契约码，玩家看到「操作未能完成」而不知道该装助手还是重试。
    #[test]
    fn helper_codes_map_to_contract_codes() {
        assert_eq!(
            map_helper_code("SOURCE_QUOTA_EXCEEDED"),
            ErrorCode::SourceQuotaExceeded
        );
        assert_eq!(
            map_helper_code("LAUNCHER_SOURCE_HELPER_VERSION"),
            ErrorCode::SourceHelperVersion
        );
        assert_eq!(
            map_helper_code("NETDISK_AUTH_REQUIRED"),
            ErrorCode::NetdiskAuthRequired
        );
        assert_eq!(map_helper_code("bogus-code"), ErrorCode::Internal);
    }

    // 风险：长输出截断按字节切坏 UTF-8，错误详情里出现乱码或 panic。
    #[test]
    fn truncate_is_char_safe() {
        let text = "蓝奏网盘".repeat(100);
        let cut = truncate(&text, 10);
        assert!(cut.chars().count() <= 11);
        assert!(cut.ends_with('…'));
    }
}
