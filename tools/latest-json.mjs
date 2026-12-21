#!/usr/bin/env node
/**
 * 生成本地发布用的 `latest.json`（Tauri updater 清单）。
 *
 * CI 走 `tauri-action` 时由它生成，这个脚本是「没有 CI 也能发」的那条路：
 * 从 `bundle/nsis/*.exe.sig` 读签名，配上安装包地址，写一份清单。
 *
 * 用法：
 *   node tools/latest-json.mjs --version 0.1.1 --repo Poboking/baka-launcher
 *   node tools/latest-json.mjs --version 0.1.1 --tag v0.1.1 --notes release-notes.md
 *
 * 产物：`src-tauri/target/release/bundle/nsis/latest.json`
 * 上传：`gh release upload <tag> "<nsis 目录>/latest.json"   --clobber`
 */
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const bundleDir = join(root, 'src-tauri', 'target', 'release', 'bundle', 'nsis');

function arg(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  if (index >= 0 && process.argv[index + 1]) return process.argv[index + 1];
  if (fallback === undefined) {
    console.error(`缺少参数 --${name}`);
    process.exit(1);
  }
  return fallback;
}

const version = arg('version');
const repo = arg('repo', 'Poboking/baka-launcher');
const tag = arg('tag', `v${version}`);
const notes = arg('notes', null);

let sigFiles;
let installers;
try {
  const files = readdirSync(bundleDir);
  sigFiles = files.filter((name) => name.endsWith('.exe.sig'));
  installers = files.filter((name) => name.endsWith('.exe'));
} catch (error) {
  console.error(`读不到打包产物：${bundleDir}`);
  console.error(String(error.message ?? error));
  process.exit(1);
}

if (sigFiles.length !== 1) {
  console.error(
    `需要恰好一份 .exe.sig（带 TAURI_SIGNING_PRIVATE_KEY 重新打包才有），当前 ${sigFiles.length} 份。`,
  );
  process.exit(1);
}

const installerName = sigFiles[0].replace(/\.sig$/, '');
if (!installers.includes(installerName)) {
  console.error(`有 .sig 却找不到同名安装包：${installerName}`);
  process.exit(1);
}

const signature = readFileSync(join(bundleDir, sigFiles[0]), 'utf8').trim();
// GitHub 上传资产时把空格换成点：`Baka Launcher_x.exe` 落地叫 `Baka.Launcher_x.exe`。
// 不按这个规则拼 URL，latest.json 能读到、下载却 404 —— 实测踩过一次。
const assetName = installerName.replace(/ /g, '.');
const payload = {
  version,
  notes: notes ? readFileSync(resolve(root, notes), 'utf8').trim() : `Baka Launcher ${tag}`,
  pub_date: new Date().toISOString(),
  platforms: {
    'windows-x86_64': {
      signature,
      // 与 scripts/publish-manifest.mjs 同口径：地址指向自有内容 CDN（Cloudflare Worker → R2），
      // 列表里所有客户端（含没有镜像回退代码的 ≤0.1.15）都直接下载这个地址；上传见
      // scripts/publish-launcher-asset.mjs。
      url: `https://eratw-android.asia/updates/packages/${encodeURIComponent(assetName)}`,
    },
  },
};

const out = join(bundleDir, 'latest.json');
writeFileSync(out, `${JSON.stringify(payload, null, 2)}\n`, 'utf8');
console.log(`已生成 ${out}`);
console.log(`  平台 windows-x86_64 → ${payload.platforms['windows-x86_64'].url}`);
