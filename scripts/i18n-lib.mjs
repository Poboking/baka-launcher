// 文案多语言工具共用：统一语言列表、读取与校验规则。
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';

export const LOCALES = ['zh-CN', 'ja-JP', 'en-US'];
export const PARTS = ['', '.detail', '.library'];
export const META_KEYS = new Set(['meta.locale', 'meta.tone']);

export async function loadLocale(root, locale) {
  const parts = await Promise.all(
    PARTS.map(async (suffix) =>
      JSON.parse(await readFile(resolve(root, `src/copy/${locale}${suffix}.json`), 'utf8')),
    ),
  );
  return Object.assign({}, ...parts);
}

export function flatten(value, prefix = '') {
  const rows = [];
  for (const [key, child] of Object.entries(value)) {
    const path = prefix ? `${prefix}.${key}` : key;
    if (child && typeof child === 'object' && !Array.isArray(child)) {
      rows.push(...flatten(child, path));
    } else {
      rows.push({ key: path, text: String(child) });
    }
  }
  return rows;
}

export function placeholders(text) {
  return [...text.matchAll(/\{(\w+)\}/g)].map((match) => match[1]).sort();
}

/** 校验三种语言键集合、占位符完全一致，且没有空文案；返回错误列表。 */
export function validateLocales(dicts) {
  const errors = [];
  const base = LOCALES[0];
  const baseEntries = flatten(dicts[base]).filter((row) => !META_KEYS.has(row.key));
  const baseMap = new Map(baseEntries.map((row) => [row.key, row.text]));

  for (const locale of LOCALES) {
    const dict = dicts[locale];
    if (!dict) {
      errors.push(`${locale}: 缺少字典`);
      continue;
    }
    if (dict.meta?.locale !== locale) {
      errors.push(`${locale}: meta.locale 应为 ${locale}，实际为 ${String(dict.meta?.locale)}`);
    }
    const entries = flatten(dict).filter((row) => !META_KEYS.has(row.key));
    const map = new Map(entries.map((row) => [row.key, row.text]));
    for (const key of baseMap.keys()) {
      if (!map.has(key)) errors.push(`${locale}: 缺少键 ${key}`);
    }
    for (const key of map.keys()) {
      if (!baseMap.has(key)) errors.push(`${locale}: 多余键 ${key}`);
    }
    for (const [key, text] of map) {
      if (!text.trim()) errors.push(`${locale}: 空文案 ${key}`);
      if (baseMap.has(key)) {
        const expected = placeholders(baseMap.get(key)).join(',');
        const actual = placeholders(text).join(',');
        if (expected !== actual) {
          errors.push(`${locale}: 占位符不匹配 ${key}（应为 {${expected}}，实际 {${actual}}）`);
        }
      }
    }
  }
  return errors;
}