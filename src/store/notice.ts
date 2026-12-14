/**
 * 结果提示（右下角浮条）：一件事做完了，得有一句话说它做完了。
 *
 * 为什么不复用顶部的错误条：错误条是**常驻**的错误面（一条红字 + 一个动作），
 * 提示是**短暂**的结果回执。两者混在一起，玩家会分不清「刚才失败了」还是
 * 「刚才那件已经成功的事留了个红字在屏幕上」。
 *
 * 谁在用：任务终态（成功/失败/取消）由事件桥统一播报，界面自己不用再各写一遍。
 */
import { useSyncExternalStore } from 'react';

export type NoticeTone = 'ok' | 'fail' | 'info';

export interface Notice {
  id: number;
  tone: NoticeTone;
  text: string;
}

interface NoticeState {
  items: Notice[];
}

const store = createNoticeStore();
let seq = 0;
/** 同一条文案连播时只留一条：重复点同一个按钮不该叠出一摞一样的条。 */
const MIN_TIMEOUT_MS = 4500;
const MAX_TIMEOUT_MS = 9000;
/** 计时器按 id 存：鼠标停在纸条上时要把这一条的时间冻住，不能被别的条顶掉。 */
const timers = new Map<number, number>();

/**
 * 一句话该留多久。固定 4.5 秒对「已保存」够用，对一条带完整路径的回执太短——
 * 玩家刚看清开头，条就没了。按字数给，封顶 9 秒，免得长错误一直赖着。
 */
function durationFor(text: string) {
  return Math.min(MAX_TIMEOUT_MS, Math.max(MIN_TIMEOUT_MS, 2200 + text.length * 90));
}

function schedule(id: number, text: string) {
  const timer = window.setTimeout(() => dismissNotice(id), durationFor(text));
  timers.set(id, timer);
}

function createNoticeStore() {
  let snapshot: NoticeState = { items: [] };
  const listeners = new Set<() => void>();
  const emit = () => {
    for (const listener of listeners) listener();
  };
  return {
    get: () => snapshot,
    set(next: NoticeState) {
      snapshot = next;
      emit();
    },
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

export function dismissNotice(id: number) {
  const timer = timers.get(id);
  if (timer !== undefined) {
    window.clearTimeout(timer);
    timers.delete(id);
  }
  store.set({ items: store.get().items.filter((item) => item.id !== id) });
}

/** 玩家在读这条（悬停/键盘聚焦）：把自走计时停掉，读完再走。 */
export function holdNotice(id: number) {
  const timer = timers.get(id);
  if (timer === undefined) return;
  window.clearTimeout(timer);
  timers.delete(id);
}

export function releaseNotice(id: number, text: string) {
  if (timers.has(id)) return;
  if (!store.get().items.some((item) => item.id === id)) return;
  schedule(id, text);
}

export function notify(tone: NoticeTone, text: string) {
  const trimmed = text.trim();
  if (!trimmed) return;
  const current = store.get().items;
  // 同一条文案再来一次 = 玩家又做了一遍同样的事，必须再弹一次。
  // 旧的那条连同它的计时器一起收走：留着计时器等于给一次替换多挂一颗定时炸弹，
  // 到点回调一个已经不存在的 id（白跑一次 setState + 一次全树通知）。
  const kept: Notice[] = [];
  for (const item of current) {
    if (item.text !== trimmed) {
      kept.push(item);
      continue;
    }
    const timer = timers.get(item.id);
    if (timer !== undefined) {
      window.clearTimeout(timer);
      timers.delete(item.id);
    }
  }
  const id = ++seq;
  // 最多摞三条：再多就盖住页面了，玩家也读不过来。
  const next = [...kept, { id, tone, text: trimmed }];
  const items = next.slice(-3);
  // 被挤出去的那条，连同它的计时器一起收走：留着的定时器到点会回调一个已不在列表里的 id，
  // `dismissNotice` 于是白跑一次 setState + 一次全树通知。
  for (const item of next.slice(0, next.length - items.length)) {
    const timer = timers.get(item.id);
    if (timer !== undefined) {
      window.clearTimeout(timer);
      timers.delete(item.id);
    }
  }
  store.set({ items });
  schedule(id, trimmed);
}

export function useNotices() {
  return useSyncExternalStore(store.subscribe, store.get);
}
