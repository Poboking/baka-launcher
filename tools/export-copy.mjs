// 把玩家可见文案压成「键 → 文本」清单，交给 GPT 润色。
// 只读 src/copy/zh-CN.json，因此不存在第二份文案源。
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const source = resolve(root, 'src/copy/zh-CN.json');
const target = resolve(root, 'copy/zh-CN.json');

const dict = JSON.parse(await readFile(source, 'utf8'));

function flatten(value, prefix = '') {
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

const entries = flatten(dict).filter((row) => row.key !== 'meta.locale' && row.key !== 'meta.tone');
const payload = {
  locale: dict.meta?.locale ?? 'zh-CN',
  tone: dict.meta?.tone ?? '',
  generatedAt: new Date().toISOString(),
  count: entries.length,
  entries,
};

await mkdir(dirname(target), { recursive: true });
await writeFile(target, `${JSON.stringify(payload, null, 2)}\n`, 'utf8');
console.log(`已导出 ${entries.length} 条文案 → ${target}`);
