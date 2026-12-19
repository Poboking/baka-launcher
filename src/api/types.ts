/**
 * 宿主命令面的 DTO 形状（`src-tauri/src/host/commands`）。
 *
 * 只描述前端真正读到的字段；后端多给的字段不在这里重复声明，避免两边各写一份"全集"。
 */

export interface LauncherError {
  code?: string;
  message?: string;
  detail?: string;
}

export interface StoredExecutable {
  relativePath: string;
  args: string[];
  env: Record<string, string>;
  windowMode: string;
  sha256?: string | null;
}

export interface RuntimeRef {
  id: string;
  version: string;
  channel: string;
}

export interface RootSpec {
  id: string;
  label?: string;
  relativePath?: string;
  accepts?: string[];
  format?: string;
  writableInShared?: boolean;
}

/** `launcher_game_define`：宿主内嵌的游戏定义（前端不再写死目录布局）。 */
export interface GameDefinition {
  id: string;
  name: string;
  runtimeId: string;
  saveRoots: Required<RootSpec>[];
  contentRoots: Required<RootSpec>[];
  executables: { id: string; file: string; arch: string | null; recommended: boolean }[];
  catalogEntryId: string | null;
  /** 安装期封套前缀（EraUma = `game`）；`null` = 解包根就是游戏根。 */
  installPrefix: string | null;
  /** 可执行体由运行时包提供，安装后不写 exe 到游戏根。 */
  executableFromRuntime: boolean;
  /** 运行时钉死版本；`null` = 不钉。 */
  runtimeVersion: string | null;
}

export interface StoredInstance {
  id: string;
  name: string;
  adapterId: string;
  gameId: string;
  createdAt: string;
  updatedAt: string;
  sourceRoot: string | null;
  isolation: string;
  state: string;
  baseId: string | null;
  overlayMode: string;
  executable: StoredExecutable;
  runtime: RuntimeRef | null;
  saveRoots: RootSpec[];
  contentRoots: RootSpec[];
  launchCount: number;
  lastLaunchedAt: string | null;
  lastExit: { reason: string; endedAt: string; exitCode: number | null } | null;
  notes: string | null;
}

export interface InstanceDto extends StoredInstance {
  instanceRoot: string;
  gameRoot: string;
}

/** 列表/快照摘要：卡片、英雄区与任务名查找所需小字段；完整实例走 launcher_instance_get。 */
export interface InstanceSummary {
  id: string;
  name: string;
  adapterId: string;
  gameId: string;
  state: string;
  isolation: string;
  overlayMode: string;
  sourceRoot: string | null;
  baseId: string | null;
  launchCount: number;
  lastLaunchedAt: string | null;
  lastExit: StoredInstance['lastExit'];
  createdAt: string;
  updatedAt: string;
  gameRoot: string;
  runtime: RuntimeRef | null;
  executableRelativePath: string;
}

export interface ProcessStatus {
  instanceId: string;
  state: string;
  pid: number | null;
  sessionId: string | null;
  startedAt: string | null;
  elapsedMs: number;
  exitCode: number | null;
  exitReason: string | null;
  lastError: LauncherError | null;
}

export interface TaskProgress {
  done: number;
  total: number;
  unit: string;
  message: string;
  messageKey: string;
}

/**
 * 任务里存着的**安装意图**。界面只看有没有它：有这一格，这条失败任务就能原样重来。
 * 重放的参数在宿主手里，前端不读、也不重算。
 */
export interface TaskIntent {
  kind: string;
  entryId: string;
  /** 条目名。安装任务的 `instanceId` 是空的，行标题上的游戏名就靠它。 */
  label: string;
}

/** 口上资源安装的重放意图：实例 + 资源 + 所选链接序号（按列表顺序回退）。 */
export interface KoujouInstallIntent {
  resourceId: string;
  linkIndices: number[];
  /** 资源名，任务行标题靠它。 */
  label: string;
}

export interface TaskDto {
  id: string;
  kind: string;
  instanceId: string | null;
  state: string;
  progress: TaskProgress | null;
  createdAt: string;
  startedAt: string | null;
  endedAt: string | null;
  error: LauncherError | null;
  cancellable: boolean;
  /**
   * 终态回执。成功时是任务自己的报告；工坊多包安装半途失败时带
   * `installed`（装好的）与 `failed`（卡住的），见 `partialInstall`。
   */
  result?: unknown;
  /** 只有能原样重放的任务才有（今天只有在线安装）；旧账本读进来是 undefined。 */
  intent?: TaskIntent | null;
  /** 口上资源安装的重放意图；与 intent 互斥，旧任务记录缺省为 null。 */
  koujouIntent?: KoujouInstallIntent | null;
}

/** `launcher_snapshot`：一次拿全库/进程/任务；`seq` 是之后事件的水位。 */
export interface LauncherSnapshot {
  seq: number;
  instances: InstanceSummary[];
  processes: ProcessStatus[];
  tasks: TaskDto[];
}

export interface CandidateExecutable {
  id: string;
  relativePath: string;
  arch: string | null;
  recommended: boolean;
}

export interface CatalogEntry {
  id: string;
  name: string;
  version: string | null;
  author: string | null;
  description: string;
  fileName: string | null;
  size: string | null;
  updatedAt: string | null;
  downloadUrl: string | null;
  sha1: string | null;
  commitUrl: string | null;
  /** 多部件条目（代码 + 素材分仓）：空或缺省 = 只有 `downloadUrl` 一个包。 */
  parts?: CatalogPart[];
  /** 来源列表（网盘/MEGA/直链）：按顺序尝试，同 `into` 的互为备选。 */
  sources?: CatalogSource[];
  /** 对应游戏定义 id；缺省 = `eratw`。 */
  gameId?: string | null;
  /** 打印文本的语言；null/缺省 = 没探到足够样品，不标。 */
  lang?: CatalogLang | null;
  /** 开发通道；null/缺省 = 这个条目没有独立开发分支，界面不提供「抢先体验」。 */
  dev?: DevChannel | null;
  /** 健康标签；目前只有 `dead`（上游删了包）。缺省 = 正常，老缓存不带这个字段。 */
  flags?: EntryFlag[];
  /** 失效原因（HTTP 状态 + 地址），只用于提示。 */
  deadReason?: string | null;
}

/** 条目健康标签：`dead` = 下载地址已不存在（404 / 410），重试不会成功。 */
export type EntryFlag = 'dead';

/**
 * 条目的开发通道：跟着仓库的开发分支出新版本。
 *
 * `headSha` 是清单刷新那一刻的 HEAD（列表上显示日期用）；真正安装时宿主会重新取一次，
 * 所以界面上写的日期只是「上次看到」，不是承诺。
 */
export interface DevChannel {
  provider: string;
  repo: string;
  branch: string;
  headSha: string | null;
  headDay: string | null;
}

/** 汉化三档按「日文残留在多少行」分，其余是原语种。 */
export type CatalogLang = 'zhFull' | 'zhMost' | 'zhSome' | 'ja' | 'en' | 'ko';

export interface CatalogPart {
  url: string;
  sha1: string | null;
  /** 解到游戏根的哪个子目录；`null` = 游戏根（代码包）。 */
  into: string | null;
  label: string | null;
}

export interface CatalogSource {
  schemaVersion: number;
  id: string;
  kind: 'http' | 'netdisk' | 'mega';
  provider: string;
  url: string;
  passcode?: string | null;
  fileId?: string | null;
  sha1?: string | null;
  into?: string | null;
  label?: string | null;
  size?: number | null;
}

/** 设置页「网盘」卡：每个登录网盘的状态 + 助手可用性。 */
export interface SourceProviderStatus {
  id: string;
  status: string;
}

export interface SourceHelperStatus {
  id: string;
  available: boolean;
  version: string | null;
  /** 宿主要求的版本；旧版助手 state=outdated、available=false。旧宿主/mock 可缺省。 */
  requiredVersion?: string | null;
  /** ready / missing / outdated；旧宿主可缺省，前端按 available 兜底。 */
  state?: 'ready' | 'missing' | 'outdated' | string;
}

/** 安装前助手门控里的单个助手需求（`launcher_source_helper_requirements`）。 */
export interface HelperRequirement {
  id: string;
  requiredVersion: string;
  installedVersion: string | null;
  /** ready / missing / outdated。 */
  state: 'ready' | 'missing' | 'outdated' | string;
  ready: boolean;
}

/** 来源/条目的助手门控结论。弹窗条件严格是 `needsInstall === true`。 */
export interface HelperRequirements {
  /** 该来源是否依赖外部助手（直链/蓝奏恒 false）。 */
  requiresHelper: boolean;
  /** 是否必须弹窗：需要助手且至少一个未就绪。 */
  needsInstall: boolean;
  requirements: HelperRequirement[];
}

/** `launcher_source_helpers_state` / `baka:helper-download`：单个来源助手的下载状态。 */
export interface HelperDownload {
  id: string;
  state: 'idle' | 'downloading' | 'done' | 'failed' | 'cancelled';
  done: number;
  total: number;
  error?: LauncherError | null;
}

export interface SourceStatus {
  providers: SourceProviderStatus[];
  helpers: SourceHelperStatus[];
}

export interface CatalogPage {
  source: string;
  series: string;
  fetchedAt: string;
  etag: string | null;
  entries: CatalogEntry[];
  warnings: string[];
  /** 清单来源版本，用来让旧缓存失效。 */
  revision: number;
  /** 本次读取来自内置种子 / 本地缓存 / 远端快照。 */
  origin?: 'bundled' | 'cache' | 'remote';
  /** 是否在后台继续刷新。 */
  stale?: boolean;
}

export interface BaseVersion {
  id: string;
  version: string;
  createdAt: string;
  identity: string;
  current: boolean;
  usedBy: number;
  /** `stable` / `dev`。 */
  channel?: 'stable' | 'dev';
  /** 装的时候钉住的 commit；界面显示前 8 位。 */
  sha?: string | null;
}

/** 一条改动（`kind` 是稳定码，文案在 copy）。 */
export interface ChangelogItem {
  sha: string;
  short: string;
  kind: 'feature' | 'fix' | 'polish' | 'other';
  scope: string | null;
  text: string;
  day: string;
  url: string;
  /** 维护性提交：不进列表，只计数。 */
  meta: boolean;
}

/** 一页仓库更新汇报。 */
export interface Changelog {
  schemaVersion: number;
  entryId: string;
  entryName: string | null;
  provider: string;
  repo: string;
  branch: string;
  sourceUrl: string;
  headSha: string | null;
  headDay: string | null;
  /** 这个实例装的是哪颗 commit；null = 没装过 / 来源记录里没有 commit。 */
  installedSha: string | null;
  /** 这颗 commit 来自哪条渠道；发布版与开发分支不是同一条线，不能跨分支算落后。 */
  installedChannel: 'stable' | 'dev' | null;
  /** 已装 commit 之后的新提交条数。 */
  behind: number;
  /** 已装 commit 不在最近这批里，`behind` 只是下限。 */
  truncated: boolean;
  /** 被折叠的维护性提交条数。 */
  muted: number;
  items: ChangelogItem[];
  fetchedAt: string;
}

export interface RestorePoint {
  id: string;
  kind: string;
  label: string;
  createdAt: string;
  state: string;
}

export interface Finding {
  kind: 'missing' | 'size_changed' | 'hash_changed' | 'extra' | string;
  path: string;
  expected: string | null;
  actual: string | null;
}

export interface VerifyResult {
  ok: boolean;
  identity: string;
  recordedIdentity: string;
  identityMatches: boolean;
  checkedAt: string;
  findings: Finding[];
}

export interface Inspection {
  instance: InstanceDto;
  executable: {
    absolutePath: string;
    exists: boolean;
    sha256: string | null;
    trusted: boolean;
    changedSinceTrust: boolean;
  };
  runtime: {
    required: RuntimeRef | null;
    resolved: unknown;
    capabilities: {
      nativeMods: boolean;
      sidecarSaves: boolean;
      displayList: boolean;
      compiledCache: boolean;
    } | null;
  };
  paths: {
    instanceRoot: string;
    gameRoot: string;
    saveRoots: string[];
    logDir: string;
    backupDir: string;
  };
  warnings: string[];
}

export interface DiskUsage {
  bytes: number;
  files: number;
}

/** 数据根盘点：逻辑字节（硬链接会重复计），只用于展示。 */
export interface StorageArea {
  id: string;
  bytes: number;
  files: number;
}

/** 启动时处理掉的上次迁移中断：rolledBack=已自动搬回原根，committed=已切到新根。 */
export interface StorageRecovery {
  kind: 'rolledBack' | 'committed' | string;
  from: string;
  to: string;
  entries: number;
}

export interface StorageState {
  dataRoot: string;
  configRoot: string;
  legacy: boolean;
  chosenByUser: boolean;
  onSystemDrive: boolean;
  totalBytes: number;
  totalFiles: number;
  areas: StorageArea[];
  recovery?: StorageRecovery | null;
}

/** 首屏存储条元数据：不含占用字节，占用统计由玩家显式触发。 */
export interface StorageMeta {
  dataRoot: string;
  configRoot: string;
  legacy: boolean;
  chosenByUser: boolean;
  onSystemDrive: boolean;
  recovery?: StorageRecovery | null;
}

/** 清理回执的一条：删掉了什么（相对数据根的名字）、多大。 */
export interface StorageCleanEntry {
  kind: 'orphan' | 'transaction' | 'staging' | string;
  name: string;
  bytes: number;
  files: number;
}

export interface StorageClean {
  bytes: number;
  files: number;
  orphans: number;
  snapshots: number;
  staging: number;
  entries: StorageCleanEntry[];
}

export interface PackManifest {
  schemaVersion: number;
  id: string;
  name: string;
  version: string;
  kind: string;
  gameId: string;
  files: { rootId: string; path: string; sha256: string; size: number }[];
  loadOrder: number;
  requires?: { id: string; version: string }[] | null;
  conflicts?: string[] | null;
  author?: string | null;
  license?: string | null;
}

export interface FileRef {
  rootId: string;
  path: string;
}

export interface Conflict {
  rootId: string;
  path: string;
  kind: string;
  existingPackId: string | null;
  existingPath: string | null;
  resolution: string;
}

export interface ContentPlan {
  planId: string;
  manifest: PackManifest;
  targets: { rootId: string; relativePath: string }[];
  additions: FileRef[];
  overwrites: FileRef[];
  merges: FileRef[];
  conflicts: Conflict[];
  missingRequirements: string[];
  warnings: string[];
  expiresAt: string;
}

export interface InstalledContent {
  manifest: PackManifest;
  enabled: boolean;
  order: number;
  installedAt: string;
  /** 列表接口恒为空数组；明细以 fileCount/totalBytes 汇总，卸载由后端按归属表处理。 */
  ownedFiles: FileRef[];
  status: string;
  issueCount: number;
  /** 列表摘要：包内文件数。 */
  fileCount: number;
  /** 列表摘要：manifest 声明文件总字节。 */
  totalBytes: number;
}

export interface ContentIssue {
  packId: string;
  code: string;
  path?: string | null;
  message: string;
}

export interface Diagnosis {
  instanceId: string;
  issues: ContentIssue[];
}

export interface SaveEntry {
  path: string;
  rootId: string;
  name: string;
  bytes: number;
  mtimeMs: number;
}

export interface SaveRootState {
  rootId: string;
  approved: boolean;
  exists: boolean;
}

export interface SaveListing {
  entries: SaveEntry[];
  roots: SaveRootState[];
  warnings: string[];
  /** 源目录里还躺着的存档数；0 表示没有可取回的，UI 不显示这个动作。 */
  sourcePending: number;
  /** 分页前全部条目数。 */
  total: number;
  offset: number;
  limit: number;
  hasMore: boolean;
  /** 分页前全部条目字节和。 */
  totalBytes: number;
}

export interface SourceAdopt {
  adopted: number;
  skipped: number;
  backupId: string | null;
}

export interface SaveBackup {
  id: string;
  instanceId: string;
  createdAt: string;
  label: string;
  bytes: number;
  entryCount: number;
  reason: string;
}

export interface SaveImportPlan {
  planId: string;
  backupId: string;
  overwrites: string[];
  warnings: string[];
  entryCount: number;
  totalBytes: number;
  expiresAt: string;
}

export interface LogSession {
  id: string;
  instanceId: string;
  startedAt: string;
  endedAt: string | null;
  exitCode: number | null;
  stdoutBytes: number;
  stderrBytes: number;
}

/** 一个口上/补丁发布帖里的网盘链接；提取码已拼在 URL 或单独列出。 */
export interface KoujouLink {
  provider: string;
  kind: string;
  url: string;
  codes: string[];
  floor?: number | null;
  /** 稳定链接标识（`l` + 12 位 hex），由目录导出写入；旧目录缺省，缺省时隐藏链接反馈入口。 */
  linkId?: string;
  /** 多文件分享里要下载的那个文件 id；缺省时由后端按单文件分享解析。 */
  fileId?: string | null;
}

/** 库页展开面板里的口上/补丁资源条目：一帖一条，只含目录元数据。 */
export interface KoujouResource {
  id: string;
  name: string;
  character: string;
  category: 'kojo' | 'patch' | string;
  author: string;
  platform: string;
  sourceUrl: string;
  /** 新目录的统一摘要字段（旧 `note` 已弃用，后端向旧缓存兼容回退）。 */
  summary: string;
  characters: string[];
  tags: string[];
  status: string;
  version: string;
  updatedAt: string;
  gameType: string;
  gameVersion: string;
  unpackPassword?: string | null;
  links: KoujouLink[];
}

export interface KoujouCatalog {
  supported: boolean;
  resources: KoujouResource[];
  generatedAt: string;
  source: 'bundled' | 'cache' | 'remote' | string;
  stale: boolean;
}

/* ------------------------------ Era 网盘游戏 ------------------------------ */

export interface EraGamesCounts {
  reviewedThreads: number;
  includedThreads: number;
  excludedThreads: number;
  games: number;
  links: number;
  uniqueLinks: number;
}

export interface EraTaxonomyOption {
  value: string;
  label: string;
  description: string;
}

export interface EraTaxonomyTag {
  id: string;
  label: string;
  group: string;
  categories: string[];
  description: string;
}

export interface EraExcludeReason {
  value: string;
  label: string;
  desc: string;
}

export interface EraGamesTaxonomy {
  tags: EraTaxonomyTag[];
  gameIds: EraTaxonomyOption[];
  series: EraTaxonomyOption[];
  langs: EraTaxonomyOption[];
  statuses: EraTaxonomyOption[];
  linkKinds: string[];
  excludeReasons: EraExcludeReason[];
}

/** 爬虫收录的网盘游戏条目（47 款 / 106 条链接）；与口上目录独立读取与缓存。 */
export interface EraGame {
  id: string;
  tid: number;
  forum: string;
  name: string;
  version: string;
  author: string;
  summary: string;
  description: string;
  tags: string[];
  gameId: string;
  series: string;
  lang: string;
  status: string;
  updatedAt: string;
  sourceUrl: string;
  unpackPassword?: string | null;
  links: KoujouLink[];
}

export interface EraGamesCatalog {
  supported: boolean;
  games: EraGame[];
  generatedAt: string;
  source: 'bundled' | 'cache' | 'remote' | string;
  stale: boolean;
  counts: EraGamesCounts;
  taxonomy: EraGamesTaxonomy;
}

/* ------------------------------ 口上反馈（P9-4） ------------------------------ */

/** 反馈词表标签定义；`mode` 决定同组内单选/多选样式，`retired` 下线后不再渲染。 */
export interface KoujouFeedbackTagDef {
  id: string;
  label: string;
  group: string;
  mode: 'single' | 'multi';
  retired?: boolean;
}

export interface KoujouFeedbackCategory {
  id: string;
  label: string;
  tags: KoujouFeedbackTagDef[];
}

/** 词表目标映射：`prefix` 命中目标键前缀（`kojo:` / `patch:` / `link:`），决定类目。 */
export interface KoujouFeedbackTargetDef {
  id: string;
  category: string;
  prefix: string;
}

export interface KoujouFeedbackSchema {
  schemaVersion: number;
  vocabVersion: number;
  categories: KoujouFeedbackCategory[];
  targets: KoujouFeedbackTargetDef[];
}

export interface KoujouFeedbackTagCount {
  id: string;
  n: number;
}

/** 远端已公开评价（快照最多 5 条）；正文只按纯文本渲染。 */
export interface KoujouFeedbackReview {
  id: string;
  body: string;
  createdAt: number;
}

export type KoujouFeedbackLocalReviewStatus = 'pending' | 'published' | 'failed' | 'deleted';

/** 本机评价：待审核 / 已公开 / 提交失败 / 已删除。 */
export interface KoujouFeedbackLocalReview {
  id: string;
  targetKey: string;
  body: string;
  status: KoujouFeedbackLocalReviewStatus;
  createdAt: number;
  updatedAt: number;
  failCount: number;
}

/** 单个目标（资源或链接）的合并状态：远端计数/公开评价 + 本机选中/本机评价。 */
export interface KoujouFeedbackTargetState {
  targetKey: string;
  selectedTagIds: string[];
  tags: KoujouFeedbackTagCount[];
  reviewTotal: number;
  reviews: KoujouFeedbackReview[];
  localReviews: KoujouFeedbackLocalReview[];
}

/** `launcher_koujou_feedback_load`：反馈快照 + 本机覆盖层，与目录读取解耦。 */
export interface KoujouFeedbackLoadDto {
  supported: boolean;
  enabled: boolean;
  schema: KoujouFeedbackSchema | null;
  generatedAt: string | null;
  cachedAt: number | null;
  stale: boolean;
  targets: KoujouFeedbackTargetState[];
  pendingCount: number;
}

export interface LogChunk {
  stream: string;
  ts: number;
  /** 宿主已解码的文本（编码顺序：实例声明 → 严格 UTF-8 → GB18030）。 */
  text: string;
  truncated: boolean;
}

export interface LogPage {
  session: LogSession;
  chunks: LogChunk[];
  truncated: boolean;
}

/** 游戏自己写在游戏目录里的日志（`emuera.log`），不是会话日志。 */
export interface GameLog {
  name: string;
  bytes: number;
  text: string;
  truncated: boolean;
}

export interface CreateInstanceRequest {
  name: string;
  sourceRoot: string;
  adapterId: string;
  gameId: string;
  candidateId: string;
  isolation: string;
  includeSaves: boolean;
  runtimeId?: string | null;
}

export interface LaunchProfile {
  candidateId: string;
  executable: StoredExecutable;
  cwdRelative: string;
  saveRoots: RootSpec[];
  contentRoots: Required<RootSpec>[];
  warnings: string[];
}

/* -------------------------------- 工坊 -------------------------------- */

/** `launcher_workshop_sources`：一个源 = 一把公钥 + 一个索引地址。 */
export interface WorkshopSource {
  id: string;
  name: string;
  kind: 'dir' | 'https' | 'git';
  location: string;
  publicKey: string;
  addedAt: string;
  lastSyncAt?: string | null;
  packageCount?: number | null;
}

export interface IndexRequirement {
  id: string;
  version: string;
}

/** 索引里的一条包（详情与列表共用这一形状）。 */
export interface WorkshopPackage {
  id: string;
  name: string;
  version: string;
  kind: string;
  gameId: string;
  description: string;
  author?: string | null;
  license?: string | null;
  homepage?: string | null;
  tags: string[];
  capabilities: string[];
  downloadUrl: string;
  sha256: string;
  size: number;
  loadOrder: number;
  requires: IndexRequirement[];
  conflicts: string[];
  updatedAt?: string | null;
}

export interface WorkshopIndex {
  schemaVersion: number;
  source: string;
  generatedAt?: string | null;
  packages: WorkshopPackage[];
}

export interface WorkshopUpdate {
  id: string;
  installedVersion: string;
  availableVersion: string;
  sha256: string;
}

/** `content.lock.json`：装了什么、从哪个源来、谁签的。 */
export interface WorkshopLockPackage {
  id: string;
  version: string;
  sha256: string;
  loadOrder: number;
  enabled: boolean;
  sourceId: string;
  signer: string;
}

export interface WorkshopLock {
  schemaVersion: number;
  instanceId: string;
  resolvedAt: string;
  /** 这次装包用的是哪一版索引（索引的 `generatedAt`）；旧锁没有这一项。 */
  indexGeneratedAt?: string | null;
  packages: WorkshopLockPackage[];
}


/**
 * `launcher_platform_caps`：宿主能力位。
 *
 * 只回答"本机能不能"，不回答"是什么系统"——界面按位隐藏入口，不写平台判断。
 * 缺省全为 false：拿不到就当成不能，不假装成功。
 */
export interface PlatformCaps {
  processLaunch: boolean;
  inprocessHost: boolean;
  hardlink: boolean;
  revealInFolder: boolean;
  nativeDialog: boolean;
  windowGeometry: boolean;
  driveSelection: boolean;
}

/* ------------------------------ 窗口外框 ------------------------------ */

/**
 * 无边框窗口的形态。前端只拿它决定画"最大化"还是"还原"、要不要收起标题栏，
 * 不拿它推断任何业务状态。
 */
export interface WindowState {
  maximized: boolean;
  fullscreen: boolean;
}

export type WindowAction =
  | 'minimize'
  | 'toggle_maximize'
  | 'close'
  | 'toggle_fullscreen'
  | 'drag';

/** 最小化时内容被吸向哪条边。 */
export type GenieEdge = 'top' | 'bottom' | 'left' | 'right';

/**
 * 一段最小化动画的几何。**只给调试回路看**：位图不出宿主进程，前端不参与绘制，
 * 所以这里只有"多大、往哪条边吸"，没有任何像素数据。
 */
export interface GenieMeta {
  /** 位图的物理像素尺寸。 */
  width: number;
  height: number;
  edge: GenieEdge;
}

/**
 * 一次最小化的结论。
 *
 * - `played`  动画由宿主在播，窗口会在 94% 处自己最小化；
 * - `handled` 全屏态不播动画，宿主已经直接最小化了；
 * - `skipped` 没接管，调用方必须补一次普通最小化。
 */
export type GenieOutcome = 'played' | 'handled' | 'skipped';

/* ------------------------------ 显示设置 ------------------------------ */

export interface WindowSize {
  width: number;
  height: number;
}

export type DisplayEngine = 'emuera' | 'era-electron' | 'unsupported';
export type WindowMode = 'custom' | 'adaptive' | 'fullscreen';

export interface WindowLocks {
  width: boolean;
  height: boolean;
  maximize: boolean;
}

/**
 * 一个实例当前生效的显示设置（Emuera 读 `emuera.config`，EraElectron 读 `game/ere.config.json`）。
 *
 * 这些键改坏了不报错，只表现为"字全是方块"或"窗口开到屏幕外"，
 * 所以前端必须拿到读数与判定结果，而不是让玩家自己去找配置文件。
 */
export interface DisplayDto {
  engine: DisplayEngine;
  /** 配置文件在不在。不在时下面全是 null。 */
  configPresent: boolean;
  font: string | null;
  fontSize: number | null;
  lineHeight: number | null;
  window: WindowSize | null;
  /** 配置里的字体本机在不在；null = 拿不到字体表，不判定。 */
  fontInstalled: boolean | null;
  /** 缺字体时会被换成的那个。 */
  fontFallback: string | null;
  /** `font/Saitamaar.ttf` 在不在。 */
  aaFont: boolean;
  /** 窗口超出工作区时会被夹到的尺寸；不越界就是 null。 */
  fittedWindow: WindowSize | null;
  /** 配置里是否启用了启动全屏（Emuera 最大化 / EraElectron autoMax）。 */
  maximized: boolean;
  /** 按当前屏幕工作区算出的自适应窗口尺寸；拿不到屏幕时 null。 */
  adaptiveWindow: WindowSize | null;
  /** 当前配置对应的窗口模式。 */
  windowMode: WindowMode;
  /** 游戏强制配置锁住的窗口键；锁住后写入不会生效。 */
  windowLocks: WindowLocks;
}

/** 一键修复动了哪几样（`font` / `aaFont` / `window`）。 */
export interface DisplayFixDto {
  display: DisplayDto;
  fixed: string[];
}

/* ------------------------------ 检查更新 ------------------------------ */

/**
 * 实例相对清单的版本结论。
 *
 * - `latest`           与清单同一版；
 * - `update_available` 清单上的包变了（commit 或 sha1）；
 * - `unknown`          推不出来（老实例没有来源记录、条目已下架、清单不可用）；
 *                      此时 `reason` 说明为什么，`action` 给出该做什么。
 *
 * `confidence` 区分结论的可靠度：`recorded` 装的时候记过来源、`inferred` 由证据推断、
 * `manual` 玩家自己指定。推断结论必须让玩家看得出来，不能冒充确定结论。
 */
export interface UpdateCheckDto {
  state: 'latest' | 'update_available' | 'unknown';
  entryId: string | null;
  entryName: string | null;
  installedAt: string | null;
  latestUpdatedAt: string | null;
  confidence: 'recorded' | 'inferred' | 'manual' | null;
  inferred: boolean;
  /** 稳定码，不是玩家文案：`no-source-evidence` / `catalog-entry-gone` / ... */
  reason: string | null;
  /** 稳定码：`specify-source` / `refresh-catalog` / `retry-check`。 */
  action: string | null;
  evidence: string[];
}

/**
 * 批量检查事件里的逐实例结论（`baka:launcher-instance-updates` 的 `item` 阶段）。
 * 比单实例 `UpdateCheckDto` 多实例标识、检查时间与失败技术细节。
 */
export interface InstanceUpdateDto {
  instanceId: string;
  instanceName: string;
  state: 'latest' | 'update_available' | 'unknown';
  confidence: 'recorded' | 'inferred' | 'manual' | null;
  inferred: boolean;
  reason: string | null;
  action: string | null;
  entryId: string | null;
  entryName: string | null;
  installedAt: string | null;
  latestUpdatedAt: string | null;
  evidence: string[];
  checkedAt: string;
  error: string | null;
}

/** `baka:launcher-instance-updates` 事件载荷：`item` 逐条推，`done`/`cancelled` 带全量结果。 */
export interface InstanceUpdatesEvent {
  phase: 'item' | 'done' | 'cancelled';
  update?: InstanceUpdateDto;
  checkedAt?: string;
  results?: InstanceUpdateDto[];
}

/** `launcher_instance_set_origin` 回执：玩家手动指定的来源记录（前端只回显，不读指纹）。 */
export interface OriginDto {
  schemaVersion: number;
  entryId: string;
  entryName: string;
  parts: unknown[];
  installedAt: string;
  confidence: string | null;
  sourceUrl: string | null;
  evidence: string[];
  inferredAt: string | null;
  manualAt: string | null;
}

/** `launcher_runtime_pack_state` 回执：内置引擎/字体运行时包的本地状态投影。 */
export interface RuntimePackState {
  /** 当前生效引擎标识（清单 engineDir，版本编码在桶目录名里）。 */
  engineVersion: string;
  /** 当前生效字体标识（清单字体文件名，逗号连接；无字体为空串）。 */
  fontVersion: string;
  /** 有已落盘的远端/覆盖清单且目标引擎桶未就位时为 true。 */
  updateAvailable: boolean;
  /** 可更新到的引擎标识；无更新为 null。 */
  latestEngineVersion: string | null;
  /** 上次成功刷新时间（Unix 毫秒）；0 = 从未。 */
  lastCheckedAt: number;
  /** 是否配置了可用信任锚；false 时界面显示「未配置更新源」。 */
  hasTrustAnchor: boolean;
}

/** `launcher_assets_state` 回执：前端资源（热更包）的本地状态投影。 */
export interface AssetsState {
  /** `embedded`（内嵌 dist）或 `hot`（数据根热更版本）。 */
  source: string;
  /** 本次启动实际加载的版本；内嵌模式为 null。 */
  activeVersion: string | null;
  /** 指针当前指向的版本（下次启动生效）。 */
  currentVersion: string | null;
  /** 上一版（回滚用）。 */
  previousVersion: string | null;
  rollbackAvailable: boolean;
  assetsDir: string;
  /** 已下载待重启生效的版本；null 表示没有待重启更新。 */
  pendingVersion: string | null;
}

/** `launcher_assets_apply` 回执：本地资源包安装结果。 */
export interface InstallReport {
  version: string;
  signer: string;
  files: number;
  bytes: number;
  previousVersion: string | null;
}

/** 运行时能力位，与 Rust `RuntimeCapabilities` 同形；面板只按 available/issues 展示。 */
export interface RuntimeCapabilities {
  nativeMods: boolean;
  sidecarSaves: boolean;
  displayList: boolean;
  compiledCache: boolean;
  inputForwarding: boolean;
  saveWriteSet: boolean;
  nativeWindow: boolean;
}

/** `launcher_runtime_list` 元素：已安装的本地运行时。 */
export interface InstalledRuntime {
  id: string;
  version: string;
  kind: string;
  entry: string;
  capabilities: RuntimeCapabilities;
  path: string;
  /** 入口在且依赖满足才为真；否则 issues 给一句人话。 */
  available: boolean;
  issues: string[];
  installedAt: string;
  /** 安装目录占用字节。 */
  sizeBytes: number;
  /** 签名者公钥 id；旧安装记录为空串。 */
  signer: string;
  /** 来源安装包 SHA-256；旧安装记录为空串。 */
  sourceSha256: string;
}

/** `launcher_runtime_keys` 元素：已登记的运行时信任公钥。 */
export interface TrustedRuntimeKey {
  id: string;
  publicKey: string;
  addedAt: string;
}

/** `launcher_repo_stars`：项目仓库当前 Star 数（关于卡展示字段）。 */
export interface RepoStars {
  count: number;
}
