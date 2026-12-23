/**
 * dev-only 假宿主：浏览器里跑 UI 时顶替 `__TAURI_INTERNALS__.invoke`。
 *
 * 只覆盖界面真正读的命令，形状照 `api/types.ts`；没覆盖的返回 `null` 并 console.warn，
 * 这样"哪块界面还依赖宿主"会当场暴露，而不是白屏。
 *
 * 用法：`node tools/debug.mjs web` 起 vite + 无头 Edge，URL 带 `?mock=1`。
 * 生产构建里 `import.meta.env.DEV` 是字面 false，这段代码整块被摇掉。
 */

import pkg from '../../package.json';
import {
  createKoujouFixtures,
  feedbackSchemaFixture,
  feedbackSnapshotFixture,
} from './koujouMock';
import type {
  DisplayDto,
  KoujouFeedbackLoadDto,
  KoujouFeedbackLocalReview,
  KoujouFeedbackSchema,
  KoujouFeedbackTargetState,
} from '../api/types';

const ISO = '2026-12-09T14:43:00.000Z';

/**
 * 场景：夹具只能证明"正常时长得对"，证明不了"出错时说得对"。
 *
 * 以前「运行中禁用装包」「存档读失败给重试」这些分支只能靠读代码，因为 mock 永远
 * 成功、进程表永远空。所以这里给夹具加一条轨道：`?scene=running` 让宿主报一台正在
 * 跑的游戏，`?scene=fail-reads` 让四个只读命令抛错，`?scene=offline` 让整个宿主离线。
 * 调试工具用 `node tools/debug.mjs scene running` 切，不用手改 URL。
 */
const scene = new URLSearchParams(location.search).get('scene') ?? '';

/**
 * 测试开关（仅 dev mock）：
 * - `?feedbackDelay=ms`：反馈六个命令统一延迟，用于快速连点/乱序回包的竞态验收。
 * - `?scene=fail-feedback-write`：反馈写命令（标签/评价/举报）全部 reject，读命令正常。
 * - `?scene=feedback-disabled`：反馈 load 成功但 enabled=false，验只读降级。
 */
const feedbackDelayMs = Number(new URLSearchParams(location.search).get('feedbackDelay') ?? 0) || 0;
const feedbackWriteCommands = [
  'launcher_koujou_feedback_set_tags',
  'launcher_koujou_feedback_add_custom_tag',
  'launcher_koujou_feedback_delete_custom_tag',
  'launcher_koujou_feedback_submit_review',
  'launcher_koujou_feedback_edit_review',
  'launcher_koujou_feedback_delete_review',
  'launcher_koujou_feedback_report_review',
];
const wait = (ms: number) => new Promise<void>((resolve) => window.setTimeout(resolve, ms));

/** 事件桥（仅 dev mock）：把 @tauri-apps/api/event 的回调存下来，供 `__bakaMock.emit` 模拟服务端事件。 */
const eventCallbacks = new Map<number, (payload: unknown) => void>();
const eventListeners = new Map<string, number>();
let eventCallbackSeq = 0;
function mockTransformCallback(cb: (payload: unknown) => void): number {
  const id = ++eventCallbackSeq;
  eventCallbacks.set(id, cb);
  return id;
}

/** 假宿主内部发事件（任务进度 / 助手下载进度）：走与 `__bakaMock.emit` 同一条回调桥。 */
function emitMockEvent(event: string, payload: unknown): boolean {
  const callbackId = eventListeners.get(event);
  const cb = callbackId != null ? eventCallbacks.get(callbackId) : undefined;
  if (cb) {
    cb({ payload });
    return true;
  }
  return false;
}

/**
 * 窗口形态：`?frame=fullscreen|maximized` 让预览一开始就是那个形态。
 *
 * 没有它，全屏/最大化下的布局（顶栏标题要不要跟内容列对齐、窗口按钮还剩几个）
 * 只能在真机上按 F11 看——而真机全屏是 2560 宽，预览是 1280，看到的根本不是一屏。
 */
const frameParam = new URLSearchParams(location.search).get('frame') ?? '';
let frameState = {
  maximized: frameParam === 'maximized' || frameParam === 'fullscreen',
  fullscreen: frameParam === 'fullscreen',
};

/** 页内可改的失败清单：先 fail 一条、点「重试」前再 ok 回来，能验完整回路。 */
const failing = new Set<string>(
  scene === 'fail-reads'
    ? [
        'launcher_save_list',
        'launcher_content_list',
        'launcher_log_sessions',
        'launcher_workshop_index',
        // 反馈读取失败但口上目录仍成功：验证两条读链路解耦，目录照常展示。
        'launcher_koujou_feedback_load',
      ]
    : scene === 'fail-feedback-write'
      ? feedbackWriteCommands
      : [],
);

const runningProcess = {
  instanceId: '265d8a23',
  state: 'running',
  pid: 21547,
  sessionId: 'sess-1',
  startedAt: new Date(Date.now() - 9 * 60 * 1000).toISOString(),
  elapsedMs: 9 * 60 * 1000,
  exitCode: null,
  exitReason: null,
  lastError: null,
};

const instance = (
  id: string,
  name: string,
  executable: string,
  launchCount: number,
  lastExit: { reason: string; endedAt: string; exitCode: number | null } | null,
  catalogEntryId: string | null = null,
) => ({
  id,
  name,
  adapterId: 'eratw',
  gameId: 'eratw',
  catalogEntryId,
  supportsKoujou: true,
  createdAt: ISO,
  updatedAt: ISO,
  sourceRoot: 'D:\\Game\\eratw\\eratw-sub-modding-eratw4.980-260326-SANYOUSEI(PC)',
  isolation: 'overlay',
  state: 'ready',
  baseId: 'base_dfb',
  overlayMode: 'hardlink',
  executable: {
    relativePath: executable,
    args: [],
    env: {},
    windowMode: 'auto',
    sha256: '0bc9e0145d51',
  },
  runtime: { id: 'emuera', version: '1.824', channel: 'bundled' },
  saveRoots: [{ id: 'saves', label: 'sav', relativePath: 'sav', format: 'emuera' }],
  contentRoots: [{ id: 'game', label: '游戏目录', relativePath: '.', accepts: ['erb', 'csv'] }],
  launchCount,
  lastLaunchedAt: ISO,
  lastExit,
  notes: null,
  instanceRoot: `C:\\Users\\123\\AppData\\Roaming\\dev.poboking.baka\\launcher\\instances\\${id}`,
  gameRoot: `C:\\Users\\123\\AppData\\Roaming\\dev.poboking.baka\\launcher\\instances\\${id}\\overlay`,
});

const instances = [
  instance('265d8a23', 'eraTW', 'Emuera_LazyLoadingV3.0_x64.exe', 9, {
    // 与宿主 ExitReason 的序列化值一致（user / killed / crashed / exited）：
    // mock 写短名会让「前端文案映射」这一层在开发时永远看起来是坏的。
    reason: 'crashed',
    endedAt: ISO,
    exitCode: -1,
  }),
  instance('49dada27', 'eraThe World', 'Emuera1824+v15+EMv8c+EEv17.exe', 0, null, 'eraTheWorld-snake'),
  instance('7c31b0e4', 'eraTW 副本', 'Emuera_LazyLoadingV3.0_x64.exe', 1, {
    reason: 'exited',
    endedAt: ISO,
    exitCode: 0,
  }),
];

const EMUERA_LOG = `# 环境信息
Emuera.NET 1.824+v22+EMv18+EEv53 Lazyloadingv3.0 NAudio x64 NAudio

# 变体
eraThe World【画蛇添足版】0.00

# 日志

如果出现了错误，请根据目录下的报错指导文件进行报错
21547ファイルが確認できデー イニン グテーブルに記録されています
警告Lv1:EXTRA\\KOUJOU.ERB:第1行:函数"@SYSTEM_TITLE"已经被定义过(TITLE.ERB的3行)
@SYSTEM_TITLE
ファイル読み込みが完了しました。経過時間: 8.17秒
Enterキーまたはクリックで進めます
「追加口上」样例
这只是用来验证工坊链路。
函数结尾发生错误:Emuera.NET 1.824+v22+EMv18+EEv53 Lazyloadingv3.0 NAudio x64 NAudio
意料之外的脚本结尾
`;

const session = {
  id: 'sess-1',
  instanceId: '265d8a23',
  startedAt: ISO,
  endedAt: ISO,
  exitCode: -1,
  stdoutBytes: 0,
  stderrBytes: 0,
};

/** 最近 14 天每天的游玩分钟夹具（今天在最后）。 */
const SESSION_MINUTES = [45, 0, 30, 95, 120, 60, 0, 25, 150, 80, 0, 40, 110, 70];

function mockSessions() {
  const now = Date.now();
  const sessions: Array<Record<string, unknown>> = [];
  for (let offset = 13; offset >= 0; offset -= 1) {
    const minutes = SESSION_MINUTES[13 - offset];
    if (!minutes) continue;
    const day = new Date(now);
    day.setHours(0, 0, 0, 0);
    day.setDate(day.getDate() - offset);
    let start: number;
    let end: number;
    if (offset === 0) {
      end = now;
      start = end - minutes * 60000;
    } else {
      end = day.getTime() + 21 * 3600000;
      start = end - minutes * 60000;
    }
    sessions.push({
      id: `sess-mock-${offset}`,
      instanceId: '265d8a23',
      startedAt: new Date(start).toISOString(),
      endedAt: new Date(end).toISOString(),
      exitCode: 0,
      stdoutBytes: 0,
      stderrBytes: 0,
    });
  }
  if (scene === 'running') {
    sessions.push({
      id: 'sess-1',
      instanceId: '265d8a23',
      startedAt: runningProcess.startedAt,
      endedAt: null,
      exitCode: null,
      stdoutBytes: 0,
      stderrBytes: 0,
    });
  }
  return sessions;
}

let koujouResources = createKoujouFixtures();

interface MockFeedbackLocal {
  selectedTagIds: string[];
  reviews: KoujouFeedbackLocalReview[];
}

const feedbackLocal = new Map<string, MockFeedbackLocal>();
const customFeedbackTags: { id: string; label: string }[] = [];

function mockFeedbackSchema(): KoujouFeedbackSchema {
  const custom = customFeedbackTags.map((tag) => ({
    ...tag,
    group: '自定义',
    mode: 'multi' as const,
  }));
  return {
    ...feedbackSchemaFixture,
    categories: feedbackSchemaFixture.categories.map((category) =>
      category.id === 'kojo' || category.id === 'patch'
        ? { ...category, tags: [...category.tags, ...custom] }
        : category,
    ),
  };
}

function feedbackTargetState(targetKey: string): KoujouFeedbackTargetState {
  const snap = feedbackSnapshotFixture.targets[targetKey];
  const local = feedbackLocal.get(targetKey);
  return {
    targetKey,
    selectedTagIds: local?.selectedTagIds ?? [],
    tags: snap?.tags ?? [],
    reviewTotal: snap?.reviewTotal ?? 0,
    reviews: snap?.reviews ?? [],
    localReviews: local?.reviews ?? [],
  };
}

function feedbackLoadDto(instanceId: string): KoujouFeedbackLoadDto {
  if (instanceId !== '265d8a23') {
    return {
      supported: false,
      enabled: false,
      schema: null,
      generatedAt: null,
      cachedAt: null,
      stale: false,
      targets: [],
      pendingCount: 0,
    };
  }
  const keys = new Set([
    ...Object.keys(feedbackSnapshotFixture.targets),
    ...feedbackLocal.keys(),
  ]);
  const targets = [...keys].map(feedbackTargetState);
  const pendingCount = targets.reduce(
    (sum, target) => sum + target.localReviews.filter((review) => review.status === 'pending').length,
    0,
  );
  return {
    supported: true,
    enabled: scene !== 'feedback-disabled',
    schema: mockFeedbackSchema(),
    generatedAt: feedbackSnapshotFixture.generatedAt,
    cachedAt: Date.now(),
    stale: false,
    targets,
    pendingCount,
  };
}

function findLocalReview(reviewId: string): KoujouFeedbackLocalReview | undefined {
  for (const local of feedbackLocal.values()) {
    const found = local.reviews.find((review) => review.id === reviewId);
    if (found) return found;
  }
  return undefined;
}

/** 假宿主：移除任务会同时出现在 `instance_remove` 的返回值和下一次 `task_list` 里，
 *  与真宿主的行为一致（命令返回的快照 + 任务表里的同一条）。 */
let removeTask: Record<string, unknown> | null = null;

type MockTask = Record<string, any>;

/** 运行期动态任务（口上安装 / 在线安装），与静态种子任务一起出现在 task_list。 */
const dynamicTasks: MockTask[] = [];
let taskSeq = 0;

/** 助手内存态：默认 yunx 缺失；helper-required 场景同样缺失，走「安装」主按钮。 */
const mockHelpers: Record<
  string,
  {
    id: string;
    state: 'idle' | 'downloading' | 'done' | 'failed' | 'cancelled';
    available: boolean;
    version: string | null;
    requiredVersion: string;
    done: number;
    total: number;
    error: { code: string; message: string; detail?: string } | null;
  }
> = {
  mega: { id: 'mega', state: 'done', available: true, version: '0.1.0', requiredVersion: '0.1.0', done: 0, total: 0, error: null },
  // koujou-helper-fail：助手起初就绪，任务运行中突然失效，用来验失败后的自动门控与续跑。
  yunx:
    scene === 'koujou-helper-fail'
      ? { id: 'yunx', state: 'done', available: true, version: '1.3.7', requiredVersion: '1.3.8', done: 0, total: 0, error: null }
      : { id: 'yunx', state: 'idle', available: false, version: null, requiredVersion: '1.3.8', done: 0, total: 220_979_058, error: null },
};

function helperDownloadDtos() {
  return Object.values(mockHelpers).map((h) => ({
    id: h.id,
    state: h.state,
    done: h.done,
    total: h.total,
    error: h.error,
  }));
}

function emitHelper(id: string) {
  const dto = helperDownloadDtos().find((item) => item.id === id);
  if (dto) emitMockEvent('baka:helper-download', dto);
}

function startHelperDownload(id: string) {
  const h = mockHelpers[id];
  if (!h || h.state === 'downloading') return;
  if (id === 'mega') {
    h.state = 'done';
    h.available = true;
    h.version = h.requiredVersion;
    h.done = 0;
    h.error = null;
    emitHelper(id);
    return;
  }
  h.state = 'downloading';
  h.done = 0;
  h.error = null;
  emitHelper(id);
  const ratios = [0.25, 0.5, 0.75, 1];
  ratios.forEach((ratio, index) => {
    window.setTimeout(() => {
      if (h.state !== 'downloading') return;
      h.done = Math.round(h.total * ratio);
      if (index === ratios.length - 1) {
        h.state = 'done';
        h.available = true;
        h.version = h.requiredVersion;
        h.done = h.total;
      }
      emitHelper(id);
    }, 260 * (index + 1));
  });
}

function mockProviders() {
  const base = [
    { id: 'lanzou', status: 'anon' },
    { id: 'quark', status: 'connected' },
    { id: 'uc', status: 'disconnected' },
    { id: 'pan123', status: 'expired' },
    { id: 'baidu', status: 'disconnected' },
    { id: 'xunlei', status: 'disconnected' },
    { id: 'c139', status: 'disconnected' },
    { id: 'pan115', status: 'disconnected' },
    { id: 'guangya', status: 'disconnected' },
    { id: 'ilanzou', status: 'disconnected' },
  ];
  // 与真实后端一致：YunX 未就绪时登录网盘统一不可用，而不是一边缺助手一边显示已连接。
  if (!mockHelpers.yunx.available) {
    return base.map((item) => (item.id === 'lanzou' ? item : { ...item, status: 'unavailable' }));
  }
  return base;
}

function mockSourceStatus() {
  return {
    providers: mockProviders(),
    helpers: Object.values(mockHelpers).map((h) => ({
      id: h.id,
      available: h.available,
      version: h.version,
      requiredVersion: h.requiredVersion,
      state: h.state === 'done' ? 'ready' : h.version ? 'outdated' : 'missing',
    })),
  };
}

/** 链接/来源分类，口径对齐 Rust 映射：直链/蓝奏免助手，mega 内置，其余网盘走 yunx。 */
type MockLinkKind = 'direct' | 'yunx' | 'mega' | 'unsupported';
const MOCK_DIRECT_KINDS = new Set(['http', 'direct', 'lanzou', 'lanzou_pan']);
const MOCK_HELPER_KINDS = new Set([
  'baidu', 'baidu_pan', 'quark', 'quark_pan', 'uc', 'uc_pan',
  'pan123', '123pan', '123pan_pan',
  'xunlei', 'xunlei_pan', 'c139', '139', '139yun', 'pan115', '115', '115pan',
  'guangya', 'guangyapan', 'ilanzou', 'lanzouy', 'mega',
]);
function classifyMockLink(link: { kind?: unknown; provider?: unknown }): MockLinkKind {
  const kind = String(link.kind ?? '').trim().toLowerCase();
  if (kind) {
    if (MOCK_DIRECT_KINDS.has(kind)) return 'direct';
    if (kind === 'mega') return 'mega';
    if (MOCK_HELPER_KINDS.has(kind)) return 'yunx';
    return 'unsupported';
  }
  const provider = String(link.provider ?? '').trim().toLowerCase();
  if (provider.includes('百度') || provider.includes('夸克') || provider.includes('uc') ||
      provider.includes('123') || provider.includes('139') || provider.includes('115') ||
      provider.includes('迅雷') || provider.includes('光鸭') ||
      (provider.includes('蓝奏') && provider.includes('优享')) ||
      provider.includes('ilanzou') || provider.includes('lanzouy')) return 'yunx';
  if (provider.includes('mega')) return 'mega';
  if (provider.includes('蓝奏') || provider.includes('直链') ||
      provider.includes('http') || provider.includes('direct')) return 'direct';
  return 'unsupported';
}

function buildHelperRequirements(needed: Set<MockLinkKind>): Record<string, unknown> {
  const requirements: Record<string, unknown>[] = [];
  let needsInstall = false;
  for (const id of needed) {
    if (id !== 'yunx' && id !== 'mega') continue;
    const h = mockHelpers[id];
    if (!h) continue;
    const ready = h.available && h.state === 'done';
    if (!ready) needsInstall = true;
    requirements.push({
      id,
      requiredVersion: h.requiredVersion,
      installedVersion: h.version,
      state: ready ? 'ready' : h.version ? 'outdated' : 'missing',
      ready,
    });
  }
  return {
    requiresHelper: requirements.length > 0,
    needsInstall,
    requirements,
  };
}

/** 在线安装条目夹具：默认三条直链；helper-required 场景追加直链/蓝奏/百度网盘三条。 */
function mockCatalogEntries(): Record<string, any>[] {
  const entries: Record<string, any>[] = [
    {
      id: 'eratw-snake-full',
      name: 'eraTW 画蛇添足',
      version: '蛇版 · 全量素材',
      author: '中文 era 宇宙',
      description:
        '全量素材：立绘、差分、背景与音效一次装齐，包含完整剧本与口上数据，解压即玩；安装前请确认磁盘剩余空间充足，不要在线解压压缩包。附带的额外补丁与字体文件请按包内说明放置，遇到报错先看目录里的指引文件。如果启动后画面比例异常，请检查 Emuera 版本与显卡缩放设置；存档默认落在游戏目录的 saves 文件夹内，升级版本时保留该文件夹即可继承进度。',
      fileName: null,
      size: '938 MB',
      updatedAt: '2024-12-01T00:00:00Z',
      downloadUrl: 'https://cdn.erag.eu.org/eratw-snake-full.zip',
      sha1: '2'.repeat(40),
      commitUrl: 'https://gitgud.io/era-games-zh/touhou/eratw-sub-modding',
      lang: 'zhFull',
    },
    {
      id: 'eratw-snake-lite',
      name: 'eraTW 画蛇添足',
      version: '蛇版 · 轻量立绘',
      author: '中文 era 宇宙',
      description:
        '只带 BGI 立绘与通用背景，体积约为全量版的三分之一；适合硬盘吃紧或先试玩的人。包含完整剧本、口上与系统数据，立绘差分少于全量版，存档与全量版通用。',
      fileName: null,
      size: '319 MB',
      updatedAt: '2024-12-01T00:00:00Z',
      downloadUrl: 'https://cdn.erag.eu.org/eratw-snake-lite.zip',
      sha1: '3'.repeat(40),
      commitUrl: 'https://gitgud.io/era-games-zh/touhou/eratw-sub-modding',
      lang: 'zhFull',
    },
    {
      id: 'eraTheWorld',
      name: 'eraThe World',
      version: null,
      author: '一彌',
      description: '东方世界观',
      fileName: 'eraTheWorld.zip',
      size: '88 MB',
      updatedAt: '2022-08-24T13:42:25Z',
      downloadUrl: 'https://cdn.erag.eu.org/eraTheWorld.zip',
      sha1: 'c575bdbb2a9b9997f03e08f6e9b3072b52840bd5',
      commitUrl: null,
    },
    {
      id: 'eraTheWorld-snake',
      name: 'eraThe World',
      version: null,
      author: '蛇版',
      description: '社区版本',
      fileName: 'eraTheWorld-snake.zip',
      size: '92 MB',
      updatedAt: '2025-03-26T00:00:00Z',
      downloadUrl: 'https://cdn.erag.eu.org/eraTheWorld-snake.zip',
      sha1: '0000000000000000000000000000000000000000',
      commitUrl: null,
      dev: {
        provider: 'gitlab',
        repo: 'era-games-zh/touhou/eratw-sub-modding',
        branch: 'develop',
        headSha: '4028ae41ee386264bd073ac11c31d0dcc75a70e5',
        headDay: '2026-12-14',
      },
    },
    {
      id: 'eratohoK',
      name: 'eratohoK',
      version: null,
      author: '一彌',
      description: '红魔馆',
      fileName: 'eratohoK.zip',
      size: '41 MB',
      updatedAt: '2021-11-02T10:00:00Z',
      downloadUrl: 'https://cdn.erag.eu.org/eratohoK.zip',
      sha1: '1111111111111111111111111111111111111111',
      commitUrl: null,
    },
  ];
  if (scene === 'helper-required') {
    entries.push(
      {
        id: 'mock-direct-http',
        name: '直链测试游戏',
        version: null,
        author: 'mock',
        description: '纯直链来源，不应弹出助手窗。',
        fileName: 'direct.zip',
        size: '12 MB',
        updatedAt: '2026-12-01T00:00:00Z',
        downloadUrl: 'https://cdn.example.com/direct.zip',
        sha1: 'a'.repeat(40),
        commitUrl: null,
      },
      {
        id: 'mock-lanzou-entry',
        name: '蓝奏测试游戏',
        version: null,
        author: 'mock',
        description: '蓝奏云免助手。',
        fileName: 'lanzou.zip',
        size: '18 MB',
        updatedAt: '2026-12-01T00:00:00Z',
        downloadUrl: null,
        sha1: null,
        commitUrl: null,
        sources: [
          { schemaVersion: 1, id: 'lz', kind: 'lanzou', provider: 'lanzou', url: 'https://lanzou.example.com/mock' },
        ],
      },
      {
        id: 'mock-netdisk-baidu',
        name: '网盘测试游戏',
        version: null,
        author: 'mock',
        description: '百度网盘来源，需要云析助手。',
        fileName: 'baidu.zip',
        size: '220 MB',
        updatedAt: '2026-12-01T00:00:00Z',
        downloadUrl: null,
        sha1: null,
        commitUrl: null,
        sources: [
          { schemaVersion: 1, id: 'bd', kind: 'baidu', provider: 'baidu', url: 'https://pan.baidu.com/s/mock' },
        ],
      },
    );
  }
  return entries;
}

const NONE_REQUIREMENTS = { requiresHelper: false, needsInstall: false, requirements: [] };

function requirementsForEntry(entryId: string, includeFallback: boolean): Record<string, unknown> {
  const entry = mockCatalogEntries().find((item) => item.id === entryId);
  if (!entry) throw { code: 'LAUNCHER_NOT_FOUND', message: `mock: 条目不存在 ${entryId}` };
  // 预检：有直链兜底（downloadUrl/parts）时后端按免助手候选短路，绝不弹窗。
  if (!includeFallback && (entry.downloadUrl || (entry.parts ?? []).length > 0)) return NONE_REQUIREMENTS;
  const needed = new Set<MockLinkKind>();
  let directCapable = false;
  let firstUnsupported: unknown = null;
  for (const source of entry.sources ?? []) {
    const kind = classifyMockLink(source);
    if (kind === 'unsupported') {
      firstUnsupported ??= { code: 'LAUNCHER_NETDISK_UNSUPPORTED', message: 'mock: 不支持的网盘来源' };
      continue;
    }
    if (kind === 'direct') {
      if (!includeFallback) directCapable = true;
      continue;
    }
    if (kind === 'yunx' || kind === 'mega') needed.add(kind);
  }
  if (directCapable) return NONE_REQUIREMENTS;
  if (needed.size === 0 && firstUnsupported) throw firstUnsupported;
  return buildHelperRequirements(needed);
}

function requirementsForKoujou(
  resourceId: string,
  indices: number[],
  includeFallback: boolean,
): Record<string, unknown> {
  const resource = koujouResources.find((item) => item.id === resourceId);
  if (!resource) throw { code: 'LAUNCHER_NOT_FOUND', message: `mock: 口上资源不存在 ${resourceId}` };
  const needed = new Set<MockLinkKind>();
  let directCapable = false;
  let firstUnsupported: unknown = null;
  for (const index of indices) {
    const link = resource.links[index];
    if (!link) continue;
    const kind = classifyMockLink(link);
    if (kind === 'unsupported') {
      firstUnsupported ??= { code: 'LAUNCHER_NETDISK_UNSUPPORTED', message: 'mock: 该网盘暂不支持自动下载' };
      continue;
    }
    if (kind === 'direct') {
      if (!includeFallback) directCapable = true;
      continue;
    }
    if (kind === 'yunx' || kind === 'mega') needed.add(kind);
  }
  if (directCapable) return NONE_REQUIREMENTS;
  if (needed.size === 0 && firstUnsupported) throw firstUnsupported;
  return buildHelperRequirements(needed);
}

/** 与真宿主一致：事件跨越 IPC 序列化，订阅方拿到的是新对象快照（否则原地 mutate 会让 memo 跳过渲染）。 */
function emitTask(task: MockTask) {
  emitMockEvent('baka:launcher-task', { task: JSON.parse(JSON.stringify(task)) as MockTask });
}

/** 口上安装任务状态机：queued → running（下载/校验/安装阶段）→ succeeded；koujou-fail 场景首次失败。 */
function startKoujouInstall(resourceId: string, indices: number[], manual = false): MockTask {
  const resource = koujouResources.find((item) => item.id === resourceId);
  if (!resource) throw { code: 'LAUNCHER_NOT_FOUND', message: 'mock: 口上资源不存在' };
  // 与宿主一致：同一资源已有在途口上安装任务时合并返回，不重复开任务。
  const active = dynamicTasks.find(
    (item) =>
      item.kind === 'koujou-install' &&
      item.koujouIntent?.resourceId === resourceId &&
      (item.state === 'queued' || item.state === 'running'),
  );
  if (active) return active;
  const task: MockTask = {
    id: `task-koujou-${++taskSeq}`,
    kind: 'koujou-install',
    instanceId: '265d8a23',
    state: 'queued',
    progress: null,
    createdAt: ISO,
    startedAt: ISO,
    endedAt: null,
    error: null,
    cancellable: true,
    koujouIntent: {
      resourceId: resource.id,
      linkIndices: indices,
      label: resource.name,
      ...(manual ? { manual: true } : {}),
    },
  };
  dynamicTasks.unshift(task);
  emitTask(task);
  const total = 12_000_000;
  const setProgress = (done: number, messageKey: string) => {
    if (task.state === 'cancelled') return;
    task.state = 'running';
    task.progress = { done, total, unit: 'bytes', message: messageKey, messageKey };
    emitTask(task);
  };
  window.setTimeout(() => setProgress(1_200_000, 'koujouDownloading'), 250);
  window.setTimeout(() => setProgress(5_400_000, 'koujouDownloading'), 700);
  window.setTimeout(() => setProgress(total, 'koujouVerifying'), 1100);
  window.setTimeout(() => setProgress(total, 'koujouApplying'), 1400);
  window.setTimeout(() => {
    if (task.state === 'cancelled') return;
    if (scene === 'koujou-fail' && !koujouFailedOnce.has(resource.id)) {
      koujouFailedOnce.add(resource.id);
      task.state = 'failed';
      task.endedAt = ISO;
      task.cancellable = false;
      task.error = { code: 'LAUNCHER_SOURCE_NETWORK', message: 'mock: 下载失败', detail: 'mock 首次失败，重试可成功' };
      task.progress = { done: 6_000_000, total, unit: 'bytes', message: 'koujouDownloading', messageKey: 'koujouDownloading' };
      emitTask(task);
      return;
    }
    if (scene === 'koujou-helper-fail' && !koujouFailedOnce.has(resource.id)) {
      koujouFailedOnce.add(resource.id);
      mockHelpers.yunx = {
        id: 'yunx',
        state: 'idle',
        available: false,
        version: null,
        requiredVersion: '1.3.8',
        done: 0,
        total: 230_000_000,
        error: null,
      };
      emitHelper('yunx');
      task.state = 'failed';
      task.endedAt = ISO;
      task.cancellable = false;
      task.error = { code: 'LAUNCHER_SOURCE_HELPER_VERSION', message: 'mock: 运行中助手失效', detail: 'mock 首次失败，助手装好后重试可成功' };
      task.progress = { done: 6_000_000, total, unit: 'bytes', message: 'koujouDownloading', messageKey: 'koujouDownloading' };
      emitTask(task);
      return;
    }
    task.state = 'succeeded';
    task.endedAt = ISO;
    task.cancellable = false;
    if (manual) {
      task.result = {
        instanceId: task.instanceId,
        resourceId: resource.id,
        manual: true,
        manualDir: `D:\\BakaLauncher\\instances\\${task.instanceId}\\manual\\${resource.id}`,
      };
    }
    task.progress = { done: total, total, unit: 'bytes', message: 'koujouDone', messageKey: 'koujouDone' };
    emitTask(task);
  }, 1850);
  return task;
}

const koujouFailedOnce = new Set<string>();

/** 在线安装任务状态机：queued → running(installDownloading) → succeeded。 */
function startCatalogInstall(entryId: string): MockTask {
  const task: MockTask = {
    id: `task-catalog-${++taskSeq}`,
    kind: 'install',
    instanceId: null,
    state: 'queued',
    progress: null,
    createdAt: ISO,
    startedAt: ISO,
    endedAt: null,
    error: null,
    cancellable: true,
    intent: { kind: 'install', entryId, label: entryId },
  };
  dynamicTasks.unshift(task);
  emitTask(task);
  const total = 91_781_309;
  window.setTimeout(() => {
    if (task.state === 'cancelled') return;
    task.state = 'running';
    task.progress = { done: 21_000_000, total, unit: 'bytes', message: 'installDownloading', messageKey: 'installDownloading' };
    emitTask(task);
  }, 250);
  window.setTimeout(() => {
    if (task.state === 'cancelled') return;
    task.progress = { done: 60_000_000, total, unit: 'bytes', message: 'installDownloading', messageKey: 'installDownloading' };
    emitTask(task);
  }, 900);
  window.setTimeout(() => {
    if (task.state === 'cancelled') return;
    task.state = 'succeeded';
    task.endedAt = ISO;
    task.cancellable = false;
    task.progress = { done: total, total, unit: 'bytes', message: 'installDone', messageKey: 'installDone' };
    emitTask(task);
  }, 2200);
  return task;
}

function cancelDynamicTask(taskId: string): MockTask | null {
  const task = dynamicTasks.find((item) => item.id === taskId);
  if (!task) return null;
  if (task.state === 'queued' || task.state === 'running') {
    task.state = 'cancelled';
    task.endedAt = ISO;
    task.cancellable = false;
    emitTask(task);
  }
  return task;
}

function retryDynamicTask(taskId: string): MockTask | null {
  const task = dynamicTasks.find((item) => item.id === taskId);
  if (!task) return null;
  if (task.koujouIntent) {
    return startKoujouInstall(
      task.koujouIntent.resourceId,
      task.koujouIntent.linkIndices ?? [],
      task.koujouIntent.manual === true,
    );
  }
  if (task.intent?.entryId) {
    return startCatalogInstall(task.intent.entryId);
  }
  return null;
}

/**
 * 显示设置夹具：详情页的「窗口模式」开关（自适应窗口 / 全屏）依赖
 * `launcher_instance_display`，mock 缺这条命令时整个显示面板都不会出现。
 */
const mockDisplays = new Map<string, DisplayDto>();
const MOCK_ADAPTIVE_WINDOW = { width: 1552, height: 852 };

function mockDisplayFor(instanceId: string): DisplayDto {
  let display = mockDisplays.get(instanceId);
  if (!display) {
    display = {
      engine: 'emuera',
      configPresent: true,
      font: '黑体',
      fontSize: 18,
      lineHeight: 18,
      window: { width: MOCK_ADAPTIVE_WINDOW.width, height: MOCK_ADAPTIVE_WINDOW.height },
      fontInstalled: true,
      fontFallback: null,
      aaFont: true,
      fittedWindow: null,
      maximized: false,
      adaptiveWindow: { ...MOCK_ADAPTIVE_WINDOW },
      windowMode: 'adaptive',
      windowLocks: { width: false, height: false, maximize: false, position: false },
    };
    mockDisplays.set(instanceId, display);
  }
  return display;
}

const handlers: Record<string, (args: Record<string, unknown>) => unknown> = {
  launcher_instance_list: () => instances,
  launcher_instance_get: (args) => {
    const target = instances.find((item) => item.id === args.instanceId) ?? instances[0];
    return {
      instance: target,
      executable: {
        absolutePath: `${target.gameRoot}\\${target.executable.relativePath}`,
        exists: true,
        sha256: '0bc9e0145d51',
        trusted: true,
        changedSinceTrust: false,
      },
      runtime: {
        required: target.runtime,
        resolved: 'emuera',
        capabilities: {
          nativeMods: false,
          sidecarSaves: false,
          displayList: true,
          compiledCache: true,
        },
      },
      paths: {
        instanceRoot: target.instanceRoot,
        gameRoot: target.gameRoot,
        saveRoots: [`${target.gameRoot}\\sav`],
        logDir: `${target.instanceRoot}\\logs`,
        backupDir: `${target.instanceRoot}\\backups`,
      },
      warnings: [],
    };
  },
  launcher_instance_usage: () => ({ bytes: 2411724, files: 41 }),
  launcher_instance_display: (args) => ({ ...mockDisplayFor(String(args.instanceId)) }),
  launcher_instance_display_fix: (args) => {
    const display = mockDisplayFor(String(args.instanceId));
    const fixed: string[] = [];
    if (display.fittedWindow) {
      display.window = { ...display.fittedWindow };
      display.fittedWindow = null;
      fixed.push('window');
    }
    return { display: { ...display }, fixed };
  },
  launcher_instance_window_set: (args) => {
    const display = mockDisplayFor(String(args.instanceId));
    const mode = String(args.mode);
    if (mode === 'adaptive' && display.adaptiveWindow) {
      display.window = { ...display.adaptiveWindow };
      display.maximized = false;
      display.fittedWindow = null;
      display.windowMode = 'adaptive';
    } else if (mode === 'fullscreen') {
      display.maximized = true;
      display.windowMode = 'fullscreen';
    } else {
      throw new Error(`未知的窗口模式：${mode}`);
    }
    return { ...display };
  },
  /** 假宿主：返回一条跑到一半的移除任务，用来验进度条与实例消失后的自动退回。 */
  launcher_instance_remove: (args) => {
    removeTask = {
      id: 'task-remove-1',
      kind: 'instance-remove',
      instanceId: String(args.instanceId),
      state: 'running',
      progress: {
        done: 1780,
        total: 4751,
        unit: 'files',
        message: '正在移除实例',
        messageKey: 'removing',
      },
      createdAt: ISO,
      startedAt: ISO,
      endedAt: null,
      error: null,
      result: null,
      cancellable: false,
    };
    return removeTask;
  },
  launcher_storage_meta: () => ({
    dataRoot: 'D:\\BakaLauncher',
    configRoot: 'C:\\Users\\player\\AppData\\Roaming\\dev.poboking.baka\\launcher',
    legacy: false,
    chosenByUser: false,
    onSystemDrive: false,
    recovery: null,
  }),
  launcher_storage_state: () => ({
    dataRoot: 'D:\\BakaLauncher',
    configRoot: 'C:\\Users\\player\\AppData\\Roaming\\dev.poboking.baka\\launcher',
    legacy: false,
    chosenByUser: false,
    onSystemDrive: false,
    totalBytes: 1946157056,
    totalFiles: 16233,
    areas: [
      { id: 'instances', bytes: 1288490188, files: 12800 },
      { id: 'games', bytes: 536870912, files: 3200 },
      { id: 'trash', bytes: 0, files: 0 },
      { id: 'cache', bytes: 12582912, files: 120 },
      { id: 'other', bytes: 108003328, files: 113 },
    ],
  }),
  // `entries` 必须有：界面按 `entries.length` 决定说「没有可清理的」还是报数字，
  // 缺了这一格就是一次 `undefined.length` 崩溃（会被错误面接住，但那不是要验的东西）。
  launcher_storage_clean: () => ({
    bytes: 0,
    files: 0,
    orphans: 0,
    snapshots: 0,
    staging: 0,
    entries: [],
  }),
  launcher_storage_migrate: () => null,
  launcher_process_list: () => (scene === 'running' ? [runningProcess] : []),
  launcher_task_list: () => [
    ...dynamicTasks,
    ...(removeTask ? [removeTask] : []),
    // 游戏跑着时不会有导入任务压在同一实例上；两个同时出现是自相矛盾的画面。
    ...(scene === 'running'
      ? []
      : [
          {
            id: 'task-1',
            kind: 'instance-overlay',
            instanceId: '265d8a23',
            state: 'running',
            progress: { done: 8120, total: 16155, unit: 'files', message: '正在导入游戏文件', messageKey: 'overlayImporting' },
            createdAt: ISO,
            startedAt: ISO,
            endedAt: null,
            error: null,
            cancellable: true,
          },
        ]),
    {
      id: 'task-2',
      kind: 'workshop-install',
      instanceId: '265d8a23',
      state: 'failed',
      progress: null,
      createdAt: ISO,
      startedAt: ISO,
      endedAt: ISO,
      error: {
        code: 'LAUNCHER_CONTENT_BROKEN',
        message: '包签名校验失败',
        detail: 'sig mismatch at files[12]',
      },
      // 半途失败的回执：界面据此说"已装好几个"，不然只有一句"操作失败"。
      result: {
        installed: [{ id: 'extra-voices', version: '1.2.0', files: 2, bytes: 14131 }],
        failed: { id: 'koujou-pack', code: 'LAUNCHER_CONTENT_BROKEN', message: '包签名校验失败' },
      },
      cancellable: false,
    },
    {
      id: 'task-install-1',
      kind: 'install',
      instanceId: null,
      state: 'running',
      progress: {
        done: 21_000_000,
        total: 91_781_309,
        unit: 'bytes',
        message: '正在下载安装包',
        messageKey: 'installDownloading',
      },
      createdAt: ISO,
      startedAt: ISO,
      endedAt: null,
      error: null,
      cancellable: true,
    },
  ],
  launcher_snapshot: () => ({
    seq: 1,
    instances,
    processes: scene === 'running' ? [runningProcess] : [],
    tasks: handlers.launcher_task_list({}),
  }),
  launcher_log_sessions: (args) =>
    args.instanceId === '265d8a23' ? mockSessions() : [session, { ...session, id: 'sess-0', exitCode: 0, startedAt: ISO }],
  launcher_log_tail: () => ({ session, chunks: [], truncated: false }),
  launcher_log_read: () => ({ session, chunks: [], truncated: false }),
  launcher_log_game: () => ({
    name: 'EMUERA.LOG',
    text: EMUERA_LOG,
    bytes: EMUERA_LOG.length,
    truncated: false,
  }),
  launcher_log_export: () => null,
  launcher_save_list: () => ({
    entries: [],
    roots: [],
    warnings: [],
    sourcePending: 2,
    total: 0,
    offset: 0,
    limit: 200,
    hasMore: false,
    totalBytes: 0,
  }),
  launcher_save_backups: () => [],
  launcher_content_list: () => [
    {
      manifest: {
        id: 'koujou',
        name: '追加口上',
        version: '1.2.0',
        kind: 'erb',
        files: [{ path: 'ERB/KOUJOU.ERB', size: 12048 }, { path: 'CSV/KOUJOU.csv', size: 2048 }],
        dependencies: [],
        conflicts: [],
      },
      enabled: true,
      order: 0,
      installedAt: ISO,
      ownedFiles: [
        { path: 'ERB/KOUJOU.ERB', size: 12048 },
        { path: 'CSV/KOUJOU.csv', size: 2048 },
      ],
      status: 'installed',
      issueCount: 0,
      fileCount: 2,
      totalBytes: 14096,
    },
  ],
  launcher_content_issues: () => [],
  launcher_koujou_list: (args) =>
    args.instanceId === '265d8a23'
      ? {
          supported: true,
          resources: koujouResources.map((item) => {
            const links = item.links.map((link) => ({ ...link }));
            // 夹具：给仅蓝奏的卡片补一条不支持的网盘链接，验证详情行禁用与标注。
            if (item.id === 'kojo:10000003' && !links.some((link) => link.kind === '139yun')) {
              links.push({
                provider: '139云盘',
                kind: '139yun',
                url: 'https://yun.139.com/share/unsupported-mock',
                codes: [],
                floor: 9,
                linkId: 'mock-link-unsupported-139',
              });
            }
            return { ...item, links };
          }),
          generatedAt: ISO,
          source: args.force ? 'remote' : 'bundled',
          stale: !args.force,
        }
      : { supported: false, resources: [], generatedAt: '', source: 'bundled', stale: false },
  launcher_koujou_feedback_load: async (args) => {
    if (feedbackDelayMs) await wait(feedbackDelayMs);
    return feedbackLoadDto(String(args.instanceId ?? ''));
  },
  launcher_koujou_feedback_set_tags: async (args) => {
    if (feedbackDelayMs) await wait(feedbackDelayMs);
    const targetKey = String(args.targetKey ?? '');
    const tagIds = Array.isArray(args.tagIds) ? args.tagIds.map((id) => String(id)) : [];
    const current = feedbackLocal.get(targetKey) ?? { selectedTagIds: [], reviews: [] };
    current.selectedTagIds = tagIds;
    feedbackLocal.set(targetKey, current);
    return feedbackTargetState(targetKey);
  },
  launcher_koujou_feedback_add_custom_tag: async (args) => {
    if (feedbackDelayMs) await wait(feedbackDelayMs);
    const label = String(args.label ?? '').trim();
    if (!label) throw { code: 'LAUNCHER_INTERNAL', message: '标签名称不能为空' };
    const schema = mockFeedbackSchema();
    if (
      schema.categories.some((category) =>
        category.tags.some((tag) => tag.label.toLowerCase() === label.toLowerCase()),
      )
    ) {
      throw { code: 'LAUNCHER_INTERNAL', message: '标签已存在' };
    }
    customFeedbackTags.push({
      id: `custom:mock${Date.now().toString(16)}${customFeedbackTags.length}`,
      label,
    });
    return mockFeedbackSchema();
  },
  launcher_koujou_feedback_delete_custom_tag: async (args) => {
    if (feedbackDelayMs) await wait(feedbackDelayMs);
    const tagId = String(args.tagId ?? '');
    const index = customFeedbackTags.findIndex((tag) => tag.id === tagId);
    if (index < 0) throw { code: 'LAUNCHER_INTERNAL', message: '自定义标签不存在' };
    customFeedbackTags.splice(index, 1);
    for (const local of feedbackLocal.values()) {
      local.selectedTagIds = local.selectedTagIds.filter((id) => id !== tagId);
    }
    return mockFeedbackSchema();
  },
  launcher_koujou_feedback_submit_review: async (args) => {
    if (feedbackDelayMs) await wait(feedbackDelayMs);
    const targetKey = String(args.targetKey ?? '');
    const body = String(args.body ?? '');
    const clientReviewId = args.clientReviewId ? String(args.clientReviewId) : undefined;
    const current = feedbackLocal.get(targetKey) ?? { selectedTagIds: [], reviews: [] };
    // 客户端 UUID 幂等：重试同 id 不重复插入；失败后重试重新入队并清 failCount。
    const existing = clientReviewId
      ? current.reviews.find((review) => review.id === clientReviewId)
      : undefined;
    if (existing) {
      existing.body = body;
      existing.status = 'pending';
      existing.failCount = 0;
      existing.updatedAt = Date.now();
      feedbackLocal.set(targetKey, current);
      return existing;
    }
    const review: KoujouFeedbackLocalReview = {
      id: clientReviewId ?? `mock-review-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
      targetKey,
      body,
      status: 'pending',
      createdAt: Date.now(),
      updatedAt: Date.now(),
      failCount: 0,
    };
    current.reviews.push(review);
    feedbackLocal.set(targetKey, current);
    return review;
  },
  launcher_koujou_feedback_edit_review: async (args) => {
    if (feedbackDelayMs) await wait(feedbackDelayMs);
    const review = findLocalReview(String(args.reviewId ?? ''));
    if (!review) throw { code: 'LAUNCHER_NOT_FOUND', message: 'mock: 评价不存在' };
    review.body = String(args.body ?? '');
    // 编辑已公开评价一律退回待审核，与后端语义一致。
    review.status = 'pending';
    review.updatedAt = Date.now();
    return review;
  },
  launcher_koujou_feedback_delete_review: async (args) => {
    if (feedbackDelayMs) await wait(feedbackDelayMs);
    const review = findLocalReview(String(args.reviewId ?? ''));
    if (!review) throw { code: 'LAUNCHER_NOT_FOUND', message: 'mock: 评价不存在' };
    review.status = 'deleted';
    review.updatedAt = Date.now();
    return review;
  },
  launcher_koujou_feedback_report_review: async () => {
    if (feedbackDelayMs) await wait(feedbackDelayMs);
    return { reported: true };
  },
  launcher_workshop_lock: () => ({ packages: [] }),
  launcher_workshop_sources: () => [],
  launcher_workshop_index: () => ({ entries: [], sources: [], updatedAt: ISO }),
  launcher_game_define: () => ({
    id: 'eratw',
    name: 'eraTW',
    runtimeId: 'emuera',
    saveRoots: [{ id: 'saves', label: 'sav', relativePath: 'sav', format: 'emuera' }],
    contentRoots: [{ id: 'game', label: '游戏目录', relativePath: '.', accepts: ['erb', 'csv'] }],
    executables: [{ id: 'emuera', file: 'Emuera.exe', arch: 'x64', recommended: true }],
    catalogEntryId: null,
    installPrefix: null,
    executableFromRuntime: false,
    runtimeVersion: null,
  }),
  launcher_source_status: () => mockSourceStatus(),
  launcher_source_connect: () => {
    if (!mockHelpers.yunx.available) return mockSourceStatus();
    return {
      providers: mockProviders().map((item) =>
        item.id === 'lanzou' || item.status === 'unavailable' ? item : { ...item, status: 'connected' },
      ),
      helpers: mockSourceStatus().helpers,
    };
  },
  launcher_source_helpers_state: () => helperDownloadDtos(),
  launcher_source_helpers_download: (args) => {
    // 客户端把 helperId 平铺在参数里；兼容包在 request 里的写法。
    const helperId = String(args.helperId ?? (args.request as Record<string, unknown> | undefined)?.helperId ?? '');
    if (helperId) {
      startHelperDownload(helperId);
    } else {
      startHelperDownload('mega');
      startHelperDownload('yunx');
    }
    return helperDownloadDtos();
  },
  launcher_source_helpers_cancel: (args) => {
    const helperId = String(args.helperId ?? (args.request as Record<string, unknown> | undefined)?.helperId ?? '');
    const h = mockHelpers[helperId];
    if (h && h.state === 'downloading') {
      h.state = 'cancelled';
      h.done = 0;
      h.error = null;
      emitHelper(helperId);
    }
    return helperDownloadDtos();
  },
  launcher_source_helper_requirements: (args) => {
    const request = (args.request ?? args) as Record<string, unknown>;
    const includeFallback = request.includeFallbackCandidates === true;
    if (typeof request.entryId === 'string' && request.entryId) {
      return requirementsForEntry(request.entryId, includeFallback);
    }
    if (typeof request.resourceId === 'string' && request.resourceId) {
      const indices = Array.isArray(request.linkIndices)
        ? request.linkIndices.map((value) => Number(value)).filter((value) => Number.isInteger(value))
        : [];
      return requirementsForKoujou(request.resourceId, indices, includeFallback);
    }
    return NONE_REQUIREMENTS;
  },
  launcher_app_info: () => ({ version: pkg.version, platform: 'win32' }),
  /** 清单夹具：故意让 eraThe World 有两个条目，在线安装的「选版本」分支才有东西可点。 */
  launcher_catalog_touhou: () => ({
    source: 'https://erag.eu.org/touhou/',
    series: 'touhou',
    fetchedAt: ISO,
    etag: null,
    warnings: [],
    origin: 'bundled',
    stale: true,
    entries: mockCatalogEntries(),
    recommendations: [
      {
        entryId: 'eratw-snake-full',
        note: '游戏内容极为丰富，纯爱向，目前有 206 套可选角色口上。',
      },
    ],
  }),
  launcher_catalog_install: (args) => startCatalogInstall(String(args.entryId ?? 'mock-entry')),
  launcher_task_cancel: (args) => cancelDynamicTask(String(args.taskId ?? '')),
  launcher_task_retry: (args) => retryDynamicTask(String(args.taskId ?? '')),
  /** 口上资源下载安装：queued→running→succeeded/failed，支持取消与 retry 重放 koujouIntent。 */
  launcher_koujou_install: (args) => {
    const resourceId = String(args.resourceId ?? '');
    const linkIndices = Array.isArray(args.linkIndices)
      ? [...new Set(args.linkIndices.map((value) => Number(value)).filter((value) => Number.isInteger(value)))]
          .slice(0, 8)
      : [];
    return startKoujouInstall(resourceId, linkIndices);
  },
  launcher_koujou_manual: (args) => {
    const resourceId = String(args.resourceId ?? '');
    const linkIndices = Array.isArray(args.linkIndices)
      ? [...new Set(args.linkIndices.map((value) => Number(value)).filter((value) => Number.isInteger(value)))]
          .slice(0, 8)
      : [];
    return startKoujouInstall(resourceId, linkIndices, true);
  },
  launcher_koujou_open_manual: () => null,
  /** 设置页的「本地运行时」面板：一份可用、一份缺依赖，顺带把告警行撑出来。 */
  launcher_runtime_list: () => [
    {
      id: 'emuera-skia-v18',
      version: '18.0.0',
      kind: 'emuera',
      entry: 'Emuera_skiaV18.0_x64.exe',
      capabilities: {
        nativeMods: false,
        sidecarSaves: true,
        displayList: true,
        compiledCache: true,
        inputForwarding: false,
        saveWriteSet: false,
        nativeWindow: true,
      },
      path: 'D:\\BakaLauncher\\runtime\\emuera-skia-v18',
      available: true,
      issues: [],
      installedAt: ISO,
      sizeBytes: 6_291_456,
      signer: 'a1b2c3d4',
      sourceSha256: 'd'.repeat(64),
    },
    {
      id: 'emuera-legacy',
      version: '1.824',
      kind: 'emuera',
      entry: 'Emuera.exe',
      capabilities: {
        nativeMods: false,
        sidecarSaves: false,
        displayList: true,
        compiledCache: true,
        inputForwarding: false,
        saveWriteSet: false,
        nativeWindow: true,
      },
      path: 'D:\\BakaLauncher\\runtime\\emuera-legacy',
      available: false,
      issues: ['入口缺失'],
      installedAt: ISO,
      sizeBytes: 1_048_576,
      signer: '',
      sourceSha256: '',
    },
  ],
  launcher_runtime_keys: () => [
    { id: 'a1b2c3d4', publicKey: 'e'.repeat(64), addedAt: ISO },
  ],
  /** 更新汇报夹具：三类改动 + 一条维护性提交，分组与折叠都有得看。 */
  launcher_changelog_sources: () => ['eraTheWorld-snake'],
  /** 本体更新结论：指向同一个蛇版条目，详情页的「更新汇报」入口才有得点。 */
  launcher_instance_check_update: () => ({
    state: 'update_available',
    entryId: 'eraTheWorld-snake',
    entryName: 'eraThe World',
    installedAt: ISO,
    latestUpdatedAt: '2026-12-14T00:00:00Z',
    confidence: 'recorded',
    inferred: false,
    reason: null,
    action: null,
    evidence: [],
  }),
  launcher_changelog_entry: () => ({
    schemaVersion: 1,
    entryId: 'eraTheWorld-snake',
    entryName: 'eraThe World',
    provider: 'gitlab',
    repo: 'era-games-zh/touhou/eratw-sub-modding',
    branch: 'develop',
    sourceUrl: 'https://gitgud.io/era-games-zh/touhou/eratw-sub-modding/-/commits/develop',
    headSha: '4028ae41ee386264bd073ac11c31d0dcc75a70e5',
    headDay: '2026-12-14',
    installedSha: '9f1c2d3e4a5b6c7d8e9f0a1b2c3d4e5f60718293',
    installedChannel: 'dev',
    behind: 3,
    truncated: false,
    muted: 2,
    fetchedAt: ISO,
    items: [
      { sha: '4028ae41ee386264bd073ac11c31d0dcc75a70e5', short: '4028ae41', kind: 'feature', scope: '口上', text: 'A5/A6 补回移植遗漏定义', day: '2026-12-14', url: '#', meta: false },
      { sha: '1111111111111111111111111111111111111111', short: '11111111', kind: 'fix', scope: '赌场', text: '骰子上界与单独对局败北分支修正', day: '2026-12-13', url: '#', meta: false },
      { sha: '2222222222222222222222222222222222222222', short: '22222222', kind: 'polish', scope: '立绘', text: '宽图动作号改由 SELECTCOM 映射', day: '2026-12-12', url: '#', meta: false },
      { sha: '3333333333333333333333333333333333333333', short: '33333333', kind: 'other', scope: null, text: '人设增加到 k135', day: '2026-12-11', url: '#', meta: false },
      { sha: '4444444444444444444444444444444444444444', short: '44444444', kind: 'other', scope: null, text: '更新版本号并补充说明', day: '2026-12-10', url: '#', meta: true },
      { sha: '5555555555555555555555555555555555555555', short: '55555555', kind: 'other', scope: '工具', text: '口上模板风格审计', day: '2026-12-10', url: '#', meta: true },
    ],
  }),
  /** 关于页 Star 数：假宿主回一个固定数（多位数，验排版与等宽数字）。 */
  launcher_repo_stars: () => ({ count: 128 }),
  /** 假宿主没有窗口可上色；列进来是为了不触发「未覆盖命令」告警。 */
  launcher_window_background: () => null,
  /** 窗口形态：真宿主按 Win32 事实回，假宿主回自己那份可变状态。 */
  launcher_window_state: () => frameState,
  /** 动作回**目标**形态（与真宿主一致）：按下「全屏」立刻翻成全屏，再按回来。 */
  launcher_window_action: (args) => {
    const action = args.action as string | undefined;
    if (action === 'toggle_fullscreen') frameState = { ...frameState, fullscreen: !frameState.fullscreen };
    else if (action === 'toggle_maximize') frameState = { ...frameState, maximized: !frameState.maximized };
    return frameState;
  },
  /** 关于页读版本号：真宿主由 app 插件提供，假宿主直接取 package.json 真源。 */
  'plugin:app|version': () => pkg.version,
  /**
   * 打开外部链接：假宿主只把地址记进 calls（`mock calls` 里查得到点没点对），
   * 真开一个浏览器标签页会打断预览流程——何况这里根本没装浏览器。
   */
  'plugin:opener|open_url': () => null,
  launcher_open_external: () => null,
  /**
   * 事件订阅：假宿主发不出事件，但必须回一个 id——否则 api/event 拿到 null 去登记回调表，
   * 卸载时 `unlisten()` 会去翻一个不存在的条目，整个页面在路由切换的瞬间进错误边界。
   */
  'plugin:event|listen': (args) => {
    const callbackId = Number((args as Record<string, unknown>).handler);
    const eventName = String((args as Record<string, unknown>).event ?? '');
    if (eventName && Number.isFinite(callbackId)) eventListeners.set(eventName, callbackId);
    return 1;
  },
  'plugin:event|unlisten': (args) => {
    const eventName = String((args as Record<string, unknown>).event ?? '');
    if (eventName) eventListeners.delete(eventName);
    return null;
  },
  /** 假宿主按「桌面 + 无进程内承载器」报：与当前唯一发行形态一致。 */
  launcher_platform_caps: () => ({
    processLaunch: true,
    inprocessHost: false,
    hardlink: true,
    revealInFolder: true,
    nativeDialog: true,
    windowGeometry: true,
    driveSelection: true,
  }),
};

export function installMock() {
  const calls: string[] = [];
  const invoke = async (command: string, args: Record<string, unknown> = {}) => {
    calls.push(command);
    // 整台宿主离线的样子：错误面、空库、按钮全灰都该能看，而不是只在真机上偶尔见到。
    if (scene === 'offline' || failing.has(command)) {
      throw {
        code: scene === 'offline' ? 'LAUNCHER_HOST_UNAVAILABLE' : 'LAUNCHER_IO',
        message: scene === 'offline' ? 'mock: 宿主不可用' : `mock: ${command} 读取失败`,
        detail: `scene=${scene || 'default'} command=${command}`,
      };
    }
    const handler = handlers[command];
    if (!handler) {
      console.warn(`[mock] 未覆盖的命令：${command}`, args);
      return null;
    }
    return handler(args);
  };
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
    invoke,
    transformCallback: mockTransformCallback,
    metadata: { currentWindow: { label: 'main' }, currentWebview: { windowLabel: 'main', label: 'main' } },
  };
  // 真实 Tauri 由宿主注入事件插件内部对象；浏览器 mock 缺它会在监听卸载时抛
  // “Cannot read properties of undefined (reading 'unregisterListener')”。这里补齐回调表清理。
  (window as unknown as Record<string, unknown>).__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener: (event: string, eventId: number) => {
      eventCallbacks.delete(eventId);
      eventListeners.delete(event);
    },
  };
  // 页内开关：`__bakaMock.fail('launcher_save_list')` → 点「重试」前 `ok(...)` 回来，
  // 一条失败 → 重试 → 成功的回路不用重载页面就能走完。
  (window as unknown as Record<string, unknown>).__bakaMock = {
    scene,
    calls,
    /** 页内改窗口形态；派一次 resize 让 `useWindowState` 立刻对一次快照。 */
    frame: (next: Partial<typeof frameState>) => {
      frameState = { ...frameState, ...next };
      window.dispatchEvent(new Event('resize'));
      return frameState;
    },
    fail: (command: string) => (failing.add(command), true),
    ok: (command: string) => failing.delete(command),
    list: () => [...failing],
    /** 模拟服务端事件（如 baka:koujou-feedback）；返回是否有监听者。 */
    emit: (event: string, payload: unknown) => emitMockEvent(event, payload),
    /** 调整助手状态/下载进度并广播（设置页各状态视觉验收用）。 */
    helper: (id: 'mega' | 'yunx', patch: Partial<(typeof mockHelpers)['mega']>) => {
      const h = mockHelpers[id];
      if (!h) return null;
      Object.assign(h, patch);
      emitHelper(id);
      return { ...h };
    },
  };
  console.info(`[mock] 假宿主已装：scene=${scene || 'default'}，数据全部来自夹具`);
}
