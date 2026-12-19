/**
 * 安装前「网盘助手门控」的全局控制器。
 *
 * 与 `helperDownload.ts` 的区别：后者是设置页「下载全部助手」的清单状态；
 * 这里服务在线安装 / 口上资源安装——来源确实依赖外部助手且助手缺失/版本不符时，
 * 弹一次**只针对所需助手**的确认框，就绪后自动续跑被中断的安装动作。
 *
 * 续跑动作存在模块级 store 里（而不是组件 state），弹窗重渲染、调用方组件卸载都不丢。
 */
import { useSyncExternalStore } from 'react';
import type { HelperRequirement, LauncherError } from '../api/types';

export type HelperGatePhase = 'confirm' | 'working' | 'done' | 'failed';

/** 任务因网盘助手缺失/版本不符失败时宿主给出的稳定错误码。 */
export const HELPER_ERROR_CODES: ReadonlySet<string> = new Set([
  'LAUNCHER_SOURCE_HELPER_UNAVAILABLE',
  'LAUNCHER_SOURCE_HELPER_VERSION',
  'LAUNCHER_NETDISK_SIDECAR_UNAVAILABLE',
  'LAUNCHER_NETDISK_SIDECAR_VERSION',
]);

export function isHelperError(code: string | null | undefined): boolean {
  return Boolean(code && HELPER_ERROR_CODES.has(code));
}

export interface HelperGateState {
  open: boolean;
  requirements: HelperRequirement[];
  /** 本次门控只处理的助手 id（第一个未就绪项）；严禁「安装全部助手」。 */
  helperId: string | null;
  phase: HelperGatePhase;
  error: LauncherError | null;
  /** 助手就绪后自动执行的续跑动作（原始安装 / 失败任务 retry）。 */
  resume: (() => void | Promise<void>) | null;
  /** 单次门控版本号：旧异步完成/旧弹窗回调不能关掉后来打开的新门控。 */
  version: number;
}

const CLOSED: HelperGateState = {
  open: false,
  requirements: [],
  helperId: null,
  phase: 'confirm',
  error: null,
  resume: null,
  version: 0,
};

let state: HelperGateState = CLOSED;
const listeners = new Set<() => void>();

function setState(patch: Partial<HelperGateState>) {
  state = { ...state, ...patch };
  listeners.forEach((listener) => listener());
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function getSnapshot() {
  return state;
}

/** 弹窗组件订阅门控状态。 */
export function useHelperGate(): HelperGateState {
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

/** 打开门控：登记需求与就绪后的续跑动作。 */
export function openHelperGate(
  requirements: HelperRequirement[],
  resume: (() => void | Promise<void>) | null,
): void {
  // 已有门控在跑/待确认时，不让另一个入口覆盖它的需求与续跑动作，避免把任务续到别处。
  if (state.open) return;
  const target = requirements.find((item) => !item.ready) ?? requirements[0] ?? null;
  setState({
    open: true,
    requirements,
    helperId: target?.id ?? null,
    phase: 'confirm',
    error: null,
    resume,
    version: state.version + 1,
  });
}

/** 用户取消 / 关闭：丢弃续跑动作，下次点安装重新走门控。 */
export function cancelHelperGate(): void {
  setState({ ...CLOSED, version: state.version + 1 });
}

export function setHelperGatePhase(phase: HelperGatePhase, error?: LauncherError | null): void {
  setState({ phase, ...(error !== undefined ? { error } : {}) });
}

/** 助手就绪：取出续跑动作、关窗，再执行（只执行一次）。版本不匹配时忽略旧回调。 */
export async function completeHelperGate(expectedVersion?: number): Promise<void> {
  if (expectedVersion !== undefined && expectedVersion !== state.version) return;
  const resume = state.resume;
  setState({ ...CLOSED, version: state.version + 1 });
  if (resume) {
    try {
      await resume();
    } catch {
      // 续跑动作自身已用 reportFrom 呈现错误；这里只防止未处理 rejection。
    }
  }
}
