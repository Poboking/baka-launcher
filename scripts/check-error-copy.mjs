#!/usr/bin/env node
/**
 * 错误码 → 玩家文案 全覆盖门禁。
 *
 * 后端只给稳定 `code` + 技术 `detail`，玩家话必须由前端从 `src/copy` 取。
 * 任何漏映射的 code 都会让原始报错（reqwest / Os 错误串）直接铺到正文——
 * 这是缺陷④复活的路径，本脚本把它钉死。
 *
 * 抽取口径：
 *  1. `src-tauri/src/core/error.rs` 的 `ErrorCode::as_str` 匹配臂是 `LAUNCHER_*`
 *     契约码的唯一权威来源（其余 Rust 代码只引用枚举，不重复写字面量）；
 *  2. 全量 Rust 源里手工构造的 DTO 码（`code: "dotted.name"`，如
 *     `update.blocked_running`）与 `.code("...")` 构造器；
 *  3. `engine/origin.rs` 的来源回填 reason / action 常量。
 *
 * 比对方向：
 *  - Rust 错误码 ⊆ `src/copy/zh-CN.json` 的 `errors` 键（缺失即失败）；
 *  - `errors` 里 code 形状的键（`LAUNCHER_*` / `a.b`）必须在 Rust 侧存在
 *    （反向抓过期文案；`generic` / `noExecutable` 等前端合成键不属此列）；
 *  - origin reason / action 常量 ⊆ `zh-CN.detail.json` 的 `detail.origin.*`，反向同样校验。
 *
 * 诊断 finding 码（`conflict` / `executable-missing` 等 kebab 短码）不是
 * `LauncherErrorDto`，后端直接给中文 `message`，不进本门禁。
 */
import { readFile, readdir } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');

async function walk(dir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...(await walk(full)));
    else if (entry.name.endsWith('.rs')) out.push(full);
  }
  return out;
}

function uniq(values) {
  return [...new Set(values)];
}

function collect(regex, text, group = 1) {
  const found = [];
  for (const match of text.matchAll(regex)) found.push(match[group]);
  return found;
}

const rustDir = join(root, 'src-tauri', 'src');
const rustFiles = await walk(rustDir);
const rustText = await Promise.all(rustFiles.map((f) => readFile(f, 'utf8')));
const allRust = rustText.join('\n');

// 1. 权威 LAUNCHER_* 契约码（只认 core/error.rs 的 as_str 臂，避开注释里的反例）。
const errorRs = await readFile(join(rustDir, 'core', 'error.rs'), 'utf8');
const launcherCodes = uniq(collect(/"(LAUNCHER_[A-Z0-9_]+)"/g, errorRs));

// 2. 手工 DTO 码：`code: "update.blocked_running"` 与 `.code("...")`。
const manualCodes = uniq([
  ...collect(/\bcode\s*:\s*"([a-z][a-z0-9_]*(?:\.[a-z0-9_]+)+)"/g, allRust),
  ...collect(/\.code\(\s*"([^"]+)"\s*\)/g, allRust),
]);
const rustErrorCodes = new Set([...launcherCodes, ...manualCodes]);

// 3. 来源回填 reason / action 常量。
const originRs = await readFile(join(rustDir, 'engine', 'origin.rs'), 'utf8');
const originReasons = uniq(
  collect(/pub\s+const\s+REASON_[A-Z0-9_]+\s*:\s*&str\s*=\s*"([^"]+)"/g, originRs),
);
const originActions = uniq(
  collect(/pub\s+const\s+ACTION_[A-Z0-9_]+\s*:\s*&str\s*=\s*"([^"]+)"/g, originRs),
);

// 前端文案。
const copy = JSON.parse(await readFile(join(root, 'src', 'copy', 'zh-CN.json'), 'utf8'));
const detailCopy = JSON.parse(
  await readFile(join(root, 'src', 'copy', 'zh-CN.detail.json'), 'utf8'),
);
const errorKeys = Object.keys(copy.errors ?? {});
const originReasonKeys = Object.keys(detailCopy.detail?.origin?.reason ?? {});
const originActionKeys = Object.keys(detailCopy.detail?.origin?.action ?? {});

const failures = [];

// 方向一：后端错误码必须有玩家文案。
for (const code of rustErrorCodes) {
  if (!errorKeys.includes(code)) failures.push(`缺少错误文案：${code}（src/copy/zh-CN.json errors）`);
}

// 方向二：errors 里 code 形状的键必须能在后端找到（抓过期/拼错的文案键）。
const codeShaped = /^(LAUNCHER_[A-Z0-9_]+|[a-z][a-z0-9_]*\.[a-z0-9_.]+)$/;
for (const key of errorKeys) {
  if (codeShaped.test(key) && !rustErrorCodes.has(key)) {
    failures.push(`文案键无后端来源：${key}（errors 中 code 形状键必须对应 Rust 码）`);
  }
}

// origin reason / action 双向。
for (const code of originReasons) {
  if (!originReasonKeys.includes(code)) {
    failures.push(`缺少来源原因文案：${code}（zh-CN.detail.json detail.origin.reason）`);
  }
}
for (const code of originActions) {
  if (!originActionKeys.includes(code)) {
    failures.push(`缺少来源动作文案：${code}（zh-CN.detail.json detail.origin.action）`);
  }
}
for (const key of originReasonKeys) {
  if (!originReasons.includes(key)) {
    failures.push(`来源原因文案无后端来源：${key}`);
  }
}
for (const key of originActionKeys) {
  if (!originActions.includes(key)) {
    failures.push(`来源动作文案无后端来源：${key}`);
  }
}

if (failures.length > 0) {
  console.error('✗ 错误码文案覆盖校验失败：');
  for (const line of failures) console.error(`  - ${line}`);
  process.exit(1);
}

console.log(
  `✓ 错误码文案全覆盖：${rustErrorCodes.size} 个后端错误码 → errors；` +
    `${originReasons.length} reason / ${originActions.length} action → detail.origin`,
);
