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
const TIMEOUT_MS = 4500;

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
  store.set({ items: store.get().items.filter((item) => item.id !== id) });
}

export function notify(tone: NoticeTone, text: string) {
  const trimmed = text.trim();
  if (!trimmed) return;
  const current = store.get().items;
  // 同一条文案再来一次 = 玩家又做了一遍同样的事，必须再弹一次。
  // 去掉旧的（它的超时回调找不到 id 就自然失效），换成新的。
  const kept = current.filter((item) => item.text !== trimmed);
  const id = ++seq;
  // 最多摞三条：再多就盖住页面了，玩家也读不过来。
  store.set({ items: [...kept, { id, tone, text: trimmed }].slice(-3) });
  window.setTimeout(() => dismissNotice(id), TIMEOUT_MS);
}

export function useNotices() {
  return useSyncExternalStore(store.subscribe, store.get);
}
