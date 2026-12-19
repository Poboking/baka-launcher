/**
 * 外部 store（库 / 进程 / 任务 / 清单）+ 一条事件桥。
 *
 * **状态所有权**：Rust 宿主是权威源（安装态、运行态、任务态、事务态），这里只是投影。
 * 恢复顺序固定为「先挂监听 → 再拉快照 → 放行比快照新的事件」；事件带 `seq`，
 * 晚到的旧事件直接丢弃。不要反过来写成「先拉全量再挂监听」——那中间的窗口就是丢事件窗口。
 *
 * 为什么不用 Context：进度事件 10 Hz，Context 会让整棵树重渲染。每个订阅者只取
 * 自己那一片快照，没变就是同一个引用（`useSyncExternalStore` 按 Object.is 比对）。
 * 不做全局轮询；窗口聚焦时对一次快照。
 */
import { useSyncExternalStore } from 'react';
import {
  catalog as catalogApi,
  library as libraryApi,
  process as processApi,
  snapshot as snapshotApi,
  tasks as taskApi,
} from '../api/client';
import type {
  CatalogPage,
  InstanceSummary,
  LauncherError,
  LauncherSnapshot,
  ProcessStatus,
  TaskDto,
} from '../api/types';
import { copy, f, kindText } from '../copy';
import { markStartup } from '../lib/startup-perf';
import { notify } from './notice';

/** 各面板（日志/存档/工坊）都要发同一种提示，统一从 store 出去，别各自 import notice。 */
export { notify } from './notice';

/* -------------------------------- 工具 -------------------------------- */

function toError(raw: unknown): LauncherError {
  if (typeof raw === 'object' && raw !== null) {
    const value = raw as LauncherError;
    return { code: value.code, message: value.message, detail: value.detail };
  }
  // Tauri 对 serde 反序列化失败、命令不存在等 IPC 层异常只给字符串，没有稳定 code。
  // 主行必须回落文案表（LAUNCHER_INTERNAL），原始串只进折叠技术详情，不能直接铺到玩家面前。
  return { code: 'LAUNCHER_INTERNAL', detail: String(raw) };
}

function createStore<T>(initial: T) {
  let snapshot = initial;
  const listeners = new Set<() => void>();
  return {
    get: () => snapshot,
    set(next: T) {
      snapshot = next;
      for (const listener of listeners) listener();
    },
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

/* -------------------------------- 库 -------------------------------- */

interface LibraryState {
  items: InstanceSummary[];
  loaded: boolean;
  error: LauncherError | null;
}

const libraryStore = createStore<LibraryState>({ items: [], loaded: false, error: null });

/**
 * 操作失败的错误面（右下角那张常驻的纸）与「库列表读不出来」是**两个**状态。
 *
 * 合成一个字段就会出这种事故：任务失败 → 弹错误面 → 同一条事件顺手刷一次库 →
 * `applyLibrary` 把 `error` 抹成 null → 玩家只看见一张闪过去的红纸。列表读失败
 * 则属于库页自己的空态（那里就地给重试），也不该被拿去当全局错误面。
 */
const errorStore = createStore<{ error: LauncherError | null }>({ error: null });

function applyLibrary(items: InstanceSummary[]) {
  libraryStore.set({ items, loaded: true, error: null });
}

export async function refreshLibrary() {
  try {
    applyLibrary(await libraryApi.list());
  } catch (raw) {
    libraryStore.set({ ...libraryStore.get(), loaded: true, error: toError(raw) });
  }
}

/**
 * 事件触发的库刷新：只在水位没被更新事件推进时落地。
 * 否则更旧的一次拉取会覆盖掉更新事件带来的状态。
 */
async function pullLibrary() {
  const mark = lastSeq;
  try {
    const items = await libraryApi.list();
    if (lastSeq === mark) applyLibrary(items);
  } catch {
    // 拉取失败不弹错：下一次事件或聚焦会对回来。
  }
}

/**
 * 事件驱动的库刷新合并器。
 *
 * 一次装包会连着冒 `baka:launcher-instance`：解包、落位、登记各一条。逐条拉一次
 * 全量 `list()` 是白花 IPC，且每次都换新数组 → 库页整张重渲染。60 ms 内只认第一次，
 * 后续事件共用那一次拉取的结果（`lastSeq` 已经在 `pullLibrary` 里保证不覆盖更新的水位）。
 */
let libraryPullTimer: number | null = null;

function schedulePullLibrary() {
  if (libraryPullTimer !== null) return;
  libraryPullTimer = window.setTimeout(() => {
    libraryPullTimer = null;
    void pullLibrary();
  }, 60);
}

export function reportError(error: LauncherError | null) {
  errorStore.set({ error });
}

/** 常驻错误面。只写在 `reportError` 里，只有玩家按「关闭」能清。 */
export function useErrorNotice(): LauncherError | null {
  return useSyncExternalStore(errorStore.subscribe, () => errorStore.get().error);
}

/** 任何 catch 到的值 → 一次错误面（宿主抛的是 `LauncherErrorDto`，字符串也能兜）。 */
export function reportFrom(raw: unknown) {
  reportError(toError(raw));
}

export function useLibrary() {
  return useSyncExternalStore(libraryStore.subscribe, libraryStore.get);
}

/**
 * 只取一条实例的名字（壳用它写标题）。
 *
 * 让壳订阅整个 `items` 是这类启动器最贵的错误：库每次刷新都是新数组、新对象，
 * 于是标题栏、图标栏、当前视图跟着整棵树重渲染一遍。这里把判据压成**一个字符串**，
 * 值没变就不重渲染 —— 订阅面越小，进度事件能惊动的东西越少。
 */
export function useInstanceName(instanceId: string | null): string | undefined {
  return useSyncExternalStore(libraryStore.subscribe, () =>
    instanceId
      ? libraryStore.get().items.find((item) => item.id === instanceId)?.name
      : undefined,
  );
}

/* -------------------------------- 进程 -------------------------------- */

interface ProcessState {
  byId: Record<string, ProcessStatus>;
}

const processStore = createStore<ProcessState>({ byId: {} });

function applyProcesses(list: ProcessStatus[]) {
  const byId: Record<string, ProcessStatus> = {};
  for (const status of list) byId[status.instanceId] = status;
  processStore.set({ byId });
}

export async function refreshProcesses() {
  try {
    applyProcesses(await processApi.list());
  } catch {
    // 进程读数拿不到不弹错：实例卡会退回到持久化 state。
  }
}

export function patchProcess(status: ProcessStatus) {
  const current = processStore.get().byId;
  processStore.set({ byId: { ...current, [status.instanceId]: status } });
}

export function useProcess(instanceId: string | null) {
  return useSyncExternalStore(processStore.subscribe, () =>
    instanceId ? processStore.get().byId[instanceId] : undefined,
  );
}

/** 有没有任何一个实例在跑。迁移数据目录前必须知道这件事：搬盘时进程还攥着文件句柄。 */
export function useAnyRunning() {
  return useSyncExternalStore(processStore.subscribe, () =>
    // 不能只看表里有没有条目：退出的记录会留着（详情页要显示退出码），
    // 那样玩过一次游戏之后迁移就永远点不动了。
    Object.values(processStore.get().byId).some(
      (status) =>
        status.state === 'running' || status.state === 'starting' || status.state === 'stopping',
    ),
  );
}

/* -------------------------------- 任务 -------------------------------- */

interface TaskState {
  all: TaskDto[];
  activeByInstance: Record<string, TaskDto>;
}

const taskStore = createStore<TaskState>({ all: [], activeByInstance: {} });

function indexTasks(list: TaskDto[]): TaskState {
  const activeByInstance: Record<string, TaskDto> = {};
  for (const task of list) {
    if (
      task.instanceId &&
      (task.state === 'queued' || task.state === 'running') &&
      !activeByInstance[task.instanceId]
    ) {
      activeByInstance[task.instanceId] = task;
    }
  }
  return { all: list, activeByInstance };
}

function applyTasks(list: TaskDto[]) {
  taskStore.set(indexTasks(list));
}

export async function refreshTasks() {
  try {
    applyTasks(await taskApi.list());
  } catch {
    // 同上：任务表读不到只影响任务中心，不影响库。
  }
}

export function upsertTask(task: TaskDto) {
  const before = taskStore.get().all.find((item) => item.id === task.id);
  const all = taskStore.get().all.filter((item) => item.id !== task.id);
  all.unshift(task);
  taskStore.set(indexTasks(all.slice(0, 200)));
  // 落终态 → 一条结果回执。**在这里判重**，因为它同时被事件桥和命令返回调用：
  // 同一个任务会从两条路进来，按"上一次是不是已经终态"去重，一次操作只弹一条。
  const settled = (state?: string) =>
    state === 'succeeded' || state === 'failed' || state === 'cancelled';
  if (settled(task.state) && !settled(before?.state)) announceTask(task);
}

export function useTasks() {
  return useSyncExternalStore(taskStore.subscribe, taskStore.get);
}

/**
 * 任务角标上的那个数字。
 *
 * 与 `useInstanceName` 同一条理由：订阅 `all` 会让 10 Hz 的进度事件把整个壳连同
 * 当前页一起重渲染；这里快照是**数字**，`useSyncExternalStore` 按值比较，进度再多也不惊动谁。
 */
export function useActiveTaskCount(): number {
  return useSyncExternalStore(
    taskStore.subscribe,
    () =>
      taskStore
        .get()
        .all.filter((task) => task.state === 'running' || task.state === 'queued').length,
  );
}

/** 数据目录迁移期间锁住写操作；快照是布尔值，10 Hz 进度不会带着库页重渲染。 */
export function useStorageMigrating() {
  return useSyncExternalStore(taskStore.subscribe, () =>
    taskStore.get().all.some(
      (task) =>
        task.kind === 'storage-migrate' &&
        (task.state === 'queued' || task.state === 'running'),
    ),
  );
}

export function useTaskFor(instanceId: string) {
  return useSyncExternalStore(
    taskStore.subscribe,
    () => taskStore.get().activeByInstance[instanceId],
  );
}

/** 任务落终态时的一句话说清结果：不做这一步，玩家只能自己去任务页翻。 */
function announceTask(task: TaskDto) {
  const kind = kindText(task.kind);
  if (task.state === 'succeeded') notify('ok', f(copy.notice.done, { kind }));
  else if (task.state === 'failed') notify('fail', f(copy.notice.failed, { kind }));
  else notify('info', f(copy.notice.cancelled, { kind }));
}

/* -------------------------------- 清单 -------------------------------- */

interface CatalogState {
  page: CatalogPage | null;
  loading: boolean;
  refreshing: boolean;
  /** 没有任何可用清单（种子也坏了）且联网失败。 */
  error: boolean;
  /** 已有清单但本次刷新/后台刷新失败：保留列表，仅给内联提示。 */
  refreshFailed: boolean;
}

const catalogStore = createStore<CatalogState>({
  page: null,
  loading: true,
  refreshing: false,
  error: false,
  refreshFailed: false,
});

let catalogPending: Promise<void> | null = null;
let catalogPendingForce = false;

/** 清单页投影；对话框打开时调 refreshCatalog，事件驱动的静默换表也走同一份状态。 */
export function useCatalog() {
  return useSyncExternalStore(catalogStore.subscribe, catalogStore.get);
}

/** 拉取清单；失败保留旧表/种子，只立错误标记，不弹错。 */
export async function refreshCatalog(force = false): Promise<void> {
  if (catalogPending) {
    if (catalogPendingForce || !force) return catalogPending;
    await catalogPending;
    return refreshCatalog(true);
  }
  const task = (async () => {
    catalogStore.set({
      ...catalogStore.get(),
      loading: true,
      refreshing: force,
      error: false,
      refreshFailed: false,
    });
    try {
      const page = await catalogApi.touhou(force);
      catalogStore.set({
        ...catalogStore.get(),
        page,
        loading: false,
        refreshing: false,
        error: false,
        refreshFailed: false,
      });
    } catch {
      const current = catalogStore.get();
      catalogStore.set({
        ...current,
        loading: false,
        refreshing: false,
        error: current.page === null,
        refreshFailed: current.page !== null,
      });
    }
  })();
  catalogPending = task;
  catalogPendingForce = force;
  try {
    await task;
  } finally {
    if (catalogPending === task) {
      catalogPending = null;
      catalogPendingForce = false;
    }
  }
}

/* ------------------------------- 同步协议 ------------------------------- */
/** 已处理的最高事件序号；快照把它抬到水位。 */
let lastSeq = 0;
/** 快照落地前，事件先排队——它们一定比快照新。 */
let synced = false;
const buffered: Array<() => void> = [];

function applySnapshot(snap: LauncherSnapshot) {
  applyLibrary(snap.instances);
  applyProcesses(snap.processes);
  applyTasks(snap.tasks);
  // 快照水位只升不降：它可能晚于已经处理过的事件返回。
  lastSeq = Math.max(lastSeq, snap.seq);
}

/** 拉一次完整快照：启动、重载、窗口聚焦都用它对齐。 */
export async function resync() {
  try {
    applySnapshot(await snapshotApi.get());
  } catch (raw) {
    libraryStore.set({ ...libraryStore.get(), loaded: true, error: toError(raw) });
  }
}

function acceptEvent(seq: unknown, apply: () => void) {
  if (typeof seq === 'number') {
    if (seq <= lastSeq) return;
    lastSeq = seq;
  }
  if (synced) apply();
  else buffered.push(apply);
}

/* -------------------------------- 事件桥 -------------------------------- */

interface SeqPayload {
  seq?: number;
}

interface ProcessEvent extends SeqPayload {
  status?: ProcessStatus;
}

interface TaskEvent extends SeqPayload {
  task?: TaskDto;
}

interface CatalogEventPayload {
  ok?: boolean;
  fetchedAt?: string;
  stale?: boolean;
  origin?: string;
  changed?: boolean;
  entryCount?: number;
  errorCode?: string;
  error?: string;
  detail?: string | null;
}

let wired = false;

/** 启动时调用一次：**先挂监听**，再拉快照，最后放行排队事件。 */
export async function bootstrap() {
  if (wired) return;
  wired = true;

  // 事件模块动态载入：首屏只认 `invoke`，事件桥等第一帧之后再挂（主包预算）。
  // 事件桥挂不上不是致命错：快照仍在，手动刷新也照常工作。
  const { listen } = await import('@tauri-apps/api/event').catch(() => ({ listen: null }));

  if (listen) {
    try {
      await Promise.all([
        listen<SeqPayload>('baka:launcher-instance', (event) => {
          acceptEvent(event.payload?.seq, schedulePullLibrary);
        }),
        listen<ProcessEvent>('baka:launcher-process', (event) => {
          const status = event.payload?.status;
          if (status) acceptEvent(event.payload?.seq, () => patchProcess(status));
        }),
        listen<TaskEvent>('baka:launcher-task', (event) => {
          const task = event.payload?.task;
          if (!task) return;
          acceptEvent(event.payload?.seq, () => {
            upsertTask(task);
            if (task.state === 'failed' && task.error) {
              reportError(task.error);
            }
            if (task.state === 'succeeded' || task.state === 'failed' || task.state === 'cancelled') {
              schedulePullLibrary();
            }
          });
        }),
        listen<CatalogEventPayload>('baka:catalog', (event) => {
          // 后台刷新成功：宿主已替换缓存，重取一次把新表投影到 store（不闪空、不弹错）。
          // stale:true 是刷新失败：旧缓存/种子原样保留，只给界面一个内联失败标记。
          if (event.payload?.stale === false) void refreshCatalog(false);
          else if (event.payload?.stale === true) {
            catalogStore.set({ ...catalogStore.get(), refreshFailed: true });
          }
        }),
        listen<{ stale?: boolean }>('baka:era-games', (event) => {
          // 网盘游戏是安装清单的一部分：其后台刷新落缓存后重新拉一次清单。
          if (event.payload?.stale === false) void refreshCatalog(false);
        }),
      ]);
    } catch {
      // 事件桥挂不上（插件没注册、老宿主）不是致命错：快照仍在，聚焦对账也在。
      // 但**不能**让它把后面的快照一起带走：那会把 `synced` 永远停在 false，
      // 此后每个事件都进缓冲区，界面只能靠一次聚焦才对回来。
    }
  }

  try {
    applySnapshot(await snapshotApi.get());
    markStartup('bootstrap_snapshot');
  } catch {
    // 老宿主或浏览器夹具没有快照命令：退回逐项拉取，语义仍然一致。
    await Promise.all([refreshLibrary(), refreshProcesses(), refreshTasks()]);
  }

  synced = true;
  for (const apply of buffered.splice(0)) apply();

  // 窗口重新聚焦：一次 reconcile（窗口隐藏期间事件可能被合并）。
  window.addEventListener('focus', () => {
    void resync();
  });
}
