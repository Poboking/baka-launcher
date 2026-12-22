#!/usr/bin/env node
// 把启动器发布资产（NSIS 安装包、前端热更资源包 `web-assets-<version>.zip`）发布到自有内容 CDN：
// Cloudflare R2 `baka-content` 的 `packages/`，公开地址 `https://eratw-android.asia/updates/packages/<文件名>`（Worker 提供 Range 断点续传）。
//
// 为什么需要它：更新清单 latest.json 的安装包地址改为指向这里（scripts/publish-manifest.mjs），
// 旧客户端（0.1.12–0.1.15）没有镜像回退代码、新客户端也不该在 GitHub 直连不可达时卡死；
// 自有域名 + Cloudflare CDN 在所有网络环境都能直接下载（下载后仍由内嵌公钥验签，内容不可伪造）。
//
// 用法：
//   node scripts/publish-launcher-asset.mjs --file .local/cdn-v0.1.17/Baka.Launcher_0.1.17_x64-setup.exe
//   node scripts/publish-launcher-asset.mjs --file dist-assets/web-assets-0.1.18.1.zip
//   可选：--token-file <含 kojo_admin_token 的 properties>、--base https://eratw-android.asia
//   令牌也可用环境变量 CATALOG_PUBLISH_TOKEN（与 Worker 的 KOJO_ADMIN_TOKEN 同值）。
//
// 流程：按 32 MB 分块经 Worker 的 multipart PUT 上传（Bearer 令牌）→ 公开回读校验大小、
// 首段 Range 字节与整文件 SHA-256。
import { createHash } from 'node:crypto';
import { createReadStream, readFileSync, statSync } from 'node:fs';
import { open } from 'node:fs/promises';
import path from 'node:path';
import { pipeline } from 'node:stream/promises';

const PART_BYTES = 32 * 1024 * 1024;
const REQUEST_TIMEOUT_MS = 10 * 60 * 1000;
const DEFAULT_BASE = 'https://eratw-android.asia';
// GitHub 上传资产时把空格换成点：`Baka Launcher_x.exe` 落地叫 `Baka.Launcher_x.exe`。
const INSTALLER_NAME_RE = /^Baka\.Launcher_[0-9A-Za-z.-]+_x64-setup\.exe$/;
// 前端热更资源包：`web-assets-<version>.zip`（与 pack-assets / publish-web-pointer 版本形状一致）；
// Worker 只认无路径分隔符的文件名，路径段固定 `packages/`。
const WEB_ASSETS_NAME_RE = /^web-assets-\d+\.\d+\.\d+(?:\.\d+)?(?:-[0-9A-Za-z.-]+)?\.zip$/;

function isAllowedAssetName(name) {
  return INSTALLER_NAME_RE.test(name) || WEB_ASSETS_NAME_RE.test(name);
}

function parseArgs(argv) {
  const opts = { file: '', tokenFile: '', base: DEFAULT_BASE };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const take = () => {
      i += 1;
      if (i >= argv.length) throw new Error(`缺少参数值：${arg}`);
      return argv[i];
    };
    if (arg === '--file') opts.file = take();
    else if (arg === '--token-file') opts.tokenFile = take();
    else if (arg === '--base') opts.base = take();
    else if (arg === '--help' || arg === '-h') {
      console.log('用法：node scripts/publish-launcher-asset.mjs --file <Baka.Launcher_x.y.z_x64-setup.exe | web-assets-<version>.zip> [--token-file <properties>] [--base <url>]');
      process.exit(0);
    } else throw new Error(`未知参数：${arg}`);
  }
  if (!opts.file) throw new Error('缺少 --file');
  return opts;
}

// properties 文件按 key=value 解析；只取令牌，不打印其它内容。
function readProperties(file) {
  const text = readFileSync(file, 'utf8');
  const props = {};
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith('#')) continue;
    const eq = trimmed.indexOf('=');
    if (eq <= 0) continue;
    props[trimmed.slice(0, eq).trim().toLowerCase()] = trimmed.slice(eq + 1).trim();
  }
  return props;
}

function resolveToken(opts) {
  const fromEnv = (process.env.CATALOG_PUBLISH_TOKEN || process.env.KOJO_ADMIN_TOKEN || '').trim();
  if (fromEnv) return fromEnv;
  if (opts.tokenFile) {
    const props = readProperties(opts.tokenFile);
    const token = props.kojo_admin_token || props.catalog_publish_token || '';
    if (token) return token;
  }
  throw new Error('缺少发布令牌：设置 CATALOG_PUBLISH_TOKEN 或传 --token-file（含 kojo_admin_token）');
}

async function sha256File(file) {
  const hash = createHash('sha256');
  await pipeline(createReadStream(file), hash);
  return hash.digest('hex');
}

async function authFetch(url, token, init = {}, retries = 4) {
  let lastError;
  for (let attempt = 1; attempt <= retries; attempt += 1) {
    let res;
    try {
      res = await fetch(url, {
        ...init,
        headers: { Authorization: `Bearer ${token}`, ...(init.headers || {}) },
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      });
    } catch (err) {
      lastError = err;
      console.error(`[publish] 请求失败（第 ${attempt}/${retries} 次）：${err.message}`);
      if (attempt < retries) await new Promise((resolve) => setTimeout(resolve, 1000 * attempt));
      continue;
    }
    if (res.ok) return res;
    const detail = (await res.text().catch(() => '')).slice(0, 300);
    if (res.status >= 500 && attempt < retries) {
      console.error(`[publish] HTTP ${res.status}，第 ${attempt}/${retries} 次重试`);
      await new Promise((resolve) => setTimeout(resolve, 2000 * attempt));
      continue;
    }
    throw new Error(`HTTP ${res.status} ${url}：${detail}`);
  }
  throw lastError || new Error(`请求失败：${url}`);
}

async function uploadPackage(base, name, file, size, token) {
  const url = `${base}/updates/packages/${encodeURIComponent(name)}`;
  const created = await authFetch(url, token, { method: 'POST' });
  const { uploadId } = await created.json();
  if (!uploadId) throw new Error('创建分块上传失败：响应缺少 uploadId');
  console.error(`[publish] 创建分块上传 uploadId=${uploadId}，文件 ${size} 字节`);
  const plan = [];
  for (let offset = 0, partNumber = 1; offset < size; offset += PART_BYTES, partNumber += 1) {
    plan.push({ partNumber, offset, length: Math.min(PART_BYTES, size - offset) });
  }
  const parts = [];
  const handle = await open(file, 'r');
  try {
    for (const { partNumber, offset, length } of plan) {
      const buffer = Buffer.allocUnsafe(length);
      const { bytesRead } = await handle.read(buffer, 0, length, offset);
      if (bytesRead !== length) throw new Error(`读取分块失败：offset=${offset} 期望 ${length} 实际 ${bytesRead}`);
      const partUrl = `${url}?uploadId=${encodeURIComponent(uploadId)}&partNumber=${partNumber}`;
      const res = await authFetch(partUrl, token, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/octet-stream' },
        body: buffer,
      });
      const part = await res.json();
      if (part.partNumber !== partNumber || !part.etag) {
        throw new Error(`分块 ${partNumber} 响应不合法：${JSON.stringify(part)}`);
      }
      parts.push({ partNumber, etag: part.etag });
      console.error(`[publish] 分块 ${partNumber} 完成（${parts.length}/${plan.length}）`);
    }
  } finally {
    await handle.close();
  }
  const completed = await authFetch(`${url}?uploadId=${encodeURIComponent(uploadId)}`, token, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json; charset=utf-8' },
    body: JSON.stringify({ parts }),
  });
  const result = await completed.json();
  if (!result.ok || Number(result.size) !== size) {
    throw new Error(`完成分块上传异常：${JSON.stringify(result)}（期望 ${size} 字节）`);
  }
  return url;
}

async function verifyPublic(url, file, size, sha256) {
  const head = await fetch(url, { method: 'HEAD' });
  if (head.status !== 200) throw new Error(`回读 HEAD 失败：HTTP ${head.status}`);
  const length = Number(head.headers.get('content-length') || 0);
  if (length !== size) throw new Error(`回读大小不一致：${length} != ${size}`);
  const ranged = await fetch(url, { headers: { Range: 'bytes=0-15' } });
  if (ranged.status !== 206) throw new Error(`回读 Range 失败：HTTP ${ranged.status}`);
  const rangeBytes = Buffer.from(await ranged.arrayBuffer());
  const fd = await open(file, 'r');
  try {
    const head16 = Buffer.alloc(16);
    await fd.read(head16, 0, 16, 0);
    if (!rangeBytes.equals(head16)) throw new Error('回读首段字节不一致');
  } finally {
    await fd.close();
  }
  // 整文件下载回读：14 MB 量级，确保 CDN 返回的每一段都是同一份字节。
  const full = await fetch(url);
  if (full.status !== 200) throw new Error(`回读整包失败：HTTP ${full.status}`);
  const hash = createHash('sha256');
  for await (const chunk of full.body) hash.update(chunk);
  const remoteSha = hash.digest('hex');
  if (remoteSha !== sha256) throw new Error(`回读 SHA-256 不一致：${remoteSha} != ${sha256}`);
  console.log(`[publish] 公开回读校验通过：${url}`);
  console.log(`[publish] size=${size} sha256=${sha256}`);
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const file = path.resolve(opts.file);
  const name = path.basename(file);
  if (!isAllowedAssetName(name)) throw new Error(`资产文件名不符合约定：${name}`);
  let info;
  try {
    info = statSync(file);
  } catch {
    throw new Error(`资产文件不存在：${file}`);
  }
  if (!info.isFile()) throw new Error(`资产路径不是文件：${file}`);
  const size = info.size;
  if (size <= 0) throw new Error(`资产文件为空：${file}`);
  const token = resolveToken(opts);
  const sha256 = await sha256File(file);
  console.error(`[publish] 上传 ${name}（${size} 字节，sha256=${sha256}）→ ${opts.base}/updates/packages/`);
  const url = await uploadPackage(opts.base.replace(/\/+$/, ''), name, file, size, token);
  await verifyPublic(url, file, size, sha256);
}

try {
  await main();
} catch (err) {
  console.error(`[publish] 发布资产失败：${err?.message ?? err}`);
  process.exit(1);
}