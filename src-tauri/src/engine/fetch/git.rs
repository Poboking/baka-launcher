//! Git 传输（`FetchSpec::Repo` 的实现）：`https://` 仓库 → 本地浅克隆 worktree（gix）。
//!
//! **全仓唯一 `use gix` 的文件**：gix 的类型（Repository / ObjectId / …）不出本模块，
//! 上层只见到 `FetchReport`；不认识工坊、source id、索引文件，也不会拼布局路径（`dest` 由调用方给）。
//!
//! 信任边界不在这一层：这里只保证"树已落地"，索引验签仍归工坊 `index::accept`。
//!
//! 相对旧实现（外挂本机 git 子进程），差异全是收紧：
//! - 不读本机 git 配置（`open::Options::isolated()`）：全局 `url.*.insteadOf`、credential helper、
//!   `core.sshCommand` 之类的重定向进不来；
//! - 不弹任何凭据提示：需要认证的地址直接失败；
//! - 代理走 `platform::proxy` 的统一解析（环境 → 系统代理 → PAC），与下载器同一口径。
//!
//! 同步策略（可证明的自愈）：
//! - 无 `.git`（含上次克隆死在半路）或 `origin` 不是目标地址（源地址被改过）→ 清空缓存、浅克隆；
//! - `origin` 是目标地址 → 增量：`depth=1` fetch + 把当前分支移到远端 HEAD + 重建工作区；
//! - 增量半路失败（仓库损坏 / 浅文件缺失 / 远端改写历史）→ 清空缓存重来一次，仍失败才报错。

use std::collections::HashSet;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gix::protocol::transport::client::blocking_io::http as gix_http;
use gix::protocol::transport::client::blocking_io::http::reqwest as gix_reqwest;

use super::{FetchPhase, FetchProgress, FetchProgressFn, FetchReport};
use crate::core::error::{internal, io_failure, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::core::fetch::HttpsRepo;

/// 单次同步的墙钟上限：慢网 + 大仓库也该在这个窗口里出结果（沿用旧 git 子进程的 180 s 口径）。
const SYNC_TIMEOUT: Duration = Duration::from_secs(180);
const USER_AGENT: &str = "baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// 缓存目录里没有可信的 `.git`，或它的 origin 不是目标：清空后浅克隆。
    Fresh,
    /// 缓存指向同一仓库：增量 fetch + 重置工作区。
    Incremental,
}

/// 缓存现状 → 走哪条路。纯函数，单测直接锁状态判定。
fn plan(has_git_dir: bool, origin_url: Option<&str>, wanted: &HttpsRepo) -> Plan {
    if !has_git_dir {
        return Plan::Fresh;
    }
    match origin_url {
        Some(url) if url == wanted.as_str() => Plan::Incremental,
        _ => Plan::Fresh,
    }
}

pub(super) fn sync_repo(
    repo: &HttpsRepo,
    dest: &Path,
    depth: NonZeroU32,
    cancel: &AtomicBool,
    progress: FetchProgressFn<'_>,
) -> LauncherResult<FetchReport> {
    crate::engine::install::ensure_tls_provider();
    let _guard = lock_dest(dest);
    if cancel.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    let has_git_dir = dest.join(".git").is_dir();
    let origin = has_git_dir.then(|| origin_url(dest)).flatten();
    with_deadline(cancel, |interrupt| {
        match plan(has_git_dir, origin.as_deref(), repo) {
            Plan::Fresh => {
                wipe(dest)?;
                clone_fresh(repo, dest, depth, interrupt, progress)
            }
            Plan::Incremental => {
                incremental(repo, dest, depth, interrupt, progress).or_else(|err| {
                    if interrupt.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                        return Err(err);
                    }
                    // 增量失败不能把同步卡在坏缓存上：清掉重来一次；这一次再失败才把错误抛出去。
                    wipe(dest)?;
                    clone_fresh(repo, dest, depth, interrupt, progress)
                })
            }
        }
    })
}

fn clone_fresh(
    repo: &HttpsRepo,
    dest: &Path,
    depth: NonZeroU32,
    interrupt: &AtomicBool,
    progress: FetchProgressFn<'_>,
) -> LauncherResult<FetchReport> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| io_failure("创建 git 缓存目录", parent, &err))?;
    }
    progress(FetchProgress {
        phase: FetchPhase::Fetching,
        done: 0,
        total: None,
    });
    let mut prepare = gix::clone::PrepareFetch::new(
        repo.as_str(),
        dest,
        gix::create::Kind::WithWorktree,
        gix::create::Options::default(),
        open_options(),
    )
    .map_err(|err| git_error("初始化 git 克隆", err))?
    // 浅克隆 + 单分支（gix 对 shallow 默认走单分支 refspec，对齐旧实现的 --single-branch）。
    .with_shallow(gix::remote::fetch::Shallow::DepthAtRemote(depth))
    .configure_connection(|conn| {
        conn.set_credentials(|_| Ok(None));
        conn.set_transport_options(transport_options());
        Ok(())
    });
    let (mut checkout, _outcome) = prepare
        .fetch_then_checkout(gix::progress::Discard, interrupt)
        .map_err(|err| git_error("拉取 git 仓库", err))?;
    if interrupt.load(Ordering::SeqCst) {
        return Err(interrupted());
    }
    progress(FetchProgress {
        phase: FetchPhase::Checkout,
        done: 0,
        total: None,
    });
    let (shallow_repo, checkout_outcome) = checkout
        .main_worktree(gix::progress::Discard, interrupt)
        .map_err(|err| git_error("检出 git 工作区", err))?;
    // main_worktree 的中断不算错误（只检出了一部分）：必须自己看标志位。
    if interrupt.load(Ordering::SeqCst) {
        return Err(interrupted());
    }
    let head = shallow_repo
        .head_id()
        .map_err(|err| git_error("读取 git HEAD", err))?
        .detach();
    Ok(FetchReport {
        bytes: checkout_outcome.bytes_written,
        revision: Some(head.to_string()),
    })
}

fn incremental(
    repo_url: &HttpsRepo,
    dest: &Path,
    depth: NonZeroU32,
    interrupt: &AtomicBool,
    progress: FetchProgressFn<'_>,
) -> LauncherResult<FetchReport> {
    let repo =
        gix::open_opts(dest, open_options()).map_err(|err| git_error("打开 git 缓存", err))?;
    let head_referent = repo
        .head()
        .ok()
        .and_then(|head| head.referent_name().map(|name| name.to_string()));

    progress(FetchProgress {
        phase: FetchPhase::Fetching,
        done: 0,
        total: None,
    });
    let remote = repo
        .find_remote("origin")
        .map_err(|err| git_error("读取 git 远端配置", err))?;
    let connection = remote
        .connect(gix::remote::Direction::Fetch)
        .map_err(|err| git_error("连接 git 远端", err))?
        // 不提供任何凭据：公开仓直通；需要认证的地址直接失败，绝不弹提示。
        .with_credentials(|_| Ok(None))
        .with_transport_options(transport_options());
    let prepare = connection
        .prepare_fetch(gix::progress::Discard, Default::default())
        .map_err(|err| git_error("协商 git 引用", err))?;
    let outcome = prepare
        .with_shallow(gix::remote::fetch::Shallow::DepthAtRemote(depth))
        .with_reflog_message(gix::remote::fetch::RefLogMessage::Prefixed {
            action: "fetch".into(),
        })
        .receive(gix::progress::Discard, interrupt)
        .map_err(|err| git_error("拉取 git 对象", err))?;
    if interrupt.load(Ordering::SeqCst) {
        return Err(interrupted());
    }

    let target = fetch_target(&outcome.ref_map, head_referent.as_deref())
        .ok_or_else(|| internal("git 远端没有可用分支").detail(repo_url.as_str()))?;

    let name: gix::refs::FullName = match head_referent.as_deref() {
        Some(branch) => branch
            .try_into()
            .map_err(|_| internal("git 缓存的 HEAD 指向了非法引用名").detail(branch.to_string()))?,
        None => "HEAD"
            .try_into()
            .map_err(|_| internal("git 引用名 HEAD 无效"))?,
    };
    repo.edit_reference(gix::refs::transaction::RefEdit::update(
        name,
        target,
        gix::refs::transaction::PreviousValue::Any,
        "fetch: reset to remote head",
    ))
    .map_err(|err| git_error("更新 git 分支引用", err))?;

    progress(FetchProgress {
        phase: FetchPhase::Checkout,
        done: 0,
        total: None,
    });
    // 缓存目录不承载玩家数据：先清空工作区，再按新树整树检出，等价 `reset --hard` 的覆盖语义，
    // 又不用依赖 gix 的"覆盖已改文件 / 删除消失文件"分支。
    clear_worktree(dest)?;
    let commit = repo
        .find_object(target)
        .map_err(|err| git_error("读取 git 提交", err))?
        .peel_to_commit()
        .map_err(|err| git_error("读取 git 提交", err))?;
    let tree_id = commit
        .tree_id()
        .map_err(|err| git_error("读取 git 树", err))?
        .detach();
    let mut index = repo
        .index_from_tree(&tree_id)
        .map_err(|err| git_error("构建 git 索引", err))?;
    let mut options = repo
        .checkout_options(gix::worktree::stack::state::attributes::Source::IdMapping)
        .map_err(|err| git_error("读取 git 检出选项", err))?;
    options.destination_is_initially_empty = true;
    let checkout_outcome = gix::worktree::state::checkout(
        &mut index,
        dest,
        repo.objects
            .clone()
            .into_arc()
            .map_err(|err| git_error("打开 git 对象库", err))?,
        &gix::progress::Discard,
        &gix::progress::Discard,
        interrupt,
        options,
    )
    .map_err(|err| git_error("检出 git 工作区", err))?;
    if interrupt.load(Ordering::SeqCst) {
        return Err(interrupted());
    }
    index
        .write(
            gix::index::write::Options::default(),
            // 权限模型沿用进程默认（Umask），不从 git 配置读。
            Default::default(),
        )
        .map_err(|err| git_error("写入 git 索引", err))?;
    Ok(FetchReport {
        bytes: checkout_outcome.bytes_written,
        revision: Some(target.to_string()),
    })
}

/// 远端 HEAD → 提交 id。优先级：与本地 HEAD 同名的远端分支 → 远端公告的 HEAD → 任一 `refs/heads/*`。
fn fetch_target(
    ref_map: &gix::remote::fetch::RefMap,
    head_referent: Option<&str>,
) -> Option<gix::ObjectId> {
    if let Some(head) = head_referent {
        if let Some(id) = ref_map
            .mappings
            .iter()
            .find(|mapping| {
                mapping
                    .remote
                    .as_name()
                    .is_some_and(|name| AsRef::<[u8]>::as_ref(name) == head.as_bytes())
            })
            .and_then(|mapping| mapping.remote.as_id())
        {
            return Some(id.to_owned());
        }
    }
    if let Some(id) = ref_map
        .remote_refs
        .iter()
        .find(|reference| reference.unpack().0 == "HEAD")
        .and_then(|reference| reference.unpack().1)
    {
        return Some(id.to_owned());
    }
    ref_map
        .mappings
        .iter()
        .find(|mapping| {
            mapping
                .remote
                .as_name()
                .is_some_and(|name| name.starts_with(b"refs/heads/"))
        })
        .and_then(|mapping| mapping.remote.as_id())
        .map(|id| id.to_owned())
}

/// 只认仓库本地配置：不读 `~/.gitconfig` / 系统配置 / 环境变量，结果与本机装没装 git、配过什么无关。
fn open_options() -> gix::open::Options {
    gix::open::Options::isolated()
}

/// 每次连接显式下发的 HTTP 传输选项：完全由应用决定，不依赖任何 git 配置。
fn transport_options() -> Box<dyn std::any::Any> {
    let backend = gix_reqwest::Options {
        // 与下载器同一口径：环境代理 → 系统手动代理 → PAC/WPAD → 直连。
        configure_client: Some(Box::new(|builder| {
            Ok(crate::engine::http::with_system_proxy_blocking(builder))
        })),
        configure_request: None,
    };
    let backend: Arc<Mutex<dyn std::any::Any + Send + Sync>> = Arc::new(Mutex::new(backend));
    let mut http = gix_http::Options::default();
    http.user_agent = Some(USER_AGENT.to_string());
    http.ssl_verify = true;
    http.backend = Some(backend);
    Box::new(http)
}

/// 现有缓存的 `origin` 地址；打不开/没配 origin 返回 `None`（由 `plan` 判为重建）。
fn origin_url(dest: &Path) -> Option<String> {
    let repo = gix::open_opts(dest, open_options()).ok()?;
    let remote = repo.find_remote("origin").ok()?;
    let url = remote.url(gix::remote::Direction::Fetch)?;
    Some(url.to_bstring().to_string())
}

/// 观察线程只做一件事：外部取消或超过截止时间时置位 `interrupt`，gix 在长操作里读它。
/// 结束后按触发源重述错误——被中断后的底层错误文本（"interrupted" / 半路 I/O）没有意义。
fn with_deadline<T>(
    cancel: &AtomicBool,
    run: impl FnOnce(&AtomicBool) -> LauncherResult<T>,
) -> LauncherResult<T> {
    let interrupt = AtomicBool::new(false);
    let done = AtomicBool::new(false);
    let deadline = Instant::now() + SYNC_TIMEOUT;
    let outcome = std::thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            while !done.load(Ordering::SeqCst) && !interrupt.load(Ordering::SeqCst) {
                if cancel.load(Ordering::SeqCst) || Instant::now() >= deadline {
                    interrupt.store(true, Ordering::SeqCst);
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let outcome = run(&interrupt);
        done.store(true, Ordering::SeqCst);
        let _ = watcher.join();
        outcome
    });
    if interrupt.load(Ordering::SeqCst) {
        return Err(if cancel.load(Ordering::SeqCst) {
            cancelled()
        } else {
            internal("git 同步超时").detail(format!("超过 {} 秒", SYNC_TIMEOUT.as_secs()))
        });
    }
    outcome
}

fn cancelled() -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::TaskCancelled, "已取消")
}

fn interrupted() -> LauncherErrorDto {
    internal("git 同步被中断")
}

fn git_error(what: &str, err: impl std::fmt::Display) -> LauncherErrorDto {
    internal(what).detail(err.to_string())
}

/// 同一 `dest` 同时只允许一个同步在跑（前台同步按钮与后台更新检查可能撞车）：等待，不失败。
struct DestGuard(PathBuf);

impl Drop for DestGuard {
    fn drop(&mut self) {
        let (lock, cv) = busy();
        if let Ok(mut set) = lock.lock() {
            set.remove(&self.0);
        }
        cv.notify_all();
    }
}

fn busy() -> &'static (Mutex<HashSet<PathBuf>>, Condvar) {
    static BUSY: OnceLock<(Mutex<HashSet<PathBuf>>, Condvar)> = OnceLock::new();
    BUSY.get_or_init(|| (Mutex::new(HashSet::new()), Condvar::new()))
}

fn lock_dest(dest: &Path) -> DestGuard {
    let (lock, cv) = busy();
    let key = dest.to_path_buf();
    let mut set = lock.lock().unwrap_or_else(|err| err.into_inner());
    while set.contains(&key) {
        let (next, _) = cv
            .wait_timeout(set, Duration::from_millis(50))
            .unwrap_or_else(|err| err.into_inner());
        set = next;
    }
    set.insert(key.clone());
    DestGuard(key)
}

/// 清空缓存目录本身。只接受"目录或不存在"：路径形状不对（文件 / 链接）就拒，绝不越过它删别的。
fn wipe(dest: &Path) -> LauncherResult<()> {
    match std::fs::symlink_metadata(dest) {
        Ok(meta) if meta.is_dir() => {
            std::fs::remove_dir_all(dest).map_err(|err| io_failure("清理 git 缓存", dest, &err))
        }
        Ok(_) => Err(internal("git 缓存路径不是目录").detail(dest.display().to_string())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_failure("检查 git 缓存", dest, &err)),
    }
}

/// 清掉工作区里的全部条目（保留 `.git`）：缓存目录不承载玩家数据，随后整树检出即可。
fn clear_worktree(dest: &Path) -> LauncherResult<()> {
    let entries =
        std::fs::read_dir(dest).map_err(|err| io_failure("读取 git 工作区", dest, &err))?;
    for entry in entries {
        let entry = entry.map_err(|err| io_failure("读取 git 工作区", dest, &err))?;
        if entry.file_name() == ".git" {
            continue;
        }
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|err| io_failure("检查 git 工作区条目", &path, &err))?;
        // symlink_metadata：链接按文件删（只删链接本身），不跟着它删到别处。
        if meta.is_dir() {
            std::fs::remove_dir_all(&path)
                .map_err(|err| io_failure("清理 git 工作区", &path, &err))?;
        } else {
            std::fs::remove_file(&path)
                .map_err(|err| io_failure("清理 git 工作区", &path, &err))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fetch::{FetchSpec, RepoFetch};

    fn repo(url: &str) -> HttpsRepo {
        HttpsRepo::parse(url).expect("测试地址")
    }

    /// 风险：缓存里 `.git` 残了一半、或 origin 指向别的仓（源地址被改过）却仍走增量路径，
    /// 会让同步永远在旧仓库 / 坏仓库上打转。
    #[test]
    fn plan_rebuilds_unless_cache_is_usable() {
        let wanted = repo("https://github.com/a/b.git");
        assert_eq!(plan(false, None, &wanted), Plan::Fresh);
        assert_eq!(plan(true, None, &wanted), Plan::Fresh);
        assert_eq!(
            plan(true, Some("https://github.com/x/y.git"), &wanted),
            Plan::Fresh
        );
        assert_eq!(
            plan(true, Some("https://github.com/a/b.git"), &wanted),
            Plan::Incremental
        );
    }

    /// 风险：gix 运输层没真跑通过——单测只锁地址闸和状态判定，真机上一条 clone 都没执行。
    ///
    /// 默认不跑（真实网络）。`BAKA_LIVE_GIT_REPO` 指一个公开的 `https://…git`：
    /// 第一次同步必须浅克隆落地（`.git` + 工作区 + 40 位提交 id）；第二次必须走增量路径且 HEAD 不动；
    /// 若同时给了 `BAKA_LIVE_GIT_REPO_SECOND`（另一个仓库），第三次必须跟随新仓库。
    #[test]
    #[ignore]
    fn live_git_transport_clones_then_refreshes() {
        let Ok(url) = std::env::var("BAKA_LIVE_GIT_REPO") else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("baka-git-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dest = dir.join("worktree");
        let depth = NonZeroU32::new(1).expect("1 非零");
        let cancel = AtomicBool::new(false);

        let spec = FetchSpec::Repo(RepoFetch {
            repo: repo(&url),
            depth,
        });
        let first = super::super::fetch(&spec, &dest, &cancel, &|_| {}).expect("首次浅克隆");
        assert!(dest.join(".git").is_dir(), "clone 必须真的落地");
        assert!(
            first.revision.as_deref().is_some_and(|rev| rev.len() == 40),
            "必须回报 HEAD 提交 id：{:?}",
            first.revision
        );

        let second = super::super::fetch(&spec, &dest, &cancel, &|_| {}).expect("第二次增量同步");
        assert_eq!(
            second.revision, first.revision,
            "同仓库无新提交时 HEAD 不应移动"
        );

        if let Ok(other) = std::env::var("BAKA_LIVE_GIT_REPO_SECOND") {
            let spec = FetchSpec::Repo(RepoFetch {
                repo: repo(&other),
                depth,
            });
            let third = super::super::fetch(&spec, &dest, &cancel, &|_| {}).expect("换仓后重建");
            assert_ne!(third.revision, first.revision, "换源后必须跟随新仓库");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
