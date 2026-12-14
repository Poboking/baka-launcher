/**
 * 工坊包更新提醒：宿主是权威源，这里只做投影、事件订阅与命令调用。
 *
 * 冷启动零网络：`initWorkshopUpdates` 只读 `launcher_workshop_update_state`
 * （宿主落盘结论）回显，不主动检查；真正的检查只在玩家进入工坊视图时由 App 触发，
 * 宿主侧 TTL 决定是否联网。收到 `baka:workshop-updates` 事件后重读一次结论刷新计数，
 * 不做轮询（AGENTS §3）。
 */
import { useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';

export type WorkshopUpdateStatus = 'latest' | 'update_available' | 'unknown';

export interface WorkshopPackageUpdate {
  packageId: string;
  installedVersion: string;
  latestVersion: string | null;
  status: WorkshopUpdateStatus;
  reason?: string | null;
}

export interface WorkshopUpdatesState {
  schemaVersion: number;
  checkedAt: number;
  stale: boolean;
  updates: WorkshopPackageUpdate[];
}

/** 玩家已读的检查结论：与更新红点 seenVersion 同思路，按 checkedAt 判定是否重点。 */
const SEEN_KEY = 'baka.workshop.seen';

export interface WorkshopSeen {
  count: number;
  checkedAt: number;
}

interface WorkshopUpdatesStore {
  state: WorkshopUpdatesState | null;
  loaded: boolean;
  seen: WorkshopSeen | null;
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

function readSeen(): WorkshopSeen | null {
  if (typeof window === 'undefined') return null;
  try {
    const raw = window.localStorage.getItem(SEEN_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<WorkshopSeen>;
    if (typeof parsed.count === 'number' && typeof parsed.checkedAt === 'number') {
      return { count: parsed.count, checkedAt: parsed.checkedAt };
    }
    return null;
  } catch {
    return null;
  }
}

const store = createStore<WorkshopUpdatesStore>({
  state: null,
  loaded: false,
  seen: readSeen(),
});

export function applyWorkshopUpdates(state: WorkshopUpdatesState | null) {
  store.set({ state, loaded: true, seen: store.get().seen });
}

/** 启动零网络回显：只读宿主持久化结论；老宿主或无文件时保持空，不弹错。 */
export async function refreshWorkshopUpdateState() {
  try {
    const state = await invoke<WorkshopUpdatesState | null>(
      'launcher_workshop_update_state',
    );
    applyWorkshopUpdates(state);
  } catch {
    store.set({ state: null, loaded: true, seen: store.get().seen });
  }
}

/** 进入工坊视图 / 显式检查：`force` 跳过宿主 TTL。失败由宿主保留旧结论。 */
export async function checkWorkshopUpdates(force = false): Promise<WorkshopUpdatesState | null> {
  try {
    const state = await invoke<WorkshopUpdatesState>('launcher_workshop_update_check', {
      force,
    });
    applyWorkshopUpdates(state);
    return state;
  } catch {
    // 命令级异常（如旧宿主没有该命令）静默：通知面不出现，不打扰玩家。
    return null;
  }
}

export function useWorkshopUpdates(): WorkshopUpdatesState | null {
  return useSyncExternalStore(store.subscribe, () => store.get().state);
}

/** 通知面只认可更新包数；unknown/latest 不进计数。 */
export function workshopUpdateCount(state: WorkshopUpdatesState | null): number {
  return state?.updates.filter((update) => update.status === 'update_available').length ?? 0;
}

/**
 * rail 红点判定：有可更新包，且当前结论比玩家已读的更新（checkedAt 更大）。
 * 进工坊页不自动灭点（尚未处理）；玩家在工坊页点「已知悉」后才持久化已读。
 * 同一 checkedAt 的旧结论回显不重点；新检查拿到更新的 checkedAt 才再亮。
 */
export function selectWorkshopDot(
  state: WorkshopUpdatesState | null,
  seen: WorkshopSeen | null,
): boolean {
  if (!state || workshopUpdateCount(state) === 0) return false;
  if (seen && state.checkedAt <= seen.checkedAt) return false;
  return true;
}

/** 玩家在工坊页确认已知悉：把当前结论的 count/checkedAt 落 localStorage，红点灭。 */
export function markWorkshopUpdatesSeen(): void {
  const { state } = store.get();
  if (!state || workshopUpdateCount(state) === 0) return;
  const seen: WorkshopSeen = {
    count: workshopUpdateCount(state),
    checkedAt: state.checkedAt,
  };
  try {
    window.localStorage.setItem(SEEN_KEY, JSON.stringify(seen));
  } catch {
    // 存不下只影响跨重启记忆，本次会话仍灭点。
  }
  store.set({ ...store.get(), seen });
}

/** rail 红点订阅：只回布尔，结论/已读变化才重渲染。 */
export function useWorkshopUpdateDot(): boolean {
  const snapshot = useSyncExternalStore(store.subscribe, () => store.get());
  return selectWorkshopDot(snapshot.state, snapshot.seen);
}

let wired = false;

/** 启动时调用一次：先读持久化结论，再挂完成事件；事件只触发本地重读，不轮询。 */
export function initWorkshopUpdates() {
  if (wired) return;
  wired = true;
  void refreshWorkshopUpdateState();

  void (async () => {
    const { listen } = await import('@tauri-apps/api/event').catch(() => ({ listen: null }));
    if (!listen) return;
    try {
      await listen<{ count?: number; checkedAt?: number; stale?: boolean }>(
        'baka:workshop-updates',
        () => {
          void refreshWorkshopUpdateState();
        },
      );
    } catch {
      // 事件桥挂不上不是致命错：进工坊时的命令返回仍会更新计数。
    }
  })();
}
