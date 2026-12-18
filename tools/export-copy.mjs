// 把玩家可见文案压成「键 → 文本」清单，交给 GPT 润色。
// 只读 src/copy/ 下的两份 JSON（详情页那份单独成文件，免得挤进首屏主包），
// 因此不存在第二份文案源。
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const sources = [
  'src/copy/zh-CN.json',
  'src/copy/zh-CN.detail.json',
  'src/copy/zh-CN.library.json',
].map((name) => resolve(root, name));
const target = resolve(root, 'copy/zh-CN.json');

const parts = await Promise.all(
  sources.map(async (path) => JSON.parse(await readFile(path, 'utf8'))),
);
const dict = Object.assign({}, ...parts);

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

// 纯文本版：一行 `key: 文案`，方便整段复制给外部润色，不带 JSON 元信息。
const textTarget = resolve(root, 'copy/zh-CN.txt');
await writeFile(
  textTarget,
  `${entries.map((row) => `${row.key}: ${row.text}`).join('\n')}\n`,
  'utf8',
);
console.log(`已导出可复制文案 → ${textTarget}`);
