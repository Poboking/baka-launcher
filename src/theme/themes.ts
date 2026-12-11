/** 主题契约：主题 ID 与持久化键的唯一来源。新增主题只改这里 + tokens.css 的 L3。 */
export const THEMES = ['ice', 'dark', 'midnight'] as const;

export type ThemeId = (typeof THEMES)[number];
export type ThemePref = ThemeId | 'system';

export const THEME_STORAGE_KEY = 'baka.theme';
export const THEME_ATTR = 'data-theme';

/** 默认主题：冰蓝。旧版本存下的 'light' 与任何无效值都落回这里。 */
export const DEFAULT_THEME: ThemeId = 'ice';

export function isThemeId(value: unknown): value is ThemeId {
  return typeof value === 'string' && (THEMES as readonly string[]).includes(value);
}

export function isThemePref(value: unknown): value is ThemePref {
  return value === 'system' || isThemeId(value);
}

/** 系统偏好：`prefers-color-scheme: light` 映射到冰蓝，其余回落深墨。 */
export function systemTheme(): ThemeId {
  return typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: light)').matches
    ? 'ice'
    : 'dark';
}

export function resolveTheme(pref: ThemePref): ThemeId {
  return pref === 'system' ? systemTheme() : pref;
}

/** 轮换顺序：冰蓝 → 深墨 → 午夜 → 跟随系统。 */
export function nextPref(pref: ThemePref): ThemePref {
  const order: ThemePref[] = [...THEMES, 'system'];
  return order[(order.indexOf(pref) + 1) % order.length];
}
