#!/usr/bin/env node
/**
 * 玩家文案风格门禁：只查「文案本身写得对不对」，与 check-error-copy.mjs 同构。
 *
 * 扫描范围：src/copy/zh-CN.json 与 src/copy/zh-CN.detail.json 的全部叶子字符串（玩家可见值）。
 * 两份都是 export-copy 合并导出的文案源。detail.json 是懒加载的实例详情视图
 * （src/views/InstanceView.tsx 等），不是错误折叠区——错误原始串走 errorDetail()，
 * 不来自本文件，故默认套用同一套规则；仅 detail.conflictKind 这类文件级技术清单里的
 * 次级标注按前缀窄豁免内部词，原因见 DETAIL_INTERNAL_EXEMPT_PREFIXES 注释。
 *
 * 规则宁少不滥，只保留真会退化、且当前文案里有真实命中的三类：
 *  1. 内部概念泄漏：Rust 领域类型 / 实现术语直接进玩家文案（AGENTS §7、DESIGN §8.3）。
 *  2. 说教 / 冗长句式：厂商公告腔（AGENTS §2）。
 *  3. 长度上限：正文 60 字、标题 20 字；确需超长的卡片说明走 LENGTH_EXEMPT_PREFIXES 显式豁免。
 *
 * 成功一行 `✓ …`；失败逐条 `[文件] key | 命中规则 | 原文` 输出到 stderr 并 exit 1。
 * `node scripts/check-copy-style.mjs --self-test` 跑内置最小自检（违规必拦、合法必放）。
 */
import { readFile } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
// 两份玩家文案源：主界面文案 + 懒加载实例详情文案；tools/export-copy.mjs 也按同一顺序合并。
const COPY_SOURCES = [
  { label: 'zh-CN.json', file: join(root, 'src', 'copy', 'zh-CN.json') },
  { label: 'zh-CN.detail.json', file: join(root, 'src', 'copy', 'zh-CN.detail.json') },
  { label: 'zh-CN.library.json', file: join(root, 'src', 'copy', 'zh-CN.library.json') },
];

// ---- 规则 1：内部概念泄漏 -------------------------------------------------
// 拉丁标识符按词边界匹配（大小写不敏感）。只收玩家永远不需要的领域 / 实现词；
// 玩家熟知的格式名（ZIP/TAR）、协议名（HTTPS/Git）、运行时名（Emuera/.NET）、
// 产品名（Baka Launcher/GitHub）不列入——它们出现在文案里是正常的。
const INTERNAL_LATIN = [
  'overlay',       // AGENTS §7：UI 不出现 overlay
  'schemaVersion', // 持久化字段，玩家无感
  'baseInstall',   // 领域类型 BaseInstall
  'contentLock',   // 领域类型 ContentLock
  'runtimeRef',    // 领域类型 RuntimeRef
  'transaction',   // 领域类型 Transaction
  'snapshot',      // 领域类型 Snapshot
  'staging',       // 暂存目录实现细节
  'hardlink',      // 硬链接实现细节
  'blake3',        // 哈希算法实现细节
  'minisign',      // 签名实现细节
  'ed25519',       // 签名算法实现细节
  'schema',        // 数据版本概念（schemaVersion 的词根，单独出现也拦）
];

// 中文内部词：与上面拉丁词对应的玩家文案泄漏，或 AGENTS / DESIGN 点名的中文术语。
// 「基座」= BaseInstall 的中文内部叫法（任务 hint 明确要求拦 base 语义）；
// 「快照」= Snapshot 的中文译法，storage.cleanConfirm 有真实命中；
// 「硬链接」「事务」「指针」为 AGENTS §7 / 任务点名。
const INTERNAL_ZH = ['事务', '指针', '硬链接', '基座', '快照'];

// 刻意不拦的词及原因（避免后来者误加回）：
//  - zip / tar：玩家安装的就是 ZIP 内容包，格式名是玩家语言（detail.content.hint 即用「ZIP 内容包」）。
//  - base（裸英文）：语义依赖上下文，可能是正常游戏名 / 通用词；中文「基座」已覆盖真实泄漏。
//  - 暂存：staging 的中文直译，但当前 zh-CN.json 无命中，且「临时」语义可接受，不扩大清单。
//  - SHA-256 / PID / HTTPS / Git / Emuera / .NET：玩家可见的标准名或运行时名，不是内部概念。

// ---- 规则 2：说教 / 冗长句式 -----------------------------------------------
// 只收明确的厂商说教套话；不拦单个「请」字（「请先关闭后再更新」是正常动作指引）。
const PREACH_PHRASES = [
  '请注意',
  '建议您',
  '请务必',
  '您需要',
  '为了您的',
  '温馨提示',
  '最好不要',
  '禁止',
];

// ---- 规则 3：长度上限 ------------------------------------------------------
const BODY_MAX = 60; // 正文 / 说明：超过即视为把整段说明塞进一条文案
const TITLE_MAX = 20; // 标题 / 标签 / 名称类键：超过即视为标题里写句子
const TITLE_KEY_RE = /^(title|label|name|tagline|heading|tab|chip)$/i;

// 显式豁免：确需超长的卡片说明，在这里列 key 前缀（如 'workshop.global'）并注明原因。
// 不得用通配符豁免整个域；新增豁免必须能说出具体哪条文案、为什么不能拆短。
const LENGTH_EXEMPT_PREFIXES = [];

// detail.json 唯一的内部词窄豁免：detail.conflictKind.* 渲染在「安装内容包」计划弹窗的
// 文件级冲突清单里（src/views/instance/ContentPanel.tsx:338-346，mono 路径后随的 muted
// 次级标注，与 existingPackId 并列），属于安装 / 排障细节；「基座」是 BaseInstall 层的
// 精确叫法，支援排障会引用。这里只豁免「内部概念泄漏」规则，说教与长度规则照常生效。
// 不得扩大成整个 detail 域的通配放行；新增豁免必须写明具体 key 前缀与渲染位置。
const DETAIL_INTERNAL_EXEMPT_PREFIXES = ['detail.conflictKind'];

function flattenLeaves(value, prefix = '', out = []) {
  for (const [key, child] of Object.entries(value)) {
    const path = prefix ? `${prefix}.${key}` : key;
    if (child && typeof child === 'object' && !Array.isArray(child)) {
      flattenLeaves(child, path, out);
    } else {
      out.push({ key: path, text: String(child) });
    }
  }
  return out;
}

function isExemptLength(key) {
  return LENGTH_EXEMPT_PREFIXES.some((prefix) => key === prefix || key.startsWith(`${prefix}.`));
}

function isInternalExempt(key) {
  return DETAIL_INTERNAL_EXEMPT_PREFIXES.some(
    (prefix) => key === prefix || key.startsWith(`${prefix}.`),
  );
}

// 纯函数：对一份 copy 对象跑全部规则，返回 failures[{key,rule,text}]。
// 主流程与 --self-test 共用，保证自检覆盖的就是线上口径。
export function collectFailures(copy) {
  const failures = [];
  const latinRe = new RegExp(`\\b(?:${INTERNAL_LATIN.join('|')})\\b`, 'i');

  for (const { key, text } of flattenLeaves(copy)) {
    // meta.locale / meta.tone 是 export-copy 也排除的开发者元数据，不是玩家文案。
    if (key === 'meta.locale' || key === 'meta.tone') continue;

    // 窄豁免只放开内部概念词；说教、长度规则对豁免 key 仍然生效。
    if (!isInternalExempt(key)) {
      const latinHit = text.match(latinRe);
      if (latinHit) {
        failures.push({ key, rule: `内部概念泄漏（${latinHit[0]}）`, text });
      }

      const zhHit = INTERNAL_ZH.find((word) => text.includes(word));
      if (zhHit) {
        failures.push({ key, rule: `内部概念泄漏（${zhHit}）`, text });
      }
    }

    const preachHit = PREACH_PHRASES.find((phrase) => text.includes(phrase));
    if (preachHit) {
      failures.push({ key, rule: `说教句式（${preachHit}）`, text });
    }

    if (!isExemptLength(key)) {
      const len = [...text].length;
      const isTitle = TITLE_KEY_RE.test(key.split('.').pop());
      const max = isTitle ? TITLE_MAX : BODY_MAX;
      if (len > max) {
        failures.push({
          key,
          rule: isTitle ? `标题超长（${len} > ${TITLE_MAX}）` : `正文超长（${len} > ${BODY_MAX}）`,
          text,
        });
      }
    }
  }
  return failures;
}

function countLeaves(copy) {
  return flattenLeaves(copy).filter(
    ({ key }) => key !== 'meta.locale' && key !== 'meta.tone',
  ).length;
}

async function main() {
  const sources = await Promise.all(
    COPY_SOURCES.map(async (source) => ({
      ...source,
      copy: JSON.parse(await readFile(source.file, 'utf8')),
    })),
  );

  const failures = [];
  const leafCounts = [];
  for (const source of sources) {
    leafCounts.push({ label: source.label, count: countLeaves(source.copy) });
    for (const failure of collectFailures(source.copy)) {
      failures.push({ ...failure, source: source.label });
    }
  }

  if (failures.length > 0) {
    console.error('✗ 文案风格校验失败：');
    for (const failure of failures) {
      console.error(`  - [${failure.source}] ${failure.key} | ${failure.rule} | ${failure.text}`);
    }
    process.exit(1);
  }

  const total = leafCounts.reduce((sum, item) => sum + item.count, 0);
  const breakdown = leafCounts.map((item) => `${item.label} ${item.count} 条`).join('、');
  console.log(
    `✓ 文案风格校验通过：${total} 条叶子字符串（${breakdown}），未发现内部概念泄漏、说教句式或超长。`,
  );
}

// ---- 最小自检：违规样本必须被拦，合法样本必须放行 --------------------------
function runSelfTest() {
  const bad = {
    a: { leak: '这是 overlay 目录，别碰' },
    b: { preach: '请注意保存进度' },
    c: { longBody: '字'.repeat(61) },
    d: { 'x.title': '这是一个超过二十个字的标题样例啊啊啊啊啊啊啊' },
    e: { zhLeak: '基座文件在这' },
  };
  const good = {
    a: { clean: '游戏正在运行，请先关闭后再更新。' },
    b: { title: '在线安装' },
    c: { properNouns: 'Baka Launcher 安装 .NET，工坊包为 ZIP 格式，SHA-256 校验。' },
    d: { action: '启动' },
  };

  const badFailures = collectFailures(bad);
  const goodFailures = collectFailures(good);

  const expectRules = ['内部概念泄漏', '说教句式', '正文超长', '标题超长'];
  const gotRules = new Set(badFailures.map((f) => f.rule.split('（')[0]));
  const missing = expectRules.filter((rule) => !gotRules.has(rule));
  if (missing.length > 0) {
    console.error(`✗ 自检失败：违规样本未被拦截：${missing.join('、')}`);
    for (const failure of badFailures) console.error(`  - ${failure.key} | ${failure.rule}`);
    process.exit(1);
  }
  if (goodFailures.length > 0) {
    console.error('✗ 自检失败：合法样本被误拦：');
    for (const failure of goodFailures) {
      console.error(`  - ${failure.key} | ${failure.rule} | ${failure.text}`);
    }
    process.exit(1);
  }

  // detail 文件方向：主界面文案命中内部词必拦；豁免前缀（安装计划冲突清单标注）放行。
  const detailBad = collectFailures({
    detail: { diskHint: '不含与基座共享的游戏文件' },
  });
  if (
    !detailBad.some(
      (failure) => failure.key === 'detail.diskHint' && failure.rule.startsWith('内部概念泄漏'),
    )
  ) {
    console.error('✗ 自检失败：detail 主界面文案的内部词未被拦截。');
    for (const failure of detailBad) console.error(`  - ${failure.key} | ${failure.rule}`);
    process.exit(1);
  }
  const detailExempt = collectFailures({
    detail: { conflictKind: { baseFile: '覆盖基座文件' } },
  });
  if (detailExempt.length > 0) {
    console.error('✗ 自检失败：detail.conflictKind 豁免样本被误拦：');
    for (const failure of detailExempt) {
      console.error(`  - ${failure.key} | ${failure.rule} | ${failure.text}`);
    }
    process.exit(1);
  }

  console.log(
    `✓ 自检通过：${badFailures.length} 条违规样本全部拦截（${expectRules.join(' / ')}），` +
      `${Object.keys(good).length} 组合法样本全部放行；detail 方向违规必拦、豁免必放。`,
  );
}

if (process.argv.includes('--self-test')) {
  runSelfTest();
} else {
  await main();
}
