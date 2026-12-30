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
/// 伴随进程在宿主退出/取消时的退出码（与 `STOP_EXIT_CODE` 同源语义）。
const KILL_EXIT_CODE: u32 = 0x4C41_554E;
const STDERR_TAIL_LIMIT: usize = 20;

/// 取消/超时时是否硬杀伴随进程。
#[derive(Debug, Clone, Copy)]
pub struct CallPolicy {
    pub terminate_on_cancel: bool,
    pub terminate_on_timeout: bool,
}

impl CallPolicy {
    /// 一次性进程（MEGA）：取消/超时后状态未知，直接杀掉最省心。
    pub const HARD: Self = Self {
        terminate_on_cancel: true,
        terminate_on_timeout: true,
    };
    /// 常驻进程（YunX）：用户取消只放弃等待、不杀共享进程；超时仍视为进程失联并回收。
    pub const SOFT_CANCEL: Self = Self {
        terminate_on_cancel: false,
        terminate_on_timeout: true,
    };
    /// best-effort 收尾（cleanup）：等不到响应就算了，绝不能把常驻进程带走。
    pub const BEST_EFFORT: Self = Self {
        terminate_on_cancel: false,
        terminate_on_timeout: false,
    };
}

/// 伴随进程的最小环境：宿主白名单 + 选定代理。`PATH`、`JAVA_HOME`、`JAVA_TOOL_OPTIONS`、
/// `_JAVA_OPTIONS`、`JDK_JAVA_OPTIONS` 一律不传：YunX 用包内 `runtime\bin\server\jvm.dll`，
/// 不查 PATH、不认系统 JDK，也不允许宿主环境变量往 JVM 里塞参数。
fn sidecar_child_env(
    proxy: &crate::platform::proxy::ProxyEnv,
) -> LauncherResult<std::collections::BTreeMap<String, String>> {
    let mut env = crate::engine::process::build_env(&Default::default())?;
    for (key, value) in proxy.to_child_env() {
        env.insert(key, value);
    }
    Ok(env)
}

/// 当前可用的伴随进程网络出口，按尝试顺序排列：环境代理 → 系统手动代理 → PAC/WPAD → 直连。
///
/// 每一跳都是合法形态，失败时由调用方换下一跳（见 `mega::materialize`）。
pub fn sidecar_routes_for(target: &str) -> Vec<crate::platform::proxy::ProxyEnv> {
    use crate::platform::proxy::{
        auto_system_proxy, candidate_reachable, env_proxy, manual_system_proxy, ProxyEnv,
        SystemProxyDecision,
    };
    let mut routes: Vec<ProxyEnv> = Vec::new();
    if let Some(env) = env_proxy() {
        if candidate_reachable(&env) {
            routes.push(env);
        }
    }
    // 手动系统代理零延迟，优先；它可用时不再触发 WinHTTP 的 PAC/WPAD 解析（可能阻塞数秒）。
    let mut manual_ready = false;
    if let Some(manual) = manual_system_proxy() {
        if candidate_reachable(&manual) {
            manual_ready = true;
            if !routes.contains(&manual) {
                routes.push(manual);
            }
        }
    }
    if !manual_ready {
        if let Some(SystemProxyDecision::Forward(env)) = auto_system_proxy(target) {
            if !env.is_empty() && candidate_reachable(&env) && !routes.contains(&env) {
                routes.push(env);
            }
        }
    }
    let direct = ProxyEnv::default();
    if !routes.contains(&direct) {
        routes.push(direct);
    }
    routes
}

/// 单次选择的默认出口：环境代理 → 系统代理（PAC 按通用目标解析）→ 直连。
pub fn default_route() -> crate::platform::proxy::ProxyEnv {
    sidecar_routes_for("https://www.baidu.com/")
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// 伴随进程的控制句柄：进程、stdin、Job 从协议状态里拆出来，可跨线程共享。
///
/// 退出路径只需要关掉 stdin 请助手收尾，不该依赖拿到 [`SidecarClient`]（业务线程可能正阻塞在
/// `connect` / `resolve` 的等待里持有常驻槽锁）；拿到这个句柄就能独立发起优雅关闭。
pub struct SidecarProcess {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    job: Arc<dyn ProcessContainment>,
}

impl SidecarProcess {
    /// 进程仍活着才可复用；已退出/超时被终止的实例必须丢弃重拉。
    pub fn is_alive(&self) -> bool {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        matches!(child.try_wait(), Ok(None))
    }

    pub fn close_stdin(&self) {
        let _ = self.stdin.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn write_line(&self, line: &[u8]) -> std::io::Result<()> {
        let mut guard = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        let stdin = guard
            .as_mut()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "stdin 已关闭"))?;
        stdin.write_all(line)?;
        stdin.write_all(b"\n")?;
        stdin.flush()
    }

    /// 先关 stdin 请伴随进程自行收尾（取消在途请求、冲清理队列、checkpoint 数据库、释放 CEF），
    /// 宽限期内没退再走 Job 强杀。退出路径必须尽量优雅：硬杀会让 JCEF 下次启动报异常退出并重建数据目录。
    pub fn shutdown(&self, grace: Duration) {
        self.close_stdin();
        let deadline = Instant::now() + grace;
        loop {
            let exited = {
                let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => true,
                    Ok(None) => false,
                }
            };
            if exited {
                return;
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.terminate();
    }

    fn terminate(&self) {
        let _ = self.job.terminate(KILL_EXIT_CODE);
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for SidecarProcess {
    fn drop(&mut self) {
        let _ = self.job.terminate(KILL_EXIT_CODE);
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let _ = child.kill();
        let _ = child.wait();
    }
}

pub struct SidecarClient {
    process: Arc<SidecarProcess>,
    lines: Receiver<Result<String, String>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    next_id: u64,
    timeout: Duration,
    unavailable_code: ErrorCode,
    kinds: Vec<String>,
    label: String,
}

impl SidecarClient {
    /// 只完成进程创建、挂进 Job、接管 stdio；**不做 hello 握手**。
    pub fn spawn_process(
        program: &Path,
        args: &[String],
        label: &str,
        unavailable_code: ErrorCode,
        proxy: &crate::platform::proxy::ProxyEnv,
        timeout: Duration,
    ) -> LauncherResult<Self> {
        // 只接受绝对路径：相对程序名会被 CreateProcess 按 PATH / 系统目录搜索，等于留了一条劫持缝。
        // 助手入口由 helper_program 从 launcher 根目录拼出，永远是绝对路径。
        if !program.is_absolute() {
            return Err(
                LauncherErrorDto::new(unavailable_code, format!("{label}不可用"))
                    .detail(format!("helper={}（必须是绝对路径）", program.display())),
            );
        }
        if !program.is_file() {
            return Err(
                LauncherErrorDto::new(unavailable_code, format!("{label}不可用"))
                    .detail(format!("helper={}", program.display())),
            );
        }
        // 伴随进程不继承宿主全部环境（避免令牌/私有变量外泄），只留最低需要 + 本次选定的代理变量：
        // 助手自己发 HTTPS 请求，用户经 Clash 等代理访问 MEGA/YunX 时需要把出口带进去。
        let env = sidecar_child_env(proxy)?;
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
        if let Err(err) = crate::platform::process::adopt(&*job, &mut child, pid) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        let Some(stdin) = child.stdin.take() else {
            let _ = job.terminate(KILL_EXIT_CODE);
            let _ = child.kill();
            let _ = child.wait();
            return Err(crate::core::error::internal("伴随进程标准输入不可用"));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = job.terminate(KILL_EXIT_CODE);
            let _ = child.kill();
            let _ = child.wait();
            return Err(crate::core::error::internal("伴随进程标准输出不可用"));
        };
        let Some(stderr) = child.stderr.take() else {
            let _ = job.terminate(KILL_EXIT_CODE);
            let _ = child.kill();
            let _ = child.wait();
            return Err(crate::core::error::internal("伴随进程标准错误不可用"));
        };

        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        if let Err(err) = thread::Builder::new()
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
        {
            // 子进程还没交给 SidecarClient 托管，spawn 失败必须在这里收尸，不能留给操作系统。
            let _ = job.terminate(KILL_EXIT_CODE);
            let _ = child.kill();
            let _ = child.wait();
            return Err(
                crate::core::error::internal("伴随进程读线程启动失败").detail(err.to_string())
            );
        }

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

        Ok(Self {
            process: Arc::new(SidecarProcess {
                child: Mutex::new(child),
                stdin: Mutex::new(Some(stdin)),
                job,
            }),
            lines: rx,
            stderr_tail,
            next_id: 0,
            timeout,
            unavailable_code,
            kinds: Vec::new(),
            label: label.to_string(),
        })
    }

    /// 进程控制句柄（关 stdin / 等退出 / 强杀），可交给退出路径跨线程使用。
    pub fn process_handle(&self) -> Arc<SidecarProcess> {
        self.process.clone()
    }

    /// 用指定网络出口启动并握手；出口只通过环境变量交给伴随进程（不落配置、不读其它环境）。
    pub fn spawn_with_proxy(
        program: &Path,
        args: &[String],
        label: &str,
        verify_kind: &str,
        unavailable_code: ErrorCode,
        version_code: ErrorCode,
        timeout: Duration,
        proxy: &crate::platform::proxy::ProxyEnv,
    ) -> LauncherResult<Self> {
        let mut client =
            Self::spawn_process(program, args, label, unavailable_code, proxy, timeout)?;
        client.handshake(verify_kind, version_code)?;
        Ok(client)
    }

    /// hello 握手：校验协议版本与业务族（`hello.kinds` 没声明 `verify_kind` 就按版本不匹配拒绝）。
    pub fn handshake(&mut self, verify_kind: &str, version_code: ErrorCode) -> LauncherResult<()> {
        let hello = self.call("hello", json!({}), None, None, None)?;
        let version = hello.get("v").and_then(Value::as_u64).unwrap_or(0) as u32;
        let label = self.label.clone();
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
        self.kinds = kinds;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn kinds(&self) -> &[String] {
        &self.kinds
    }

    /// 伴随进程仍活着才可复用；已退出/超时被终止的实例必须丢弃重拉。
    pub fn is_alive(&self) -> bool {
        self.process.is_alive()
    }

    /// 发一条业务请求并等最终响应；`event: progress` 会回调并重置超时。
    pub fn call(
        &mut self,
        op: &str,
        params: Value,
        cancel: Option<&AtomicBool>,
        progress: Option<&mut dyn FnMut(u64, u64)>,
        timeout: Option<Duration>,
    ) -> LauncherResult<Value> {
        self.call_with(op, params, cancel, progress, timeout, CallPolicy::HARD)
    }

    /// 把一条请求写进协议流并返回本次请求 id（不等待响应）。
    fn write_request(&mut self, op: &str, params: Value) -> LauncherResult<u64> {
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
        self.process.write_line(line.as_bytes()).map_err(|err| {
            LauncherErrorDto::new(self.unavailable_code, format!("{}连接中断", self.label))
                .detail(err.to_string())
        })?;
        Ok(id)
    }

    /// 只把请求写进协议流、不等待响应：给「伴随进程正忙，但这件收尾请求不能丢」的场景用。
    ///
    /// 助手按行串行处理；本请求会排在在途请求之后执行，它的响应因 `id` 不匹配被后续调用丢弃。
    pub fn send_no_wait(&mut self, op: &str, params: Value) -> LauncherResult<()> {
        self.write_request(op, params).map(|_| ())
    }

    /// 同 [`Self::call`]，但按 `policy` 决定取消/超时是否硬杀进程。
    ///
    /// 常驻助手（YunX）被多个操作共享：取消下载任务或一次 best-effort 超时不该把整棵 JVM 送走。
    /// 软返回留下的迟到响应会按请求 `id` 被后续调用丢弃，无需重启进程对齐流。
    pub fn call_with(
        &mut self,
        op: &str,
        params: Value,
        cancel: Option<&AtomicBool>,
        mut progress: Option<&mut dyn FnMut(u64, u64)>,
        timeout: Option<Duration>,
        policy: CallPolicy,
    ) -> LauncherResult<Value> {
        let id = self.write_request(op, params)?;

        let budget = timeout.unwrap_or(self.timeout);
        let mut deadline = Instant::now() + budget;
        loop {
            if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                if policy.terminate_on_cancel {
                    self.process.terminate();
                }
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
                        if policy.terminate_on_timeout {
                            self.process.terminate();
                        }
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
        let mut dto = LauncherErrorDto::new(mapped, helper_message(mapped, text)).detail(detail);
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
}

/// 助手的网盘拦截文案把账号风控与分享文件黑名单混在一起，旧包还写着「更换账号」；
/// 后者换账号也没用，宿主统一改成对两种原因都成立的恢复指引，原始 errno 留在 detail。
fn helper_message(mapped: ErrorCode, raw: String) -> String {
    if mapped == ErrorCode::NetdiskDownloadBlocked {
        "网盘拒绝了此次下载，请改用其他链接或稍后重试".to_string()
    } else {
        raw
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
        assert_eq!(
            map_helper_code("NETDISK_DOWNLOAD_BLOCKED"),
            ErrorCode::NetdiskDownloadBlocked
        );
        assert_eq!(
            helper_message(
                ErrorCode::NetdiskDownloadBlocked,
                "网盘账号下载受限，请稍后重试或更换账号".to_string()
            ),
            "网盘拒绝了此次下载，请改用其他链接或稍后重试"
        );
        assert_eq!(
            helper_message(ErrorCode::SourceNetwork, "原始原因".to_string()),
            "原始原因"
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

    // 风险：宿主里的 PATH / JAVA_HOME / JAVA_TOOL_OPTIONS 被带进伴随进程，导致系统 Java 被误用
    // 或 JVM 被外部参数劫持；伴随进程只能拿到白名单 + 代理。
    #[test]
    fn sidecar_env_never_inherits_java_or_path() {
        let env = sidecar_child_env(&crate::platform::proxy::ProxyEnv::default()).unwrap();
        for forbidden in [
            "PATH",
            "JAVA_HOME",
            "JAVA_TOOL_OPTIONS",
            "_JAVA_OPTIONS",
            "JDK_JAVA_OPTIONS",
        ] {
            assert!(!env.contains_key(forbidden), "不应注入 {forbidden}");
        }
        assert!(env
            .keys()
            .all(|key| crate::engine::process::ENV_WHITELIST.contains(&key.as_str())));
    }

    // 风险：伴随进程出口列表漏掉直连或重复注入同一条出口，代理失效时无处回退。
    #[test]
    fn routes_always_end_with_direct_and_dedupe() {
        let routes = sidecar_routes_for("https://g.api.mega.co.nz/cs");
        assert!(!routes.is_empty(), "至少要有一条出口");
        assert!(
            routes.last().is_some_and(|route| route.is_empty()),
            "最后一跳必须是直连"
        );
        let mut unique = routes.clone();
        unique.dedup();
        assert_eq!(routes.len(), unique.len(), "出口不能重复");
    }
}
