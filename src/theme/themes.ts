/**
 * 主题契约：主题 ID 与持久化键的唯一来源。新增主题只改这里 + tokens.css 的 L3。
 *
 * 顺序即菜单顺序：先两个默认（白纸 / 幽蓝），再是其它的颜色。默认这两个覆盖了
 * "白天用纸、夜里用蓝"的两种常态，其余按口味挑，不占默认位。
 */
export const THEMES = ['ice', 'midnight', 'dark', 'dracula', 'sepia', 'celadon'] as const;

/** 出厂的两个默认：白纸给白天，幽蓝给夜里。系统跟随就只在这两个之间翻。 */
export const DEFAULT_THEMES = ['ice', 'midnight'] as const;

export type ThemeId = (typeof THEMES)[number];
export type ThemePref = ThemeId | 'system';

export const THEME_STORAGE_KEY = 'baka.theme';
export const THEME_ATTR = 'data-theme';

/** 默认主题：白纸。旧版本存下的 'light' 与任何无效值都落回这里。 */
export const DEFAULT_THEME: ThemeId = 'ice';

export function isThemeId(value: unknown): value is ThemeId {
  return typeof value === 'string' && (THEMES as readonly string[]).includes(value);
}

export function isThemePref(value: unknown): value is ThemePref {
  return value === 'system' || isThemeId(value);
}

export function isDefaultTheme(id: ThemeId): boolean {
  return (DEFAULT_THEMES as readonly string[]).includes(id);
}

/** 系统偏好：亮色 → 白纸，暗色 → 幽蓝（不是墨夜——出厂默认只有这两套）。 */
export function systemTheme(): ThemeId {
  return typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: light)').matches
    ? 'ice'
    : 'midnight';
}

export function resolveTheme(pref: ThemePref): ThemeId {
  return pref === 'system' ? systemTheme() : pref;
}
