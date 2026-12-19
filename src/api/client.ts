/** 命令面客户端：一处声明参数名，组件里不再手写 `invoke` 字符串。 */
import { invoke } from '@tauri-apps/api/core';
import type {
  AssetsState,
  BaseVersion,
  CatalogPage,
  Changelog,
  ContentPlan,
  CreateInstanceRequest,
  Diagnosis,
  DisplayDto,
  DisplayFixDto,
  CandidateExecutable,
  FileRef,
  GameDefinition,
  Inspection,
  InstalledContent,
  InstanceDto,
  InstanceSummary,
  KoujouCatalog,
  KoujouFeedbackLoadDto,
  KoujouFeedbackLocalReview,
  KoujouFeedbackSchema,
  KoujouFeedbackTargetState,
    LaunchProfile,
  LauncherSnapshot,
  GameLog,
  LogPage,
  LogSession,
  PlatformCaps,
  ProcessStatus,
  RestorePoint,
  SaveBackup,
  SaveImportPlan,
  SaveListing,
  SourceAdopt,
  StorageClean,
  StorageMeta,
  StorageState,
  TaskDto,
  DiskUsage,
  UpdateCheckDto,
  OriginDto,
  VerifyResult,
  WorkshopIndex,
  WorkshopLock,
  WorkshopPackage,
  WorkshopSource,
  WorkshopUpdate,
  WindowAction,
  WindowState,
  GenieMeta,
  GenieOutcome,
  InstallReport,
  RuntimePackState,
  InstalledRuntime,
  TrustedRuntimeKey,
  SourceStatus,
  RepoStars,
  HelperDownload,
  HelperRequirements,
} from './types';

const call = invoke;

/* ------------------------------ 状态快照 ------------------------------ */

export const snapshot = {
  /** 权威状态一次拿全；事件按 `seq` 追平，快照是恢复的唯一依据。 */
  get: () => call<LauncherSnapshot>('launcher_snapshot'),
};

/* --------------------------------- 库 --------------------------------- */

export const library = {
  list: () => call<InstanceSummary[]>('launcher_instance_list'),
  get: (instanceId: string) => call<Inspection>('launcher_instance_get', { instanceId }),
  usage: (instanceId: string) => call<DiskUsage>('launcher_instance_usage', { instanceId }),
  create: (request: CreateInstanceRequest, profile: LaunchProfile) =>
    call<{ instance: InstanceDto; task: TaskDto | null }>('launcher_instance_create', {
      request,
      profile,
    }),
  update: (instanceId: string, patch: Record<string, unknown>) =>
    call<InstanceDto>('launcher_instance_update', { instanceId, patch }),
  /** 移除实例。**返回任务**：删文件要按条目报进度，同步命令只会给玩家一颗没有变化的灰按钮。
   *  默认把存档备份另存一份：删掉的东西玩家再也拿不回来，而备份很便宜。 */
  remove: (instanceId: string, deleteFiles: boolean, keepBackups = true) =>
    call<TaskDto>('launcher_instance_remove', { instanceId, deleteFiles, keepBackups }),
  /** 上次准备被打断（state=incomplete）时的唯一出路：按基座重建实例目录。 */
  repair: (instanceId: string) =>
    call<TaskDto>('launcher_instance_repair', { instanceId }),
  duplicate: (instanceId: string, name?: string) =>
    call<{ instance: InstanceDto; task: TaskDto | null }>('launcher_instance_duplicate', {
      instanceId,
      name,
    }),
  openFolder: (instanceId: string, which: 'instance' | 'game' | 'logs' | 'backups') =>
    call<void>('launcher_instance_open_folder', { instanceId, which }),
  verify: (instanceId: string, deep = false) =>
    call<VerifyResult>(
      deep ? 'launcher_instance_verify_deep' : 'launcher_instance_verify',
      { instanceId },
    ),
  bases: (instanceId: string) => call<BaseVersion[]>('launcher_base_list', { instanceId }),
  switchBase: (instanceId: string, baseId: string) =>
    call<TaskDto>('launcher_base_switch', { instanceId, baseId }),
  restorePoints: (instanceId: string) =>
    call<RestorePoint[]>('launcher_restore_points', { instanceId }),
  restoreLast: (instanceId: string) => call<InstanceDto>('launcher_restore_last', { instanceId }),
  /** 当前生效的字体/字号/行高/窗口，与缺失判定。 */
  display: (instanceId: string) =>
    call<DisplayDto>('launcher_instance_display', { instanceId }),
  /** 一键修复：缺字体换掉、字符画字体补齐、窗口夹回工作区。 */
  displayFix: (instanceId: string) =>
    call<DisplayFixDto>('launcher_instance_display_fix', { instanceId }),
  /** 切换窗口模式：自适应窗口 / 全屏（按引擎写对应配置文件）。 */
  windowSet: (instanceId: string, mode: 'adaptive' | 'fullscreen') =>
    call<DisplayDto>('launcher_instance_window_set', { instanceId, mode }),
};

/* ----------------------- 系统运行时（.NET 等） ----------------------- */

export const runtime = {
  /** 打开下载页。只认白名单 id，不接受任意 URL。 */
  download: (
    which: 'dotnet-desktop' | 'dotnet-framework35' | 'dotnet-framework4',
  ) => call<void>('launcher_runtime_download', { which }),
};

/* --------------------------- 内置运行时包（引擎/字体） --------------------------- */

export const runtimePack = {
  /** 本地只读状态：当前版本、可更新判定、上次检查、信任锚。不联网。 */
  state: () => call<RuntimePackState>('launcher_runtime_pack_state'),
  /** 手动刷新清单：默认绕过 TTL 强制拉取验签，返回刷新后的状态。 */
  refresh: (force = true) =>
    call<RuntimePackState>('launcher_runtime_pack_refresh', { force }),
};

/* --------------------------- 网盘与来源助手 --------------------------- */

export const sources = {
  /** 登录网盘状态 + 助手是否可用（不联网；有登录组件时短暂拉起进程查状态）。 */
  status: () => call<SourceStatus>('launcher_source_status'),
  /** 触发一个网盘的登录流程；玩家在伴随窗口里完成登录后返回最新状态。 */
  connect: (provider: string) =>
    call<SourceStatus>('launcher_source_connect', { provider }),
  /** 两个来源助手的当前下载状态（纯本地读，不触网）。 */
  helpersState: () => call<HelperDownload[]>('launcher_source_helpers_state'),
  /** 确保助手就位：不传 helperId = 全部（设置页用）；指定时只处理该助手。进度走 baka:helper-download 事件。 */
  downloadHelpers: (helperId?: string) =>
    call<HelperDownload[]>('launcher_source_helpers_download', { helperId }),
  /** 取消一个正在下载的助手；终态 `cancelled` 经命令返回与事件同步。 */
  cancelHelpers: (helperId: string) =>
    call<HelperDownload[]>('launcher_source_helpers_cancel', { helperId }),
  /**
   * 安装前助手门控：在线安装条目传 `{ entryId }`；口上资源传 `{ resourceId, linkIndices }`。
   * 直链 / 蓝奏来源恒返回 `needsInstall=false`，调用方绝不能仅因本机助手缺失而弹窗。
   * Rust 命令把请求体包在 `request` 参数里（`HelperRequirementRequest`）。
   */
  helperRequirements: (req: {
    entryId?: string;
    resourceId?: string;
    linkIndices?: number[];
    /** 运行期回退门控：预检必须为 false/缺省，只有免助手候选已失败后才传 true。 */
    includeFallbackCandidates?: boolean;
  }) => call<HelperRequirements>('launcher_source_helper_requirements', { request: req }),
};

/* --------------------------- 前端资源热更（界面包） --------------------------- */

export const assets = {
  /** 本地只读状态：当前版本与「已下载待重启生效」版本。不联网、不触发写。 */
  state: () => call<AssetsState>('launcher_assets_state'),
  /** 原生对话框选本地签名资源包并在同一命令内安装；玩家取消选择时返回 null。 */
  importLocal: () => call<InstallReport | null>('launcher_assets_apply'),
  /** 交换当前与上一版指针；无可回滚版本时后端返回错误，由面板就地渲染。 */
  rollback: () => call<AssetsState>('launcher_assets_rollback'),
};

/* --------------------------- 本地运行时包（签名归档） --------------------------- */

export const localRuntime = {
  /** 已安装运行时摘要（id/版本/大小/来源/可用性）。 */
  list: () => call<InstalledRuntime[]>('launcher_runtime_list'),
  /** 原生对话框选本地签名运行时包并在同一命令内安装；玩家取消选择时返回 null。 */
  install: () => call<InstalledRuntime | null>('launcher_runtime_install'),
  /** 卸载指定版本；id/版本在 Rust 侧过形状闸，不接受任意路径。 */
  remove: (runtimeId: string, version: string) =>
    call<void>('launcher_runtime_remove', { runtimeId, version }),
  /** 已登记的运行时信任公钥。 */
  keys: () => call<TrustedRuntimeKey[]>('launcher_runtime_keys'),
  /** 登记一次公钥（64 hex）；重复添加幂等返回已存在记录。 */
  addKey: (publicKey: string) =>
    call<TrustedRuntimeKey>('launcher_runtime_add_key', { publicKey }),
};

/* -------------------------------- 进程 -------------------------------- */

export const process = {
  list: () => call<ProcessStatus[]>('launcher_process_list'),
  status: (instanceId: string) => call<ProcessStatus>('launcher_process_status', { instanceId }),
  start: (instanceId: string) => call<ProcessStatus>('launcher_start', { instanceId }),
  stop: (instanceId: string) => call<ProcessStatus>('launcher_stop', { instanceId }),
  /** 玩家确认过「游戏还在跑也要关」：放行关窗并退出宿主。 */
  close: () => call<void>('launcher_app_close'),
  /** 首帧已经画好，可以亮窗口了（宿主侧另有 1 秒兜底）。 */
  ready: () => call<void>('launcher_app_show'),
};

/* --------------------------------- 任务 --------------------------------- */

export const tasks = {
  list: () => call<TaskDto[]>('launcher_task_list'),
  cancel: (taskId: string) => call<void>('launcher_task_cancel', { taskId }),
  /** 失败/取消的安装按**当时**的意图原样重来，返回新任务（旧的那条留在历史里）。 */
  retry: (taskId: string) => call<TaskDto>('launcher_task_retry', { taskId }),
  clearFinished: () => call<void>('launcher_task_clear_finished'),
  /** 摘掉一条终态任务（单行关闭）；运行中的任务后端拒绝。 */
  dismiss: (taskId: string) => call<void>('launcher_task_dismiss', { taskId }),
};

/* -------------------------------- 内容包 -------------------------------- */

export const content = {
  list: (instanceId: string) =>
    call<InstalledContent[]>('launcher_content_list', { instanceId }),
  plan: (instanceId: string, archivePath: string) =>
    call<ContentPlan>('launcher_content_plan', { instanceId, archivePath }),
  apply: (planId: string, resolutions?: { rootId: string; path: string; action: string }[]) =>
    call<TaskDto>('launcher_content_apply', { planId, resolutions }),
  uninstall: (instanceId: string, packId: string, files?: FileRef[]) =>
    call<TaskDto>('launcher_content_uninstall', { instanceId, packId, files }),
  setEnabled: (instanceId: string, packId: string, enabled: boolean) =>
    call<TaskDto>('launcher_content_set_enabled', { instanceId, packId, enabled }),
  setOrder: (instanceId: string, packIds: string[]) =>
    call<void>('launcher_content_set_order', { instanceId, packIds }),
  diagnose: (instanceId: string) => call<Diagnosis>('launcher_content_diagnose', { instanceId }),
};

/* --------------------------------- 存档 --------------------------------- */

export const saves = {
  list: (instanceId: string, offset = 0, limit = 200) =>
    call<SaveListing>('launcher_save_list', { instanceId, offset, limit }),
  backups: (instanceId: string) => call<SaveBackup[]>('launcher_save_backups', { instanceId }),
  adoptSource: (instanceId: string) =>
    call<SourceAdopt>('launcher_save_adopt_source', { instanceId }),
  backup: (instanceId: string, label?: string) =>
    call<TaskDto>('launcher_save_backup', { instanceId, req: { label, reason: 'manual' } }),
  restore: (instanceId: string, backupId: string) =>
    call<TaskDto>('launcher_save_restore', {
      instanceId,
      backupId,
      opts: { backupCurrent: true },
    }),
  deleteBackup: (instanceId: string, backupId: string) =>
    call<void>('launcher_save_delete_backup', { instanceId, backupId }),
  planImport: (instanceId: string, archivePath: string) =>
    call<SaveImportPlan>('launcher_save_import', { instanceId, archivePath }),
  applyImport: (planId: string) => call<TaskDto>('launcher_save_apply_import', { planId }),
  export: (instanceId: string) =>
    call<string | null>('launcher_save_export', { instanceId, req: {} }),
};

/* --------------------------------- 日志 --------------------------------- */

export const logs = {
  sessions: (instanceId: string) =>
    call<LogSession[]>('launcher_log_sessions', { instanceId }),
  /** 每流一次只拉 64 KB 原文：两条流 base64 合计约 171 KB，留在单次 IPC 预算里。 */
  tail: (instanceId: string, sessionId?: string, maxBytes = 64 * 1024) =>
    call<LogPage>('launcher_log_tail', {
      instanceId,
      query: { sessionId, maxBytes },
    }),
  game: (instanceId: string) => call<GameLog | null>('launcher_log_game', { instanceId }),
  read: (sessionId: string, maxBytes = 256 * 1024) =>
    call<LogPage>('launcher_log_read', { sessionId, query: { maxBytes } }),
  export: (instanceId: string, sessionId?: string) =>
    call<string | null>('launcher_log_export', {
      instanceId,
      sessionId,
      includeDiagnostics: false,
    }),
};

/* ------------------------------- 口上资源 ------------------------------- */

export const koujou = {
  list: (instanceId: string, force = false) =>
    call<KoujouCatalog>('launcher_koujou_list', { instanceId, force }),
  /** 按所选链接序号（按列表顺序回退，≤8、去重）启动口上资源下载安装任务。 */
  install: (instanceId: string, resourceId: string, linkIndices: number[]) =>
    call<TaskDto>('launcher_koujou_install', { instanceId, resourceId, linkIndices }),
  /** 手动安装：只下载并解压到实例手动安装目录，不改动游戏文件。 */
  manual: (instanceId: string, resourceId: string, linkIndices: number[]) =>
    call<TaskDto>('launcher_koujou_manual', { instanceId, resourceId, linkIndices }),
  /** 打开该资源的手动安装目录。 */
  openManual: (instanceId: string, resourceId: string) =>
    call<void>('launcher_koujou_open_manual', { instanceId, resourceId }),
  /** 反馈快照 + 本机覆盖层；只在口上面板展开/进详情时懒加载，失败不影响目录。 */
  feedbackLoad: (instanceId: string, force = false) =>
    call<KoujouFeedbackLoadDto>('launcher_koujou_feedback_load', { instanceId, force }),
  /** 整组覆盖该目标的本机标签选择；后端先写本地排队，不因网络失败阻塞点击。 */
  feedbackSetTags: (instanceId: string, targetKey: string, tagIds: string[]) =>
    call<KoujouFeedbackTargetState>('launcher_koujou_feedback_set_tags', {
      instanceId,
      targetKey,
      tagIds,
    }),
  /** 新增本机自定义标签；返回注入自定义标签后的完整词表。 */
  feedbackAddCustomTag: (instanceId: string, label: string) =>
    call<KoujouFeedbackSchema>('launcher_koujou_feedback_add_custom_tag', {
      instanceId,
      label,
    }),
  /** 删除本机自定义标签；返回更新后的完整词表。 */
  feedbackDeleteCustomTag: (instanceId: string, tagId: string) =>
    call<KoujouFeedbackSchema>('launcher_koujou_feedback_delete_custom_tag', {
      instanceId,
      tagId,
    }),
  /** 提交评价；clientReviewId 为客户端 UUID，重试同 id 幂等。 */
  feedbackSubmitReview: (
    instanceId: string,
    targetKey: string,
    body: string,
    clientReviewId?: string,
  ) =>
    call<KoujouFeedbackLocalReview>('launcher_koujou_feedback_submit_review', {
      instanceId,
      targetKey,
      body,
      clientReviewId,
    }),
  feedbackEditReview: (instanceId: string, reviewId: string, body: string) =>
    call<KoujouFeedbackLocalReview>('launcher_koujou_feedback_edit_review', {
      instanceId,
      reviewId,
      body,
    }),
  feedbackDeleteReview: (instanceId: string, reviewId: string) =>
    call<KoujouFeedbackLocalReview>('launcher_koujou_feedback_delete_review', {
      instanceId,
      reviewId,
    }),
  feedbackReportReview: (instanceId: string, reviewId: string, reason: string) =>
    call<{ reported: boolean }>('launcher_koujou_feedback_report_review', {
      instanceId,
      reviewId,
      reason,
    }),
};


/* --------------------------------- 目录 --------------------------------- */

export const pick = {
  sourceRoot: (title: string) =>
    call<string | null>('launcher_pick_source_root', { title }),
  archive: (title: string) => call<string | null>('launcher_pick_archive', { title }),
  writeRoot: (instanceId: string, rootId: string) =>
    call<string | null>('launcher_pick_write_root', { instanceId, rootId }),
};

export const external = {
  /** 系统默认浏览器打开 http/https 外部链接（由宿主校验 scheme）。 */
  open: (url: string) => call<void>('launcher_open_external', { url }),
};

export const games = {
  probe: (dir: string) => call<CandidateExecutable[]>('launcher_game_probe', { dir }),
  define: (gameId: string) => call<GameDefinition>('launcher_game_define', { gameId }),
};

export const catalog = {
  touhou: (force = false) => call<CatalogPage>('launcher_catalog_touhou', { force }),
  /** `channel = 'dev'` 时宿主现场取开发分支 HEAD，并把代码包钉到那颗 commit。 */
  install: (
    entryId: string,
    request: CreateInstanceRequest,
    profile: LaunchProfile,
    channel: 'stable' | 'dev' = 'stable',
  ) => call<TaskDto>('launcher_catalog_install', { entryId, request, profile, channel }),
  /** 这个实例相对清单是不是最新。默认用缓存清单，`force` 才联网。 */
  checkUpdate: (instanceId: string, force = false) =>
    call<UpdateCheckDto>('launcher_instance_check_update', { instanceId, force }),
  /** 批量检查全部实例：后台任务（kind `instanceCheckAll`），逐实例结果走事件。 */
  checkAllUpdates: (force = false) =>
    call<TaskDto>('launcher_instance_check_all', { force }),
  /** 玩家手动指定来源：清单条目 id 或 http(s) 链接，写入 `confidence = manual`。 */
  setOrigin: (instanceId: string, source: string) =>
    call<OriginDto>('launcher_instance_set_origin', { instanceId, source }),
};

export const changelog = {
  /** 哪些条目有更新汇报（一次拿全，界面据此决定是否显示入口）。 */
  sources: () => call<string[]>('launcher_changelog_sources'),
  /** 一页更新汇报；给了 `instanceId` 就会带上「已装的 commit」算落后几条。 */
  entry: (entryId: string, instanceId?: string, force = false) =>
    call<Changelog>('launcher_changelog_entry', { entryId, instanceId, force }),
};

/* -------------------------------- 数据目录 ------------------------------- */

export const storage = {
  /** 首屏元数据：O(1)，不扫盘；根路径/标记/恢复结论。 */
  meta: () => call<StorageMeta>('launcher_storage_meta'),
  /** 全树盘点：显式动作（点开占用 / 清理后刷新）才调用。 */
  state: () => call<StorageState>('launcher_storage_state'),
  clean: () => call<StorageClean>('launcher_storage_clean'),
  /** 原生目录对话框在命令内部；返回 null = 用户取消，否则是已入队的迁移任务。 */
  migrate: () => call<TaskDto | null>('launcher_storage_migrate'),
};

/* --------------------------------- 工坊 --------------------------------- */

export const workshop = {
  sources: () => call<WorkshopSource[]>('launcher_workshop_sources'),
  addSource: (input: {
    id: string;
    name: string;
    kind: string;
    location: string;
    publicKey: string;
  }) => call<WorkshopSource>('launcher_workshop_source_add', input),
  removeSource: (id: string) =>
    call<void>('launcher_workshop_source_remove', { id }),
  sync: (sourceId: string) =>
    call<WorkshopIndex>('launcher_workshop_sync', { sourceId }),
  search: (
    sourceId: string,
    query: string,
    options: { gameId?: string; kind?: string; limit?: number } = {},
  ) =>
    call<WorkshopPackage[]>('launcher_workshop_search', {
      sourceId,
      query,
      gameId: options.gameId,
      kind: options.kind,
      limit: options.limit,
    }),
  pkg: (sourceId: string, packageId: string, version?: string) =>
    call<WorkshopPackage>('launcher_workshop_package', {
      sourceId,
      packageId,
      version,
    }),
  install: (instanceId: string, sourceId: string, packageIds: string[]) =>
    call<TaskDto>('launcher_workshop_install', { instanceId, sourceId, packageIds }),
  uninstall: (instanceId: string, packageId: string) =>
    call<TaskDto>('launcher_workshop_uninstall', { instanceId, packageId }),
  updates: (instanceId: string, sourceId: string) =>
    call<WorkshopUpdate[]>('launcher_workshop_updates', { instanceId, sourceId }),
  lock: (instanceId: string) =>
    call<WorkshopLock | null>('launcher_workshop_lock', { instanceId }),
};

/* ------------------------------ 窗口外框 ------------------------------ */

export const frame = {
  state: () => call<WindowState>('launcher_window_state'),
  /** 动作本身回目标形态（Win32 异步生效，回读会拿到旧值）。 */
  act: (action: WindowAction) => call<WindowState>('launcher_window_action', { action }),
  /**
   * 起一段最小化动画：宿主抓一张窗口位图、算好几何后返回 `null` 表示"没接管"
   * （抓图失败 / 上一段还没收尾），调用方补一次 `act('minimize')` 走系统最小化。
   */
  genieArm: () => call<GenieMeta | null>('launcher_genie_arm'),
  /** 播动画：**整段在宿主里跑**，播到 94% 宿主自己把窗口最小化。
   *
   * 只有 `skipped` 才表示没接管，调用方补一次普通最小化；`handled` 是全屏态
   * （宿主已直接最小化），`played` 是动画在播 —— 这两种都不能再补。
   * 位图从不离开进程：实测把它递给渲染器要 224 ms（15 MB / 60 MB·s⁻¹），
   * 而绘制只要 0.2 ms/帧 —— 渲染器不参与，那 224 ms 就不存在。
   */
  genieMinimize: () => call<GenieOutcome>('launcher_genie_minimize'),
  /** 放弃预抓与闸（按下之后又拖走时用），不动窗口。 */
  genieAbandon: () => call<void>('launcher_genie_abandon'),
};

/* ------------------------------ 关于页数据 ------------------------------ */

export const about = {
  /** 项目仓库当前 Star 数。只读远端页面，失败由调用方静默降级，不弹错误。 */
  stars: () => call<RepoStars>('launcher_repo_stars'),
};

/* ------------------------------ 宿主能力 ------------------------------ */

/** 宿主能力位：一次取回、进程内缓存，不做轮询（能力位在一次会话里不会变）。 */
export const platformApi = {
  caps: () => call<PlatformCaps>('launcher_platform_caps'),
};
