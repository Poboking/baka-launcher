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
import { armMinimize, disarmMinimize, playMinimize } from '../minimize/genie';

const NEUTRAL: WindowState = { maximized: false, fullscreen: false };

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
     * 任何一步失败都要补一次普通最小化 —— 最小化按钮不能变成"点了没反应"。
     */
    if (action === 'minimize') {
      armMinimize();
      void (async () => {
        try {
          const meta = await frame.genieMinimize();
          if (!meta) {
            disarmMinimize();
            await frame.act('minimize');
            return;
          }
          try {
            const bitmap = await frame.genieFrame();
            const cleanup = await playMinimize(meta, bitmap);
            // 覆盖层要撑到窗口真的最小化之后再撤，否则中间闪一帧空窗口。
            try {
              await frame.genieEnd();
            } finally {
              cleanup();
            }
          } catch {
            // 渲染器建不出来 / 位图读不出来：放掉这次动画，但窗口还得最小化。
            disarmMinimize();
            await frame.genieAbandon().catch(() => undefined);
            await frame.act('minimize');
          }
        } catch {
          disarmMinimize();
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
