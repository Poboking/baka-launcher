// 打包并签名运行时包（DESIGN.md §9.3）：runtime.json + runtime.sig + 载荷文件。
//
// 用法（Windows；依赖系统自带 bsdtar 生成 ZIP，私钥只在仓库外）：
//   node tools/pack-runtime.mjs --source <运行时目录> --id era-electron --version 5.1.0 \
//     --entry era-electron.exe --exclude game --key <私钥 PEM> --out <输出.zip>
//
// 清单里的 files[] 按相对路径排序；签名覆盖 runtime.json 的原始字节（不做 JCS）。

import { spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

function usage(message) {
  if (message) console.error(`错误：${message}`);
  console.error(
    '用法：node tools/pack-runtime.mjs --source <目录> --id <id> --version <ver> --entry <相对入口> --key <pem> --out <zip> [--kind exe] [--args <json>] [--capabilities <json>] [--exclude <相对目录>]...',
  );
  process.exit(1);
}

function parseArgs(argv) {
  const options = { kind: 'exe', args: [], capabilities: {}, excludes: [] };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    const value = argv[i + 1];
    if (!flag.startsWith('--') || value === undefined) usage(`参数不完整：${flag}`);
    i += 1;
    switch (flag) {
      case '--source':
        options.source = value;
        break;
      case '--id':
        options.id = value;
        break;
      case '--version':
        options.version = value;
        break;
      case '--entry':
        options.entry = value;
        break;
      case '--kind':
        options.kind = value;
        break;
      case '--args':
        options.args = JSON.parse(value);
        break;
      case '--capabilities':
        options.capabilities = JSON.parse(value);
        break;
      case '--exclude':
        options.excludes.push(value);
        break;
      case '--key':
        options.key = value;
        break;
      case '--out':
        options.out = value;
        break;
      default:
        usage(`不认识的参数：${flag}`);
    }
  }
  for (const required of ['source', 'id', 'version', 'entry', 'key', 'out']) {
    if (!options[required]) usage(`缺少 --${required}`);
  }
  return options;
}

function walkFiles(root, relative = '') {
  const files = [];
  const entries = fs.readdirSync(path.join(root, relative), { withFileTypes: true });
  for (const entry of entries) {
    const rel = relative ? `${relative}/${entry.name}` : entry.name;
    if (entry.isDirectory()) {
      files.push(...walkFiles(root, rel));
    } else if (entry.isFile()) {
      files.push(rel);
    }
  }
  return files;
}

function sha256File(file) {
  return new Promise((resolve, reject) => {
    const hash = crypto.createHash('sha256');
    const stream = fs.createReadStream(file);
    stream.on('error', reject);
    stream.on('data', (chunk) => hash.update(chunk));
    stream.on('end', () => resolve(hash.digest('hex')));
  });
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  const source = path.resolve(options.source);
  const out = path.resolve(options.out);
  if (!fs.statSync(source).isDirectory()) usage(`--source 不是目录：${source}`);

  const excluded = new Set(options.excludes.map((item) => item.replace(/\\/g, '/').replace(/\/+$/, '')));
  const files = walkFiles(source)
    .filter((rel) => !excluded.has(rel.split('/')[0]))
    .sort();
  if (!files.includes(options.entry)) usage(`入口不在包内：${options.entry}`);

  const manifestFiles = [];
  for (const rel of files) {
    const absolute = path.join(source, rel);
    const stat = fs.statSync(absolute);
    manifestFiles.push({
      path: rel,
      sha256: await sha256File(absolute),
      size: stat.size,
    });
  }
  const manifest = {
    schemaVersion: 1,
    id: options.id,
    version: options.version,
    kind: options.kind,
    entry: options.entry,
    args: options.args,
    capabilities: options.capabilities,
    files: manifestFiles,
    requires: {},
  };
  const manifestBytes = Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`, 'utf8');
  const privateKey = crypto.createPrivateKey(fs.readFileSync(options.key, 'utf8'));
  const signature = crypto.sign(null, manifestBytes, privateKey).toString('hex');

  const staging = fs.mkdtempSync(path.join(path.dirname(out), '.pack-runtime-'));
  try {
    fs.writeFileSync(path.join(staging, 'runtime.json'), manifestBytes);
    fs.writeFileSync(path.join(staging, 'runtime.sig'), `${signature}\n`);
    for (const rel of files) {
      const target = path.join(staging, rel);
      fs.mkdirSync(path.dirname(target), { recursive: true });
      try {
        fs.linkSync(path.join(source, rel), target);
      } catch {
        fs.copyFileSync(path.join(source, rel), target);
      }
    }
    const bsdtar =
      process.platform === 'win32' && fs.existsSync('C:\\Windows\\System32\\tar.exe')
        ? 'C:\\Windows\\System32\\tar.exe'
        : 'tar';
    const entries = ['runtime.json', 'runtime.sig', ...files];
    const result = spawnSync(bsdtar, ['-a', '-cf', out, ...entries], {
      cwd: staging,
      stdio: 'inherit',
    });
    if (result.status !== 0) {
      throw new Error(`tar 创建 ZIP 失败：exit ${result.status}`);
    }
  } finally {
    fs.rmSync(staging, { recursive: true, force: true });
  }
  console.log(`已生成 ${out}（${files.length} 个文件，签名者公钥指纹 ${crypto
    .createHash('sha256')
    .update(crypto.createPublicKey(privateKey).export({ type: 'spki', format: 'der' }).subarray(-32))
    .digest('hex')
    .slice(0, 16)}）`);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
