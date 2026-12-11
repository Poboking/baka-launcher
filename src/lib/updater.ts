/**
 * 自更新：**只有玩家点了才联网**。DESIGN §13 要求冷启动不联网，所以这里没有
 * 启动时静默检查，红点也不做——安静地查一次再悄悄装上的启动器，玩家无法拒绝。
 *
 * 插件按需 `import()`：不点更新的人不该为它付首屏字节；同时让"插件没注册"
 * 这类装配错误只落在这一个面板里，不连累壳。
 */
import type { Update } from '@tauri-apps/plugin-updater';

export type UpdatePhase = 'checking' | 'available' | 'downloading' | 'ready' | 'current' | 'failed';

export interface UpdateInfo {
  version: string;
  /** 发布说明（GitHub Release body）。 */
  notes: string | null;
}

export interface UpdateOutcome {
  phase: UpdatePhase;
  info?: UpdateInfo;
  /** 0–100，只有 downloading 有意义；未知总长时为 undefined。 */
  percent?: number;
  message?: string;
}

/** 下载与安装必须作用在同一个 `Update` 句柄上，所以在这里留住它。 */
let pending: Update | null = null;

/** 浏览器预览（`?mock=1`）里没有 IPC，界面据此把入口藏掉。 */
export function updateSupported(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export async function checkForUpdate(): Promise<UpdateOutcome> {
  const { check } = await import('@tauri-apps/plugin-updater');
  const found = await check();
  if (!found) {
    pending = null;
    return { phase: 'current' };
  }
  pending = found;
  return {
    phase: 'available',
    info: { version: found.version, notes: found.body?.trim() || null },
  };
}

export async function downloadUpdate(
  onProgress: (percent: number | undefined) => void,
): Promise<UpdateOutcome> {
  if (!pending) throw new Error('没有待安装的更新');
  let total = 0;
  let done = 0;
  await pending.download((event) => {
    if (event.event === 'Started') {
      total = event.data.contentLength ?? 0;
      onProgress(total > 0 ? 0 : undefined);
      return;
    }
    if (event.event === 'Progress') {
      done += event.data.chunkLength;
      onProgress(total > 0 ? Math.min(100, Math.round((done / total) * 100)) : undefined);
    }
  });
  // NSIS 走 passive：安装器自己铺进度，装完由它接管进程收尾。
  await pending.install();
  return { phase: 'ready' };
}

/** 安装完成后的重启。安装器已接管进程时这一步会失败，属正常。 */
export async function restartForUpdate(): Promise<void> {
  const { relaunch } = await import('@tauri-apps/plugin-process');
  await relaunch();
}
