/**
 * 三个外部 store（库 / 进程 / 任务）+ 一条事件桥。
 *
 * 为什么不用 Context：进度事件 10 Hz，Context 会让整棵树重渲染。这里每个订阅者只取
 * 自己那一片快照，没变就是同一个引用（`useSyncExternalStore` 按 Object.is 比对）。
 * 事件只在 `bootstrap()` 里挂一次；不做全局轮询，窗口聚焦时 reconcile 一次。
 */
import { useSyncExternalStore } from 'react';
import { library as libraryApi, process as processApi, tasks as taskApi } from '../api/client';
import type { InstanceDto, LauncherError, ProcessStatus, TaskDto } from '../api/types';

/* -------------------------------- 工具 -------------------------------- */

function toError(raw: unknown): LauncherError {
  if (typeof raw === 'object' && raw !== null) {
    const value = raw as LauncherError;
    return { code: value.code, message: value.message, detail: value.detail };
  }
  return { message: String(raw) };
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

/* --------------------------------- 库 --------------------------------- */

interface LibraryState {
  items: InstanceDto[];
  loaded: boolean;
  error: LauncherError | null;
}

const libraryStore = createStore<LibraryState>({ items: [], loaded: false, error: null });

export async function refreshLibrary() {
  try {
    const items = await libraryApi.list();
    libraryStore.set({ items, loaded: true, error: null });
  } catch (raw) {
    libraryStore.set({ ...libraryStore.get(), loaded: true, error: toError(raw) });
  }
}

export function reportError(error: LauncherError | null) {
  libraryStore.set({ ...libraryStore.get(), error });
}

/** 任何 catch 到的值 → 一次错误面（宿主抛的是 `LauncherErrorDto`，字符串也能兜）。 */
export function reportFrom(raw: unknown) {
  reportError(toError(raw));
}

export function useLibrary() {
  return useSyncExternalStore(libraryStore.subscribe, libraryStore.get);
}

/* -------------------------------- 进程 -------------------------------- */

interface ProcessState {
  byId: Record<string, ProcessStatus>;
}

const processStore = createStore<ProcessState>({ byId: {} });

export async function refreshProcesses() {
  try {
    const list = await processApi.list();
    const byId: Record<string, ProcessStatus> = {};
    for (const status of list) byId[status.instanceId] = status;
    processStore.set({ byId });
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

export async function refreshTasks() {
  try {
    taskStore.set(indexTasks(await taskApi.list()));
  } catch {
    // 同上：任务表读不到只影响任务中心，不影响库。
  }
}

export function upsertTask(task: TaskDto) {
  const all = taskStore.get().all.filter((item) => item.id !== task.id);
  all.unshift(task);
  taskStore.set(indexTasks(all.slice(0, 200)));
}

export function useTasks() {
  return useSyncExternalStore(taskStore.subscribe, taskStore.get);
}

export function useTaskFor(instanceId: string) {
  return useSyncExternalStore(
    taskStore.subscribe,
    () => taskStore.get().activeByInstance[instanceId],
  );
}

/* -------------------------------- 事件桥 -------------------------------- */

interface ProcessEvent {
  status?: ProcessStatus;
}

interface TaskEvent {
  task?: TaskDto;
}

let wired = false;

/** 启动时调用一次：先拉一遍全量，再挂事件。 */
export async function bootstrap() {
  await Promise.all([refreshLibrary(), refreshProcesses(), refreshTasks()]);
  if (wired) return;
  wired = true;

  // 事件模块动态载入：首屏只认 `invoke`，事件桥等第一帧之后再挂（主包预算）。
  // 事件桥挂不上不是致命错：库/详情仍可手动刷新，只是不自动跟随。
  const { listen } = await import('@tauri-apps/api/event').catch(() => ({ listen: null }));
  if (!listen) return;

  await Promise.all([
    listen('baka:launcher-instance', () => {
      void refreshLibrary();
    }),
    listen<ProcessEvent>('baka:launcher-process', (event) => {
      const status = event.payload?.status;
      if (status) patchProcess(status);
    }),
    listen<TaskEvent>('baka:launcher-task', (event) => {
      const task = event.payload?.task;
      if (!task) return;
      upsertTask(task);
      if (task.state === 'failed' && task.error) {
        reportError(task.error);
      }
      if (task.state === 'succeeded' || task.state === 'failed' || task.state === 'cancelled') {
        void refreshLibrary();
      }
    }),
  ]);

  // 窗口重新聚焦：一次 reconcile（事件可能因为窗口隐藏被合并掉）。
  window.addEventListener('focus', () => {
    void refreshLibrary();
    void refreshProcesses();
    void refreshTasks();
  });
}
