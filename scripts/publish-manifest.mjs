#!/usr/bin/env node
// 发布侧清单后处理：tauri-action 产出的 latest.json 只有 version/notes/pub_date/platforms，
// 客户端已能消费 rolloutPercent/minVersion/blockedVersions，但发布侧没人写这些字段，
// 灰度、最低版本门槛、拉黑坏版本就永远不会生效。本脚本在 CI 里先校验再注入策略字段并原地覆盖；
// --check 只校验不写盘，供本地演练。纯 Node，无第三方依赖。
//
// 同时把安装包地址改写成 gh-proxy 镜像前缀：0.1.12–0.1.15 没有下载镜像候选代码，
// 清单里的 url 必须自带镜像才能让它们自动更新；0.1.17+ 的 download.rs 会把前缀剥回
// github.com 原地址并补上直连与其余镜像候选，镜像失效仍有退路。
import { readFileSync, writeFileSync } from 'node:fs';

const REPO_OWNER = 'Poboking';
const REPO_NAME = 'baka-launcher';
const WINDOWS_PLATFORM_KEY = 'windows-x86_64';
// 境内可达的 GitHub Release 资产镜像前缀；与 src-tauri/src/engine/download.rs 的
// GITHUB_MIRROR_PREFIXES 首项保持一致。
const MIRROR_PREFIX = 'https://gh-proxy.com/';

// 只接受本仓库 Release 资产的下载地址；客户端验签依赖该 URL 与签名配套，错指向会让更新必挂。
const RELEASE_ASSET_PATH_RE =
  /^\/poboking\/baka-launcher\/releases\/download\/[^/]+\/[^/]+$/i;

const TOP_FIELD_ORDER = ['version', 'notes', 'pub_date', 'platforms'];
const PLATFORM_FIELD_ORDER = ['url', 'signature'];
const POLICY_FIELD_ORDER = ['rolloutPercent', 'minVersion', 'blockedVersions'];

const USAGE = `用法：
  node scripts/publish-manifest.mjs [path]            校验并原地注入策略字段（默认 ./latest.json）
  node scripts/publish-manifest.mjs --check <path>    只校验不写盘，用于本地演练

环境变量（均可选，未设置时走安全默认）：
  BAKA_ROLLOUT_PERCENT   灰度比例 0–100，默认 100（全量）
  BAKA_MIN_VERSION       最低可直接升级的版本，默认不写
  BAKA_BLOCKED_VERSIONS  逗号分隔的拉黑版本，默认不写`;

class UsageError extends Error {}

function parseArgs(argv) {
  let checkPath = null;
  let positional = null;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--check') {
      if (i + 1 >= argv.length || argv[i + 1].startsWith('-')) {
        throw new UsageError('--check 缺少清单路径');
      }
      checkPath = argv[i + 1];
      i += 1;
    } else if (arg.startsWith('--check=')) {
      checkPath = arg.slice('--check='.length);
      if (!checkPath) throw new UsageError('--check 缺少清单路径');
    } else if (arg === '--help' || arg === '-h') {
      return { help: true };
    } else if (arg.startsWith('-')) {
      throw new UsageError(`未知参数：${arg}`);
    } else if (positional === null) {
      positional = arg;
    } else {
      throw new UsageError(`多余参数：${arg}`);
    }
  }
  return { help: false, checkPath, positional };
}

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

// 校验与改写共用的口径：去掉可选的镜像前缀后必须是本仓库的 Release 资产地址。
function isRepoReleaseAssetUrl(url) {
  let parsed = null;
  try {
    parsed = new URL(url);
  } catch {
    return false;
  }
  return parsed.protocol === 'https:'
    && parsed.hostname.toLowerCase() === 'github.com'
    && RELEASE_ASSET_PATH_RE.test(parsed.pathname);
}

// 镜像前缀地址剥回 github.com 原地址；没有前缀时原样返回。
function stripMirrorPrefix(url) {
  return url.startsWith(MIRROR_PREFIX) ? url.slice(MIRROR_PREFIX.length) : url;
}

// 发布用地址：本仓库 Release 资产统一加镜像前缀；已带前缀的不重复加（幂等）。
function withMirrorPrefix(url) {
  if (typeof url !== 'string' || url.startsWith(MIRROR_PREFIX)) return url;
  return isRepoReleaseAssetUrl(url) ? `${MIRROR_PREFIX}${url}` : url;
}

// 策略值全部来自环境变量；非法值直接判失败，宁可发版中断也不发出语义不明的清单。
function resolvePolicy(env) {
  const problems = [];

  let rolloutPercent = 100;
  const rawRollout = (env.BAKA_ROLLOUT_PERCENT ?? '').trim();
  if (rawRollout !== '') {
    if (!/^\d+$/.test(rawRollout)) {
      problems.push(`BAKA_ROLLOUT_PERCENT 必须是 0–100 的整数，当前为 ${JSON.stringify(rawRollout)}`);
    } else {
      const value = Number(rawRollout);
      if (value > 100) {
        problems.push(`BAKA_ROLLOUT_PERCENT 不能大于 100，当前为 ${value}`);
      } else {
        rolloutPercent = value;
      }
    }
  }

  const minVersion = (env.BAKA_MIN_VERSION ?? '').trim();

  // 去空白、去空项、去重并保持顺序；重复条目对客户端无意义，还会让清单膨胀。
  const blockedVersions = [...new Set(
    (env.BAKA_BLOCKED_VERSIONS ?? '')
      .split(',')
      .map((item) => item.trim())
      .filter(Boolean),
  )];

  return { rolloutPercent, minVersion: minVersion || null, blockedVersions, problems };
}

function validateManifest(manifest) {
  const problems = [];
  if (!isPlainObject(manifest)) {
    return ['清单根节点必须是 JSON 对象'];
  }

  if (typeof manifest.version !== 'string' || manifest.version.trim() === '') {
    problems.push('缺少非空 version 字段');
  }

  const platforms = manifest.platforms;
  if (!isPlainObject(platforms)) {
    problems.push('缺少 platforms 对象');
    return problems;
  }

  const windows = platforms[WINDOWS_PLATFORM_KEY];
  if (!isPlainObject(windows)) {
    problems.push(`缺少 platforms.${WINDOWS_PLATFORM_KEY} 条目`);
    return problems;
  }

  const url = windows.url;
  if (typeof url !== 'string' || url.trim() === '') {
    problems.push(`platforms.${WINDOWS_PLATFORM_KEY}.url 缺失`);
  } else {
    const raw = url.trim();
    const direct = stripMirrorPrefix(raw);
    let parsed = null;
    try {
      parsed = new URL(direct);
    } catch {
      parsed = null;
    }
    if (!parsed) {
      problems.push(`platforms.${WINDOWS_PLATFORM_KEY}.url 不是合法 URL：${raw}`);
    } else if (parsed.protocol !== 'https:') {
      problems.push(
        `platforms.${WINDOWS_PLATFORM_KEY}.url 必须是 https，当前为 ${parsed.protocol}//${parsed.host}`,
      );
    } else if (
      parsed.hostname.toLowerCase() !== 'github.com'
      || !RELEASE_ASSET_PATH_RE.test(parsed.pathname)
    ) {
      problems.push(
        `platforms.${WINDOWS_PLATFORM_KEY}.url 必须指向 ${REPO_OWNER}/${REPO_NAME} 的 Release 资产（可带 ${MIRROR_PREFIX} 镜像前缀），当前为 ${raw}`,
      );
    }
  }

  // 签名为空时客户端验签必然失败，这里在发版侧提前拦下。
  if (typeof windows.signature !== 'string' || windows.signature.trim() === '') {
    problems.push(`platforms.${WINDOWS_PLATFORM_KEY}.signature 为空，无签名清单会被客户端拒绝安装`);
  }

  return problems;
}

function orderObject(obj, preferredOrder) {
  const ordered = {};
  for (const key of preferredOrder) {
    if (Object.prototype.hasOwnProperty.call(obj, key)) ordered[key] = obj[key];
  }
  for (const key of Object.keys(obj)) {
    if (!preferredOrder.includes(key)) ordered[key] = obj[key];
  }
  return ordered;
}

// 固定字段顺序输出：已知 tauri 字段在前、未知字段保留（前向兼容）、策略字段收尾。
// 每次都按本次环境变量重建策略字段，重复执行不会产生重复键，结果幂等。
function buildOutput(manifest, policy) {
  const platforms = {};
  for (const [key, value] of Object.entries(manifest.platforms)) {
    platforms[key] = isPlainObject(value)
      ? orderObject({ ...value, url: withMirrorPrefix(value.url) }, PLATFORM_FIELD_ORDER)
      : value;
  }

  const ordered = {};
  for (const key of TOP_FIELD_ORDER) {
    if (key === 'platforms') {
      ordered.platforms = platforms;
    } else if (Object.prototype.hasOwnProperty.call(manifest, key)) {
      ordered[key] = manifest[key];
    }
  }
  for (const [key, value] of Object.entries(manifest)) {
    if (!TOP_FIELD_ORDER.includes(key) && !POLICY_FIELD_ORDER.includes(key)) {
      ordered[key] = value;
    }
  }

  ordered.rolloutPercent = policy.rolloutPercent;
  if (policy.minVersion) ordered.minVersion = policy.minVersion;
  if (policy.blockedVersions.length > 0) ordered.blockedVersions = policy.blockedVersions;
  return ordered;
}

function printSummary(out, { written, targetPath }) {
  const windows = out.platforms[WINDOWS_PLATFORM_KEY];
  const lines = [
    `${written ? '清单已处理并写入' : '清单校验通过（--check 未写盘）'}：${targetPath}`,
    `  version: ${out.version}`,
    `  windows url: ${windows.url}`,
    `  rolloutPercent: ${out.rolloutPercent}`,
    `  minVersion: ${out.minVersion ?? '<不写>'}`,
    `  blockedVersions: ${out.blockedVersions ? out.blockedVersions.join(', ') : '<不写>'}`,
  ];
  console.log(lines.join('\n'));
}

function main() {
  const { help, checkPath, positional } = parseArgs(process.argv.slice(2));
  if (help) {
    console.log(USAGE);
    return;
  }

  const targetPath = checkPath ?? positional ?? 'latest.json';
  const isCheck = checkPath !== null;

  let raw;
  try {
    raw = readFileSync(targetPath, 'utf8');
  } catch (error) {
    throw new Error(`读取清单失败 ${targetPath}：${error?.message ?? error}`);
  }

  let manifest;
  try {
    manifest = JSON.parse(raw);
  } catch (error) {
    throw new Error(`清单不是合法 JSON：${error?.message ?? error}`);
  }

  const policy = resolvePolicy(process.env);
  const problems = [...validateManifest(manifest), ...policy.problems];
  if (problems.length > 0) {
    console.error('发布清单校验失败：');
    for (const problem of problems) console.error(`  - ${problem}`);
    process.exit(1);
  }

  const output = buildOutput(manifest, policy);
  if (!isCheck) {
    writeFileSync(targetPath, `${JSON.stringify(output, null, 2)}\n`, 'utf8');
  }
  printSummary(output, { written: !isCheck, targetPath });
}

try {
  main();
} catch (error) {
  console.error(`发布清单处理失败：${error?.message ?? error}`);
  process.exit(error instanceof UsageError ? 2 : 1);
}
