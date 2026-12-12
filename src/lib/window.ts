/**
 * 无边框窗口的外框控制。
 *
 * 窗口现在没有系统标题栏（`tauri.conf.json` 的 `decorations:false`），最小化、
 * 最大化、关窗、全屏都得自己接。全部走宿主命令，而不是把
 * `@tauri-apps/api/window` 拖进主包——那一整块（+16 KB raw）只是几个布尔值和
 * 四个动作的包装，还会把窗口 API 的版本耦合带进首屏。
 *
 * 状态同步只做一件事：**尺寸变了就按一次**。拖动边角会连发几十条 resize，
 * 去抖 120 ms 后只打一次 IPC；系统快捷键（Win+↑、双击标题栏）改出来的形态
 * 也一并跟上，不需要铺事件通道。
 */
import { useCallback, useEffect, useState } from 'react';

import { frame } from '../api/client';
import type { WindowAction, WindowState } from '../api/types';
import { armMinimize, collapseMinimize, disarmMinimize, playMinimize } from '../minimize/genie';

const NEUTRAL: WindowState = { maximized: false, fullscreen: false };

/**
 * 抓图 + 两跳 IPC 正常在 40–90 ms 内回来。超过这个数说明宿主那边卡住了
 * （大窗口抓图、磁盘、别的什么），与其让玩家对着没反应的按钮，不如立刻
 * 走系统最小化 —— 动画是锦上添花，最小化本身不能等。
 */
const META_TIMEOUT_MS = 350;

/** 发出 `genie_end` 之后，等它的应答最多等这么久；超时也照撤覆盖层。 */
const RELEASE_MS = 240;

function after(ms: number, value: null): Promise<null> {
  return new Promise((resolve) => {
    window.setTimeout(() => resolve(value), ms);
  });
}

/**
 * 浏览器预览（`?mock=1`）里没有真窗口：按钮整组不画，也不去猜形态。
 * 假宿主也挂了 `__TAURI_INTERNALS__`（它顶替的是 invoke），所以要看
 * `__bakaMockCalls` 这个只有 mock 才有的标记——否则预览里会拿到 null 状态。
 */
export function frameSupported(): boolean {
  if (typeof window === 'undefined') return false;
  const host = window as unknown as Record<string, unknown>;
  return '__TAURI_INTERNALS__' in host && !('__bakaMockCalls' in host);
}

/** 只接受带两个布尔的对象：宿主没实现这条命令时回 null，别让 null 进 state。 */
function asState(value: unknown): WindowState | null {
  if (!value || typeof value !== 'object') return null;
  const next = value as Partial<WindowState>;
  if (typeof next.maximized !== 'boolean' || typeof next.fullscreen !== 'boolean') return null;
  return { maximized: next.maximized, fullscreen: next.fullscreen };
}

export function useWindowState(): {
  state: WindowState;
  act: (action: WindowAction) => void;
} {
  const [state, setState] = useState<WindowState>(NEUTRAL);

  const sync = useCallback(() => {
    if (!frameSupported()) return;
    void frame
      .state()
      .then((next) => {
        const safe = asState(next);
        if (safe) setState(safe);
      })
      .catch(() => undefined);
  }, []);

  useEffect(() => {
    if (!frameSupported()) return;
    let timer = 0;
    const onResize = () => {
      window.clearTimeout(timer);
      timer = window.setTimeout(sync, 120);
    };
    sync();
    window.addEventListener('resize', onResize);
    return () => {
      window.removeEventListener('resize', onResize);
      window.clearTimeout(timer);
    };
  }, [sync]);

  const act = useCallback((action: WindowAction) => {
    if (!frameSupported()) return;

    /**
     * 最小化：先在页面里播神灯动画，播完再让宿主真正最小化。
     *
     * 动画覆盖层属于主窗口自己（见 `src/minimize/genie.ts` 顶部注释），所以顺序
     * 必须是"先播、后最小化"：窗口一旦最小化，它的 WebView 就被合成器收走，
     * 屏幕上一个像素都画不出来。
     *
     * 两条不能踩的线：
     * 1. **任何一步失败都要补一次普通最小化** —— 最小化按钮不能变成"点了没反应"。
     * 2. **撤覆盖层不许挂在 `genie_end` 的应答上** —— 那一跳发出去的同时窗口就
     *    被最小化了，WebView 被挂起后应答可能永远回不来。真丢了应答，`#root`
     *    会一直停在 opacity 0，从任务栏点回来是一整块黑，玩家只会说"应用没了"。
     *    所以发出去之后就按时间兜底撤。
     */
    if (action === 'minimize') {
      armMinimize();
      void (async () => {
        try {
          const meta = await Promise.race([frame.genieMinimize(), after(META_TIMEOUT_MS, null)]);
          if (!meta) {
            // 宿主没接管（抓图失败 / 上一段还没收尾）：仍要给出"走了"的反馈。
            disarmMinimize();
            await collapseMinimize();
            await frame.act('minimize');
            return;
          }
          const bitmap = await frame.genieFrame();
          const cleanup = await playMinimize(meta, bitmap);
          // 收尾：窗口一被最小化，WebView 就被挂起，那一跳的应答可能永远回不来。
          // 所以应答与超时赛跑，谁先到谁收场（`cleanup` 自己是幂等的）。
          const settled = frame.genieEnd().catch(() => undefined);
          const guard = window.setTimeout(cleanup, RELEASE_MS);
          void settled.then(() => {
            window.clearTimeout(guard);
            cleanup();
          });
        } catch {
          // 渲染器建不出来 / 位图读不出来 / 覆盖层没起来：放掉这次动画，
          // 但窗口还得最小化，而且闸必须放掉，否则下一次连动画都不播。
          disarmMinimize();
          await frame.genieAbandon().catch(() => undefined);
          await collapseMinimize().catch(() => undefined);
          await frame.act('minimize').catch(() => undefined);
        }
      })();
      return;
    }

    // 宿主回的是**目标**形态：先用它把图标翻过去，窗口真正变完之后
    // resize 会把事实再校正一次（Win32 的切换是异步的，回读会拿到旧值）。
    void frame
      .act(action)
      .then((next) => {
        const safe = asState(next);
        if (safe) setState(safe);
      })
      .catch(() => undefined);
  }, []);

  return { state, act };
}
