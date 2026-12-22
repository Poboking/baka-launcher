#!/usr/bin/env node
// 前端热更指针发布脚本：读取已签名的 web-assets-<version>.zip，生成客户端
// src-tauri/src/engine/assets_autoupdate.rs 契约的 latest-web.json，随资源包一起
// gh release upload。客户端只把指针当发现元数据，包本身仍走 ed25519 + BLAKE3 验签。
//
// 契约（与 WebAssetsPointer / POINTER_SCHEMA_VERSION / MAX_POINTER_BYTES 逐字对齐）：
//   schemaVersion = 1（客户端 POINTER_SCHEMA_VERSION）
//   version       = 包名里的版本：`<原生版本>` 或 `<原生版本>.<热修号>`（如 0.1.18.1），
//                   原生部分必须等于 tauri.conf.json 真源版本（客户端只加载同原生版本线的热更资源）
//   url           = 资源包绝对 https URL：默认本仓库 Release 资产；传 --asset-url 指向自有内容 CDN
//   sha256        = 可选；zip 原始字节 SHA-256，客户端下载后据此校验
//   publishedAt   = 可选；生成时刻 UTC ISO-8601
// 指针整体必须远小于客户端 64 KiB 上限。纯 Node 内置模块，无第三方依赖。
//
// --previous：传已有 latest-web.json 路径时校验新版本必须严格高于旧版本（防热修回退/误覆写）。
// --check：不写盘，只校验输入并把将生成的 JSON 打印到 stdout（供 CI 与本地核对）。
import { createHash } from 'node:crypto';
import { closeSync, createReadStream, openSync, readdirSync, readFileSync, readSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { pipeline } from 'node:stream/promises';

const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const CONF_PATH = join(REPO_ROOT, 'src-tauri', 'tauri.conf.json');

const REPO_OWNER = 'Poboking';
const REPO_NAME = 'baka-launcher';
const POINTER_FILE = 'latest-web.json';
// 与 release.yml 资源包步骤的 --out dist-assets 对齐；显式 --package 时不使用。
const DEFAULT_ASSETS_DIR = 'dist-assets';

const SCHEMA_VERSION = 1;
// 与客户端 assets_autoupdate.rs MAX_POINTER_BYTES 同值；生成结果超限时宁可失败也不发坏指针。
const MAX_POINTER_BYTES = 64 * 1024;

const VERSION_RE = /^\d+\.\d+\.\d+(?:\.\d+)?(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;
// 本仓库发版标签固定 v 前缀（release.yml 触发 tags: ['v*']）；URL 路径段必须是真实 tag。
const TAG_RE = /^v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;
const ASSET_NAME_RE = /^web-assets-(.+)\.zip$/;

const USAGE = `用法：
  node scripts/publish-web-pointer.mjs --package <web-assets-<version>.zip> [--tag <vX.Y.Z>] [--asset-url <https url>] [--previous <latest-web.json>] [--out <latest-web.json>]
  node scripts/publish-web-pointer.mjs --dir <产物目录> [--tag <vX.Y.Z>] [--asset-url <https url>] [--previous <latest-web.json>] [--out <latest-web.json>]
  node scripts/publish-web-pointer.mjs --package <zip> [--previous <latest-web.json>] --check

输入（二选一）：
  --package <路径>   直接指定签名资源包 zip
  --dir <目录>       扫描目录下唯一的 web-assets-*.zip，默认 dist-assets

版本真源：src-tauri/tauri.conf.json 的 version；包名版本必须等于真源版本（整包发布），
或为真源版本加纯数字热修后缀（如 0.1.18.1，热更通道），否则 exit 1。
标签解析：--tag > 环境变量 GITHUB_REF_NAME > v<真源版本>；用于默认 GitHub 资产 URL 与校验 tag 形状。
资源包地址：--asset-url 指定时用该 https 地址（如自有 CDN），否则拼本仓库 Release 资产 URL。
单调校验：--previous 指向已有指针 JSON 时要求新版本严格高于其中 version（损坏/非数字版本 fail-closed）。
输出：默认写当前目录 latest-web.json；--out 可改路径。--check 只校验并打印 JSON，不写盘。
--help, -h 显示本帮助。`;

class UsageError extends Error {}

function parseArgs(argv) {
  const opts = { package: null, dir: null, tag: null, assetUrl: null, previous: null, out: null, check: false, help: false };
  const takeValue = (arg, i) => {
    if (i + 1 >= argv.length || argv[i + 1].startsWith('-')) {
      throw new UsageError(`${arg} 缺少值`);
    }
    return [argv[i + 1], i + 1];
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      opts.help = true;
    } else if (arg === '--check') {
      opts.check = true;
    } else if (arg === '--package' || arg.startsWith('--package=')) {
      const [v, ni] = arg.startsWith('--package=')
        ? [arg.slice('--package='.length), i]
        : takeValue(arg, i);
      opts.package = v;
      i = ni;
    } else if (arg === '--dir' || arg.startsWith('--dir=')) {
      const [v, ni] = arg.startsWith('--dir=')
        ? [arg.slice('--dir='.length), i]
        : takeValue(arg, i);
      opts.dir = v;
      i = ni;
    } else if (arg === '--tag' || arg.startsWith('--tag=')) {
      const [v, ni] = arg.startsWith('--tag=')
        ? [arg.slice('--tag='.length), i]
        : takeValue(arg, i);
      opts.tag = v;
      i = ni;
    } else if (arg === '--out' || arg.startsWith('--out=')) {
      const [v, ni] = arg.startsWith('--out=')
        ? [arg.slice('--out='.length), i]
        : takeValue(arg, i);
      opts.out = v;
      i = ni;
    } else if (arg === '--asset-url' || arg.startsWith('--asset-url=')) {
      const [v, ni] = arg.startsWith('--asset-url=')
        ? [arg.slice('--asset-url='.length), i]
        : takeValue(arg, i);
      opts.assetUrl = v;
      i = ni;
    } else if (arg === '--previous' || arg.startsWith('--previous=')) {
      const [v, ni] = arg.startsWith('--previous=')
        ? [arg.slice('--previous='.length), i]
        : takeValue(arg, i);
      opts.previous = v;
      i = ni;
    } else {
      throw new UsageError(`未知参数：${arg}`);
    }
  }
  if (opts.package && opts.dir) {
    throw new UsageError('--package 与 --dir 只能二选一');
  }
  for (const [flag, value] of [
    ['--package', opts.package],
    ['--dir', opts.dir],
    ['--tag', opts.tag],
    ['--asset-url', opts.assetUrl],
    ['--previous', opts.previous],
    ['--out', opts.out],
  ]) {
    if (value !== null && value.trim() === '') {
      throw new UsageError(`${flag} 不能为空值`);
    }
  }
  return opts;
}

function readSourceVersion() {
  let raw;
  try {
    raw = readFileSync(CONF_PATH, 'utf8');
  } catch (error) {
    throw new Error(`读取版本真源失败 ${CONF_PATH}：${error?.message ?? error}`);
  }
  const version = JSON.parse(raw).version;
  if (typeof version !== 'string' || !VERSION_RE.test(version)) {
    throw new Error(`真源 ${CONF_PATH} 的 version 非法：${JSON.stringify(version)}`);
  }
  return version;
}

function resolvePackage(opts, sourceVersion) {
  if (opts.package) {
    const abs = resolve(process.cwd(), opts.package);
    return { absPath: abs, assetName: abs.split(/[\\/]/).pop() };
  }

  const dir = resolve(process.cwd(), opts.dir ?? DEFAULT_ASSETS_DIR);
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch (error) {
    throw new Error(`读取产物目录失败 ${dir}：${error?.message ?? error}（可用 --package 显式指定 zip）`);
  }
  const zips = entries
    .filter((entry) => entry.isFile() && ASSET_NAME_RE.test(entry.name))
    .map((entry) => entry.name)
    .sort();
  if (zips.length === 0) {
    throw new Error(`目录 ${dir} 下没有 web-assets-<version>.zip 产物`);
  }
  if (zips.length > 1) {
    throw new Error(`目录 ${dir} 下存在多个 web-assets-*.zip（${zips.join(', ')}），请用 --package 显式指定`);
  }
  return { absPath: join(dir, zips[0]), assetName: zips[0] };
}

function versionMatchesSource(pkgVersion, sourceVersion) {
  if (pkgVersion === sourceVersion) {
    return true;
  }
  const prefix = `${sourceVersion}.`;
  if (!pkgVersion.startsWith(prefix)) {
    return false;
  }
  // 热修号固定为单一纯数字段，与 pack-assets（3/4 段）和客户端版本线闸门一致。
  return /^[0-9]+$/.test(pkgVersion.slice(prefix.length));
}

function numericVersionParts(version) {
  if (typeof version !== 'string' || !/^\d+\.\d+\.\d+(?:\.\d+)?$/.test(version)) {
    return null;
  }
  return version.split('.').map((part) => BigInt(part));
}

function compareNumericVersions(left, right) {
  const a = numericVersionParts(left);
  const b = numericVersionParts(right);
  if (!a || !b) {
    return null;
  }
  const width = Math.max(a.length, b.length);
  for (let index = 0; index < width; index += 1) {
    const x = a[index] ?? 0n;
    const y = b[index] ?? 0n;
    if (x !== y) {
      return x < y ? -1 : 1;
    }
  }
  return 0;
}

function validatePreviousPointer(pointerPath, newVersion) {
  const absPath = resolve(process.cwd(), pointerPath);
  let raw;
  try {
    raw = readFileSync(absPath, 'utf8');
  } catch (error) {
    throw new Error(`读取已有指针失败 ${absPath}：${error?.message ?? error}`);
  }
  let doc;
  try {
    doc = JSON.parse(raw);
  } catch (error) {
    throw new Error(`已有指针无法解析 ${absPath}：${error?.message ?? error}`);
  }
  if (!doc || typeof doc !== 'object' || doc.schemaVersion !== SCHEMA_VERSION) {
    throw new Error(`已有指针 schemaVersion 不受支持（期望 ${SCHEMA_VERSION}）：${absPath}`);
  }
  const previousVersion = doc.version;
  if (typeof previousVersion !== 'string' || !VERSION_RE.test(previousVersion)) {
    throw new Error(`已有指针 version 非法：${JSON.stringify(previousVersion)}`);
  }
  const order = compareNumericVersions(newVersion, previousVersion);
  if (order === null) {
    throw new Error(`无法比较版本（仅支持纯数字点分版本）：已有 ${previousVersion} / 新 ${newVersion}`);
  }
  if (order <= 0) {
    throw new Error(`新热修版本 ${newVersion} 必须严格高于已有指针版本 ${previousVersion}`);
  }
  return previousVersion;
}

function validateAssetUrl(assetUrl, assetName) {
  let parsed;
  try {
    parsed = new URL(assetUrl);
  } catch {
    throw new Error(`资源包 URL 非法：${JSON.stringify(assetUrl)}`);
  }
  if (parsed.protocol !== 'https:') {
    throw new Error(`资源包 URL 必须是 https：${assetUrl}`);
  }
  if (parsed.username || parsed.password) {
    throw new Error('资源包 URL 不允许携带凭据');
  }
  if (!parsed.pathname.endsWith(`/${assetName}`)) {
    throw new Error(`资源包 URL 的路径必须以 /${assetName} 结尾：${assetUrl}`);
  }
  return parsed.toString();
}

function validatePackage(absPath, assetName, sourceVersion) {
  let stat;
  try {
    stat = statSync(absPath);
  } catch {
    throw new Error(`资源包不存在：${absPath}`);
  }
  if (!stat.isFile()) {
    throw new Error(`资源包路径不是文件：${absPath}`);
  }
  if (stat.size === 0) {
    throw new Error(`资源包为空文件：${absPath}`);
  }

  const nameMatch = assetName.match(ASSET_NAME_RE);
  if (!nameMatch) {
    throw new Error(`资产名不符合 web-assets-<version>.zip：${assetName}`);
  }
  const pkgVersion = nameMatch[1];
  if (!versionMatchesSource(pkgVersion, sourceVersion)) {
    throw new Error(
      `资源包版本 ${pkgVersion} 与真源 ${CONF_PATH} 的 ${sourceVersion} 不一致；`
      + `只允许 ${sourceVersion} 或 ${sourceVersion}.<纯数字热修号>，请核对包名或先同步版本号`,
    );
  }

  // 廉价 zip 魔数闸：挡住把非 zip 文件当资源包上传（客户端安装必拒）。
  const header = Buffer.alloc(4);
  const fd = openSync(absPath, 'r');
  let headerRead;
  try {
    headerRead = readSync(fd, header, 0, 4, 0);
  } finally {
    closeSync(fd);
  }
  if (headerRead < 2 || header[0] !== 0x50 || header[1] !== 0x4b) {
    throw new Error(`资源包不是有效 ZIP（缺少 PK 魔数）：${absPath}`);
  }
  return { pkgVersion, size: stat.size };
}

async function sha256File(absPath) {
  const hash = createHash('sha256');
  await pipeline(createReadStream(absPath), hash);
  return hash.digest('hex');
}

function resolveTag(opts, env, version) {
  const raw = opts.tag ?? (env.GITHUB_REF_NAME && TAG_RE.test(env.GITHUB_REF_NAME) ? env.GITHUB_REF_NAME : null)
    ?? `v${version}`;
  if (!TAG_RE.test(raw)) {
    throw new Error(`Release 标签形状非法（应为 vX.Y.Z）：${JSON.stringify(raw)}`);
  }
  return raw;
}

function buildPointer({ version, tag, assetName, sha256, assetUrl }) {
  const url = assetUrl ?? `https://github.com/${REPO_OWNER}/${REPO_NAME}/releases/download/${tag}/${assetName}`;
  // 字段顺序固定，与客户端 serde 反序列化字段一一对应；只输出契约内字段。
  return {
    schemaVersion: SCHEMA_VERSION,
    version,
    url,
    sha256,
    publishedAt: new Date().toISOString(),
  };
}

function assertPointerSize(document) {
  const bytes = Buffer.byteLength(document, 'utf8');
  if (bytes > MAX_POINTER_BYTES) {
    throw new Error(`指针 JSON 为 ${bytes} 字节，超过客户端上限 ${MAX_POINTER_BYTES} 字节`);
  }
  return bytes;
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(USAGE);
    return;
  }

  const sourceVersion = readSourceVersion();
  const { absPath, assetName } = resolvePackage(opts, sourceVersion);
  const { pkgVersion, size } = validatePackage(absPath, assetName, sourceVersion);
  const tag = resolveTag(opts, process.env, sourceVersion);
  const assetUrl = opts.assetUrl ? validateAssetUrl(opts.assetUrl, assetName) : null;
  const previousVersion = opts.previous
    ? validatePreviousPointer(opts.previous, pkgVersion)
    : null;
  const sha256 = await sha256File(absPath);
  const pointer = buildPointer({ version: pkgVersion, tag, assetName, sha256, assetUrl });
  const document = JSON.stringify(pointer, null, 2);
  const pointerBytes = assertPointerSize(document);

  if (opts.check) {
    // --check 只输出纯 JSON，便于重定向到文件或被 CI 核对；人类摘要走 stderr。
    console.log(document);
    const monotonic = previousVersion ? `（高于已有 ${previousVersion}）` : '';
    console.error(`校验通过（--check 未写盘）：${assetName} ${size}B sha256=${sha256.slice(0, 16)}… 指针 ${pointerBytes}B${monotonic}`);
    return;
  }

  const outPath = resolve(process.cwd(), opts.out ?? POINTER_FILE);
  writeFileSync(outPath, `${document}\n`, 'utf8');
  console.log([
    `指针已写入：${outPath}`,
    `  schemaVersion: ${pointer.schemaVersion}`,
    `  version: ${pointer.version}`,
    `  url: ${pointer.url}`,
    `  sha256: ${pointer.sha256}`,
    `  publishedAt: ${pointer.publishedAt}`,
    `  指针字节: ${pointerBytes}（客户端上限 ${MAX_POINTER_BYTES}）`,
  ].join('\n'));
}

main().catch((error) => {
  console.error(`前端热更指针发布失败：${error?.message ?? error}`);
  process.exit(error instanceof UsageError ? 2 : 1);
});
