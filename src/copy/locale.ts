/**
 * 界面语言：文案字典与组件解耦，按语言拆成独立 JSON 块。
 *
 * 首屏语言由 `initLocale()` 在 React 挂载前加载；切换语言只加载目标语言的
 * 主文案 / 详情 / 库页三份字典，更新内存中的当前字典后通知订阅者。
 * 组件始终通过 `copy` / `libraryCopy` / `detailCopy` 读取当前语言。
 */
import { useSyncExternalStore } from 'react';
import zhMain from './zh-CN.json';
import type zhDetail from './zh-CN.detail.json';
import type zhLibrary from './zh-CN.library.json';

export type MainCopy = typeof zhMain;
export type DetailDoc = typeof zhDetail;
export type LibraryDoc = typeof zhLibrary;
export type Locale = 'zh-CN' | 'ja-JP' | 'en-US';

export interface LocaleBundle {
  main: MainCopy;
  detail: DetailDoc;
  library: LibraryDoc;
}

export interface LocaleOption {
  id: Locale;
  /** 语言自称，不随界面语言变化。 */
  label: string;
}

export const LOCALES: readonly LocaleOption[] = [
  { id: 'zh-CN', label: '简体中文' },
  { id: 'ja-JP', label: '日本語' },
  { id: 'en-US', label: 'English' },
];

export const DEFAULT_LOCALE: Locale = 'zh-CN';
export const LOCALE_STORAGE_KEY = 'baka.locale';

const loaders: Record<Locale, () => Promise<LocaleBundle>> = {
  'zh-CN': async () => ({
    main: zhMain,
    detail: (await import('./zh-CN.detail.json')).default as unknown as DetailDoc,
    library: (await import('./zh-CN.library.json')).default as unknown as LibraryDoc,
  }),
  'ja-JP': async () => ({
    main: (await import('./ja-JP.json')).default as unknown as MainCopy,
    detail: (await import('./ja-JP.detail.json')).default as unknown as DetailDoc,
    library: (await import('./ja-JP.library.json')).default as unknown as LibraryDoc,
  }),
  'en-US': async () => ({
    main: (await import('./en-US.json')).default as unknown as MainCopy,
    detail: (await import('./en-US.detail.json')).default as unknown as DetailDoc,
    library: (await import('./en-US.library.json')).default as unknown as LibraryDoc,
  }),
};

export function isLocale(value: unknown): value is Locale {
  return value === 'zh-CN' || value === 'ja-JP' || value === 'en-US';
}

function readPreferredLocale(): Locale {
  if (import.meta.env.DEV) {
    const forced = new URLSearchParams(location.search).get('lang');
    if (isLocale(forced)) return forced;
  }
  try {
    const stored = localStorage.getItem(LOCALE_STORAGE_KEY);
    if (isLocale(stored)) return stored;
  } catch {
    // 隐私模式 / 存储不可用：回落到默认语言。
  }
  return DEFAULT_LOCALE;
}

let currentLocale: Locale = DEFAULT_LOCALE;
let currentBundle: LocaleBundle | null = null;
const cache = new Map<Locale, LocaleBundle>();
const listeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** 当前语言字典；`initLocale()` 之前不应读取具体文案。 */
export function getBundle(): LocaleBundle {
  if (!currentBundle) {
    throw new Error('locale is not initialized');
  }
  return currentBundle;
}

export function getLocale(): Locale {
  return currentLocale;
}

async function loadBundle(locale: Locale): Promise<LocaleBundle> {
  const cached = cache.get(locale);
  if (cached) return cached;
  const bundle = await loaders[locale]();
  cache.set(locale, bundle);
  return bundle;
}

async function applyLocale(locale: Locale): Promise<void> {
  const bundle = await loadBundle(locale);
  currentBundle = bundle;
  currentLocale = locale;
  document.documentElement.lang = locale;
  document.documentElement.dir = 'ltr';
  for (const listener of [...listeners]) listener();
}

/** 启动时调用：读取已保存语言并加载对应字典。加载失败时退回默认语言。 */
export async function initLocale(): Promise<Locale> {
  const preferred = readPreferredLocale();
  try {
    await applyLocale(preferred);
  } catch {
    await applyLocale(DEFAULT_LOCALE);
  }
  return currentLocale;
}

/** 切换并持久化界面语言；加载失败时保持原语言。 */
export async function setLocale(locale: Locale): Promise<void> {
  if (!isLocale(locale)) return;
  if (currentBundle && locale === currentLocale) return;
  await applyLocale(locale);
  try {
    localStorage.setItem(LOCALE_STORAGE_KEY, locale);
  } catch {
    // 写不进本地存储时只在本次会话生效。
  }
}

/** 订阅当前语言；语言切换时订阅组件重新渲染。 */
export function useLocale(): Locale {
  return useSyncExternalStore(
    subscribe,
    () => currentLocale,
    () => currentLocale,
  );
}