#!/usr/bin/env node
// 前端资源热更包生产工具（离线预检切片）。
//
// 客户端校验真源：src-tauri/src/engine/assets.rs（install_package / validate_manifest /
// compute_tree_hash）+ src-tauri/src/engine/signed.rs（raw ed25519 验签）。本脚本的红线
// （路径归一化、可执行扩展名、大小/数量上限、入口文件）与该文件逐字对齐，不另发明一套。
//
// 包格式契约（签名打包写入切片落地时必须严格照此实现，当前 --check 只做离线预检、不写盘）：
//   zip 扁平根（不要 dist/ 前缀）：
//     assets-manifest.json  紧凑 JSON，字段序 schemaVersion/version/treeHash/files，
//                           files[] 字段序 path/blake3/size（serde rename_all=camelCase）
//     assets-manifest.sig   64 字节原始 ed25519 签名，覆盖清单字节原样（非 hex、非 minisign）
//     <dist 全部文件，posix 相对路径>
//   treeHash：files 按 path 字节序排序后，逐文件喂 BLAKE3(path 字节 + 0x00 + blake3hex ASCII + 0x00)。
//   信任锚：客户端 <数据根>/webview-assets/trusted-keys.json，keys[].publicKey 为 32 字节 hex。
//
// 密钥纪律：只从 --key <path> 或环境变量 BAKA_ASSETS_SIGNING_KEY 读；无默认密钥、不打印私钥、
// 不入库。注意 TAURI_SIGNING_PRIVATE_KEY 是 rsign/minisign 加密容器（见 release.yml 注释），
// 与本包 raw ed25519 签名不通用，不能复用。
//
// 当前落地：--check 离线 dry-run。扫描 dist/ 并按客户端同一套红线核对，打印将生成的资产名、
// 文件数、字节数与 CI 上传计划；不需要密钥、不写任何文件、不访问网络。
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const CONF_PATH = join(REPO_ROOT, 'src-tauri', 'tauri.conf.json');

const SCHEMA_VERSION = 1;
const MANIFEST_FILE = 'assets-manifest.json';
const SIGNATURE_FILE = 'assets-manifest.sig';
const ENTRY_FILE = 'index.html';

// 与 engine/assets.rs FORBIDDEN_EXT 同一份红线；.js/.mjs 是前端本体，允许。
const FORBIDDEN_EXT = [
  'exe', 'dll', 'sys', 'com', 'scr', 'cpl', 'msi', 'msp', 'mst', 'bat', 'cmd', 'ps1', 'psm1',
  'vbs', 'vbe', 'wsf', 'wsh', 'hta', 'lnk', 'url', 'jar', 'msix', 'appx',
];

// 与 engine/assets.rs 安装闸同一组上限，预检先拦，避免产出必被拒的包。
const MAX_ENTRIES = 10_000;
const MAX_ENTRY_BYTES = 64 * 1024 * 1024;
const MAX_UNPACKED_BYTES = 256 * 1024 * 1024;

const VERSION_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;

const USAGE = `用法：
  node scripts/pack-web-assets.mjs --check [--dist dist] [--version 0.1.6] [--signer <id>] [--out <路径>]

离线预检（不写盘、不签名、不需要密钥、不联网）：
  扫描 dist/，按客户端 engine/assets.rs 同一套路径/扩展名/大小红线核对，
  打印将生成的 zip 资产名、文件数、字节数、清单字段与 CI 上传命令。

参数：
  --dist <目录>      前端构建产物目录，默认 dist（相对当前工作目录）
  --version <版本>   包版本，默认读 src-tauri/tauri.conf.json 的 version 真源
  --signer <id>       签名者标识（仅预检展示；打包时也可用环境变量 BAKA_ASSETS_SIGNER）
  --out <路径>       计划输出 zip 路径（仅预检展示，不写盘）
  --help, -h         显示本帮助

签名打包写入（生成 web-assets-<version>.zip）在后续切片启用：
  --key <私钥路径> 或环境变量 BAKA_ASSETS_SIGNING_KEY（64hex ed25519 种子 / 32 字节原始种子）`;

class UsageError extends Error {}

function parseArgs(argv) {
  const opts = { check: false, dist: null, version: null, signer: null, out: null, help: false };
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
    } else if (arg === '--dist' || arg.startsWith('--dist=')) {
      const [v, ni] = arg.startsWith('--dist=') ? [arg.slice('--dist='.length), i] : takeValue(arg, i);
      opts.dist = v; i = ni;
    } else if (arg === '--version' || arg.startsWith('--version=')) {
      const [v, ni] = arg.startsWith('--version=') ? [arg.slice('--version='.length), i] : takeValue(arg, i);
      opts.version = v; i = ni;
    } else if (arg === '--signer' || arg.startsWith('--signer=')) {
      const [v, ni] = arg.startsWith('--signer=') ? [arg.slice('--signer='.length), i] : takeValue(arg, i);
      opts.signer = v; i = ni;
    } else if (arg === '--out' || arg.startsWith('--out=')) {
      const [v, ni] = arg.startsWith('--out=') ? [arg.slice('--out='.length), i] : takeValue(arg, i);
      opts.out = v; i = ni;
    } else {
      throw new UsageError(`未知参数：${arg}`);
    }
  }
  return opts;
}

function readSourceVersion() {
  const raw = readFileSync(CONF_PATH, 'utf8');
  const version = JSON.parse(raw).version;
  if (typeof version !== 'string' || !VERSION_RE.test(version)) {
    throw new Error(`真源 ${CONF_PATH} 的 version 非法：${JSON.stringify(version)}`);
  }
  return version;
}

// 与 paths.rs valid_component 同形：ASCII 字母数字 + - _ .，1..64，不以点开头。
function validComponent(value) {
  return value.length > 0 && value.length <= 64 && !value.startsWith('.')
    && [...value].every((ch) => /[A-Za-z0-9]/.test(ch) || ch === '-' || ch === '_' || ch === '.');
}

// 与 assets.rs forbidden_extension 同逻辑：取 basename 最后一个点后的小写扩展名；
// 无 stem（如 .gitignore）不算可执行。
function forbiddenExtension(name) {
  const file = name.split('/').pop();
  const dot = file.lastIndexOf('.');
  if (dot <= 0) return null;
  const ext = file.slice(dot + 1).toLowerCase();
  return FORBIDDEN_EXT.includes(ext) ? ext : null;
}

function isReservedName(segment) {
  const base = segment.split('.')[0].toUpperCase();
  if (['CON', 'PRN', 'AUX', 'NUL', 'CLOCK$'].includes(base)) return true;
  const m = base.match(/^(COM|LPT)(\d)$/);
  return m !== null;
}

// 与 paths.rs normalize_relative 对齐：只做“能不能用”的判定，不做 .. 折叠。
function validateRelativePath(raw) {
  if (!raw) return '资源路径为空';
  if (raw.includes('\0')) return '资源路径含 NUL';
  if (raw.startsWith('/') || raw.startsWith('\\')) return `资源路径必须相对：${raw}`;
  if (raw.includes('\\')) return `资源路径分隔符必须是 /：${raw}`;
  if (raw.length >= 2 && raw[1] === ':' && /[A-Za-z]/.test(raw[0])) return `资源路径不许带盘符：${raw}`;
  if (raw.includes(':')) return `资源路径不许含冒号（NTFS 备用数据流）：${raw}`;
  const segments = raw.split('/');
  for (const segment of segments) {
    if (segment === '') return `资源路径含空段（双斜杠/首尾斜杠）：${raw}`;
    if (segment === '.' || segment === '..') return `资源路径不许含 . / ..：${raw}`;
    if (segment.length > 255) return `资源路径单段过长：${segment}`;
    if (segment.endsWith('.') || segment.endsWith(' ')) return `资源路径段不许以点或空格结尾：${segment}`;
    if ([...segment].some((ch) => /[\u0000-\u001f]/.test(ch))) return `资源路径含控制字符：${segment}`;
    if (isReservedName(segment)) return `资源路径命中 Windows 设备保留名：${segment}`;
  }
  return null;
}

function walkFiles(dir, root, acc) {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch (error) {
    throw new Error(`读取目录失败 ${dir}：${error?.message ?? error}`);
  }
  for (const entry of entries) {
    const abs = join(dir, entry.name);
    if (entry.isDirectory()) {
      walkFiles(abs, root, acc);
    } else if (entry.isFile()) {
      const rel = relative(root, abs).split(sep).join('/');
      acc.push({ rel, abs });
    }
    // 符号链接/其它类型不跟随，避免把 dist 外文件带进包。
  }
}

function check(opts) {
  const distDir = resolve(process.cwd(), opts.dist ?? 'dist');
  let distStat;
  try {
    distStat = statSync(distDir);
  } catch {
    throw new Error(`dist 目录不存在：${distDir}（先跑 pnpm --config.verify-deps-before-run=false run build）`);
  }
  if (!distStat.isDirectory()) throw new Error(`--dist 不是目录：${distDir}`);

  const version = opts.version ?? readSourceVersion();
  if (!VERSION_RE.test(version)) throw new Error(`版本号形状非法：${version}`);
  if (!validComponent(version)) throw new Error(`版本号不能作为包目录名（valid_component）：${version}`);

  const files = [];
  walkFiles(distDir, distDir, files);

  const problems = [];
  const seenLower = new Set();
  let totalBytes = 0;
  let entryCount = 0;
  let hasEntry = false;

  for (const file of files) {
    const { rel, abs } = file;
    if (rel === MANIFEST_FILE || rel === SIGNATURE_FILE) continue; // dist 残留同名文件不进包
    const pathError = validateRelativePath(rel);
    if (pathError) { problems.push(`${pathError}（${rel}）`); continue; }
    const ext = forbiddenExtension(rel);
    if (ext) { problems.push(`资源包内带可执行文件，已拒绝：${rel}（.${ext}）`); continue; }
    if (seenLower.has(rel.toLowerCase())) { problems.push(`资源包内有重复条目：${rel}`); continue; }
    seenLower.add(rel.toLowerCase());

    const size = statSync(abs).size;
    if (size === 0) problems.push(`资源文件大小为 0：${rel}`);
    if (size > MAX_ENTRY_BYTES) problems.push(`文件超过 64MiB：${rel}（${size} 字节）`);
    totalBytes += size;
    entryCount += 1;
    if (rel === ENTRY_FILE) hasEntry = true;
  }

  if (entryCount === 0) problems.push('dist 内没有可打包文件');
  if (entryCount > MAX_ENTRIES) problems.push(`文件数 ${entryCount} 超过上限 ${MAX_ENTRIES}`);
  if (totalBytes > MAX_UNPACKED_BYTES) problems.push(`解压后总字节 ${totalBytes} 超过上限 ${MAX_UNPACKED_BYTES}`);
  if (!hasEntry) problems.push(`缺少入口文件 ${ENTRY_FILE}（客户端安装必拒）`);

  const assetName = `web-assets-${version}.zip`;
  const plannedOut = opts.out ? resolve(process.cwd(), opts.out) : resolve(process.cwd(), assetName);
  const signer = opts.signer ?? process.env.BAKA_ASSETS_SIGNER ?? '<打包时由 --signer / BAKA_ASSETS_SIGNER 提供>';

  const lines = [
    '前端资源包离线预检（--check，不写盘、不签名、不联网）',
    `  dist 目录      : ${distDir}`,
    `  版本           : ${version}${opts.version ? '（--version）' : '（tauri.conf.json 真源）'}`,
    `  计划资产名     : ${assetName}`,
    `  计划输出路径   : ${plannedOut}`,
    `  文件数         : ${entryCount}`,
    `  总字节         : ${totalBytes}`,
    `  签名者         : ${signer}`,
    '  清单字段计划   : schemaVersion=1, version, treeHash=<打包时 BLAKE3>, files[].{path,blake3,size}',
    `  签名文件       : ${SIGNATURE_FILE}（64 字节原始 ed25519，覆盖 ${MANIFEST_FILE} 字节原样）`,
    '  签名密钥       : 打包时从 --key <path> 或环境变量 BAKA_ASSETS_SIGNING_KEY 读取（64hex 种子/32 字节原始）',
    '  CI 上传计划    : gh release upload <tag> ' + assetName + ' --clobber --repo Poboking/baka-launcher',
    '  CI 跳过策略    : 未配置 BAKA_ASSETS_SIGNING_KEY 或 BAKA_ASSETS_SIGNER 时该步骤跳过、不阻断发版',
    '  红线复核       : 路径归一化/拒绝 .. 与绝对路径、无 exe/dll 等可执行扩展、入口 index.html、大小与数量上限',
  ];

  if (problems.length > 0) {
    console.error('预检失败：');
    for (const p of problems) console.error(`  - ${p}`);
    process.exit(1);
  }
  console.log(lines.join('\n'));
  console.log('预检通过：dist 可进入签名打包切片（当前 --check 不产出 zip）。');
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(USAGE);
    return;
  }
  if (!opts.check) {
    console.error(USAGE);
    process.exit(2);
  }
  check(opts);
}

try {
  main();
} catch (error) {
  console.error(`打包预检失败：${error?.message ?? error}`);
  process.exit(error instanceof UsageError ? 2 : 1);
}
