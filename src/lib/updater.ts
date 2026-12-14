/**
 * 自更新：两条入口，同一条连接。
 *
 * - 玩家点开更新面板：立刻查一次（`checkForUpdate`）。
 * - 冷启动 90 s 后静默查一次（`checkInBackground`）：找到新版本只点一颗红点，
 *   不下载、不安装、不弹窗。
 *
 * 为什么允许这一次**非用户触发**的联网（2026-12-11 裁定）：启动器是"打开就能玩"的
 * 入口，没人会为了看更新去点图标；漏掉更新意味着继续吃旧版的安装/启动缺陷。代价被
 * 三条约束压到最低：① 首帧之后 90 s 才动手，冷启动路径仍然零网络（DESIGN §13）；
 * ② 24 小时最多一次，失败静默、不重试；③ 只查不装，装不装始终由玩家决定。
 *
 * 插件按需 `import()`：不查更新的人不为它付首屏字节；同时让"插件没注册"这类装配
 * 错误只落在这一个面板里，不连累壳。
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

/** 静默检查的起始延迟：首帧之后再动手，冷启动路径不碰网络。 */
export const SILENT_CHECK_DELAY_MS = 90_000;
/** 静默检查的最小间隔。 */
const SILENT_CHECK_EVERY_MS = 24 * 60 * 60 * 1000;
const LAST_CHECK_KEY = 'baka.update.lastCheckAt';

/** 下载与安装必须作用在同一个 `Update` 句柄上，所以在这里留住它。 */
let pending: Update | null = null;
/** 同键合并：静默检查与手动点击撞在一起时只发一次请求。 */
let inflight: Promise<UpdateOutcome> | null = null;

/** 浏览器预览（`?mock=1`）里没有 IPC，界面据此把入口藏掉。 */
export function updateSupported(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export async function checkForUpdate(): Promise<UpdateOutcome> {
  if (inflight) return inflight;
  inflight = (async (): Promise<UpdateOutcome> => {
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
  })();
  try {
    return await inflight;
  } finally {
    inflight = null;
  }
}

/**
 * 静默查一次：24 小时内只查一次，失败吞掉（断网/代理没开是常态，不该弹错）。
 *
 * 返回 `null` 表示"这次没查"（不支持、刚查过）。时间戳在发起前就落盘：
 * 宁可断网那次白标记一天，也不要每次启动都去敲一遍 GitHub。
 */
export async function checkInBackground(): Promise<UpdateOutcome | null> {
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
    return await checkForUpdate();
  } catch {
    return null;
  }
}

export async function downloadUpdate(
  onProgress: (percent: number | undefined) => void,
): Promise<UpdateOutcome> {
  if (!pending) throw new Error('没有待安装的更新');
  let total = 0;
  let done = 0;
  await pending.download((event) => {
    if (event.event === 'Started') {
      // 可能是一次重新开始的下载（重定向/断线重连会再来一个 Started）：
      // 分母换了，分子也必须归零，否则百分比会从 60% 直接跳到 100%。
      total = event.data.contentLength ?? 0;
      done = 0;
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
