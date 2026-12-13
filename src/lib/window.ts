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
import { collapseMinimize } from '../minimize/genie';
import { motionOn } from './motion';

const NEUTRAL: WindowState = { maximized: false, fullscreen: false };

/**
 * 按下最小化按钮就让宿主先抓一张（真机 30–80 ms，藏在按下→松开之间）。
 *
 * 动画完全在宿主里跑（见 `src/minimize/genie.ts` 顶部注释），页面这边只需要
 * "提前说一声"。预抓必须能自己收尾：按下之后拖走、不松手（于是没有 click），
 * 抓图吃掉的闸会一直占着 —— 到点就还，否则紧接着的一次最小化会被判成
 * "上一段仍在收尾"，直接掉到替身动画。
 */
const ARM_TTL_MS = 1200;

let armTimer = 0;

/** 按下（不是松开）时调用。 */
export function primeMinimize(): void {
  if (!frameSupported() || !motionOn('genie')) return;
  window.clearTimeout(armTimer);
  armTimer = window.setTimeout(() => {
    void frame.genieAbandon().catch(() => undefined);
  }, ARM_TTL_MS);
  void frame.genieArm().catch(() => null);
}

/** 松手真的要走最小化：停掉那条兜底定时器，闸交给动画线程自己放。 */
function consumeArm(): void {
  window.clearTimeout(armTimer);
  armTimer = 0;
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
     * 最小化：**整段动画在宿主里播**，这条命令只是"开始"。
     *
     * 宿主拿到预抓的位图之后自己起线程、自己画、播到 94% 自己把窗口最小化。
     * 页面这边不参与任何一帧，所以掉帧、WebView 被挂起、合成器抢锁这些事
     * 全都伤不到动画。
     *
     * 三种答复，一种都不能错：
     * - `played`  动画在播，窗口由它自己最小化 —— 页面什么都不做；
     * - `handled` 全屏态，宿主已经直接最小化了 —— 页面也不能再做一遍；
     * - `skipped` 没接管，必须补一次普通最小化。
     *
     * 一条不能踩的线：**没接管就必须补** —— 最小化按钮不能变成"点了没反应"。
     */
    if (action === 'minimize') {
      consumeArm();
      // 玩家关掉了神灯：直接最小化，不抓图、不留替身动画——关掉动效的机器连
      // 那 220 ms 的整页缩放也不想多付。
      if (!motionOn('genie')) {
        void frame.act('minimize').catch(() => undefined);
        return;
      }
      void (async () => {
        try {
          const outcome = await frame.genieMinimize();
          if (outcome !== 'skipped') return;
          await collapseMinimize();
          await frame.act('minimize');
        } catch {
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
