/**
 * 宿主能力位：界面只按位隐藏入口，不写 `isWindows` / `isMac`。
 *
 * 为什么带缺省值：当前唯一发行形态是 Windows 桌面，取不到就沿用桌面默认，
 * 不让一次 IPC 失败把「打开目录」这种入口全吃掉。真到多平台时，缺省值会跟着
 * 平台实现一起改，界面不用动。
 */
import { useEffect, useState } from 'react';
import { platformApi } from '../api/client';
import type { PlatformCaps } from '../api/types';

const DESKTOP_DEFAULTS: PlatformCaps = {
  processLaunch: true,
  inprocessHost: false,
  hardlink: true,
  revealInFolder: true,
  nativeDialog: true,
  windowGeometry: true,
  driveSelection: true,
};

let cached: PlatformCaps | null = null;

export function usePlatformCaps(): PlatformCaps {
  const [caps, setCaps] = useState<PlatformCaps>(cached ?? DESKTOP_DEFAULTS);
  useEffect(() => {
    if (cached) return;
    let alive = true;
    void platformApi
      .caps()
      .then((next) => {
        cached = next;
        if (alive) setCaps(next);
      })
      .catch(() => {
        // 取不到就保持缺省：能力位是展示开关，不是判据，不值得弹错误面。
      });
    return () => {
      alive = false;
    };
  }, []);
  return caps;
}
