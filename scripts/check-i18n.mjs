// 校验 src/copy 下所有语言文件：键集合、占位符、空文案与 meta.locale。
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { LOCALES, loadLocale, validateLocales } from './i18n-lib.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const dicts = {};
for (const locale of LOCALES) {
  dicts[locale] = await loadLocale(root, locale);
}
const errors = validateLocales(dicts);
if (errors.length > 0) {
  console.error(`文案校验失败（${errors.length} 项）：`);
  for (const error of errors.slice(0, 80)) console.error(`  - ${error}`);
  if (errors.length > 80) console.error(`  …还有 ${errors.length - 80} 项`);
  process.exit(1);
}
console.log(`文案校验通过：${LOCALES.join(' / ')}，键集合与占位符一致。`);