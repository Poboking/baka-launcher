//! 启动器自更新后端：多源清单拉取、可取消/可续传下载、keyring 验签、
//! 安装前运行实例闸门、版本跳过与归档回滚。
//!
//! 边界：
//! - 本模块在 `engine` 层，不认识 Tauri 命令面；命令适配在 `host/commands/update.rs`；
//! - 不写死任何游戏名，也不接受任意目标路径：安装包只落 `layout.updates_dir()`；
//! - 安装 / 回滚前必须过 `prepare_install` / `prepare_rollback` 的 live 实例闸门，
//!   有 running/starting/stopping 实例时返回稳定码 `update.blocked_running`，绝不杀进程；
//! - 下载完成后必须经 keyring 验签才进 `ready`，没有「验不过也装」的旁路。

pub mod keyring;
pub mod manifest;
pub mod store;

use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::core::error::{internal, ErrorCode, LauncherErrorDto, LauncherResult};
use crate::engine::download;
use crate::engine::paths::LauncherLayout;
use crate::engine::process::{self, ProcessStatusDto};
use crate::engine::{unix_ms, EmitFn, LauncherHost};
use crate::platform::process::RunningProcess;

use keyring::UpdateKeyring;
use manifest::{compare_versions, decide, OfferDecision, UpdateManifest};
use store::{ArchivedPackage, UpdateStoreData};

/// 前端事件名，payload 与 [`UpdateStateDto`] 同形。
pub const EVENT_UPDATE: &str = "baka:update";

/// 仓库 slug（tag 版清单地址也由它拼）。
const REPO_SLUG: &str = "Poboking/baka-launcher";
/// 旧清单地址（tauri updater 同款），只作发现失败时的兜底。
///
/// GitHub 的 `releases/latest` 是「仓库最近一次非草稿、非预发布发布」，同仓的运行时包等
/// 非版本 Release 会把它顶走，`releases/latest/download/latest.json` 随之 404
/// （2026-12-16 的 `runtime-era-electron-5.1.0` 就把 0.1.10 → 0.1.11 的检查全打成了「已是最新」）。
const MANIFEST_URL: &str =
    "https://github.com/Poboking/baka-launcher/releases/latest/download/latest.json";
/// 发布列表（Atom）：无匿名限额，且每条都带 Release 的 tag。发现最新启动器版本走它，
/// 不走 api.github.com（匿名 60 次/小时，共享出口 IP 实测已被打到 403）。
const RELEASES_ATOM_URL: &str = "https://github.com/Poboking/baka-launcher/releases.atom";
/// 从发布列表里最多试几个 tag 的 `latest.json`：防单个 tag 缺资产把整次检查打死。
const DISCOVERED_TAG_CANDIDATES: usize = 3;
/// 发布列表响应上限：Atom 含各 Release 正文的 HTML，2 MiB 对十余条发布绰绰有余。
const MAX_RELEASE_FEED_BYTES: usize = 2 * 1024 * 1024;
/// 境内镜像前缀表：拼在原始 URL 前；与下载层共用同一张表，新增镜像只改那里。
const MIRROR_PREFIXES: &[&str] = download::GITHUB_MIRROR_PREFIXES;
/// 单源请求超时；多源竞速总预算。
const SOURCE_TIMEOUT: Duration = Duration::from_secs(5);
const RACE_BUDGET: Duration = Duration::from_secs(10);
/// 更新清单（latest.json）内存上限：只含版本/平台/签名 URL，1 MiB 是明显畸形的分界。
const MAX_UPDATE_MANIFEST_BYTES: usize = 1024 * 1024;
/// 下载进度事件节流（约 10 Hz）。
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);
/// 进度落盘间隔：`.part`/段文件长度才是断点真相，持久化只用于「重启后显示上次进度」，
/// 不需要跟 10 Hz 的事件同频——每个事件都原子写 + fsync 会把下载变成磁盘写放大。
const PROGRESS_PERSIST_INTERVAL: Duration = Duration::from_secs(2);
/// 安装包体积上限：当前 NSIS 包约 11 MB，256 MiB 留了 20 倍余量。
/// 超过它的一律不读进内存（被劫持清单 / 坏 CDN 返回巨物时，既不撑爆内存也不无限占盘）。
const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;
/// Windows PE（NSIS 安装器）头。MSI（OLE）与 zip 都不是这个魔数，错格式在这里就拒绝。
const PE_MAGIC: &[u8; 2] = b"MZ";
/// 归档文件名上限：NSIS 资产名通常不到 40 字符，120 给长版本号 / 渠道后缀留余量，
/// 也保证 `updates/<version>/<file>` 落在 MAX_PATH 内。
const MAX_ARCHIVE_FILE_NAME_LEN: usize = 120;

/// `launcher_update_check` 返回；phase 取值 current / available / blocked。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckDto {
    pub phase: String,
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// 本次检查实际命中的清单 URL（多源竞速赢家，可能是镜像）；与同次成功检查写入的 last_source 同值。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<LauncherErrorDto>,
}

/// `launcher_update_state` / 下载 / 取消 / 跳过 / 安装 / 回滚返回，也是事件 payload。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStateDto {
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub received: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_version: Option<String>,
    pub can_rollback: bool,
    /// 状态对应的实际命中清单 URL（竞速赢家，可能是镜像）；冷启动恢复时取自 last_source。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<LauncherErrorDto>,
}

impl Default for UpdateStateDto {
    fn default() -> Self {
        Self {
            phase: "idle".to_string(),
            version: None,
            received: 0,
            total: None,
            percent: None,
            skip_version: None,
            can_rollback: false,
            source: None,
            error: None,
        }
    }
}

struct Inner {
    state: UpdateStateDto,
    current_version: String,
    /// 本次待下载的清单（check 判定 available 后缓存）。
    available: Option<UpdateManifest>,
    available_source: Option<String>,
    store: UpdateStoreData,
    downloading: bool,
    last_progress_emit: Instant,
    last_progress_persist: Instant,
}

/// 自更新状态机：进程内单例，由 `LauncherHost` 持有。
pub struct UpdateManager {
    layout: LauncherLayout,
    emit: EmitFn,
    keyring: UpdateKeyring,
    inner: Mutex<Inner>,
    /// 当前下载任务的取消标记（`engine::download` 在块边界轮询）。
    cancel: AtomicBool,
    /// 台账是否成功读取；降级空态（状态文件损坏）时不做残留删除，避免按空台账误删归档。
    archive_sweep_enabled: bool,
}

impl UpdateManager {
    pub fn new(layout: LauncherLayout, emit: EmitFn) -> Arc<Self> {
        let (mut store, archive_sweep_enabled, load_error) = match store::load(&layout) {
            Ok(data) => (data, true, None),
            Err(err) => {
                // 不静默：错误带进快照 error 字段，更新页可显示；save 边界另有防降级闸，
                // 不会把盘上的未来/损坏状态盖成当前版本。
                eprintln!("[launcher] 更新状态读取失败，按空态启动：{}", err.message);
                (UpdateStoreData::fresh(), false, Some(err))
            }
        };
        let can_rollback = compute_can_rollback(&layout, &store, "");
        let mut state = UpdateStateDto {
            skip_version: store.skip_version.clone(),
            can_rollback,
            error: load_error,
            ..UpdateStateDto::default()
        };
        // 跨进程恢复：进程被杀时下载可能停在 downloading/verifying，但本进程没有任务在跑，
        // 绝不能恢复成 phase=downloading 却进度永远不动。收敛为 idle（可续传），保留版本与上次
        // 进度；.part 仍在盘上，start_download 走 Range 断点续传。随后清掉持久化活动标记并盖章。
        let interrupted = matches!(
            store.phase.as_deref(),
            Some("downloading") | Some("verifying")
        );
        // 续传锚点优先用 downloadVersion：下载期间清单可能已经滚到更新的版本，
        // 拿 manifest.version 当锚点会保留错目录、删掉真正有半包的那一版。
        let resume_anchor = store
            .download_version
            .clone()
            .filter(|version| valid_version_token(version))
            .filter(|version| valid_version_token(version))
            .or_else(|| {
                store
                    .manifest
                    .as_ref()
                    .map(|manifest| manifest.version.clone())
                    .filter(|version| valid_version_token(version))
            });
        if interrupted {
            if let Some(version) = &resume_anchor {
                state.version = Some(version.clone());
            }
            state.source = store.last_source.clone();
            state.received = store.received.unwrap_or(0);
            state.total = store.total;
            state.percent = store.percent;
            state.phase = "idle".to_string();
            store::clear_progress(&mut store);
            // 把锚点补进台账：老 v2 状态可能只有 phase 没有 downloadVersion，
            // 续传目录靠它才能在冷启动回收里活下来。
            if store.download_version.is_none() {
                store.download_version = resume_anchor.clone();
            }
            if let Err(err) = store::save(&layout, &store) {
                eprintln!("[launcher] 中断下载恢复落盘失败：{}", err.message);
            }
        }
        Arc::new(Self {
            layout,
            emit,
            keyring: UpdateKeyring::builtin(),
            inner: Mutex::new(Inner {
                state,
                current_version: String::new(),
                available: None,
                available_source: None,
                store,
                downloading: false,
                last_progress_emit: Instant::now(),
                last_progress_persist: Instant::now(),
            }),
            cancel: AtomicBool::new(false),
            archive_sweep_enabled,
        })
    }

    /// 启动时由 bootstrap 写入 `app.package_info().version`，不写死常量。
    pub fn set_current_version(&self, version: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.current_version = version.to_string();
        // 续传锚点已不高于当前运行版、且没有归档登记：那是装完 / 回退后留下的旧半包，
        // 清掉锚点，冷启动回收才能把目录收走。
        let stale_anchor = inner
            .store
            .download_version
            .clone()
            .filter(|anchor| compare_versions(anchor, version) != std::cmp::Ordering::Greater)
            .filter(|anchor| !inner.store.archived.contains_key(anchor));
        if let Some(anchor) = stale_anchor {
            inner.store.download_version = None;
            if let Err(err) = store::save(&self.layout, &inner.store) {
                eprintln!("[launcher] 清理过期续传锚点失败：{}", err.message);
            }
            eprintln!("[launcher] 丢弃不高于当前版的续传锚点：{anchor}");
        }
        self.reconcile_ready_locked(&mut inner);
        inner.state.can_rollback =
            compute_can_rollback(&self.layout, &inner.store, &inner.current_version);
    }

    /// 把内存待装态与台账 / 磁盘 / 当前版本对齐（不联网、不读包内容）：
    /// - 已验签归档且版本高于当前版本 → `ready`（重启后恢复待装，或 check 命中已下载包）；
    /// - `ready` 指向的归档缺失、未验签或版本已安装 → 回 `idle`，避免安装命令必败，
    ///   或 ready 与新清单版本错配（ready+新版本号却没有对应归档）；
    /// - 下载进行中由下载任务持有状态，这里不介入。
    fn reconcile_ready_locked(&self, inner: &mut Inner) {
        if inner.downloading {
            return;
        }
        let current = inner.current_version.clone();
        let candidate = inner
            .state
            .version
            .clone()
            .or_else(|| inner.store.manifest.as_ref().map(|m| m.version.clone()));
        let Some(version) = candidate else {
            if inner.state.phase == "ready" {
                inner.state.phase = "idle".to_string();
                inner.state.error = None;
            }
            return;
        };
        let newer_than_current = current.is_empty()
            || compare_versions(&version, &current) == std::cmp::Ordering::Greater;
        // 运行态里挂着一个「已经不新」的版本（改版本前留下的失败 / 中断下载）：
        // 一律收敛掉，避免红点/失败面在更新成功后仍指着旧版本。
        if !current.is_empty()
            && !newer_than_current
            && matches!(inner.state.phase.as_str(), "idle" | "failed")
        {
            inner.state.phase = "idle".to_string();
            inner.state.version = None;
            inner.state.source = None;
            inner.state.received = 0;
            inner.state.total = None;
            inner.state.percent = None;
            inner.state.error = None;
            return;
        }
        let archive = inner.store.archived.get(&version);
        let archive_ready = archive
            .map(|pkg| {
                pkg.verified
                    && self
                        .layout
                        .update_version_dir(&version)
                        .map(|dir| dir.join(&pkg.file).is_file())
                        .unwrap_or(false)
            })
            .unwrap_or(false);
        if archive_ready && newer_than_current {
            let size = archive.map(|pkg| pkg.size).unwrap_or(0);
            inner.state.phase = "ready".to_string();
            inner.state.version = Some(version);
            inner.state.received = size;
            inner.state.total = Some(size);
            inner.state.percent = Some(100);
            inner.state.error = None;
        } else if inner.state.phase == "ready" {
            // ready 包已不可装（文件缺失 / 已安装 / 版本回退）：回 idle；
            // state.version 保留为清单候选版本，供 available 视图与下载残留检测使用。
            inner.state.phase = "idle".to_string();
            inner.state.error = None;
        }
    }

    /// 冷启动后台回收 `updates/` 下未登记版本目录与孤儿 `*.part`。
    ///
    /// 台账读取失败的降级启动直接跳过（不按空台账删归档）；清理逐项容错，
    /// 任何 IO 错误只在 [`store::cleanup_orphan_archives`] 内记日志，绝不阻断启动。
    pub fn sweep_orphan_archives(&self) {
        if !self.archive_sweep_enabled {
            return;
        }
        let (archived, active_version) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // 本进程正在下载（冷启动后台回收时通常没有）或上一轮中断可续传的版本，目录保留。
            let active = if inner.downloading {
                inner.state.version.clone()
            } else {
                inner
                    .store
                    .download_version
                    .clone()
                    .filter(|version| valid_version_token(version))
            };
            (inner.store.archived.clone(), active)
        };
        let removed =
            store::cleanup_orphan_archives(&self.layout, &archived, active_version.as_deref());
        if removed > 0 {
            eprintln!("[launcher] 更新残留回收：删除 {removed} 项未登记归档/半包");
        }
    }

    pub fn snapshot(&self) -> UpdateStateDto {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut dto = inner.state.clone();
        dto.skip_version = inner.store.skip_version.clone();
        dto.can_rollback = compute_can_rollback(&self.layout, &inner.store, &inner.current_version);
        // 冷启动红点（P6）：没有进行中的下载时，用缓存清单跑一遍 decide，
        // 只有真正 Available（过了版本新、跳过、撤回、最低版本、灰度规则）才把版本放进快照，
        // 让前端不等网络检查就能亮红点；Current/Blocked 不暴露，避免绕过策略误亮。
        //
        // idle 里的 `state.version` 可能只是中断续传的锚点或旧的失败残留——它不是
        // 「可更新」的证据。所以 idle 快照的 version 一律以 decide 结论为准：
        // 没有 Available 就清掉，前端就能安全地把 idle.version 当候选读。
        if !inner.downloading && inner.state.phase == "idle" && !inner.current_version.is_empty() {
            let offer = inner.store.manifest.as_ref().filter(|manifest| {
                let cohort = inner.store.cohort_id.clone().unwrap_or_default();
                matches!(
                    decide(
                        manifest,
                        &inner.current_version,
                        &cohort,
                        inner.store.skip_version.as_deref(),
                    ),
                    OfferDecision::Available
                )
            });
            match offer {
                Some(manifest) => {
                    dto.version = Some(manifest.version.clone());
                    dto.source = inner.store.last_source.clone();
                }
                None => {
                    dto.version = None;
                    dto.source = None;
                }
            }
        }
        dto
    }

    fn emit_state(&self) {
        let dto = self.snapshot();
        if let Ok(value) = serde_json::to_value(&dto) {
            (self.emit)(EVENT_UPDATE, value);
        }
    }

    pub async fn check(
        &self,
        force: bool,
        current_version: &str,
    ) -> LauncherResult<UpdateCheckDto> {
        self.set_current_version(current_version);
        let now = unix_ms();

        // 1) 非 force 且缓存新鲜：直接用缓存，冷启动不敲网。
        let cached = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !force && store::manifest_cache_fresh(&inner.store, now) {
                inner
                    .store
                    .manifest
                    .clone()
                    .zip(inner.store.last_source.clone())
            } else {
                None
            }
        };

        // (清单, 来源, stale_error)：stale_error 非空表示清单来自过期缓存——
        // 这次并没有查成：既不刷新新鲜度，也不能把它的「不新」当「已是最新」。
        let (manifest, source, stale_error) = match cached {
            Some((manifest, source)) => (manifest, source, None),
            None => {
                let last_source = {
                    let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    inner.store.last_source.clone()
                };
                match fetch_manifest_race(last_source.as_deref()).await {
                    Ok((manifest, source)) => (manifest, source, None),
                    Err(network_err) => {
                        // 网络全挂：有过期缓存就兜底离线判定；没有就结构化 blocked + error。
                        let stale = {
                            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                            inner
                                .store
                                .manifest
                                .clone()
                                .zip(inner.store.last_source.clone())
                        };
                        match stale {
                            Some((manifest, source)) => {
                                eprintln!(
                                    "[launcher] 更新源全部失败，使用过期缓存：{}",
                                    network_err.message
                                );
                                (manifest, source, Some(network_err))
                            }
                            None => {
                                return Ok(UpdateCheckDto {
                                    phase: "blocked".to_string(),
                                    current_version: current_version.to_string(),
                                    version: None,
                                    notes: None,
                                    source: None,
                                    error: Some(network_err),
                                });
                            }
                        }
                    }
                }
            }
        };
        let stale = stale_error.is_some();

        let cohort_id = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let cohort = store::ensure_cohort_id(&mut inner.store);
            // 过期缓存只用于离线判定：写回新鲜度会让下一次检查继续拿旧清单冒充刚查过。
            if !stale {
                inner.store.last_source = Some(source.clone());
                inner.store.last_check_at = Some(now as u64);
                inner.store.manifest = Some(manifest.clone());
                inner.store.manifest_fetched_at = Some(now as u64);
            }
            // cohort 可能刚生成：即使这次只用了过期缓存也要落盘，
            // 否则每次离线检查都换一个灰度桶，同一台机器会反复横跳。
            if let Err(err) = store::save(&self.layout, &inner.store) {
                eprintln!("[launcher] 更新状态落盘失败：{}", err.message);
            }
            cohort
        };

        let decision = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            decide(
                &manifest,
                current_version,
                &cohort_id,
                inner.store.skip_version.as_deref(),
            )
        };

        let phase = match (decision, stale) {
            (OfferDecision::Available, _) => "available",
            (OfferDecision::Current, false) => "current",
            // 过期清单说「不新」证明不了什么：如实报 blocked + 网络错误，
            // 面板给的是重试，而不是「已是最新版本」。
            (OfferDecision::Current, true) | (OfferDecision::Blocked, _) => "blocked",
        };

        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.state.skip_version = inner.store.skip_version.clone();
            inner.state.can_rollback =
                compute_can_rollback(&self.layout, &inner.store, &inner.current_version);
            if inner.downloading {
                // 下载进行中：保留下载态的 version/source，检查结论不覆盖实时进度。
            } else {
                match decision {
                    OfferDecision::Available => {
                        inner.state.version = Some(manifest.version.clone());
                        inner.state.source = Some(source.clone());
                        inner.available = Some(manifest.clone());
                        inner.available_source = Some(source.clone());
                        if matches!(inner.state.phase.as_str(), "idle" | "failed") {
                            inner.state.phase = "idle".to_string();
                            inner.state.error = None;
                        }
                    }
                    OfferDecision::Current | OfferDecision::Blocked => {
                        inner.available = None;
                        // 非可提供结论不进运行态快照，避免红点把 current/blocked 误当可更新。
                        inner.state.version = None;
                        inner.state.source = None;
                    }
                }
                // 决策写入后再按台账 / 磁盘对齐：已下载验签包直接 ready，
                // 失效的 ready（文件丢失 / 已安装 / 被更新清单顶替）回 idle。
                self.reconcile_ready_locked(&mut inner);
            }
        }
        self.emit_state();

        if stale && phase == "blocked" {
            // 不带 version：失败的检查不能被前端当成「已看过某版本」而消掉红点。
            return Ok(check_result(
                "blocked",
                current_version,
                &manifest,
                &source,
                stale_error,
            ));
        }

        Ok(check_result(
            phase,
            current_version,
            &manifest,
            &source,
            None,
        ))
    }

    /// 开始 / 继续下载；已在下载或已 ready 时幂等返回当前状态。
    pub fn start_download(self: &Arc<Self>) -> LauncherResult<UpdateStateDto> {
        let target = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.downloading {
                return Ok(inner.state.clone());
            }
            if inner.state.phase == "ready" {
                if let Some(version) = inner.state.version.clone() {
                    if let Some(pkg) = inner.store.archived.get(&version) {
                        if pkg.verified
                            && self
                                .layout
                                .update_version_dir(&version)
                                .map(|dir| dir.join(&pkg.file).is_file())
                                .unwrap_or(false)
                        {
                            return Ok(inner.state.clone());
                        }
                    }
                }
            }
            let manifest = inner
                .available
                .clone()
                .or_else(|| inner.store.manifest.clone())
                .ok_or_else(|| internal("没有可下载的更新清单"))?;
            // 命令面再次过策略闸：缓存的清单可能已被跳过、拉黑、低于当前版本或灰度外，
            // UI 误触发 / 旧页面调用不能绕过 decide 直接下载。
            if !inner.current_version.is_empty() {
                let cohort = inner.store.cohort_id.clone().unwrap_or_default();
                if decide(
                    &manifest,
                    &inner.current_version,
                    &cohort,
                    inner.store.skip_version.as_deref(),
                ) != OfferDecision::Available
                {
                    return Err(
                        internal("当前版本不需要下载此更新").detail(manifest.version.clone())
                    );
                }
            }
            let (_, platform) = manifest
                .windows_platform()
                .ok_or_else(|| internal("清单缺少 Windows 平台条目"))?;
            let version = manifest.version.clone();
            let dir = self.layout.update_version_dir(&version)?;
            std::fs::create_dir_all(&dir)
                .map_err(|err| crate::core::error::io_failure("创建更新目录", &dir, &err))?;
            let file_name = safe_file_name(&platform.url);
            let dest = dir.join(&file_name);
            if dest.exists() {
                let verified = inner
                    .store
                    .archived
                    .get(&version)
                    .map(|pkg| pkg.verified)
                    .unwrap_or(false);
                if verified {
                    inner.state.phase = "ready".to_string();
                    inner.state.version = Some(version.clone());
                    inner.state.can_rollback =
                        compute_can_rollback(&self.layout, &inner.store, &inner.current_version);
                    return Ok(inner.state.clone());
                }
                // 未验签的残留包不能续用：包体、分段、断点信封与归属标记全清掉再重下。
                let _ = std::fs::remove_file(&dest);
                crate::engine::download::clear_download_artifacts(&dest);
            }
            self.cancel.store(false, Ordering::SeqCst);
            inner.downloading = true;
            inner.state.phase = "downloading".to_string();
            inner.state.version = Some(version.clone());
            inner.state.received = 0;
            inner.state.total = None;
            inner.state.percent = None;
            inner.state.error = None;
            inner.state.source = inner
                .available_source
                .clone()
                .or_else(|| inner.store.last_source.clone());
            inner.store.phase = Some("downloading".to_string());
            inner.store.download_version = Some(version.clone());
            inner.store.received = Some(0);
            inner.store.total = None;
            inner.store.percent = None;
            inner.last_progress_persist = Instant::now();
            if let Err(err) = store::save(&self.layout, &inner.store) {
                eprintln!("[launcher] 下载进度落盘失败：{}", err.message);
            }
            (
                version,
                platform.url.clone(),
                platform.signature.clone(),
                dest,
            )
        };

        let (version, url, signature, dest) = target;
        let manager = self.clone();
        tauri::async_runtime::spawn(async move {
            manager.run_download(version, url, signature, dest).await;
        });
        self.emit_state();
        Ok(self.snapshot())
    }

    async fn run_download(
        self: Arc<Self>,
        version: String,
        url: String,
        signature: Option<String>,
        dest: PathBuf,
    ) {
        let client = match crate::engine::install::client() {
            Ok(client) => client,
            Err(err) => {
                self.fail_download(&version, err);
                return;
            }
        };
        let progress = {
            let manager = self.clone();
            move |done: u64, total: u64| manager.on_progress(done, total)
        };
        let result = download::download(&client, &url, &dest, None, &self.cancel, &progress).await;

        match result {
            Ok(report) => {
                self.set_phase("verifying", Some(&version), None, None);
                // 归档已完整落盘，后续任何失败都不能再“续传”：这是不可用包，不是半包。
                // 先按元数据卡体积，再读进内存：被劫持清单指向超大文件时不能先 OOM 再验签。
                let size = match std::fs::metadata(&dest) {
                    Ok(meta) => meta.len(),
                    Err(err) => {
                        self.fail_download_final(
                            &version,
                            crate::core::error::io_failure("读取安装包", &dest, &err),
                        );
                        return;
                    }
                };
                if let Err(err) = check_installer_size(size) {
                    self.fail_download_final(&version, err);
                    return;
                }
                let bytes = match std::fs::read(&dest) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        self.fail_download_final(
                            &version,
                            crate::core::error::io_failure("读取安装包", &dest, &err),
                        );
                        return;
                    }
                };
                if let Err(err) = check_installer_size(bytes.len() as u64) {
                    self.fail_download_final(&version, err);
                    return;
                }
                let signature = signature.unwrap_or_default();
                match self.keyring.verify(&bytes, &signature) {
                    Ok(signer) => {
                        // 校验窗口内玩家点了取消：不写归档、不进 ready，收敛回 idle。
                        if self.cancel.load(Ordering::SeqCst) {
                            self.finish_verify_cancelled(&version);
                            return;
                        }
                        // 签名有效但不是 PE（清单误指 MSI/zip）：归档不可执行，按失败收敛。
                        if let Err(err) = check_installer_magic(&bytes) {
                            self.fail_download_final(&version, err);
                            return;
                        }
                        let size = bytes.len() as u64;
                        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        inner.store.archived.insert(
                            version.clone(),
                            ArchivedPackage {
                                file: dest
                                    .file_name()
                                    .map(|name| name.to_string_lossy().to_string())
                                    .unwrap_or_else(|| "setup.exe".to_string()),
                                signature: Some(signature),
                                verified: true,
                                size,
                                downloaded_at: unix_ms() as u64,
                            },
                        );
                        store::clear_progress(&mut inner.store);
                        inner.store.download_version = None;
                        if let Err(err) = store::save(&self.layout, &inner.store) {
                            eprintln!("[launcher] 更新归档台账落盘失败：{}", err.message);
                        }
                        inner.downloading = false;
                        inner.state.phase = "ready".to_string();
                        inner.state.version = Some(version.clone());
                        inner.state.received = size;
                        inner.state.total = Some(size);
                        inner.state.percent = Some(100);
                        inner.state.error = None;
                        inner.state.can_rollback = compute_can_rollback(
                            &self.layout,
                            &inner.store,
                            &inner.current_version,
                        );
                        drop(inner);
                        self.emit_state();
                        eprintln!(
                            "[launcher] 更新包验签通过（signer={signer}，version={version}）"
                        );
                    }
                    Err(err) => {
                        // 取消优先于验签失败：玩家已主动取消，不把签名错误当终态弹失败面。
                        if self.cancel.load(Ordering::SeqCst) {
                            self.finish_verify_cancelled(&version);
                        } else {
                            // 验签失败：文件留在盘上供排查，但 verified=false，安装闸门必拒。
                            self.fail_download_final(&version, err);
                        }
                    }
                }
                let _ = report;
            }
            Err(err) => {
                if err.code == "LAUNCHER_TASK_CANCELLED" {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    inner.downloading = false;
                    inner.state.phase = "idle".to_string();
                    inner.state.error = None;
                    store::clear_progress(&mut inner.store);
                    inner.store.download_version = None;
                    if let Err(save_err) = store::save(&self.layout, &inner.store) {
                        eprintln!("[launcher] 取消后进度落盘失败：{}", save_err.message);
                    }
                    drop(inner);
                    self.emit_state();
                } else {
                    self.fail_download(&version, err);
                }
            }
        }
    }

    fn fail_download(&self, version: &str, error: LauncherErrorDto) {
        // 网络 / 客户端失败：`.part` 仍可 Range 续传，保留锚点。
        self.fail_download_inner(version, error, true);
    }

    /// 归档已完整落盘但不可用（损坏 / 非 PE / 验签失败）：不存在可续传的半包，
    /// 清掉锚点，冷启动回收才能把这个坏包目录收走。
    fn fail_download_final(&self, version: &str, error: LauncherErrorDto) {
        self.fail_download_inner(version, error, false);
    }

    fn fail_download_inner(&self, version: &str, error: LauncherErrorDto, keep_anchor: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.downloading = false;
        inner.state.phase = "failed".to_string();
        inner.state.version = Some(version.to_string());
        inner.state.error = Some(error);
        if !keep_anchor && inner.store.download_version.as_deref() == Some(version) {
            inner.store.download_version = None;
        }
        store::clear_progress(&mut inner.store);
        if let Err(err) = store::save(&self.layout, &inner.store) {
            eprintln!("[launcher] 失败状态落盘失败：{}", err.message);
        }
        drop(inner);
        self.emit_state();
    }

    /// 归档复验失败（损坏/被替换/缺失）：把台账降级为未验签并把运行态落到 failed，
    /// 让 UI 的“重试”走重新下载，而不是在 ready 上反复撞同一个坏包。
    fn fail_archive_verification(
        &self,
        version: &str,
        error: LauncherErrorDto,
    ) -> LauncherErrorDto {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pkg) = inner.store.archived.get_mut(version) {
                pkg.verified = false;
            }
        }
        self.fail_download_final(version, error.clone());
        error
    }

    /// 校验阶段被取消：下载任务已结束但验签窗口内玩家点了取消。
    /// 收敛回 idle、清活动标记，不写归档台账、不进 ready；已落盘文件留给
    /// 下次下载的残留检测（未验签最终文件会被删除重下）或启动孤儿回收清理。
    fn finish_verify_cancelled(&self, version: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.downloading = false;
        inner.state.phase = "idle".to_string();
        inner.state.version = None;
        inner.state.received = 0;
        inner.state.total = None;
        inner.state.percent = None;
        inner.state.error = None;
        store::clear_progress(&mut inner.store);
        inner.store.download_version = None;
        if let Err(err) = store::save(&self.layout, &inner.store) {
            eprintln!("[launcher] 校验阶段取消落盘失败：{}", err.message);
        }
        drop(inner);
        self.emit_state();
        eprintln!("[launcher] 更新包校验阶段被取消：version={version}");
    }

    fn set_phase(
        &self,
        phase: &str,
        version: Option<&str>,
        received: Option<u64>,
        total: Option<u64>,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.state.phase = phase.to_string();
        if let Some(version) = version {
            inner.state.version = Some(version.to_string());
        }
        if let Some(received) = received {
            inner.state.received = received;
        }
        if let Some(total) = total {
            inner.state.total = Some(total);
        }
        drop(inner);
        self.emit_state();
    }

    fn on_progress(&self, done: u64, total: u64) {
        let now = Instant::now();
        let should_emit = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.state.received = done;
            if total > 0 {
                inner.state.total = Some(total);
                inner.state.percent = Some(((done as u128 * 100 / total as u128) as u32).min(100));
            }
            let due_emit = now.duration_since(inner.last_progress_emit) >= PROGRESS_EMIT_INTERVAL;
            if due_emit {
                inner.last_progress_emit = now;
            }
            // 事件 10 Hz，落盘 0.5 Hz：`.part` 长度才是断点真相，持久化只为了重启后显示上次进度。
            if now.duration_since(inner.last_progress_persist) >= PROGRESS_PERSIST_INTERVAL {
                inner.last_progress_persist = now;
                inner.store.phase = Some("downloading".to_string());
                inner.store.received = Some(done);
                if total > 0 {
                    inner.store.total = Some(total);
                    inner.store.percent =
                        Some(((done as u128 * 100 / total as u128) as u32).min(100));
                }
                if let Err(err) = store::save(&self.layout, &inner.store) {
                    eprintln!("[launcher] 下载进度落盘失败：{}", err.message);
                }
            }
            due_emit
        };
        if should_emit {
            self.emit_state();
        }
    }

    pub fn cancel(&self) -> UpdateStateDto {
        self.cancel.store(true, Ordering::SeqCst);
        self.emit_state();
        self.snapshot()
    }

    pub fn skip(&self, version: String) -> LauncherResult<UpdateStateDto> {
        if !valid_version_token(&version) {
            return Err(internal("版本号形状非法").detail(version));
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.store.skip_version = Some(version.clone());
        // 跳过的正是上一轮失败留下的半包：先撤续传锚点再落盘，否则冷启动回收会永久保留它。
        if !inner.downloading && inner.store.download_version.as_deref() == Some(version.as_str()) {
            inner.store.download_version = None;
        }
        if let Err(err) = store::save(&self.layout, &inner.store) {
            return Err(err);
        }
        inner.state.skip_version = Some(version.clone());
        if !inner.downloading
            && inner
                .available
                .as_ref()
                .map(|manifest| manifest.version == version)
                .unwrap_or(false)
        {
            inner.available = None;
            inner.state.phase = "idle".to_string();
            inner.state.version = None;
            inner.state.percent = None;
            inner.state.error = None;
            store::clear_progress(&mut inner.store);
            if let Err(err) = store::save(&self.layout, &inner.store) {
                eprintln!("[launcher] 跳过版本后进度清理落盘失败：{}", err.message);
            }
        }
        drop(inner);
        self.emit_state();
        Ok(self.snapshot())
    }

    /// 安装前闸门：有 live 实例（running/starting/stopping）或系统里有外部游戏进程
    /// 命中已登记 exe 路径时一律拒绝，返回稳定码。绝不在有游戏进程时退出 / 杀进程。
    pub fn prepare_install(&self, host: &LauncherHost) -> LauncherResult<PathBuf> {
        running_gate(host)?;
        let (version, file, signature, verified) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.state.phase != "ready" {
                return Err(internal("更新包尚未下载完成或未通过验签，不能安装"));
            }
            let version = inner
                .state
                .version
                .clone()
                .ok_or_else(|| internal("缺少待安装版本号"))?;
            let pkg = inner
                .store
                .archived
                .get(&version)
                .ok_or_else(|| internal("台账缺少待安装包的记录"))?;
            (
                version,
                pkg.file.clone(),
                pkg.signature.clone(),
                pkg.verified,
            )
        };
        // 台账 verified=false：状态机与台账不一致，收敛到 failed，别让“安装”反复撞同一记录。
        if !verified {
            return Err(
                self.fail_archive_verification(&version, internal("安装包未通过验签，不能安装"))
            );
        }
        // 台账是玩家可写的 JSON：file 必须是单段，不能借 `..\` / 分隔符逃出 updates/<version>/。
        if !safe_archive_file_name(&file) {
            return Err(
                self.fail_archive_verification(&version, internal("归档文件名非法").detail(file))
            );
        }
        let path = self.layout.update_version_dir(&version)?.join(&file);
        if !path.is_file() {
            let err = internal("安装包文件缺失").detail(path.display().to_string());
            return Err(self.fail_archive_verification(&version, err));
        }
        // 先卡体积再读：归档被替换成巨物时不能先分配几百 MB。
        let size = match std::fs::metadata(&path) {
            Ok(meta) => meta.len(),
            // 读元数据失败（AV / 索引器临时占用）不等于包损坏：保留 verified，
            // 让玩家可以原地重试，而不是把几十 MB 归档降级后重下。
            Err(err) => {
                return Err(crate::core::error::io_failure("读取安装包", &path, &err));
            }
        };
        if let Err(err) = check_installer_size(size) {
            return Err(err);
        }
        // 拉起安装器前复验：台账 verified 只代表下载时验过，归档后文件被替换 / 损坏
        // 也不能执行（与 prepare_rollback 同一口径）。
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) => {
                return Err(crate::core::error::io_failure("读取安装包", &path, &err));
            }
        };
        // 元数据与读取之间文件被换掉的竞态：读到的实际长度再卡一次。
        if let Err(err) = check_installer_size(bytes.len() as u64) {
            return Err(self.fail_archive_verification(&version, err));
        }
        // 验签是唯一信任根：先验签，过了再卡格式。篡改包必须报 TrustRequired，
        // 而不是被格式闸抢先判成 ArchiveInvalid（否则台账降级路径被绕过）。
        if let Err(err) = self
            .keyring
            .verify(&bytes, signature.as_deref().unwrap_or(""))
        {
            return Err(self.fail_archive_verification(&version, err));
        }
        if let Err(err) = check_installer_magic(&bytes) {
            // 签名有效但不是 PE：这个归档永远装不了，降级台账让“重试”重新下载。
            return Err(self.fail_archive_verification(&version, err));
        }
        Ok(path)
    }

    /// 回滚到更早的版本：同样先过 live 闸门，按版本从高到低逐个复验；
    /// 某个归档损坏就降级台账并继续试下一个，不让一个坏包堵死整条回滚路。
    pub fn prepare_rollback(&self, host: &LauncherHost) -> LauncherResult<PathBuf> {
        running_gate(host)?;
        let (candidates, current) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                rollback_candidates(&self.layout, &inner.store, &inner.current_version),
                inner.current_version.clone(),
            )
        };
        if candidates.is_empty() {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let reason = rollback_unavailable_reason(&self.layout, &inner.store, &current);
            return Err(rollback_unavailable_error(reason));
        }
        let mut demoted: Vec<String> = Vec::new();
        let mut last_error: Option<LauncherErrorDto> = None;
        for (version, pkg) in candidates {
            if !safe_archive_file_name(&pkg.file) {
                last_error = Some(internal("回滚包文件名非法").detail(pkg.file.clone()));
                demoted.push(version);
                continue;
            }
            let path = self.layout.update_version_dir(&version)?.join(&pkg.file);
            let size = match std::fs::metadata(&path) {
                Ok(meta) => meta.len(),
                Err(err) => {
                    last_error = Some(crate::core::error::io_failure(
                        "读取回滚安装包",
                        &path,
                        &err,
                    ));
                    continue;
                }
            };
            if let Err(err) = check_installer_size(size) {
                last_error = Some(err);
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(err) => {
                    last_error = Some(crate::core::error::io_failure(
                        "读取回滚安装包",
                        &path,
                        &err,
                    ));
                    continue;
                }
            };
            if let Err(err) = check_installer_size(bytes.len() as u64) {
                last_error = Some(err);
                continue;
            }
            // 回滚前复验：归档后文件被替换 / 损坏也不能装。
            match self
                .keyring
                .verify(&bytes, pkg.signature.as_deref().unwrap_or(""))
            {
                Ok(_) => {
                    if let Err(err) = check_installer_magic(&bytes) {
                        last_error = Some(err);
                        demoted.push(version);
                        continue;
                    }
                    self.mark_archives_unverified(&demoted);
                    return Ok(path);
                }
                Err(err) => {
                    last_error = Some(err);
                    demoted.push(version);
                }
            }
        }
        self.mark_archives_unverified(&demoted);
        Err(last_error.unwrap_or_else(|| rollback_unavailable_error("no_previous_version")))
    }

    /// 把复验失败的归档降级（verified=false）并落盘；下次回滚不会在同一个坏包上反复撞。
    fn mark_archives_unverified(&self, versions: &[String]) {
        if versions.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed = false;
        for version in versions {
            if let Some(pkg) = inner.store.archived.get_mut(version) {
                if pkg.verified {
                    pkg.verified = false;
                    changed = true;
                }
            }
        }
        if changed {
            if let Err(err) = store::save(&self.layout, &inner.store) {
                eprintln!("[launcher] 回滚归档降级落盘失败：{}", err.message);
            }
        }
    }
}

/// 检查 DTO 的唯一构造口径：只有 `available` 才暴露 version / notes。
///
/// current / blocked 也带版本号时，前端「有候选版本且没看过」的红点判定会把
/// 「已是最新」（版本号 == 当前版本）或「被灰度扣留」误当成可更新。
fn check_result(
    phase: &str,
    current_version: &str,
    manifest: &UpdateManifest,
    source: &str,
    error: Option<LauncherErrorDto>,
) -> UpdateCheckDto {
    let offered = phase == "available" && error.is_none();
    UpdateCheckDto {
        phase: phase.to_string(),
        current_version: current_version.to_string(),
        version: offered.then(|| manifest.version.clone()),
        notes: offered.then(|| manifest.notes.clone()).flatten(),
        source: Some(source.to_string()),
        error,
    }
}

/// live 实例数：running / starting / stopping 都算（starting/stopping 随时会变成 running）。
pub fn live_instance_count(statuses: &[ProcessStatusDto]) -> usize {
    statuses
        .iter()
        .filter(|status| matches!(status.state.as_str(), "running" | "starting" | "stopping"))
        .count()
}

/// 安装 / 回滚共用的 live 闸门：本进程内存登记表 + 系统进程里命中已登记 exe 的外部进程。
///
/// 外部进程枚举失败时 fail-open 到原有行为（只认内存表），但留一行 `blog!`；
/// 枚举只在安装 / 回滚点击时跑，不进启动路径、不开轮询。
fn running_gate(host: &LauncherHost) -> LauncherResult<()> {
    let live = live_instance_count(&process::list(host));
    let registered = process::registered_exe_paths(host);
    let external = if registered.is_empty() {
        0
    } else {
        match crate::platform::process::list_running_processes() {
            Ok(processes) => {
                // 本进程登记的 pid 已计入 liveInstances，external 只数表外进程，避免重复。
                let live_pids: HashSet<u32> = host
                    .running_map()
                    .iter()
                    .map(|(_, proc)| proc.pid)
                    .collect();
                external_matches(&registered, &processes, &live_pids).len()
            }
            Err(err) => {
                crate::blog!("[update] 系统进程枚举失败，外部进程闸门按空列表放行：{err}");
                0
            }
        }
    };
    if live > 0 || external > 0 {
        // 纯内存表命中沿用旧 detail（liveInstances=N）；有外部命中时补 external 读数。
        return Err(if external > 0 {
            blocked_running_error_detail(live, external)
        } else {
            blocked_running_error(live)
        });
    }
    Ok(())
}

/// 纯函数：系统进程镜像路径命中已登记实例 exe 集合、且不属于本进程内存登记表的，
/// 即视为外部 live 进程。`live_pids` 把启动器自己登记的进程从 external 读数里剔除，
/// 避免 detail 中 `liveInstances` 与 `external` 重复计数。
pub fn external_matches(
    registered_exes: &[PathBuf],
    processes: &[RunningProcess],
    live_pids: &HashSet<u32>,
) -> Vec<RunningProcess> {
    processes
        .iter()
        .filter(|proc| !live_pids.contains(&proc.pid))
        .filter(|proc| {
            registered_exes
                .iter()
                .any(|exe| crate::platform::process::same_image_path(exe, &proc.image_path))
        })
        .cloned()
        .collect()
}

/// 安装闸门错误：稳定 code `update.blocked_running`，前端按 code 取文案。
/// 纯内存表命中（无外部进程）时使用，detail 保持 `liveInstances=N`。
pub fn blocked_running_error(count: usize) -> LauncherErrorDto {
    blocked_running_error_detail(count, 0)
}

/// 带外部进程读数的闸门错误：detail 同时给内存表 live 数与系统进程外部命中数。
pub fn blocked_running_error_detail(live: usize, external: usize) -> LauncherErrorDto {
    LauncherErrorDto {
        code: "update.blocked_running".to_string(),
        message: "更新被运行中的实例拦截（live 闸门）".to_string(),
        detail: Some(format!("liveInstances={live}, external={external}")),
        retryable: false,
    }
}

/// 回滚无可用归档：稳定 code `update.rollback_unavailable`，玩家文案走 errors 表。
pub fn rollback_unavailable_error(reason: &str) -> LauncherErrorDto {
    LauncherErrorDto {
        code: "update.rollback_unavailable".to_string(),
        message: "没有可用的回滚归档".to_string(),
        detail: Some(format!("reason={reason}")),
        retryable: false,
    }
}

/// 待安装目标版本：清单声明的本次更新版本。该版本的归档是「待装包」，
/// 不是历史回滚目标；与运行中 `current` 一样排除出回滚候选，避免玩家点回滚装回待装包本身。
fn pending_install_version(store: &UpdateStoreData) -> Option<&str> {
    store
        .manifest
        .as_ref()
        .map(|manifest| manifest.version.as_str())
}

/// 回滚候选统一口径：已验签、**严格低于当前运行版**、非本次待安装目标版、文件名单段、归档在盘。
///
/// 不要求低于当前版会把「下载过但没装的新版」当成上一版——玩家点回滚反而被升级。
fn is_rollback_candidate(
    layout: &LauncherLayout,
    store: &UpdateStoreData,
    version: &str,
    pkg: &ArchivedPackage,
    current: &str,
) -> bool {
    if !pkg.verified || current.is_empty() {
        return false;
    }
    if compare_versions(version, current) != std::cmp::Ordering::Less {
        return false;
    }
    if pending_install_version(store).is_some_and(|pending| pending == version) {
        return false;
    }
    if !safe_archive_file_name(&pkg.file) {
        return false;
    }
    layout
        .update_version_dir(version)
        .map(|dir| dir.join(&pkg.file).is_file())
        .unwrap_or(false)
}

/// 全部合格回滚目标，按版本从高到低。调用方逐个复验，坏一个还能退到下一个。
fn rollback_candidates(
    layout: &LauncherLayout,
    store: &UpdateStoreData,
    current: &str,
) -> Vec<(String, ArchivedPackage)> {
    let mut list: Vec<(String, ArchivedPackage)> = store
        .archived
        .iter()
        .filter(|(version, pkg)| is_rollback_candidate(layout, store, version, pkg, current))
        .map(|(version, pkg)| (version.clone(), pkg.clone()))
        .collect();
    list.sort_by(|(a, _), (b, _)| compare_versions(b, a));
    list
}

/// 选最高历史版本；`None` 表示没有合格候选（当前版 / 待装包 / 更高版本都不算历史版本）。
fn select_rollback_candidate(
    layout: &LauncherLayout,
    store: &UpdateStoreData,
    current: &str,
) -> Option<(String, ArchivedPackage)> {
    rollback_candidates(layout, store, current)
        .into_iter()
        .next()
}

/// 归档文件名必须是单段：台账是玩家可写的 JSON，`file` 不能借分隔符 / `..`
/// 把安装路径带出 `updates/<version>/`。
fn safe_archive_file_name(file: &str) -> bool {
    !file.is_empty()
        && file.len() <= MAX_ARCHIVE_FILE_NAME_LEN
        && !file.starts_with('.')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// 安装包体积闸：0 字节与超大文件都不进安装 / 验签流程。
fn check_installer_size(size: u64) -> LauncherResult<()> {
    if size == 0 {
        return Err(LauncherErrorDto::new(
            ErrorCode::ArchiveInvalid,
            "安装包为空",
        ));
    }
    if size > MAX_INSTALLER_BYTES {
        return Err(
            LauncherErrorDto::new(ErrorCode::ArchiveLimit, "安装包体积异常")
                .detail(format!("{size} 字节超过上限 {MAX_INSTALLER_BYTES} 字节")),
        );
    }
    Ok(())
}

/// NSIS 安装器必须是 Windows PE；zip / MSI（OLE）在拉起前就拒绝，给玩家一句可查的错误。
fn check_installer_magic(bytes: &[u8]) -> LauncherResult<()> {
    if bytes.starts_with(PE_MAGIC) {
        Ok(())
    } else {
        Err(
            LauncherErrorDto::new(ErrorCode::ArchiveInvalid, "安装包格式不正确").detail(format!(
                "缺少 PE 头，实际前 2 字节：{:02X?}",
                &bytes[..2.min(bytes.len())]
            )),
        )
    }
}

/// 回滚无候选时的机器可读原因（只进技术详情）；判定口径与 [`select_rollback_candidate`] 一致。
/// 优先级：无归档 → 没有历史版本（只剩当前版 / 待装包）→ 历史归档未验签 → 历史归档文件缺失。
fn rollback_unavailable_reason(
    layout: &LauncherLayout,
    store: &UpdateStoreData,
    current: &str,
) -> &'static str {
    if store.archived.is_empty() {
        return "no_archive";
    }
    // 与 is_rollback_candidate 同一口径：只有严格低于当前版的归档才算「上一版」。
    let pending = pending_install_version(store);
    let history: Vec<(&String, &ArchivedPackage)> = if current.is_empty() {
        Vec::new()
    } else {
        store
            .archived
            .iter()
            .filter(|(version, _)| {
                version.as_str() != current
                    && pending != Some(version.as_str())
                    && compare_versions(version, current) == std::cmp::Ordering::Less
            })
            .collect()
    };
    if history.is_empty() {
        return "no_previous_version";
    }
    if history.iter().any(|(_, pkg)| !pkg.verified) {
        return "unverified";
    }
    let missing_verified_file = history.iter().any(|(version, pkg)| {
        pkg.verified
            && (!safe_archive_file_name(&pkg.file)
                || !layout
                    .update_version_dir(version)
                    .map(|dir| dir.join(&pkg.file).is_file())
                    .unwrap_or(false))
    });
    if missing_verified_file {
        return "archive_file_missing";
    }
    // 理论不可达：历史已验签条目文件都在时候选必非空；兜底归为文件缺失。
    "archive_file_missing"
}

fn compute_can_rollback(layout: &LauncherLayout, store: &UpdateStoreData, current: &str) -> bool {
    select_rollback_candidate(layout, store, current).is_some()
}

fn valid_version_token(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && !raw.contains('/')
        && !raw.contains('\\')
        && !raw.contains('\0')
        && !raw.contains("..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
}

/// 从下载 URL 取安全文件名：先 percent-decode，再只留字母数字与 `.-_`，其余替换为 `_`；
/// 无扩展名给默认名。
fn safe_file_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let raw = path.rsplit('/').next().unwrap_or("");
    let decoded = percent_decode(raw);
    let cleaned: String = decoded
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('.').to_string();
    let cleaned = clamp_archive_file_name(cleaned);
    if cleaned.is_empty() || !cleaned.contains('.') {
        "setup.exe".to_string()
    } else {
        cleaned
    }
}

/// 超长文件名按字节截断（清洗后全是 ASCII），保留扩展名，避免落到 MAX_PATH 外。
fn clamp_archive_file_name(mut name: String) -> String {
    if name.len() <= MAX_ARCHIVE_FILE_NAME_LEN {
        return name;
    }
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_string())
        .filter(|ext| !ext.is_empty() && ext.len() <= 8);
    let keep = MAX_ARCHIVE_FILE_NAME_LEN - extension.as_ref().map_or(0, |ext| ext.len() + 1);
    name.truncate(keep);
    match extension {
        Some(ext) => format!("{name}.{ext}"),
        None => name,
    }
}

/// 最小 percent-decode（`%20` → 空格）；非法转义原样保留，不引入 url crate。
fn percent_decode(input: &str) -> String {
    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && hex_value(bytes[index + 1]).is_some()
            && hex_value(bytes[index + 2]).is_some()
        {
            let high = hex_value(bytes[index + 1]).unwrap_or(0);
            let low = hex_value(bytes[index + 2]).unwrap_or(0);
            out.push(high * 16 + low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 直连 + 镜像的候选地址表。
fn with_mirror_variants(url: &str) -> Vec<String> {
    let mut urls = vec![url.to_string()];
    for prefix in MIRROR_PREFIXES {
        urls.push(format!("{prefix}{url}"));
    }
    urls
}

fn candidate_urls(last_source: Option<&str>) -> Vec<String> {
    let mut urls = with_mirror_variants(MANIFEST_URL);
    if let Some(last) = last_source {
        if let Some(position) = urls.iter().position(|url| url == last) {
            let hit = urls.remove(position);
            urls.insert(0, hit);
        }
    }
    urls
}

/// 只认启动器正式版 tag：`v<数字>.<数字>.<数字>`。
/// 同仓的运行时包（`runtime-era-electron-5.1.0`）、预发布（`v0.2.0-beta.1`）都不是版本发布。
fn is_launcher_version_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    let parts: Vec<&str> = rest.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// 从 `releases.atom` 抽 `releases/tag/<tag>`，只留正式版 tag，按版本号倒序（最新在前）。
fn release_tags_from_atom(xml: &str) -> Vec<String> {
    const NEEDLE: &str = "/releases/tag/";
    let mut tags: Vec<String> = Vec::new();
    let mut rest = xml;
    while let Some(position) = rest.find(NEEDLE) {
        let after = &rest[position + NEEDLE.len()..];
        let end = after
            .find(|c: char| c == '"' || c == '<' || c == '&' || c.is_whitespace())
            .unwrap_or(after.len());
        let tag = &after[..end];
        if is_launcher_version_tag(tag) && !tags.iter().any(|known| known == tag) {
            tags.push(tag.to_string());
        }
        rest = after;
    }
    tags.sort_by(|a, b| compare_versions(b, a));
    tags
}

/// 指定 tag 的更新清单地址（钉在 tag 上，不经过会被同仓其他 Release 顶走的 `releases/latest`）。
fn manifest_url_for_tag(tag: &str) -> String {
    format!("https://github.com/{REPO_SLUG}/releases/download/{tag}/latest.json")
}

/// 指定正式版 tag 的任意 Release 资产地址；供前端资源热更等同仓通道复用 tag 钉死策略。
pub(crate) fn release_asset_url_for_tag(tag: &str, asset: &str) -> String {
    format!("https://github.com/{REPO_SLUG}/releases/download/{tag}/{asset}")
}

/// 竞速拉一组清单地址：任一成功即返回。
async fn race_manifest_urls(
    client: &reqwest::Client,
    urls: Vec<String>,
) -> LauncherResult<(UpdateManifest, String)> {
    let mut futures: Vec<
        Pin<Box<dyn Future<Output = LauncherResult<(UpdateManifest, String)>> + Send>>,
    > = Vec::new();
    for url in urls {
        let client = client.clone();
        futures.push(Box::pin(async move { fetch_manifest(&client, &url).await }));
    }
    let raced = tokio::time::timeout(RACE_BUDGET, futures_util::future::select_ok(futures)).await;
    match raced {
        Ok(Ok((hit, _remaining))) => Ok(hit),
        Ok(Err(err)) => Err(err),
        Err(_) => Err(internal("更新源竞速总超时（10s）")),
    }
}

/// 从发布列表发现最新启动器版本 tag（直连 + 镜像竞速）；全失败返回空表，交给旧地址兜底。
pub(crate) async fn discover_release_tags(client: &reqwest::Client) -> Vec<String> {
    let mut futures: Vec<Pin<Box<dyn Future<Output = LauncherResult<Vec<String>>> + Send>>> =
        Vec::new();
    for url in with_mirror_variants(RELEASES_ATOM_URL) {
        let client = client.clone();
        futures.push(Box::pin(
            async move { fetch_release_tags(&client, &url).await },
        ));
    }
    match tokio::time::timeout(SOURCE_TIMEOUT, futures_util::future::select_ok(futures)).await {
        Ok(Ok((tags, _remaining))) if !tags.is_empty() => tags,
        _ => Vec::new(),
    }
}

async fn fetch_release_tags(client: &reqwest::Client, url: &str) -> LauncherResult<Vec<String>> {
    let bytes = match download::read_bounded_bytes(client, url, MAX_RELEASE_FEED_BYTES, None).await
    {
        Ok(bytes) => bytes,
        Err(download::BoundedReadError::Limit { .. }) => {
            return Err(internal("发布列表过大").detail(url.to_string()));
        }
        Err(download::BoundedReadError::Status(status)) => {
            return Err(internal("发布列表拉取失败").detail(format!("{url} 返回 HTTP {status}")));
        }
        Err(download::BoundedReadError::Connect(err)) => {
            return Err(internal("发布列表拉取失败").detail(format!("{url}：{err}")));
        }
        Err(download::BoundedReadError::Read(err)) => {
            return Err(internal("发布列表读取失败").detail(format!("{url}：{err}")));
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let tags = release_tags_from_atom(&text);
    if tags.is_empty() {
        return Err(internal("发布列表里没有启动器版本 tag").detail(url.to_string()));
    }
    Ok(tags)
}

/// 清单拉取最终失败：对玩家是更新源/网络问题（`LAUNCHER_SOURCE_NETWORK`），
/// 原始错误串进 `detail`，不以「操作未能完成」示人。
fn manifest_unreachable(err: LauncherErrorDto) -> LauncherErrorDto {
    let detail = match err.detail {
        Some(detail) => format!("{}：{detail}", err.message),
        None => err.message,
    };
    LauncherErrorDto::new(ErrorCode::SourceNetwork, "无法获取更新清单").detail(detail)
}

async fn fetch_manifest_race(
    last_source: Option<&str>,
) -> LauncherResult<(UpdateManifest, String)> {
    // 进程入口（`lib.rs::run`）已经装过一次；这里再兜一次：查更新可能在任何
    // TLS 客户端之前发生，漏装 provider 的代价是 panic，不是一条错误。
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = crate::engine::http::with_system_proxy(reqwest::Client::builder())
        .user_agent("baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)")
        .timeout(SOURCE_TIMEOUT)
        .build()
        .map_err(|err| internal("创建更新清单客户端失败").detail(err.to_string()))?;
    // 1) 发现最新正式版本，清单地址钉到具体 tag。
    let tags = discover_release_tags(&client).await;
    if !tags.is_empty() {
        let mut urls = Vec::new();
        for tag in tags.iter().take(DISCOVERED_TAG_CANDIDATES) {
            urls.extend(with_mirror_variants(&manifest_url_for_tag(tag)));
        }
        if let Ok(hit) = race_manifest_urls(&client, urls).await {
            return Ok(hit);
        }
    }
    // 2) 兜底：旧 `releases/latest` 指针（发布列表不可用，或发现出的 tag 都缺清单）。
    race_manifest_urls(&client, candidate_urls(last_source))
        .await
        .map_err(manifest_unreachable)
}

async fn fetch_manifest(
    client: &reqwest::Client,
    url: &str,
) -> LauncherResult<(UpdateManifest, String)> {
    // 流式累计上限：恶意/被劫持端点返回巨大清单时，在接收过程中即中止，不先整包缓冲。
    let bytes = match download::read_bounded_bytes(client, url, MAX_UPDATE_MANIFEST_BYTES, None)
        .await
    {
        Ok(bytes) => bytes,
        Err(download::BoundedReadError::Limit { .. }) => {
            return Err(LauncherErrorDto::new(
                ErrorCode::ArchiveLimit,
                "更新清单过大",
            ));
        }
        Err(download::BoundedReadError::Status(status)) => {
            return Err(internal("更新清单拉取失败").detail(format!("{url} 返回 HTTP {status}")));
        }
        Err(download::BoundedReadError::Connect(err)) => {
            return Err(internal("更新清单拉取失败").detail(format!("{url}：{err}")));
        }
        Err(download::BoundedReadError::Read(err)) => {
            return Err(internal("更新清单读取失败").detail(format!("{url}：{err}")));
        }
    };
    let manifest: UpdateManifest = serde_json::from_slice(&bytes)
        .map_err(|err| internal("更新清单解析失败").detail(format!("{url}：{err}")))?;
    let Some((_, platform)) = manifest.windows_platform() else {
        return Err(internal("更新清单缺少版本号或 Windows 平台条目").detail(url.to_string()));
    };
    if !valid_version_token(&manifest.version) {
        return Err(internal("更新清单版本号形状非法").detail(url.to_string()));
    }
    let package_url = platform.url.trim();
    let signature_ok = platform
        .signature
        .as_deref()
        .map(str::trim)
        .is_some_and(|signature| !signature.is_empty());
    let url_ok = reqwest::Url::parse(package_url).ok().is_some_and(|parsed| {
        matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some()
    });
    if !url_ok || !signature_ok {
        return Err(internal("更新清单缺少有效的安装包地址或签名").detail(url.to_string()));
    }
    Ok((manifest, url.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(state: &str) -> ProcessStatusDto {
        ProcessStatusDto {
            instance_id: "inst-1".to_string(),
            state: state.to_string(),
            pid: None,
            session_id: None,
            started_at: None,
            elapsed_ms: 0,
            exit_code: None,
            exit_reason: None,
            last_error: None,
        }
    }

    /// 风险：有游戏实例在跑时 install 被放行，更新器退出进程会连带杀掉游戏。
    #[test]
    fn install_gate_counts_live_states_only() {
        let statuses = vec![
            status("running"),
            status("starting"),
            status("stopping"),
            status("exited"),
            status("idle"),
            status("crashed"),
        ];
        assert_eq!(live_instance_count(&statuses), 3);
        let err = blocked_running_error(3);
        assert_eq!(err.code, "update.blocked_running");
        assert!(!err.retryable);
    }

    /// 风险：外部手动启动的游戏进程不在本进程登记表里，安装闸门漏放后，
    /// 更新器退出进程会连带杀掉玩家游戏。纯函数：系统进程路径命中已登记 exe 集合即判 live。
    #[test]
    fn external_process_match_registered_exe_set() {
        let registered = vec![
            PathBuf::from(r"D:\games\eraTW\overlay\eraTW.exe"),
            PathBuf::from(r"D:\games\other\overlay\game.exe"),
        ];
        let tracked = HashSet::from([1001u32]);
        let processes = vec![
            // 本进程登记的 pid：即使路径命中也不计入 external（liveInstances 已计）。
            RunningProcess {
                pid: 1001,
                image_path: PathBuf::from(r"D:\games\eraTW\overlay\eraTW.exe"),
            },
            RunningProcess {
                pid: 1002,
                image_path: PathBuf::from(r"C:\Windows\System32\notepad.exe"),
            },
        ];
        assert!(external_matches(&registered, &processes, &tracked).is_empty());

        let external = external_matches(
            &registered,
            &[RunningProcess {
                pid: 2002,
                image_path: PathBuf::from(r"D:\games\other\overlay\game.exe"),
            }],
            &HashSet::new(),
        );
        assert_eq!(external.len(), 1);
        assert_eq!(external[0].pid, 2002);
    }

    #[test]
    fn safe_file_name_sanitizes_url() {
        assert_eq!(
            safe_file_name("https://example.com/dl/Baka%20Launcher_0.2.0_x64-setup.exe?x=1"),
            "Baka_Launcher_0.2.0_x64-setup.exe"
        );
        assert_eq!(safe_file_name("https://example.com/dl/"), "setup.exe");

        // 超长资产名必须截断且保扩展名，否则落到 Windows 路径上限外 / 被安装闸门拒。
        let long = format!("https://example.com/{}.exe", "a".repeat(300));
        let name = safe_file_name(&long);
        assert!(name.len() <= MAX_ARCHIVE_FILE_NAME_LEN);
        assert!(name.ends_with(".exe"));
        assert!(safe_archive_file_name(&name));
    }

    #[test]
    fn candidate_urls_put_last_hit_first() {
        let last = format!("https://ghfast.top/{MANIFEST_URL}");
        let urls = candidate_urls(Some(&last));
        assert_eq!(urls[0], last);
        assert!(urls.iter().any(|u| u.starts_with("https://github.com/")));
        assert!(urls.iter().any(|u| u.starts_with("https://gh-proxy.com/")));
    }

    /// 风险：同仓的运行时包 Release 被当成最新启动器版本，检查更新指向不存在的清单。
    #[test]
    fn release_tags_from_atom_keep_only_launcher_versions_newest_first() {
        let feed = r#"<feed>
  <entry><id>tag:github.com,2008:Repository/1/runtime-era-electron-5.1.0</id>
    <link rel="alternate" type="text/html" href="https://github.com/Poboking/baka-launcher/releases/tag/runtime-era-electron-5.1.0"/></entry>
  <entry><link rel="alternate" type="text/html" href="https://github.com/Poboking/baka-launcher/releases/tag/v0.1.9"/></entry>
  <entry><link rel="alternate" type="text/html" href="https://github.com/Poboking/baka-launcher/releases/tag/v0.1.11"/></entry>
  <entry><link rel="alternate" type="text/html" href="https://github.com/Poboking/baka-launcher/releases/tag/v0.2.0-beta.1"/></entry>
  <entry><link rel="alternate" type="text/html" href="https://github.com/Poboking/baka-launcher/releases/tag/v0.1.10"/></entry>
  <entry><link rel="alternate" type="text/html" href="https://github.com/Poboking/baka-launcher/releases/tag/v1.2"/></entry>
  <entry><link rel="alternate" type="text/html" href="https://github.com/Poboking/baka-launcher/releases/tag/v0.1.11"/></entry>
</feed>"#;
        assert_eq!(
            release_tags_from_atom(feed),
            vec!["v0.1.11", "v0.1.10", "v0.1.9"]
        );
    }

    /// 风险：清单地址仍经过 `releases/latest`，同仓任意新 Release 都能把检查打成 404。
    #[test]
    fn tag_manifest_url_is_pinned_and_never_uses_latest() {
        let url = manifest_url_for_tag("v0.1.11");
        assert_eq!(
            url,
            "https://github.com/Poboking/baka-launcher/releases/download/v0.1.11/latest.json"
        );
        assert!(!url.contains("/latest/"));
    }

    /// 真实网络冒烟（默认 ignored）：清单发现必须绕过同仓的运行时包 Release，
    /// 拿到钉在版本 tag 上的清单；`releases/latest` 被顶走时也不能 404。
    /// `cargo test --lib live_manifest_discovery -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_manifest_discovery() {
        let (manifest, source) = fetch_manifest_race(None).await.expect("清单发现失败");
        eprintln!("source={source} version={}", manifest.version);
        assert!(manifest.windows_platform().is_some());
        assert!(
            source.contains("/releases/download/v"),
            "命中来源没有钉到版本 tag：{source}"
        );
    }

    fn noop_emit() -> EmitFn {
        std::sync::Arc::new(|_event: &str, _payload: serde_json::Value| {})
    }

    /// 风险：进程被杀在 downloading 后重启，若恢复成 phase=downloading 却无任务，进度会永久冻结。
    /// 必须收敛为 idle 可续传，同时保留版本与上次进度，并清掉持久化活动标记。
    #[test]
    fn recovers_interrupted_download_as_resumable_idle() {
        let dir = std::env::temp_dir().join(format!(
            "baka-update-d1-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);

        let mut store = UpdateStoreData::fresh();
        store.phase = Some("downloading".to_string());
        store.received = Some(2_000_000);
        store.total = Some(5_000_000);
        store.percent = Some(40);
        store.last_source = Some("https://gh-proxy.com/x/latest.json".to_string());
        store.manifest = Some(UpdateManifest {
            version: "0.1.1".to_string(),
            notes: None,
            pub_date: None,
            platforms: Default::default(),
            rollout_percent: None,
            min_version: None,
            blocked_versions: Vec::new(),
        });
        store::save(&layout, &store).unwrap();

        let manager = UpdateManager::new(layout.clone(), noop_emit());
        let snap = manager.snapshot();
        assert_eq!(snap.phase, "idle");
        assert_eq!(snap.version.as_deref(), Some("0.1.1"));
        assert_eq!(snap.received, 2_000_000);
        assert_eq!(snap.total, Some(5_000_000));
        assert_eq!(snap.percent, Some(40));
        assert_eq!(
            snap.source.as_deref(),
            Some("https://gh-proxy.com/x/latest.json")
        );

        let reloaded = store::load(&layout).unwrap();
        assert_eq!(reloaded.phase, None);
        assert_eq!(reloaded.received, None);
        assert_eq!(reloaded.percent, None);
        let _ = std::fs::remove_dir_all(layout.root());
    }

    fn manifest_for_test(version: &str, rollout: Option<u32>) -> UpdateManifest {
        UpdateManifest {
            version: version.to_string(),
            notes: None,
            pub_date: None,
            platforms: Default::default(),
            rollout_percent: rollout,
            min_version: None,
            blocked_versions: Vec::new(),
        }
    }

    fn manager_with_cached_manifest(
        dir: &std::path::Path,
        manifest: UpdateManifest,
        current: &str,
    ) -> Arc<UpdateManager> {
        std::fs::create_dir_all(dir).unwrap();
        let layout = LauncherLayout::new(dir);
        let mut store = UpdateStoreData::fresh();
        store.cohort_id = Some("c".to_string());
        store.manifest = Some(manifest);
        store.last_source = Some("https://gh-proxy.com/x/latest.json".to_string());
        store::save(&layout, &store).unwrap();
        let manager = UpdateManager::new(layout, noop_emit());
        manager.set_current_version(current);
        manager
    }

    /// 风险：冷启动快照绕过 decide 直接带版本，会让被灰度扣留 / 已是最新的版本误亮红点。
    #[test]
    fn cold_start_snapshot_offers_cached_manifest_only_when_available() {
        let base = std::env::temp_dir().join(format!(
            "baka-update-p6-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();

        let available = manager_with_cached_manifest(
            &base.join("a"),
            manifest_for_test("0.2.0", Some(100)),
            "0.1.0",
        );
        let snap = available.snapshot();
        assert_eq!(snap.version.as_deref(), Some("0.2.0"));
        assert_eq!(
            snap.source.as_deref(),
            Some("https://gh-proxy.com/x/latest.json")
        );

        let blocked = manager_with_cached_manifest(
            &base.join("b"),
            manifest_for_test("0.2.0", Some(0)),
            "0.1.0",
        );
        assert!(blocked.snapshot().version.is_none());

        let current = manager_with_cached_manifest(
            &base.join("c"),
            manifest_for_test("0.2.0", Some(100)),
            "0.2.0",
        );
        assert!(current.snapshot().version.is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 风险：回滚候选把「刚下载完、待安装的同版本包」也算作上一版，
    /// 玩家点回滚会装回那个待装包本身，而不是真正的历史版本。
    #[test]
    fn rollback_candidate_excludes_pending_install_archive() {
        let dir = std::env::temp_dir().join(format!(
            "baka-update-rollback-pending-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);

        let mut store = UpdateStoreData::fresh();
        store.manifest = Some(manifest_for_test("0.2.0", Some(100)));

        let pending_dir = layout.update_version_dir("0.2.0").unwrap();
        std::fs::create_dir_all(&pending_dir).unwrap();
        std::fs::write(pending_dir.join("setup-0.2.0.exe"), b"pending").unwrap();
        store.archived.insert(
            "0.2.0".to_string(),
            ArchivedPackage {
                file: "setup-0.2.0.exe".to_string(),
                signature: Some("sig".to_string()),
                verified: true,
                size: 7,
                downloaded_at: 1,
            },
        );

        let old_dir = layout.update_version_dir("0.1.5").unwrap();
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::write(old_dir.join("setup-0.1.5.exe"), b"old").unwrap();
        store.archived.insert(
            "0.1.5".to_string(),
            ArchivedPackage {
                file: "setup-0.1.5.exe".to_string(),
                signature: Some("sig".to_string()),
                verified: true,
                size: 3,
                downloaded_at: 1,
            },
        );

        let selected = select_rollback_candidate(&layout, &store, "0.1.6")
            .expect("存在历史版本 0.1.5 时应选出候选");
        assert_eq!(selected.0, "0.1.5", "待装包 0.2.0 不得成为回滚目标");
        assert!(compute_can_rollback(&layout, &store, "0.1.6"));

        let mut only_pending = store.clone();
        only_pending.archived.remove("0.1.5");
        assert!(select_rollback_candidate(&layout, &only_pending, "0.1.6").is_none());
        assert!(!compute_can_rollback(&layout, &only_pending, "0.1.6"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：回滚把「已下载但尚未安装的新版」当成上一版，玩家点回滚反而被升级；
    /// 候选必须严格低于当前运行版，且按版本从高到低排。
    #[test]
    fn rollback_candidates_are_strictly_older_and_sorted() {
        let dir = std::env::temp_dir().join(format!(
            "baka-update-rollback-order-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);
        let mut store = UpdateStoreData::fresh();
        for version in ["0.1.4", "0.1.5", "0.1.7"] {
            let version_dir = layout.update_version_dir(version).unwrap();
            std::fs::create_dir_all(&version_dir).unwrap();
            std::fs::write(version_dir.join("setup.exe"), b"pe").unwrap();
            store.archived.insert(
                version.to_string(),
                ArchivedPackage {
                    file: "setup.exe".to_string(),
                    signature: Some("sig".to_string()),
                    verified: true,
                    size: 2,
                    downloaded_at: 1,
                },
            );
        }

        let ordered: Vec<String> = rollback_candidates(&layout, &store, "0.1.6")
            .into_iter()
            .map(|(version, _)| version)
            .collect();
        assert_eq!(ordered, vec!["0.1.5", "0.1.4"]);
        assert_eq!(
            select_rollback_candidate(&layout, &store, "0.1.6")
                .map(|(version, _)| version)
                .as_deref(),
            Some("0.1.5")
        );
        // 当前版本未知时不能猜：猜错就是把启动器装回一个不确定的版本。
        assert!(select_rollback_candidate(&layout, &store, "").is_none());

        // 只有「高于当前版」的归档时，不能报成有历史版本可回滚。
        let mut only_newer = store.clone();
        only_newer.archived.retain(|version, _| version == "0.1.7");
        assert_eq!(
            rollback_unavailable_reason(&layout, &only_newer, "0.1.6"),
            "no_previous_version"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：check DTO 对 current / blocked 也带 version，前端「有候选且没看过」的
    /// 红点判定会把「已是最新」提示成新版本。
    #[test]
    fn check_result_exposes_version_only_when_available() {
        let manifest = manifest_for_test("0.2.0", Some(100));
        assert!(check_result("current", "0.2.0", &manifest, "s", None)
            .version
            .is_none());
        assert!(check_result(
            "blocked",
            "0.1.9",
            &manifest,
            "s",
            Some(internal("网络失败"))
        )
        .version
        .is_none());
        let available = check_result("available", "0.1.9", &manifest, "s", None);
        assert_eq!(available.version.as_deref(), Some("0.2.0"));
        assert_eq!(available.current_version, "0.1.9");
    }

    /// 风险：被劫持清单指向 0 字节 / 超大 / 非 PE 文件，读进内存后才发现不对。
    #[test]
    fn installer_size_and_magic_gates() {
        assert_eq!(
            check_installer_size(0).unwrap_err().code.as_str(),
            ErrorCode::ArchiveInvalid.as_str()
        );
        assert_eq!(
            check_installer_size(MAX_INSTALLER_BYTES + 1)
                .unwrap_err()
                .code
                .as_str(),
            ErrorCode::ArchiveLimit.as_str()
        );
        assert!(check_installer_size(11 * 1024 * 1024).is_ok());

        assert!(check_installer_magic(b"MZ\x90\x00rest").is_ok());
        for bad in [&b""[..], b"PK\x03\x04", b"M"] {
            assert_eq!(
                check_installer_magic(bad).unwrap_err().code.as_str(),
                ErrorCode::ArchiveInvalid.as_str()
            );
        }
    }

    /// 风险：台账 `file` 被改成 `..\..\evil.exe` 后，prepare_install 会把 updates/ 外的文件
    /// 当安装包拉起。
    #[test]
    fn archive_file_name_must_stay_in_version_dir() {
        assert!(safe_archive_file_name("Baka_Launcher_0.1.20_x64-setup.exe"));
        for bad in [
            "",
            ".",
            "..",
            "../setup.exe",
            r"..\setup.exe",
            "dir/setup.exe",
            r"dir\setup.exe",
            ".hidden",
            "a\0b",
        ] {
            assert!(!safe_archive_file_name(bad), "必须拒绝 {bad:?}");
        }
    }

    /// 风险：下载中断期间清单滚到更新的版本，重启后按 manifest.version 当锚点会保留错目录、
    /// 删掉真正有半包的那一版，续传静默丢了全部进度。
    #[test]
    fn interrupted_download_anchor_prefers_download_version_over_manifest() {
        let dir = std::env::temp_dir().join(format!(
            "baka-update-anchor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);

        let mut store = UpdateStoreData::fresh();
        store.phase = Some("downloading".to_string());
        store.download_version = Some("0.1.20".to_string());
        store.manifest = Some(manifest_for_test("0.1.21", Some(100)));
        store::save(&layout, &store).unwrap();

        let resumable = layout.update_version_dir("0.1.20").unwrap();
        let rolled = layout.update_version_dir("0.1.21").unwrap();
        std::fs::create_dir_all(&resumable).unwrap();
        std::fs::create_dir_all(&rolled).unwrap();
        std::fs::write(resumable.join("setup.part"), b"half").unwrap();
        std::fs::write(rolled.join("setup.part"), b"other").unwrap();

        let manager = UpdateManager::new(layout.clone(), noop_emit());
        manager.set_current_version("0.1.19");
        assert_eq!(
            store::load(&layout).unwrap().download_version.as_deref(),
            Some("0.1.20"),
            "续传锚点必须是真正下载的那一版，而不是滚版后的清单版本"
        );

        manager.sweep_orphan_archives();
        assert!(resumable.join("setup.part").is_file(), "半包目录不能被回收");
        assert!(!rolled.exists(), "清单滚版后的空目录不是续传目标");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：装完 / 回退后残留的续传锚点让旧半包目录永久占盘，回收永远不敢删。
    #[test]
    fn startup_drops_resume_anchor_not_newer_than_current() {
        let dir = std::env::temp_dir().join(format!(
            "baka-update-anchor-stale-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);

        let mut store = UpdateStoreData::fresh();
        store.download_version = Some("0.1.19".to_string());
        store::save(&layout, &store).unwrap();
        let stale = layout.update_version_dir("0.1.19").unwrap();
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("setup.part"), b"half").unwrap();

        let manager = UpdateManager::new(layout.clone(), noop_emit());
        manager.set_current_version("0.1.19");
        assert_eq!(store::load(&layout).unwrap().download_version, None);
        manager.sweep_orphan_archives();
        assert!(!stale.exists(), "已安装版本的旧半包应被回收");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：idle 里的续传锚点被前端当成「可更新版本」，红点亮起却点不出可下载的包
    /// （清单里根本没有这一版，或它早已被撤回）。
    #[test]
    fn idle_snapshot_only_exposes_version_offered_by_manifest() {
        let dir = std::env::temp_dir().join(format!(
            "baka-update-idle-offer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);

        let mut store = UpdateStoreData::fresh();
        store.download_version = Some("0.1.20".to_string());
        store.manifest = Some(manifest_for_test("0.1.19", Some(100)));
        store::save(&layout, &store).unwrap();

        let manager = UpdateManager::new(layout.clone(), noop_emit());
        manager.set_current_version("0.1.19");
        assert!(
            manager.snapshot().version.is_none(),
            "清单没有更新的版本时，续传锚点不能当候选"
        );

        // 清单真的给了更新版本时，快照暴露的是清单版本，不是旧锚点。
        let mut offered = store::load(&layout).unwrap();
        offered.manifest = Some(manifest_for_test("0.1.21", Some(100)));
        store::save(&layout, &offered).unwrap();
        let manager = UpdateManager::new(layout.clone(), noop_emit());
        manager.set_current_version("0.1.19");
        assert_eq!(manager.snapshot().version.as_deref(), Some("0.1.21"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：下载验签完成后重启，内存 ready 态丢失，玩家被要求重新下载已落盘的包；
    /// 已验签归档且版本高于当前时，启动写入当前版本后必须恢复 ready 待装态。
    #[test]
    fn restores_verified_pending_archive_as_ready_on_startup() {
        let dir = std::env::temp_dir().join(format!(
            "baka-update-ready-restore-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);

        let mut store = UpdateStoreData::fresh();
        store.manifest = Some(manifest_for_test("0.2.0", Some(100)));
        let pending_dir = layout.update_version_dir("0.2.0").unwrap();
        std::fs::create_dir_all(&pending_dir).unwrap();
        std::fs::write(pending_dir.join("setup-0.2.0.exe"), b"pending-bytes").unwrap();
        store.archived.insert(
            "0.2.0".to_string(),
            ArchivedPackage {
                file: "setup-0.2.0.exe".to_string(),
                signature: Some("sig".to_string()),
                verified: true,
                size: 13,
                downloaded_at: 1,
            },
        );
        store::save(&layout, &store).unwrap();

        let manager = UpdateManager::new(layout.clone(), noop_emit());
        manager.set_current_version("0.1.6");
        let snap = manager.snapshot();
        assert_eq!(snap.phase, "ready");
        assert_eq!(snap.version.as_deref(), Some("0.2.0"));
        assert_eq!(snap.percent, Some(100));
        assert_eq!(snap.total, Some(13));
        assert_eq!(snap.received, 13);
        assert!(!snap.can_rollback);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：ready 指向的归档文件被删 / 已安装后，状态机仍卡在 ready，
    /// 玩家点安装必败；重新对齐时必须回 idle，不残留 ready+失效版本。
    #[test]
    fn reconcile_drops_stale_ready_when_archive_gone() {
        let dir = std::env::temp_dir().join(format!(
            "baka-update-ready-stale-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);

        let mut store = UpdateStoreData::fresh();
        store.manifest = Some(manifest_for_test("0.2.0", Some(100)));
        let pending_dir = layout.update_version_dir("0.2.0").unwrap();
        std::fs::create_dir_all(&pending_dir).unwrap();
        let file = pending_dir.join("setup-0.2.0.exe");
        std::fs::write(&file, b"pending-bytes").unwrap();
        store.archived.insert(
            "0.2.0".to_string(),
            ArchivedPackage {
                file: "setup-0.2.0.exe".to_string(),
                signature: Some("sig".to_string()),
                verified: true,
                size: 13,
                downloaded_at: 1,
            },
        );
        store::save(&layout, &store).unwrap();

        let manager = UpdateManager::new(layout.clone(), noop_emit());
        manager.set_current_version("0.1.6");
        assert_eq!(manager.snapshot().phase, "ready");

        std::fs::remove_file(&file).unwrap();
        manager.set_current_version("0.1.6");
        let snap = manager.snapshot();
        assert_eq!(snap.phase, "idle");
        assert!(snap.error.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 风险：台账 verified 只代表下载时验过；归档后文件被替换成伪造包，
    /// install 若不再复验就会拉起未签名 / 被篡改的安装器（与 rollback 口径不一致）。
    #[test]
    fn prepare_install_rejects_tampered_archive_after_verified_ledger() {
        let dir = std::env::temp_dir().join(format!(
            "baka-update-install-verify-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);

        let mut store = UpdateStoreData::fresh();
        store.manifest = Some(manifest_for_test("0.2.0", Some(100)));
        let pending_dir = layout.update_version_dir("0.2.0").unwrap();
        std::fs::create_dir_all(&pending_dir).unwrap();
        std::fs::write(pending_dir.join("setup.exe"), b"tampered-installer-bytes").unwrap();
        store.archived.insert(
            "0.2.0".to_string(),
            ArchivedPackage {
                file: "setup.exe".to_string(),
                // 合法 64 字节 hex 签名但不是内置公钥签的：复验必须 fail-closed。
                signature: Some("00".repeat(64)),
                verified: true,
                size: 24,
                downloaded_at: 1,
            },
        );
        store::save(&layout, &store).unwrap();

        let manager = UpdateManager::new(layout.clone(), noop_emit());
        manager.set_current_version("0.1.6");
        assert_eq!(manager.snapshot().phase, "ready");

        let host = LauncherHost::with_layout(
            layout.clone(),
            noop_emit(),
            crate::games::registry(),
            crate::platform::job::containment(),
        );
        let err = manager
            .prepare_install(&host)
            .expect_err("台账 verified 但文件签名不符时必须拒绝安装");
        assert_eq!(err.code, ErrorCode::TrustRequired.as_str());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tampered_archive_failure_invalidates_ledger_so_retry_redownloads() {
        // 风险：台账 verified=true 但归档已损坏时，安装复验失败后仍停在 ready，
        // UI 重试一直重走 install，永远撞同一个坏包而不会重新下载。
        let dir = std::env::temp_dir().join(format!(
            "baka-update-install-invalidate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let layout = LauncherLayout::new(&dir);

        let mut store_data = UpdateStoreData::fresh();
        store_data.manifest = Some(manifest_for_test("0.2.0", Some(100)));
        let pending_dir = layout.update_version_dir("0.2.0").unwrap();
        std::fs::create_dir_all(&pending_dir).unwrap();
        std::fs::write(pending_dir.join("setup.exe"), b"tampered-installer-bytes").unwrap();
        store_data.archived.insert(
            "0.2.0".to_string(),
            ArchivedPackage {
                file: "setup.exe".to_string(),
                signature: Some("00".repeat(64)),
                verified: true,
                size: 24,
                downloaded_at: 1,
            },
        );
        store::save(&layout, &store_data).unwrap();

        let manager = UpdateManager::new(layout.clone(), noop_emit());
        manager.set_current_version("0.1.6");
        let host = LauncherHost::with_layout(
            layout.clone(),
            noop_emit(),
            crate::games::registry(),
            crate::platform::job::containment(),
        );
        let err = manager
            .prepare_install(&host)
            .expect_err("损坏归档必须拒绝安装");
        assert_eq!(err.code, ErrorCode::TrustRequired.as_str());
        assert_eq!(manager.snapshot().phase, "failed");
        let persisted = store::load(&layout).unwrap();
        assert!(!persisted.archived["0.2.0"].verified);
        // start_download 看到 failed + verified=false 才会清掉坏归档重新下载；
        // 若仍是 ready/verified=true 会直接返回 ready 形成死循环。

        let _ = std::fs::remove_dir_all(&dir);
    }
}
