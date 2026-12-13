/**
 * 玩家自己的动效开关。
 *
 * 为什么要它：启动器一天被打开十几次，动效只在"新内容到""手指按下"那两个瞬间出现，
 * 但**这几样是这套界面里唯一会真的吃图形性能的东西**——神灯要整屏抓图再逐帧合成，
 * 果冻要每帧写整页变换，拟声字整层 canvas，进度追数每帧写宽度。核显、远程桌面、
 * 老笔记本上就是该能关掉。系统级 `prefers-reduced-motion` 是另一回事：那是"医生
 * 开的处方"，玩家没勾就是没勾，不该由我们替他决定。
 *
 * 三条纪律：
 *   ① **默认全开**——画面是我们设计的样子，玩家自己动手才算数；
 *   ② 关掉的是动效，不是结果：进度条直接落到位、窗口直接最小化，功能一个不少；
 *   ③ 读得到就是同步的：`motionOn` 是普通函数，宿主回路（最小化那一条）在 React
 *      之外也能一句话问清楚，不必为它挂一个 context。
 *
 * 存 `baka.motion`；写不进去（隐私模式）就只在本次会话生效。
 */
import { useSyncExternalStore } from 'react';

export type MotionKey = 'genie' | 'jelly' | 'sakuga' | 'chase';

export type MotionPrefs = Record<MotionKey, boolean>;

const STORAGE_KEY = 'baka.motion';

const DEFAULTS: MotionPrefs = { genie: true, jelly: true, sakuga: true, chase: true };

function read(): MotionPrefs {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULTS };
    const parsed = JSON.parse(raw) as Partial<MotionPrefs>;
    const next = { ...DEFAULTS };
    for (const key of Object.keys(DEFAULTS) as MotionKey[]) {
      if (typeof parsed[key] === 'boolean') next[key] = parsed[key] as boolean;
    }
    return next;
  } catch {
    return { ...DEFAULTS };
  }
}

let prefs: MotionPrefs = read();
const listeners = new Set<() => void>();

export function motionOn(key: MotionKey): boolean {
  return prefs[key];
}

export function setMotion(key: MotionKey, on: boolean): void {
  if (prefs[key] === on) return;
  prefs = { ...prefs, [key]: on };
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // 写不进去照样生效：这一次会话里它是关着的。
  }
  for (const fn of listeners) fn();
}

function subscribe(fn: () => void): () => void {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}

/** 快照的**对象身份**只在真改过时变——`useSyncExternalStore` 靠它判断要不要重渲染。 */
function snapshot(): MotionPrefs {
  return prefs;
}

export function useMotionPrefs(): MotionPrefs {
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}
