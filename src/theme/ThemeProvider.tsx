import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { flushSync } from 'react-dom';
import {
  DEFAULT_THEME,
  isThemePref,
  nextPref,
  resolveTheme,
  systemTheme,
  THEME_ATTR,
  THEME_STORAGE_KEY,
  type ThemeId,
  type ThemePref,
} from './themes';
import { centerOf, runWithReveal } from './reveal';
import { spellFrom } from '../effects/sakuga';
import { syncWindowBackground } from '../desktop/window-appearance';

type ThemeContextValue = {
  /** 用户的选择，可能是 system */
  pref: ThemePref;
  /** 实际生效的主题，永远是一个具体主题 */
  theme: ThemeId;
  setPref: (pref: ThemePref) => void;
  /** 轮换到下一档；传被点的元素，新主题就从那里铺开 */
  cycle: (origin?: Element | null) => void;
};

const ThemeContext = createContext<ThemeContextValue | null>(null);

function readPref(): ThemePref {
  // 开发期用 ?theme= 强制一个外观：三套配色都要亲眼过一遍，别只信变量名。
  if (import.meta.env.DEV) {
    const forced = new URLSearchParams(location.search).get('theme');
    if (isThemePref(forced)) return forced;
  }
  try {
    const stored = localStorage.getItem(THEME_STORAGE_KEY);
    return isThemePref(stored) ? stored : DEFAULT_THEME;
  } catch {
    return DEFAULT_THEME;
  }
}

/**
 * 主题提供者：全应用只有这里改 `data-theme`。
 * 组件不关心当前是哪个主题，只消费语义 token。
 */
export function ThemeProvider({ children }: { children: ReactNode }) {
  const [pref, setPref] = useState<ThemePref>(readPref);
  const [system, setSystem] = useState<ThemeId>(systemTheme);
  /**
   * 下一格从**这一枚**算，不从 state 算：揭示的 update 回调要等下一帧才跑，
   * 同一 tick 里点两下时 state 还没提交，两次都会算出同一个 next——连点只前进一格。
   */
  const prefRef = useRef<ThemePref>(pref);
  prefRef.current = pref;

  // 跟随系统时，系统外观变化要立刻反映，不必重启。
  useEffect(() => {
    if (pref !== 'system') return;
    const query = matchMedia('(prefers-color-scheme: light)');
    const onChange = () => setSystem(query.matches ? 'ice' : 'dark');
    onChange();
    query.addEventListener('change', onChange);
    return () => query.removeEventListener('change', onChange);
  }, [pref]);

  const theme = pref === 'system' ? system : pref;

  useEffect(() => {
    document.documentElement.setAttribute(THEME_ATTR, theme);
    // WebView 之外的窗口底色（标题栏边缘、尚未绘制的区域）跟着主题走。
    void syncWindowBackground();
  }, [theme]);

  useEffect(() => {
    try {
      localStorage.setItem(THEME_STORAGE_KEY, pref);
    } catch {
      // 隐私模式写不进去，主题只在本次会话生效。
    }
  }, [pref]);

  /**
   * 换主题：按"看得见的主题"算下一步（系统亮色下 system 解析成冰蓝，若按表 +1 只会
   * 换成同色的冰蓝，看起来像没反应，玩家就会再点第二次）。
   *
   * 写 data-theme 这一步包进一次圆形揭示：新主题从点击处铺开。揭示期间 React 的提交
   * 必须是同步的（`flushSync`），否则新快照拍到的还是旧主题——先写属性再提交，双保险。
   */
  const cycle = useCallback(
    (origin?: Element | null) => {
      const current = prefRef.current;
      const next = nextPref(current, current === 'system' ? system : current);
      // 先占位再提交：两次点击之间 state 可能还没落地，ref 保证第二下接着第一下算。
      prefRef.current = next;
      runWithReveal(() => {
        document.documentElement.setAttribute(THEME_ATTR, resolveTheme(next));
        flushSync(() => setPref(next));
      }, centerOf(origin));
      // 法阵从同一个圆心铺开；揭示没走（旧内核/减动效）时它自己会等 240ms，无所谓。
      spellFrom(origin ?? null);
    },
    [system],
  );

  const value = useMemo(
    () => ({ pref, theme, setPref, cycle }),
    [pref, theme, cycle],
  );

  return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
}

export function useTheme(): ThemeContextValue {
  const context = useContext(ThemeContext);
  if (!context) throw new Error('useTheme 必须在 ThemeProvider 内使用');
  return context;
}
