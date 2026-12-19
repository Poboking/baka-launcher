//! 磁盘布局与路径判据（§9.2 / §9.3）。
//!
//! **所有写落点都由本模块拼**：命令一律不接受任意目标路径（Rust 侧的接口形状里根本没有
//! 那个参数）。这里的三条判据是全批共用的唯一一份：
//!
//! 1. `normalize_relative`：`instance.json` 里的内部路径只许 **posix 相对路径**——拒空、
//!    拒绝对路径、拒盘符、拒 UNC、拒 `..` / `.`、拒 ADS 冒号、拒尾点 / 尾空格、拒 Windows
//!    设备保留名（`CON` / `NUL` / `COM1`…）；
//! 2. `resolve_relative`：拼绝对路径后按**组件级前缀**复核（不是字符串前缀——
//!    `C:\a\bc` 不该被 `C:\a\b` 认为在域内）；
//! 3. `assert_no_reparse_between`：逐段拒绝 reparse point（符号链接 / junction），
//!    免得"看起来在实例根内、其实链到别处"。
//!
//! 实例目录名 = 宿主生成的 id（UUID 形态：ASCII 字母数字 + `-`），**绝不用用户输入拼路径**
//! （重名 / 中文 / 表情 / `..` 全在这一层无效化）。

use std::path::{Path, PathBuf};

use crate::core::error::{ErrorCode, LauncherErrorDto, LauncherResult};

pub const LAUNCHER_DIR: &str = "launcher";
pub const REGISTRY_FILE: &str = "registry.json";
pub const APPROVALS_FILE: &str = "approvals.json";
pub const INSTANCE_MANIFEST: &str = "instance.json";
pub const LOCK_FILE: &str = "running.lock";
pub const INSTANCES_DIR: &str = "instances";
pub const GAMES_DIR: &str = "games";
pub const BASE_META_FILE: &str = "base.json";
pub const BASE_MANIFEST_FILE: &str = "manifest.bin";
pub const CACHE_DIR: &str = "cache";
pub const VERIFY_CACHE_DIR: &str = "verify-cache";
/// 口上反馈持久数据目录（`koujou/`）：匿名身份、本机标签/评价/outbox、反馈快照缓存。
/// 不放进可被清理的 `cache/`（DESIGN.md §22.3）。
pub const KOUJOU_DIR: &str = "koujou";
pub const BASE_FILES_SUBDIR: &str = "files";
pub const OVERLAY_SUBDIR: &str = "overlay";
pub const RUNTIME_DIR: &str = "runtime";
/// 创意工坊（`launcher/workshop/`）：`sources.json` + 每源索引缓存。启动时不读，进工坊视图才懒加载。
pub const WORKSHOP_DIR: &str = "workshop";
pub const TRASH_DIR: &str = "trash";
/// 实例级事务台账（`instances/{id}/transactions/{txnId}/`）。
///
/// 每个目录里是一份操作前快照 + `journal.json`；恢复只读这里，不猜业务。
pub const TRANSACTIONS_SUBDIR: &str = "transactions";
/// 事务目录内的快照子目录（`overlay/`、`content/`、`game/` 与 `instance.json` 同级）。
pub const TRANSACTION_SNAPSHOT_SUBDIR: &str = "snapshot";
pub const TRANSACTION_JOURNAL_FILE: &str = "journal.json";
pub const TRANSACTION_INSTANCE_FILE: &str = "instance.json";
/// 插件源码项目解包暂存（`launcher/project-staging/{id}/`；§7.2 `launcher_project_extract`）。
/// 与实例暂存（`instances/{id}/staging/`）分开：那是内容包计划，这是**不带实例**的项目提取。
pub const PROJECT_STAGING_DIR: &str = "project-staging";
/// 在线安装暂存（`launcher/install/{taskId}/`）：下载包与解压源都在这里，
/// 基座提交后由 overlay 任务整个删掉；失败/取消也删，不产生半个实例。
pub const INSTALL_DIR: &str = "install";
/// 自更新安装包归档根（`launcher/updates/{version}/`）：留档供回滚，状态文件同级。
pub const UPDATES_DIR: &str = "updates";
pub const UPDATE_STATE_FILE: &str = "update-state.json";

pub const GAME_SUBDIR: &str = "game";
pub const LOGS_SUBDIR: &str = "logs";
pub const BACKUPS_SUBDIR: &str = "backups";
pub const STAGING_SUBDIR: &str = "staging";
/// 内容包 / 游戏插件的安装区（§9.2：同一命名空间，kind 见 `pack.json`）。
pub const CONTENT_SUBDIR: &str = "content";
pub const PACK_MANIFEST_FILE: &str = "pack.json";
pub const OWNERSHIP_FILE: &str = "ownership.json";
pub const PACK_STATE_FILE: &str = "state.json";
pub const PAYLOAD_SUBDIR: &str = "payload";
/// `backups/packs/{packId}/`（基础快照 + 每次操作的当次快照）。
pub const PACK_BACKUPS_SUBDIR: &str = "packs";
/// `backups/saves/`（存档备份 ZIP + 同名 `.json` 元数据）。
pub const SAVE_BACKUPS_SUBDIR: &str = "saves";
/// 首次安装前的基础文件快照（升级不覆盖，§10.1 第 [7] 步）。
pub const ORIGINAL_SNAPSHOT_DIR: &str = "original";
/// CSV 按行合并的基线（`backups/merge-base/{rootId}/{path}`；不随单个包卸载删除）。
pub const MERGE_BASE_SUBDIR: &str = "merge-base";

/// 实例 id 的形状闸：宿主生成的 UUID（含 `-`）。任何来自 JS 的 id 都先过这一关——
/// 它同时是「不能拿它拼出路径逃逸」的判据。
pub fn valid_instance_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// 单段名字（计划 id / 备份 id / 包 id）的形状闸。
///
/// 判据只回答「能不能当目录名」：ASCII 字母数字与 `-` `_` `.`，长度 1..=64，不许纯点、
/// 不许以点开头（`..foo` 这类在 Windows 上会被折叠，干脆一律不让进）。**不**在这里
/// 判业务字符集：包 id 更严的那一版（`^[a-z0-9][a-z0-9._-]{0,63}$`）归清单校验，
/// 这里只保证它落不成路径。
pub fn valid_component(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && !raw.starts_with('.')
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn escape(message: &str, detail: String) -> LauncherErrorDto {
    LauncherErrorDto::new(ErrorCode::PathEscape, message.to_string()).detail(detail)
}

/// Windows 设备名（大小写不敏感；带扩展名同样拦：`nul.txt` 也是设备）。不判 `CONIN$` 之类的
/// 控制台别名——它们不在本仓的路径面里出现，黑名单只留真会被"文件名"撞上的那批。
fn is_reserved_name(segment: &str) -> bool {
    let base = segment.split('.').next().unwrap_or(segment);
    let upper = base.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$") {
        return true;
    }
    // COM0-9 / LPT0-9（含 COM¹ 这类上标形态不在此列：盘上文件名极少用，且不在契约表内）
    let bytes = upper.as_bytes();
    if bytes.len() == 4 {
        let (head, digit) = bytes.split_at(3);
        if (head == b"COM" || head == b"LPT") && digit[0].is_ascii_digit() {
            return true;
        }
    }
    false
}

/// posix 相对路径的规范化（不改大小写；只做"能不能用"的判定）。
///
/// 返回规范化后的字符串（`/` 分隔）；**不**做 `..` 折叠——出现 `..` 就是拒绝，折叠会把
/// 「试图逃逸」洗成「合法路径」。
pub fn normalize_relative(raw: &str) -> LauncherResult<String> {
    if raw.is_empty() {
        return Err(escape("内部路径为空", "relativePath 不能为空".into()));
    }
    if raw.contains('\0') {
        return Err(escape("内部路径含非法字符", "relativePath 含 NUL".into()));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(escape(
            "内部路径必须是相对路径",
            format!("relativePath={raw}"),
        ));
    }
    if raw.contains('\\') {
        return Err(escape(
            "内部路径分隔符必须是 /",
            format!("relativePath={raw}"),
        ));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(escape("内部路径不许带盘符", format!("relativePath={raw}")));
    }
    if raw.contains(':') {
        return Err(escape(
            "内部路径不许含冒号（NTFS 备用数据流）",
            format!("relativePath={raw}"),
        ));
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        if segment.is_empty() {
            return Err(escape(
                "内部路径含空段",
                format!("relativePath={raw}（双斜杠 / 首尾斜杠）"),
            ));
        }
        if segment == "." || segment == ".." {
            return Err(escape(
                "内部路径不许含 . / ..",
                format!("relativePath={raw}"),
            ));
        }
        if segment.len() > 255 {
            return Err(escape("内部路径单段过长", format!("segment={segment}")));
        }
        if segment.ends_with('.') || segment.ends_with(' ') {
            return Err(escape(
                "内部路径段不许以点或空格结尾",
                format!("segment={segment}"),
            ));
        }
        if segment.chars().any(|c| c.is_control()) {
            return Err(escape("内部路径含控制字符", format!("segment={segment}")));
        }
        if is_reserved_name(segment) {
            return Err(escape(
                "内部路径命中 Windows 设备保留名",
                format!("segment={segment}"),
            ));
        }
        parts.push(segment);
    }
    Ok(parts.join("/"))
}

/// 去掉 Windows 的 verbatim 前缀：`\\?\D:\Game` → `D:\Game`。
///
/// 为什么必须有它：`std::fs::canonicalize` 在 Windows 上一律返回 verbatim 形态，
/// 而 verbatim 路径的字符串以 `\\` 开头——任何"看到 `\\` 就当网络路径"的闸都会把
/// 用户本机的 D 盘判成远程盘。真正要拒的是 UNC：`\\server\share` 与 `\\?\UNC\…`。
///
/// `\\?\Volume{…}` 这类没有盘符的形态不硬拆：它不是用户选得出来的路径，
/// 乱拆只会拼出一个不存在的路径。
pub fn strip_verbatim(path: &Path) -> PathBuf {
    crate::platform::fs::normalize_root(path)
}

/// 比较用的形态：不带前缀时零拷贝借用，带了就剥成 DOS 形态。
///
/// 存在的理由：`\\?\D:\x` 与 `D:\x` 是同一个目录，但作为字符串、作为
/// `Components` 的 `Prefix` 却处处不等。写域前缀、同卷判定、系统盘判定只要拿
/// 两种形态对比，就会安静地给出假阴性——比误报更危险，因为它放行。
pub fn comparable(path: &Path) -> std::borrow::Cow<'_, Path> {
    let text = path.as_os_str().to_string_lossy();
    if text.starts_with(r"\\?\") {
        std::borrow::Cow::Owned(strip_verbatim(path))
    } else {
        std::borrow::Cow::Borrowed(path)
    }
}

/// 是不是网络路径（UNC）。verbatim 形态先归一再判：`\\?\D:\x` 是本机路径，
/// `\\?\UNC\srv\share` 与 `\\srv\share` 才是网络。
pub fn is_network_path(path: &Path) -> bool {
    let text = strip_verbatim(path).to_string_lossy().to_string();
    text.starts_with(r"\\") || text.starts_with("//")
}

/// **组件级**前缀判据（大小写不敏感在 Windows 上，其它平台精确比较）。
///
/// 用 `Path::components()` 而不是 `str::starts_with`：后者会把 `C:\a\bc` 判成在
/// `C:\a\b` 域内。两侧先归一到同一形态：`canonicalize` 给的 `\\?\D:\…` 与
/// 拼出来的 `D:\…` 必须能比出「在里面」，否则写域闸会放行。
pub fn path_has_prefix(root: &Path, target: &Path) -> bool {
    let root = comparable(root);
    let target = comparable(target);
    let mut root_parts = root.components();
    let mut target_parts = target.components();
    loop {
        match (root_parts.next(), target_parts.next()) {
            (None, _) => return true,
            (Some(a), Some(b)) => {
                if !crate::platform::fs::path_component_eq(a, b) {
                    return false;
                }
            }
            (Some(_), None) => return false,
        }
    }
}

/// 相对路径 → 绝对路径（不碰盘；只做词法拼装 + 组件级包含复核）。
pub fn resolve_relative(root: &Path, raw: &str) -> LauncherResult<PathBuf> {
    let normalized = normalize_relative(raw)?;
    let joined = normalized
        .split('/')
        .fold(root.to_path_buf(), |acc, segment| acc.join(segment));
    if !path_has_prefix(root, &joined) {
        return Err(escape(
            "拼装后的路径逃出了根目录",
            format!("root={} target={}", root.display(), joined.display()),
        ));
    }
    Ok(joined)
}

/// 单点 reparse point 闸（叶子存在时查）。
pub fn assert_not_reparse(path: &Path) -> LauncherResult<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        // 不存在 = 无话可说（新建落点由调用方自己保证父目录干净）
        Err(_) => return Ok(()),
    };
    if crate::platform::fs::is_link_like(&meta) {
        return Err(escape(
            "路径是符号链接 / junction，拒绝穿越",
            path.display().to_string(),
        ));
    }
    Ok(())
}

/// 从 `root` 到 `target` 的**每一段已存在组件**都不得是 reparse point（含 `root` 自己）。
///
/// 逐段而不是只看叶子：`game\link\to\evil.exe` 里的 `link` 才是逃逸点。
pub fn assert_no_reparse_between(root: &Path, target: &Path) -> LauncherResult<()> {
    assert_not_reparse(root)?;
    let rel = match target.strip_prefix(root) {
        Ok(rel) => rel,
        Err(_) => {
            return Err(escape(
                "目标不在根目录内",
                format!("root={} target={}", root.display(), target.display()),
            ))
        }
    };
    let mut current = root.to_path_buf();
    for part in rel.components() {
        current.push(part);
        if !current.exists() {
            // 后续段尚不存在：上面已查过的祖先就是全部可能被替换的位置
            break;
        }
        assert_not_reparse(&current)?;
    }
    Ok(())
}

/// 规范化 + "仍以根为前缀"的合取判据（用于已存在的目录/文件）。
pub fn assert_inside_existing(root: &Path, target: &Path) -> LauncherResult<()> {
    let root_real = std::fs::canonicalize(root).map_err(|e| {
        LauncherErrorDto::new(ErrorCode::PathEscape, "根目录不可解析")
            .detail(format!("{}：{e}", root.display()))
    })?;
    let target_real = std::fs::canonicalize(target).map_err(|e| {
        LauncherErrorDto::new(ErrorCode::PathEscape, "目标路径不可解析")
            .detail(format!("{}：{e}", target.display()))
    })?;
    if !path_has_prefix(&root_real, &target_real) {
        return Err(escape(
            "规范化后目标逃出了根目录",
            format!(
                "root={} target={}",
                root_real.display(),
                target_real.display()
            ),
        ));
    }
    Ok(())
}

/// 启动器的两棵根：`config_root` 只放指针与窗口状态（KB 级），
/// `root`（数据根）放实例、基座、缓存等全部大件。
///
/// 首次启动由 `engine::storage` 决定数据根；之后以 `config_root/storage.json` 为准。
#[derive(Clone, Debug)]
pub struct LauncherLayout {
    root: PathBuf,
    config_root: PathBuf,
}

impl LauncherLayout {
    /// 旧语义：`<appData>/launcher` 既是配置根也是数据根（测试与老布局）。
    #[cfg(test)]
    pub fn new(app_data_dir: &Path) -> Self {
        let root = app_data_dir.join(LAUNCHER_DIR);
        Self {
            config_root: root.clone(),
            root,
        }
    }

    pub fn with_roots(config_root: &Path, data_root: &Path) -> Self {
        Self {
            root: data_root.to_path_buf(),
            config_root: config_root.to_path_buf(),
        }
    }

    /// 配置根：`storage.json` / `window.json` 这类不能跟着数据搬走的小文件。
    pub fn config_root(&self) -> &Path {
        &self.config_root
    }

    /// 启动器根（数据根）：诊断与日志用，业务一律走具体落点函数。
    #[allow(dead_code)]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 根目录骨架（`launcher/`、`instances/`、`runtime/`、`project-staging/`）。
    pub fn ensure_root(&self) -> LauncherResult<()> {
        for dir in [
            self.root.clone(),
            self.instances_dir(),
            self.games_dir(),
            self.runtime_dir(),
            self.project_staging_root(),
            self.install_root(),
            self.workshop_dir(),
            self.updates_dir(),
        ] {
            std::fs::create_dir_all(&dir)
                .map_err(|e| crate::core::error::io_failure("创建启动器目录", &dir, &e))?;
        }
        Self::sweep_stale_temps(&self.root);
        Ok(())
    }

    /// 收掉上一次被强杀的原子写留下的 `.tmp*`。
    ///
    /// `NamedTempFile` 只在正常析构时删自己；进程被 `TerminateProcess` 打断就留一具尸体。
    /// 只扫根这一层（`registry.json` / `approvals.json` 这类都在这里），
    /// 且只碰 5 分钟没动过的——另一个宿主进程可能正在写同一个文件。
    fn sweep_stale_temps(root: &Path) {
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        let now = std::time::SystemTime::now();
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().starts_with(".tmp") {
                continue;
            }
            let stale = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|at| now.duration_since(at).ok())
                .is_some_and(|age| age.as_secs() > 300);
            if stale {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    pub fn registry_file(&self) -> PathBuf {
        self.root.join(REGISTRY_FILE)
    }

    pub fn approvals_file(&self) -> PathBuf {
        self.root.join(APPROVALS_FILE)
    }

    pub fn instances_dir(&self) -> PathBuf {
        self.root.join(INSTANCES_DIR)
    }

    pub fn games_dir(&self) -> PathBuf {
        self.root.join(GAMES_DIR)
    }

    /// `games/{gameId}/{baseId}/`。两段都先过形状闸，绝对不接用户整段路径。
    pub fn base_dir(&self, game_id: &str, base_id: &str) -> LauncherResult<PathBuf> {
        if !valid_component(game_id) {
            return Err(escape("游戏 id 形状非法", format!("gameId={game_id}")));
        }
        if !valid_component(base_id) {
            return Err(escape("基座 id 形状非法", format!("baseId={base_id}")));
        }
        Ok(self.games_dir().join(game_id).join(base_id))
    }

    pub fn base_files_dir(&self, game_id: &str, base_id: &str) -> LauncherResult<PathBuf> {
        Ok(self.base_dir(game_id, base_id)?.join(BASE_FILES_SUBDIR))
    }

    pub fn base_meta_file(&self, game_id: &str, base_id: &str) -> LauncherResult<PathBuf> {
        Ok(self.base_dir(game_id, base_id)?.join(BASE_META_FILE))
    }

    pub fn base_manifest_file(&self, game_id: &str, base_id: &str) -> LauncherResult<PathBuf> {
        Ok(self.base_dir(game_id, base_id)?.join(BASE_MANIFEST_FILE))
    }

    /// 基座校验热缓存：放 `launcher/cache/verify-cache/{game}/{base}.bin`。
    ///
    /// 不写进基座目录，`BaseInstall` 仍然只读；缓存丢了只会让下次校验重算。
    pub fn base_verify_cache_file(&self, game_id: &str, base_id: &str) -> LauncherResult<PathBuf> {
        let _ = self.base_dir(game_id, base_id)?;
        Ok(self
            .root
            .join(CACHE_DIR)
            .join(VERIFY_CACHE_DIR)
            .join(game_id)
            .join(format!("{base_id}.bin")))
    }

    /// overlay 运行根校验热缓存：按实例 id 隔离（同一基座的不同实例 overlay 各自独立）。
    /// 不写进实例目录，实例删除时缓存随 cache 目录清理；缓存丢失只让下次校验重算。
    pub fn overlay_verify_cache_file(&self, instance_id: &str) -> LauncherResult<PathBuf> {
        if !valid_component(instance_id) {
            return Err(escape(
                "实例 id 形状非法",
                format!("sourceId={instance_id}"),
            ));
        }
        Ok(self
            .root
            .join(CACHE_DIR)
            .join(VERIFY_CACHE_DIR)
            .join("overlay")
            .join(format!("{instance_id}.bin")))
    }

    /// 实例的实际运行根。只允许由实例 id 拼，不接受包/用户路径。
    pub fn overlay_dir(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.instance_root(id)?.join(OVERLAY_SUBDIR))
    }

    pub fn overlay_staging_dir(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.instance_root(id)?.join(".overlay.staging"))
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join(RUNTIME_DIR)
    }

    /// 口上目录缓存：`cache/koujou/catalog.json`。只存目录元数据，不存下载文件。
    pub fn koujou_cache_file(&self) -> PathBuf {
        self.root
            .join(CACHE_DIR)
            .join("koujou")
            .join("catalog.json")
    }

    /// Era 游戏（网盘游戏）目录缓存：`cache/koujou/era-games.json`，与口上目录同级但独立失效。
    pub fn era_games_cache_file(&self) -> PathBuf {
        self.root
            .join(CACHE_DIR)
            .join("koujou")
            .join("era-games.json")
    }

    /// 口上反馈数据根：`koujou/`（身份与本机反馈状态，非缓存）。
    pub fn koujou_data_dir(&self) -> PathBuf {
        self.root.join(KOUJOU_DIR)
    }

    /// 匿名安装身份：`koujou/identity.json`（只生成一次，不进日志/错误 DTO）。
    pub fn koujou_identity_file(&self) -> PathBuf {
        self.koujou_data_dir().join("identity.json")
    }

    /// 本机标签/评价/outbox：`koujou/feedback-local.json`。
    pub fn koujou_feedback_local_file(&self) -> PathBuf {
        self.koujou_data_dir().join("feedback-local.json")
    }

    /// 远端反馈聚合快照缓存：`koujou/feedback-cache.json`（TTL 12h）。
    pub fn koujou_feedback_cache_file(&self) -> PathBuf {
        self.koujou_data_dir().join("feedback-cache.json")
    }

    /// 工坊根：`launcher/workshop/`（`sources.json` + `cache/<source>/`）。
    pub fn workshop_dir(&self) -> PathBuf {
        self.root.join(WORKSHOP_DIR)
    }

    /// 一个源的索引缓存目录（源 id 先过单段名字闸）。
    pub fn workshop_cache_dir(&self, source_id: &str) -> LauncherResult<PathBuf> {
        if !valid_component(source_id) {
            return Err(escape(
                "工坊源 id 形状非法",
                format!("sourceId={source_id}"),
            ));
        }
        Ok(self.workshop_dir().join("cache").join(source_id))
    }

    pub fn trash_dir(&self) -> PathBuf {
        self.root.join(TRASH_DIR)
    }

    /// 插件项目解包暂存的根：`launcher/project-staging/`（只有宿主往里拼，命令不接受落点）。
    pub fn project_staging_root(&self) -> PathBuf {
        self.root.join(PROJECT_STAGING_DIR)
    }

    /// 在线安装暂存根：`launcher/install/`。
    pub fn install_root(&self) -> PathBuf {
        self.root.join(INSTALL_DIR)
    }

    /// 一次在线安装的暂存目录：`install/{taskId}/`（taskId 先过单段名字闸）。
    pub fn install_task_dir(&self, task_id: &str) -> LauncherResult<PathBuf> {
        if !valid_component(task_id) {
            return Err(escape("安装任务 id 形状非法", format!("taskId={task_id}")));
        }
        Ok(self.install_root().join(task_id))
    }

    /// 自更新归档根：`updates/`（安装包按版本留档，回滚从这里取）。
    pub fn updates_dir(&self) -> PathBuf {
        self.root.join(UPDATES_DIR)
    }

    /// 自更新状态文件：`updates/update-state.json`（跳过版本 / 源记忆 / 清单缓存 / 归档台账）。
    pub fn update_state_file(&self) -> PathBuf {
        self.updates_dir().join(UPDATE_STATE_FILE)
    }

    /// 某个版本的归档目录：`updates/{version}/`（version 先过单段名字闸）。
    pub fn update_version_dir(&self, version: &str) -> LauncherResult<PathBuf> {
        if !valid_component(version) {
            return Err(escape("更新版本号形状非法", format!("version={version}")));
        }
        Ok(self.updates_dir().join(version))
    }

    /// 实例根。**id 必须先过形状闸**——这是"用户输入不参与拼路径"的唯一执行点。
    pub fn instance_root(&self, id: &str) -> LauncherResult<PathBuf> {
        if !valid_instance_id(id) {
            return Err(escape("实例 id 形状非法", format!("id={id}")));
        }
        Ok(self.instances_dir().join(id))
    }

    pub fn manifest_file(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.instance_root(id)?.join(INSTANCE_MANIFEST))
    }

    pub fn game_dir(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.instance_root(id)?.join(GAME_SUBDIR))
    }

    pub fn logs_dir(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.instance_root(id)?.join(LOGS_SUBDIR))
    }

    pub fn backups_dir(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.instance_root(id)?.join(BACKUPS_SUBDIR))
    }

    pub fn staging_dir(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.instance_root(id)?.join(STAGING_SUBDIR))
    }

    /// 手动安装暂存区：`instances/{id}/manual-install/{packId}/`。
    ///
    /// 无法安全自动安装的补丁把原始压缩包与解压结果留在这里，玩家自己复制到游戏目录；
    /// 它不是内容包，不写 `ownership.json`，也不会被游戏启动路径扫描。
    pub fn manual_install_dir(&self, id: &str, pack_id: &str) -> LauncherResult<PathBuf> {
        if !valid_component(pack_id) {
            return Err(escape(
                "手动安装目录包 id 形状非法",
                format!("packId={pack_id}"),
            ));
        }
        Ok(self.instance_root(id)?.join("manual-install").join(pack_id))
    }

    /// `instances/{id}/transactions/`：事务快照与 journal 的唯一根。
    pub fn transactions_dir(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.instance_root(id)?.join(TRANSACTIONS_SUBDIR))
    }

    /// 一次事务目录：`transactions/{txnId}/`（txnId 先过单段名字闸）。
    pub fn transaction_dir(&self, id: &str, txn_id: &str) -> LauncherResult<PathBuf> {
        if !valid_component(txn_id) {
            return Err(escape("事务 id 形状非法", format!("txnId={txn_id}")));
        }
        Ok(self.transactions_dir(id)?.join(txn_id))
    }

    /// 一次预检的暂存目录（内容包 / 存档导入共用）：`staging/{planId}/`。
    pub fn staging_plan_dir(&self, id: &str, plan_id: &str) -> LauncherResult<PathBuf> {
        if !valid_component(plan_id) {
            return Err(escape("计划 id 形状非法", format!("planId={plan_id}")));
        }
        Ok(self.staging_dir(id)?.join(plan_id))
    }

    /// 内容包安装区根：`content/`。目录名即包 id（**先过形状闸**）。
    pub fn content_dir(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.instance_root(id)?.join(CONTENT_SUBDIR))
    }

    pub fn pack_dir(&self, id: &str, pack_id: &str) -> LauncherResult<PathBuf> {
        if !valid_component(pack_id) {
            return Err(escape("包 id 形状非法", format!("packId={pack_id}")));
        }
        Ok(self.content_dir(id)?.join(pack_id))
    }

    pub fn pack_payload_dir(&self, id: &str, pack_id: &str) -> LauncherResult<PathBuf> {
        Ok(self.pack_dir(id, pack_id)?.join(PAYLOAD_SUBDIR))
    }

    /// `backups/packs/{packId}/`：`original/` 与每次操作的 `{timestamp}/` 都在这里。
    pub fn pack_backups_dir(&self, id: &str, pack_id: &str) -> LauncherResult<PathBuf> {
        if !valid_component(pack_id) {
            return Err(escape("包 id 形状非法", format!("packId={pack_id}")));
        }
        Ok(self
            .backups_dir(id)?
            .join(PACK_BACKUPS_SUBDIR)
            .join(pack_id))
    }

    /// `backups/saves/`：存档备份的唯一落点（**只在实例根内**）。
    pub fn save_backups_dir(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.backups_dir(id)?.join(SAVE_BACKUPS_SUBDIR))
    }

    /// `backups/merge-base/{rootId}/{path}`：CSV 按行合并的基线。
    pub fn merge_base_path(&self, id: &str, root_id: &str, path: &str) -> LauncherResult<PathBuf> {
        if !valid_component(root_id) {
            return Err(escape(
                "合并基线的根 id 形状非法",
                format!("rootId={root_id}"),
            ));
        }
        let dir = self.backups_dir(id)?.join(MERGE_BASE_SUBDIR).join(root_id);
        resolve_relative(&dir, path)
    }

    pub fn lock_file(&self, id: &str) -> LauncherResult<PathBuf> {
        Ok(self.instance_root(id)?.join(LOCK_FILE))
    }

    /// 实例目录骨架（`logs/` `backups/` `staging/`；`game/` 只由 copy 流程建）。
    pub fn ensure_instance_dirs(&self, id: &str) -> LauncherResult<PathBuf> {
        let root = self.instance_root(id)?;
        for dir in [
            root.clone(),
            self.logs_dir(id)?,
            self.backups_dir(id)?,
            self.staging_dir(id)?,
            self.transactions_dir(id)?,
        ] {
            std::fs::create_dir_all(&dir)
                .map_err(|e| crate::core::error::io_failure("创建实例目录", &dir, &e))?;
        }
        Ok(root)
    }

    /// 实例的"游戏根"：`overlay` = 实例内 `overlay/`；`copy` = 实例内 `game/`；
    /// `shared` = 用户批准的源根（legacy）。
    ///
    /// 本函数只回答"路径在哪"；调用方必须按 `isolation` 决定是否允许启动/写入。
    pub fn game_root(
        &self,
        id: &str,
        isolation: &str,
        source_root: Option<&str>,
    ) -> LauncherResult<PathBuf> {
        if isolation == "overlay" {
            return self.overlay_dir(id);
        }
        if isolation == "copy" {
            return self.game_dir(id);
        }
        let source = source_root.ok_or_else(|| {
            LauncherErrorDto::new(ErrorCode::InstanceNotReady, "实例缺少游戏根")
                .detail(format!("instance={id} isolation={isolation}"))
        })?;
        let path = PathBuf::from(source);
        if !path.is_absolute() {
            return Err(escape(
                "实例的游戏根不是绝对路径",
                format!("sourceRoot={source}"),
            ));
        }
        Ok(path)
    }
}

#[cfg(test)]
mod sweep_tests {
    use super::*;

    /// 风险：被强杀的原子写在根目录留下 `.tmp*` 尸体，越积越多；
    /// 而清理不能顺手删掉另一个宿主进程正在写的那一个。
    #[test]
    fn sweep_removes_only_stale_temp_files() {
        let dir = std::env::temp_dir().join(format!("baka-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");

        let old = dir.join(".tmpstale");
        let fresh = dir.join(".tmpfresh");
        let keep = dir.join("registry.json");
        for path in [&old, &fresh, &keep] {
            std::fs::write(path, b"{}").expect("写文件");
        }
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .expect("打开")
            .set_modified(long_ago)
            .expect("改 mtime");

        LauncherLayout::sweep_stale_temps(&dir);

        assert!(!old.exists(), "一小时的 .tmp 残留必须清掉");
        assert!(fresh.exists(), "刚写的 .tmp 可能是别的宿主在写，不能动");
        assert!(keep.exists(), "非 .tmp 文件一律不碰");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：`canonicalize` 在 Windows 上返回 `\\?\D:\…`，被"看 `\\` 就当网络盘"的闸
    /// 判成 UNC —— 玩家本机任何一个目录都选不进来（`来源不可用 · 不支持网络路径`）。
    #[test]
    fn verbatim_local_path_is_not_network() {
        let verbatim = Path::new(r"\\?\D:\Game\eraTW4.981");
        assert!(
            !is_network_path(verbatim),
            "本机盘的 verbatim 形态不是网络路径"
        );
        assert_eq!(
            strip_verbatim(verbatim),
            PathBuf::from(r"D:\Game\eraTW4.981")
        );

        // 真正要拒的两种 UNC：普通形态与 verbatim 形态。
        assert!(is_network_path(Path::new(r"\\server\share\game")));
        assert!(is_network_path(Path::new(r"\\?\UNC\server\share\game")));
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\UNC\server\share\game")),
            PathBuf::from(r"\\server\share\game"),
            "verbatim UNC 归一后仍是 UNC，别把前缀当盘符拆掉"
        );

        // 普通盘符路径与相对路径都不受影响。
        assert!(!is_network_path(Path::new(r"D:\Game\eratw")));
        assert!(!is_network_path(Path::new("game")));
        // 没有盘符的 verbatim 形态（卷 GUID）不硬拆。
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\Volume{9f2c}\game")),
            PathBuf::from(r"\\?\Volume{9f2c}\game")
        );
    }

    /// 风险：真实 `canonicalize` 出来的是 `\\?\…`，闸门却照旧判网络 —— 对话框里选任何
    /// 本机目录都会被拒（这就是 0.1.9 现场那个「来源不可用」）。
    #[test]
    fn canonicalized_local_dir_passes_the_network_gate() {
        let dir = std::env::temp_dir();
        let canonical = std::fs::canonicalize(&dir).expect("临时目录必须可 canonicalize");
        assert!(
            !is_network_path(&canonical),
            "本机目录被判成网络路径：{}",
            canonical.display()
        );
        assert!(
            !strip_verbatim(&canonical)
                .to_string_lossy()
                .starts_with(r"\\?\"),
            "verbatim 前缀必须被剥掉：{}",
            canonical.display()
        );
    }

    /// 风险：`\\?\D:\x` 与 `D:\x` 是同一目录，但 `Prefix` 组件不等 —— 写域前缀、
    /// 嵌套判定拿两种形态对比就双双失效，把"在域外"判成"在域内"（放行）。
    #[test]
    fn path_prefix_holds_across_verbatim_forms() {
        let dos = Path::new(r"D:\BakaLauncher");
        let verbatim = Path::new(r"\\?\D:\BakaLauncher\instances\a");
        assert!(
            path_has_prefix(dos, verbatim),
            "canonical 形态必须在数据根内"
        );
        assert!(
            path_has_prefix(verbatim, Path::new(r"D:\BakaLauncher\instances\a\overlay")),
            "根在外层用 canonical 形态时，内层 DOS 形态也要认得出"
        );
        // 大小写仍是 Windows 口径，不因归一而变。
        assert!(path_has_prefix(Path::new(r"d:\bakalauncher"), verbatim));
        // 域外路径不能被"归一"洗进来。
        assert!(!path_has_prefix(dos, Path::new(r"\\?\E:\BakaLauncher\a")));
        assert!(!path_has_prefix(dos, Path::new(r"\\?\D:\BakaLauncher2")));
    }
}
