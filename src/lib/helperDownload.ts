/**
 * 来源助手（网盘登录 / MEGA 下载）内置下载：薄 IPC 桥 + 事件订阅。
 *
 * 状态所有权在宿主（`launcher_source_helpers_*` 命令与 `baka:helper-download` 事件）；
 * 下载跑在引擎的进程级线程里，关掉对话框、切走页面都不会中断——「后台下载」不是
 * 前端计时器，而是宿主自己在跑。
 *
 * 解耦入口：`ensureHelpers()` —— 任何「要用到助手」的地方（设置页按钮、登录动作、
 * 未来的 MEGA 安装流水线）只调它，不关心下载地址、验签与安装；两个助手都就绪时安静
 * 返回、不弹框。
 */
import { useSyncExternalStore } from 'react';
import { listen } from '@tauri-apps/api/event';
import { sources } from '../api/client';
import type { HelperDownload } from '../api/types';

export interface HelperDownloadSnapshot {
  /** 下载框是否可见；关闭只隐藏，不中断宿主下载。 */
  open: boolean;
  items: HelperDownload[];
}

let snapshot: HelperDownloadSnapshot = { open: false, items: [] };

const listeners = new Set<() => void>();

function setSnapshot(patch: Partial<HelperDownloadSnapshot>) {
  snapshot = { ...snapshot, ...patch };
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 订阅完整快照（下载框用）：进度事件会让它重渲染，但只重渲染这张小框。 */
export function useHelperDownloads(): HelperDownloadSnapshot {
  return useSyncExternalStore(subscribe, () => snapshot);
}

/**
 * 后台正在下载的助手数量（壳的任务角标用）。
 * 返回标量，10 Hz 进度事件不会让壳重渲染；只有数量变化才惊动。
 */
export function useActiveHelperDownloadCount(): number {
  return useSyncExternalStore(
    subscribe,
    () => snapshot.items.filter((item) => item.state === 'downloading').length,
  );
}

/** 只订阅某一个助手（进度 10 Hz 只重渲染这张小卡，不惊动整页）。 */
export function useHelperDownloadItem(id: string): HelperDownload | null {
  return useSyncExternalStore(subscribe, () =>
    snapshot.items.find((item) => item.id === id) ?? null,
  );
}

/**
 * 只看状态、不看进度：返回 `mega:downloading,yunx:done` 这样的稳定字符串。
 * 设置页订阅它——10 Hz 的进度事件不会重渲染整页，状态跳变才重渲染。
 */
export function useHelperStates(): string {
  return useSyncExternalStore(subscribe, () =>
    snapshot.items.map((item) => `${item.id}:${item.state}`).join(','),
  );
}

function supported(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

let wired = false;
let lastEventAt = 0;
let refreshSeq = 0;

/** 全局只挂一次 `baka:helper-download`；事件是下载状态的权威增量。 */
function ensureWired() {
  if (wired || !supported()) return;
  wired = true;
  void listen<HelperDownload>('baka:helper-download', (event) => {
    const item = event.payload;
    if (!item?.id) return;
    lastEventAt = Date.now();
    const exists = snapshot.items.some((it) => it.id === item.id);
    const items = exists
      ? snapshot.items.map((it) => (it.id === item.id ? item : it))
      : [...snapshot.items, item];
    setSnapshot({ items });
  }).catch(() => {
    wired = false;
  });
}

function normalize(items: HelperDownload[] | null | undefined): HelperDownload[] {
  return Array.isArray(items) ? items.filter((item) => item && typeof item.id === 'string') : [];
}

/**
 * 命令快照与已在手里的状态合并：`launcher_source_helpers_state` 可能在下载命令之后
 * 才返回旧快照（发出时还没开始下载），不能让 idle 把 downloading 倒回去、让进度倒退。
 * 终态（done / failed）以宿主快照为准。
 */
function mergeHostSnapshot(
  prev: HelperDownload[],
  next: HelperDownload[],
): HelperDownload[] {
  const byId = new Map(prev.map((item) => [item.id, item]));
  return next.map((item) => {
    const old = byId.get(item.id);
    if (old && (old.state === 'downloading' || old.state === 'failed') && item.state === 'idle') {
      return old;
    }
    return item;
  });
}

/**
 * 拉一次宿主权威状态；期间若已收到事件，以事件为准，不让旧快照把进度倒回去。
 */
export async function refreshHelperDownloads(): Promise<HelperDownload[]> {
  ensureWired();
  const seq = ++refreshSeq;
  const startedAt = Date.now();
  const items = normalize(await sources.helpersState());
  // 更晚发起的刷新已经发出时，先发后至的旧快照不能回头覆盖它。
  if (seq !== refreshSeq) return snapshot.items;
  if (lastEventAt >= startedAt) return snapshot.items;
  if (items.length > 0) {
    setSnapshot({ items: mergeHostSnapshot(snapshot.items, items) });
  }
  return items;
}

async function startDownloads(helperId?: string): Promise<void> {
  // 定向下载先乐观进入 downloading：旧 failed 快照不能让弹窗在宿主线程启动前又打回失败面。
  if (helperId) {
    const exists = snapshot.items.some((item) => item.id === helperId);
    const optimistic: HelperDownload = {
      id: helperId,
      state: 'downloading',
      done: 0,
      total: 0,
      error: null,
    };
    setSnapshot({
      items: exists
        ? snapshot.items.map((item) =>
            item.id === helperId ? { ...optimistic, done: item.state === 'downloading' ? item.done : 0, total: item.state === 'downloading' ? item.total : 0 } : item,
          )
        : [...snapshot.items, optimistic],
    });
    lastEventAt = Date.now();
  }
  const startedAt = Date.now();
  try {
    const items = normalize(await sources.downloadHelpers(helperId));
    if (lastEventAt <= startedAt && items.length > 0) {
      setSnapshot({ items: mergeHostSnapshot(snapshot.items, items) });
    }
  } catch {
    // 启动失败：未完成的标成 failed，让对话框给出重试面，而不是永远停在等待下载。
    // 定向下载只把目标助手标失败，别误伤其它助手的 idle/done 状态；快照里还没有目标时也要补一条。
    const hasTarget = helperId ? snapshot.items.some((item) => item.id === helperId) : true;
    let items = snapshot.items.map((item) => {
      if (item.state === 'done') return item;
      if (helperId && item.id !== helperId) return item;
      return { ...item, state: 'failed' as const, error: item.error ?? null };
    });
    if (!hasTarget && helperId) {
      items = [
        ...items,
        {
          id: helperId,
          state: 'failed' as const,
          done: 0,
          total: 0,
          error: { code: 'LAUNCHER_SOURCE_HELPER_UNAVAILABLE' },
        },
      ];
    }
    if (items.length === 0) {
      // 宿主没给过任何快照且启动命令直接失败：补出两张失败面，别让弹窗空白卡在等待态。
      items = ['mega', 'yunx'].map((id) => ({
        id,
        state: 'failed' as const,
        done: 0,
        total: 0,
        error: null,
      }));
    }
    setSnapshot({ items });
  }
}

/** 只下载指定助手（门控弹窗 / 设置页单张卡片用）；进度仍走全局 `baka:helper-download` 事件。 */
export function downloadHelper(helperId: string): Promise<void> {
  ensureWired();
  return startDownloads(helperId);
}

/** 取消指定助手下载；宿主返回/事件的 `cancelled` 终态合并进快照。 */
export async function cancelHelperDownload(helperId: string): Promise<void> {
  ensureWired();
  const startedAt = Date.now();
  const items = normalize(await sources.cancelHelpers(helperId));
  if (lastEventAt <= startedAt && items.length > 0) {
    setSnapshot({ items });
  }
}

/**
 * 用到助手时的唯一入口：确保两个来源助手就位。
 *
 * - 都装好了：静默返回，不弹框；
 * - 有缺失/失败/正在下载：打开下载框，并让宿主在后台开始/接续下载（进度走事件）。
 *
 * 以后接入新场景（例如安装 MEGA 来源前）只需 `await ensureHelpers()`，不碰下载细节。
 */
export async function ensureHelpers(): Promise<void> {
  ensureWired();
  let items: HelperDownload[] | null = null;
  try {
    items = await refreshHelperDownloads();
  } catch {
    // 旧装配 / 宿主不可用：仍然开框，下面的下载命令失败会落成错误面。
  }
  if (items && items.length > 0 && items.every((item) => item.state === 'done')) {
    return;
  }
  setSnapshot({ open: true });
  await startDownloads();
}

/** 关闭下载框（= 转后台）：宿主下载线程继续跑，进度照发。 */
export function closeHelperDialog(): void {
  setSnapshot({ open: false });
}