/**
 * 实例本体更新结论：宿主是权威源，这里只做事件投影与订阅。
 *
 * 批量检查走任务中心（任务 kind `instanceCheckAll`，可取消），逐实例结论由
 * `baka:launcher-instance-updates` 事件推进 store；不做轮询（AGENTS §3）。
 * 详情页的单实例检查结论也并入同一张表，库页列表不必等下一次批量检查。
 */
import { useSyncExternalStore } from 'react';
import { catalog as catalogApi } from '../api/client';
import type {
  InstanceUpdateDto,
  InstanceUpdatesEvent,
  TaskDto,
  UpdateCheckDto,
} from '../api/types';
import { upsertTask } from './launcher';

interface InstanceUpdatesState {
  /** 每个实例最新一条结论；`done` 时由全量结果整体替换，`cancelled` 保留已到达的逐条。 */
  byId: Record<string, InstanceUpdateDto>;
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

const store = createStore<InstanceUpdatesState>({ byId: {} });

function applyItem(update: InstanceUpdateDto) {
  const current = store.get();
  store.set({ byId: { ...current.byId, [update.instanceId]: update } });
}

function indexResults(results: InstanceUpdateDto[]): Record<string, InstanceUpdateDto> {
  const byId: Record<string, InstanceUpdateDto> = {};
  for (const update of results) byId[update.instanceId] = update;
  return byId;
}

/** 详情页单实例检查的结论并入列表投影；单实例 DTO 不回实例名与检查时间，这里补齐。 */
export function applySingleCheck(instanceId: string, dto: UpdateCheckDto) {
  const update: InstanceUpdateDto = {
    instanceId,
    instanceName: '',
    state: dto.state,
    confidence: dto.confidence,
    inferred: dto.inferred,
    reason: dto.reason,
    action: dto.action,
    entryId: dto.entryId,
    entryName: dto.entryName,
    installedAt: dto.installedAt,
    latestUpdatedAt: dto.latestUpdatedAt,
    evidence: dto.evidence,
    checkedAt: new Date().toISOString(),
    error: null,
  };
  applyItem(update);
}

/** 发起批量检查：命令先回任务快照，立刻落任务 store，按钮不等事件到达。 */
export async function startInstanceCheckAll(force = true): Promise<TaskDto> {
  const task = await catalogApi.checkAllUpdates(force);
  upsertTask(task);
  return task;
}

/** 列表行只订阅自己那一片结论；没变就是同一个对象引用，不重渲染整页。 */
export function useInstanceUpdate(instanceId: string): InstanceUpdateDto | undefined {
  return useSyncExternalStore(
    store.subscribe,
    () => store.get().byId[instanceId],
  );
}

let wired = false;

/** 库页 / 详情页挂载时调用一次：先挂事件监听；批量命令返回与任务中心照常工作。 */
export function initInstanceUpdates() {
  if (wired) return;
  wired = true;
  void (async () => {
    const { listen } = await import('@tauri-apps/api/event').catch(() => ({ listen: null }));
    if (!listen) {
      wired = false;
      return;
    }
    try {
      await listen<InstanceUpdatesEvent>('baka:launcher-instance-updates', (event) => {
        const payload = event.payload;
        if (!payload) return;
        if (payload.phase === 'item' && payload.update) {
          applyItem(payload.update);
        } else if (payload.phase === 'done') {
          // done 是全量权威结果：整体替换，顺手清掉检查期间已移除实例的旧结论。
          store.set({ byId: indexResults(payload.results ?? []) });
        }
        // cancelled：保留已到达的逐条结论，不清空。
      });
    } catch {
      // 事件桥挂不上不是致命错：命令返回的任务与详情页单查仍可用；允许下次挂载重试。
      wired = false;
    }
  })();
}
