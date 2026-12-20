// 导出全部语言的全部玩家可见文案，供人工审校与润色。
// 文案唯一来源是 src/copy/<locale>*.json；导出到 copy/（不入仓）。
import { mkdir, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { LOCALES, META_KEYS, flatten, loadLocale, validateLocales } from '../scripts/i18n-lib.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const targetDir = resolve(root, 'copy');

const dicts = {};
for (const locale of LOCALES) {
  dicts[locale] = await loadLocale(root, locale);
}
const errors = validateLocales(dicts);
if (errors.length > 0) {
  console.error(`文案校验失败，未导出（${errors.length} 项）：`);
  for (const error of errors.slice(0, 40)) console.error(`  - ${error}`);
  if (errors.length > 40) console.error(`  …还有 ${errors.length - 40} 项`);
  process.exit(1);
}

await mkdir(targetDir, { recursive: true });
const generatedAt = new Date().toISOString();
const perLocale = new Map();

for (const locale of LOCALES) {
  const dict = dicts[locale];
  const entries = flatten(dict).filter((row) => !META_KEYS.has(row.key));
  perLocale.set(locale, new Map(entries.map((row) => [row.key, row.text])));
  const payload = {
    locale: dict.meta?.locale ?? locale,
    tone: dict.meta?.tone ?? '',
    generatedAt,
    count: entries.length,
    entries,
  };
  await writeFile(
    resolve(targetDir, `${locale}.json`),
    `${JSON.stringify(payload, null, 2)}\n`,
    'utf8',
  );
  await writeFile(
    resolve(targetDir, `${locale}.txt`),
    `${entries.map((row) => `${row.key}: ${row.text}`).join('\n')}\n`,
    'utf8',
  );
  console.log(`已导出 ${entries.length} 条文案 → copy/${locale}.json · copy/${locale}.txt`);
}

// 并排视图：一行一个键，方便横向对照人工修改。
const baseEntries = flatten(dicts[LOCALES[0]]).filter((row) => !META_KEYS.has(row.key));
const rows = baseEntries.map(({ key }) => {
  const row = { key };
  for (const locale of LOCALES) row[locale] = perLocale.get(locale).get(key) ?? '';
  return row;
});
await writeFile(
  resolve(targetDir, 'all.json'),
  `${JSON.stringify({ generatedAt, locales: LOCALES, count: rows.length, entries: rows }, null, 2)}\n`,
  'utf8',
);

function csvCell(value) {
  const text = String(value);
  return /[",\r\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text;
}
const csvHeader = ['key', ...LOCALES].map(csvCell).join(',');
const csvBody = rows.map((row) => [row.key, ...LOCALES.map((locale) => row[locale])].map(csvCell).join(','));
await writeFile(
  resolve(targetDir, 'all.csv'),
  `\uFEFF${[csvHeader, ...csvBody].join('\r\n')}\r\n`,
  'utf8',
);
console.log(`已导出并排对照表 → copy/all.json · copy/all.csv（${rows.length} 个键）`);