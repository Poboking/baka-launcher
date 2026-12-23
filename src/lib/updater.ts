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
 * - 玩家点开更新面板：`checkForUpdate(true)`；
 * - 每次冷启动首帧后静默查一次：`checkInBackground()`，force 直查发布源，失败静默；
 *   查到新版由调用方弹更新面板（跳过版本由宿主 decide 过滤，不会重复弹）。
 *
 * 浏览器预览（`?mock=1`）里没有 IPC，`updateSupported()` 为 false，界面据此藏掉入口。
 */
import { useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

/** 与 `src-tauri/src/core/error.rs` 的 `LauncherErrorDto` 同形。 */
export interface UpdateError {
  code?: string;
  message?: string;
  detail?: string | null;
}

export type UpdateCheckPhase = 'current' | 'available' | 'blocked';

export interface UpdateCheckResult {
  phase: UpdateCheckPhase;
  currentVersion: string;
  version?: string;
  notes?: string;
  source?: string;
  error?: UpdateError;
}

export type UpdateRuntimePhase = 'idle' | 'downloading' | 'verifying' | 'ready' | 'failed';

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

/** 静默检查的起始延迟：首帧之后再动手，冷启动路径不碰网络；到点查一次，有新版就弹面板。 */
export const SILENT_CHECK_DELAY_MS = 8_000;
/** 玩家已看过的版本号：看过即消，出现更高版本才再亮红点。 */
const SEEN_VERSION_KEY = 'baka.update.seenVersion';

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

export interface UpdateStoreSnapshot {
  runtime: UpdateState | null;
  check: UpdateCheckResult | null;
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

export function useUpdateStore(): UpdateStoreSnapshot {
  return useSyncExternalStore(subscribe, () => snapshot);
}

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
    if (lastEventAt >= startedAt) return snapshot.runtime;
    setSnapshot({ runtime: state });
    return state;
  } catch {
    return null;
  }
}

/**
 * 手动 / 静默检查。`force=true` 由宿主绕过自身缓存与限频。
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
 * 冷启动静默查一次（每次启动都查）：force 直达发布源，不吃宿主清单缓存，
 * 否则 6h 内重启会拿旧清单错过刚发的新版。失败吞掉（断网 / 代理没开是常态，
 * 不该弹错）；`checkForUpdate` 已把失败兜成 blocked，调用方只认 available。
 */
export async function checkInBackground(): Promise<UpdateCheckResult | null> {
  if (!updateSupported()) return null;
  return checkForUpdate(true);
}

/** 开始或继续下载（宿主断点续传）；进度与终态走 `baka:update` 事件。 */
export async function downloadUpdate(): Promise<UpdateState> {
  if (!updateSupported()) throw new Error('update unsupported');
  ensureListener();
  setSnapshot({ installing: false });
  const state = await invoke<UpdateState>('launcher_update_download');
  setSnapshot({ runtime: state });
  return state;
}

/** 取消下载；宿主回 idle / failed。分段留在盘上，本次运行内再次下载可续传。 */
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

/** 安装已下载并验签的包；NSIS 以 /S 静默替换、/R 拉起新版本，前端不做 relaunch。 */
export async function installUpdate(): Promise<UpdateState> {
  if (!updateSupported()) throw new Error('update unsupported');
  // 双触发（连点 / 面板重渲染）会拉起两个安装器互相抢 exe；状态里已在装就直接拒绝。
  if (snapshot.installing) throw new Error('update install in progress');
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

/** 当前候选版本：下载/待装状态优先，其次「确实有新版本」的检查结果。
 *
 * idle 的 runtime.version 由宿主用缓存清单跑过 decide：只有 Available 才会保留，
 * 中断续传锚点 / 旧版本残留一律被清空。check 只有 available 才带 version。
 */
export function selectUpdateVersion(snapshot: UpdateStoreSnapshot): string | null {
  const runtime = snapshot.runtime;
  if (runtime && runtime.phase !== 'idle') return runtime.version ?? null;
  if (runtime?.version) return runtime.version;
  const check = snapshot.check;
  if (check?.phase === 'available') return check.version ?? null;
  return null;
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
  }
  setSnapshot({ seenVersion: target });
}
