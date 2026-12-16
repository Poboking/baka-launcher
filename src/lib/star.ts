/**
 * 关于卡的项目 Star：实时星数与「已支持」状态。
 *
 * GitHub 不登录拿不到「当前用户是否点过 Star」，这里用可验证的回声判定：
 * 点开仓库前记下当时的星数，窗口重新聚焦时（玩家从浏览器回来）重取一次；
 * 星数涨了，说明这一次点击确实点上了 Star —— 落 localStorage 记为已支持。
 * 取不到星数时整块静默降级：不显示数字、不报错，按钮照样能点。
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { about as aboutApi } from '../api/client';

const STARRED_KEY = 'baka.star.supported';
/** 点开仓库后多久内观察星数上涨：够一次 GitHub 登录，又不至于把几天后别人的 Star 算到自己头上。 */
const DETECT_WINDOW_MS = 10 * 60_000;
/** 非点击路径的聚焦重取冷却：反复切窗口不重复打 GitHub。 */
const REFRESH_COOLDOWN_MS = 60_000;

function readStarred(): boolean {
  try {
    return localStorage.getItem(STARRED_KEY) === '1';
  } catch {
    return false;
  }
}

function writeStarred(): void {
  try {
    localStorage.setItem(STARRED_KEY, '1');
  } catch {
    // 写不进去（隐私模式）就只在本次会话生效。
  }
}

export function useRepoStar(): {
  count: number | null;
  starred: boolean;
  /** 点开仓库前调用：记下当前星数，作为这次点击是否生效的基线。 */
  arm: () => void;
} {
  const [count, setCount] = useState<number | null>(null);
  const [starred, setStarred] = useState<boolean>(readStarred);
  const countRef = useRef<number | null>(null);
  const baselineRef = useRef<{ count: number; at: number } | null>(null);
  const lastFetchRef = useRef(0);
  const seqRef = useRef(0);

  const refresh = useCallback(async () => {
    const seq = ++seqRef.current;
    lastFetchRef.current = Date.now();
    try {
      const next = await aboutApi.stars();
      if (seq !== seqRef.current) return;
      countRef.current = next.count;
      setCount(next.count);
      const baseline = baselineRef.current;
      if (!baseline) return;
      if (next.count > baseline.count) {
        baselineRef.current = null;
        setStarred(true);
        writeStarred();
      } else if (Date.now() - baseline.at > DETECT_WINDOW_MS) {
        baselineRef.current = null;
      }
    } catch {
      // 展示字段：取不到就保持现状，不打断关于页其它内容。
    }
  }, []);

  useEffect(() => {
    void refresh();
    const onFocus = () => {
      const armed = baselineRef.current !== null;
      if (armed || Date.now() - lastFetchRef.current >= REFRESH_COOLDOWN_MS) {
        void refresh();
      }
    };
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, [refresh]);

  const arm = useCallback(() => {
    if (starred || countRef.current === null) return;
    baselineRef.current = { count: countRef.current, at: Date.now() };
  }, [starred]);

  return { count, starred, arm };
}