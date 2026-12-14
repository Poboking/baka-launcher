/**
 * 自更新：薄 IPC 桥 + 事件订阅。
 *
 * 状态所有权在宿主（`launcher_update_*` 命令与 `baka:update` 事件）：
 * - `runtime`：下载 / 校验 / 待装 / 失败的实时状态，关闭面板再打开也能接着看；
 * - `check`：最近一次检查结论（current / available / blocked），与下载状态分两片，
 *   一次检查不会覆盖正在进行的下载；
 * - `seenVersion`：玩家已看过的版本号（localStorage 持久化），红点按它判定。
 *
 * 两条检查入口：
 * - 玩家点开更新面板：`checkForUpdate(true)`，手动检查永远不受 24h 限频；
 * - 冷启动 90 s 后静默查一次：`checkInBackground()`，24h 最多一次，失败静默。
 *
 * 浏览器预览（`?mock=1`）里没有 IPC，`updateSupported()` 为 false，界面据此藏掉入口。
 */
import { useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

/* --------------------------------- 类型 --------------------------------- */

/** 与 `src-tauri/src/core/error.rs` 的 `LauncherErrorDto` 同形。 */
export interface UpdateError {
  code?: string;
  message?: string;
  detail?: string | null;
}

export type UpdateCheckPhase = 'current' | 'available' | 'blocked';

/** `launcher_update_check` 返回。 */
export interface UpdateCheckResult {
  phase: UpdateCheckPhase;
  currentVersion: string;
  version?: string;
  notes?: string;
  source?: string;
  error?: UpdateError;
}

export type UpdateRuntimePhase = 'idle' | 'downloading' | 'verifying' | 'ready' | 'failed';

/** `launcher_update_state` 返回与 `baka:update` 事件 payload 同形。 */
export interface UpdateState {
  phase: UpdateRuntimePhase;
  version?: string;
  received: number;
  total?: number;
  percent?: number;
  skipVersion?: string;
  canRollback: boolean;
  source?: string;
  error?: UpdateError;
}

/** 旧面板用过的摘要类型，保留导出以免外部引用断裂。 */
export interface UpdateInfo {
  version: string;
  notes: string | null;
}

/** 旧面板的结果联合，保留导出。 */
export type UpdatePhase =
  | 'checking'
  | 'available'
  | 'downloading'
  | 'ready'
  | 'current'
  | 'failed';

export interface UpdateOutcome {
  phase: UpdatePhase;
  info?: UpdateInfo;
  percent?: number;
  message?: string;
}

/* -------------------------------- 常量 -------------------------------- */

/** 静默检查的起始延迟：首帧之后再动手，冷启动路径不碰网络。 */
export const SILENT_CHECK_DELAY_MS = 90_000;
/** 静默检查的最小间隔；只约束后台静默检查，手动检查不受限。 */
const SILENT_CHECK_EVERY_MS = 24 * 60 * 60 * 1000;
const LAST_CHECK_KEY = 'baka.update.lastCheckAt';
/** 玩家已看过的版本号：看过即消，出现更高版本才再亮红点。 */
const SEEN_VERSION_KEY = 'baka.update.seenVersion';

/* -------------------------------- 工具 -------------------------------- */

/** 浏览器预览（`?mock=1`）里没有 IPC，界面据此把入口藏掉。 */
export function updateSupported(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/** 宿主抛的是 `LauncherErrorDto`，字符串也能兜成同一形状。 */
export function normalizeUpdateError(raw: unknown): UpdateError {
  if (typeof raw === 'object' && raw !== null) {
    const value = raw as UpdateError;
    return {
      code: value.code,
      message: value.message,
      detail: value.detail ?? null,
    };
  }
  return { code: undefined, message: String(raw), detail: null };
}

function readSeenVersion(): string | null {
  try {
    return window.localStorage.getItem(SEEN_VERSION_KEY);
  } catch {
    return null;
  }
}

/* ------------------------------ 外部 store ------------------------------ */

export interface UpdateStoreSnapshot {
  /** 宿主持有的下载 / 待装 / 失败状态（事件 + state 命令投影）。 */
  runtime: UpdateState | null;
  /** 最近一次检查结论。 */
  check: UpdateCheckResult | null;
  /** 已看过的版本号（持久化）。 */
  seenVersion: string | null;
  /** 已发起安装、安装器正在接管进程：面板进入收尾态，不再给重启按钮。 */
  installing: boolean;
}

let snapshot: UpdateStoreSnapshot = {
  runtime: null,
  check: null,
  seenVersion: readSeenVersion(),
  installing: false,
};

const listeners = new Set<() => void>();

function setSnapshot(patch: Partial<UpdateStoreSnapshot>) {
  snapshot = { ...snapshot, ...patch };
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 订阅更新状态；组件只取自己需要的切片，状态变化才重渲染。 */
export function useUpdateStore(): UpdateStoreSnapshot {
  return useSyncExternalStore(subscribe, () => snapshot);
}

/** 非 React 环境（面板挂载 effect）读当前快照。 */
export function getUpdateSnapshot(): UpdateStoreSnapshot {
  return snapshot;
}

/* ----------------------------- 事件订阅 ----------------------------- */

let listenerReady: Promise<void> | null = null;
let lastEventAt = 0;

/** 全局只挂一次 `baka:update`；事件是 runtime 状态的权威增量。模块生命周期与页面一致，无需解绑。 */
function ensureListener(): Promise<void> | null {
  if (!updateSupported()) return null;
  if (listenerReady) return listenerReady;
  listenerReady = listen<UpdateState>('baka:update', (event) => {
    lastEventAt = Date.now();
    const state = event.payload;
    // 下载 / 校验开始说明安装流程尚未触发；失败则清掉安装收尾标记。
    const installing =
      state.phase === 'downloading' || state.phase === 'verifying' || state.phase === 'failed'
        ? false
        : snapshot.installing;
    setSnapshot({ runtime: state, installing });
  })
    .then(() => undefined)
    .catch(() => {
      listenerReady = null;
    });
  return listenerReady;
}

/* ------------------------------ 状态恢复 ------------------------------ */

/**
 * 拉一次宿主权威状态（启动 / 打开面板时）。
 * 拉取期间若已收到事件，以事件为准，不用旧快照覆盖实时进度。
 */
export async function refreshUpdateState(): Promise<UpdateState | null> {
  if (!updateSupported()) return null;
  ensureListener();
  const startedAt = Date.now();
  try {
    const state = await invoke<UpdateState>('launcher_update_state');
    if (lastEventAt > startedAt) return snapshot.runtime;
    setSnapshot({ runtime: state });
    return state;
  } catch {
    // 宿主命令尚未注册（旧装配 / 浏览器回路）：保持空态，面板内检查会给出失败面。
    return null;
  }
}

/* -------------------------------- 检查 -------------------------------- */

/**
 * 手动 / 静默检查。`force=true` 由宿主绕过自身缓存与限频；
 * 前端的 24h 闸门只在 `checkInBackground` 里，手动调用永远直达。
 * 检查结论只写 `check` 切片，不碰 `runtime`，进行中的下载不会被覆盖。
 */
export async function checkForUpdate(force = false): Promise<UpdateCheckResult> {
  if (!updateSupported()) {
    throw new Error('update unsupported');
  }
  ensureListener();
  try {
    const result = await invoke<UpdateCheckResult>('launcher_update_check', { force });
    setSnapshot({ check: result });
    return result;
  } catch (raw) {
    const result: UpdateCheckResult = {
      phase: 'blocked',
      currentVersion: '',
      error: normalizeUpdateError(raw),
    };
    setSnapshot({ check: result });
    return result;
  }
}

/**
 * 静默查一次：24 小时内只查一次，失败吞掉（断网 / 代理没开是常态，不该弹错）。
 * 返回 `null` 表示"这次没查"（不支持、刚查过）。时间戳在发起前就落盘：
 * 宁可断网那次白标记一天，也不要每次启动都去敲一遍清单。
 */
export async function checkInBackground(): Promise<UpdateCheckResult | null> {
  if (!updateSupported()) return null;
  let last = 0;
  try {
    last = Number(window.localStorage.getItem(LAST_CHECK_KEY) ?? 0) || 0;
  } catch {
    // 存储不可用（隐私模式）：照查，只是限频失效。
  }
  if (Date.now() - last < SILENT_CHECK_EVERY_MS) return null;
  try {
    window.localStorage.setItem(LAST_CHECK_KEY, String(Date.now()));
  } catch {
    // 同上：存不下不影响本次结果。
  }
  try {
    return await checkForUpdate(false);
  } catch {
    return null;
  }
}

/* ------------------------------ 下载/安装 ------------------------------ */

/** 开始或继续下载（宿主断点续传）；进度与终态走 `baka:update` 事件。 */
export async function downloadUpdate(): Promise<UpdateState> {
  if (!updateSupported()) throw new Error('update unsupported');
  ensureListener();
  setSnapshot({ installing: false });
  const state = await invoke<UpdateState>('launcher_update_download');
  setSnapshot({ runtime: state });
  return state;
}

/** 取消下载；宿主清理暂存并回 idle / failed。 */
export async function cancelUpdate(): Promise<UpdateState> {
  if (!updateSupported()) throw new Error('update unsupported');
  ensureListener();
  const state = await invoke<UpdateState>('launcher_update_cancel');
  setSnapshot({ runtime: state });
  return state;
}

/** 跳过指定版本：宿主持久化，后续检查不再对同一版本提示。 */
export async function skipUpdate(version: string): Promise<UpdateState> {
  if (!updateSupported()) throw new Error('update unsupported');
  ensureListener();
  const state = await invoke<UpdateState>('launcher_update_skip', { version });
  setSnapshot({ runtime: state });
  return state;
}

/** 安装已下载并验签的包；NSIS passive 由安装器接管进程，前端不做 relaunch。 */
export async function installUpdate(): Promise<UpdateState> {
  if (!updateSupported()) throw new Error('update unsupported');
  ensureListener();
  setSnapshot({ installing: true });
  try {
    const state = await invoke<UpdateState>('launcher_update_install');
    setSnapshot({ runtime: state });
    return state;
  } catch (raw) {
    // 被闸门拦下（如有游戏在跑）：回到可重试状态，错误交给面板折叠详情。
    setSnapshot({ installing: false });
    throw raw;
  }
}

/** 回滚到上一版（宿主保留安装包留档）。 */
export async function rollbackUpdate(): Promise<UpdateState> {
  if (!updateSupported()) throw new Error('update unsupported');
  ensureListener();
  const state = await invoke<UpdateState>('launcher_update_rollback');
  setSnapshot({ runtime: state });
  return state;
}

/* -------------------------------- 红点 -------------------------------- */

/** 当前候选版本：下载/待装状态优先，其次最近一次检查。 */
export function selectUpdateVersion(snapshot: UpdateStoreSnapshot): string | null {
  return snapshot.runtime?.version ?? snapshot.check?.version ?? null;
}

/**
 * 红点判定：有候选版本、未被跳过、且玩家没看过。
 * 看过即消；出现更高版本（版本号变化）才再亮。
 */
export function selectUpdateDot(snapshot: UpdateStoreSnapshot): boolean {
  const version = selectUpdateVersion(snapshot);
  if (!version) return false;
  if (snapshot.runtime?.skipVersion === version) return false;
  if (snapshot.seenVersion === version) return false;
  return true;
}

/** 标记某版本已看过（默认当前候选）；持久化，重启后红点不再为它亮。 */
export function markUpdateSeen(version?: string): void {
  const target = version ?? selectUpdateVersion(snapshot);
  if (!target) return;
  try {
    window.localStorage.setItem(SEEN_VERSION_KEY, target);
  } catch {
    // 存不下只影响跨重启记忆，本次会话仍消点。
  }
  setSnapshot({ seenVersion: target });
}

/** 下载流水线是否进行中（下载 / 校验）；此时不发起检查、不覆盖进度。 */
export function isUpdateActivePhase(phase: UpdateRuntimePhase | undefined): boolean {
  return phase === 'downloading' || phase === 'verifying';
}
