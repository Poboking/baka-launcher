#!/usr/bin/env node
// 版本号单一真源：src-tauri/tauri.conf.json 的 version（Tauri 打包与 updater 都读它）。
// sync：把真源写进 package.json 与 src-tauri/Cargo.toml，后两者的版本不允许人手改。
// check：校验三处一致；可选 --tag vX.Y.Z，去掉前导 v 后必须等于真源，否则非零退出。
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const confPath = join(root, 'src-tauri', 'tauri.conf.json');
const pkgPath = join(root, 'package.json');
const cargoPath = join(root, 'src-tauri', 'Cargo.toml');

const VERSION_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;
const CARGO_VERSION_RE = /^version\s*=\s*"([^"]*)"/m;
const CARGO_VERSION_LINE_RE = /^version\s*=\s*"[^"]*"[ \t]*(\r?\n?)/m;

function readJson(path) {
  return JSON.parse(readFileSync(path, 'utf8'));
}

function readSourceVersion() {
  const version = readJson(confPath).version;
  if (typeof version !== 'string' || !VERSION_RE.test(version)) {
    throw new Error(`真源 ${confPath} 的 version 非法：${JSON.stringify(version)}`);
  }
  return version;
}

function readPackageVersion() {
  const version = readJson(pkgPath).version;
  return typeof version === 'string' ? version : null;
}

function readCargoVersion() {
  const match = readFileSync(cargoPath, 'utf8').match(CARGO_VERSION_RE);
  return match ? match[1] : null;
}

function writePackageVersion(version) {
  const pkg = readJson(pkgPath);
  pkg.version = version;
  writeFileSync(pkgPath, `${JSON.stringify(pkg, null, 2)}\n`, 'utf8');
}

function writeCargoVersion(version) {
  const text = readFileSync(cargoPath, 'utf8');
  if (!CARGO_VERSION_LINE_RE.test(text)) {
    throw new Error(`在 ${cargoPath} 找不到 [package] 的 version 行`);
  }
  // 只替换行首的 [package] version 字段；依赖行是内联 `version = "..."`，不会被命中。
  const next = text.replace(CARGO_VERSION_LINE_RE, (_match, eol) => `version = "${version}"${eol}`);
  writeFileSync(cargoPath, next, 'utf8');
}

function parseArgs(argv) {
  let tag = null;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--tag') {
      if (i + 1 >= argv.length) throw new Error('--tag 缺少值');
      tag = argv[i + 1];
      i += 1;
    } else if (arg.startsWith('--tag=')) {
      tag = arg.slice('--tag='.length);
    } else {
      throw new Error(`未知参数：${arg}`);
    }
  }
  return tag;
}

function sync() {
  const version = readSourceVersion();
  writePackageVersion(version);
  writeCargoVersion(version);
  console.log(`已同步 ${version} → package.json、src-tauri/Cargo.toml`);
}

function check(tag) {
  const source = readSourceVersion();
  const packageVersion = readPackageVersion();
  const cargoVersion = readCargoVersion();
  const problems = [];
  if (packageVersion !== source) {
    problems.push(`package.json version=${packageVersion ?? '<缺失>'}，应为 ${source}`);
  }
  if (cargoVersion !== source) {
    problems.push(`src-tauri/Cargo.toml version=${cargoVersion ?? '<缺失>'}，应为 ${source}`);
  }
  if (tag !== null) {
    const tagVersion = tag.replace(/^v/, '');
    if (tagVersion !== source) {
      problems.push(`tag ${tag} 去掉前导 v 后为 ${tagVersion}，应为 ${source}`);
    }
  }
  if (problems.length > 0) {
    console.error('版本不一致：');
    for (const problem of problems) console.error(`  - ${problem}`);
    process.exit(1);
  }
  const tagNote = tag !== null ? ` / tag ${tag}` : '';
  console.log(`版本一致：${source}（tauri.conf.json / package.json / Cargo.toml${tagNote}）`);
}

const [command, ...rest] = process.argv.slice(2);
try {
  if (command === 'sync') {
    sync();
  } else if (command === 'check') {
    check(parseArgs(rest));
  } else {
    console.error('用法：node scripts/version.mjs <sync|check> [--tag vX.Y.Z]');
    process.exit(2);
  }
} catch (error) {
  console.error(`版本脚本失败：${error?.message ?? error}`);
  process.exit(2);
}
