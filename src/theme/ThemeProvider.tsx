import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react';
import {
  DEFAULT_THEME,
  isThemePref,
  nextPref,
  systemTheme,
  THEME_ATTR,
  THEME_STORAGE_KEY,
  type ThemeId,
  type ThemePref,
} from './themes';
import { syncWindowBackground } from '../desktop/window-appearance';

type ThemeContextValue = {
  /** 用户的选择，可能是 system */
  pref: ThemePref;
  /** 实际生效的主题，永远是一个具体主题 */
  theme: ThemeId;
  setPref: (pref: ThemePref) => void;
  cycle: () => void;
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

  const cycle = useCallback(() => setPref((current) => nextPref(current)), []);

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
