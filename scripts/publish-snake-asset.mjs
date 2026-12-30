#!/usr/bin/env node
// 发布 eraTW 蛇版静态素材包到 R2 baka-content（经 baka-launcher-content 的 /updates/packages/*）。
//
// 为什么需要它：GitGud 的 `dominare/eratw-resources` 归档全站只有一条并发槽位，热门时段
// 被别的用户占住时启动器只能 429 排队。这里把锁定 commit 的归档原样（同一份 zip 字节）
// 上传到 Cloudflare R2 静态镜像，清单（src-tauri/src/engine/catalog.rs 的
// SNAKE_STATIC_CODE / SNAKE_STATIC_FULL_ASSETS）按项目把它放进 mirrors 当兜底：
// 主地址仍是上游 GitGud 归档。
// 蛇版更新频繁，静态包不追新，只在 GitGud 限流/不可用时顶上。
//
// 用法（本机需要 Clash 代理：下载阶段调用 curl 并读取 HTTPS_PROXY/ALL_PROXY/HTTP_PROXY；
// 若要让上传的 Node fetch 也走代理，再额外设 NODE_USE_ENV_PROXY=1；直连 Cloudflare 上传通常更快）：
//   node scripts/publish-snake-asset.mjs \
//     --project dominare/eratw-resources \
//     --commit a5e29b504c8422a2b0e3724dfd6bb70db1c07089 \
//     --token-file D:\DSH\eratw-安卓移植计划\.local\kojo-feedback.properties
//   可选：--file <本地 zip>（跳过下载）、--cache-dir <目录>、--base https://eratw-android.asia
//   令牌也可用环境变量 CATALOG_PUBLISH_TOKEN。
//
// 流程：单连接（含 Range 断点续传 + 429 Retry-After 长等待）从 GitGud 下载归档 → 计算 SHA-1 →
// 以 R2 分块上传（每块 ≤90 MB，免费 Worker 单请求体上限 100 MB）→ 回读校验大小与首段 Range →
// 打印可直接贴进 catalog.rs 的 `(commit, sha1)` 常量行。
import { createHash } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import {
  createReadStream,
  createWriteStream,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  statSync,
  unlinkSync,
} from 'node:fs';
import { mkdir, open, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Readable, Transform } from 'node:stream';
import { pipeline } from 'node:stream/promises';

const PART_BYTES = 32 * 1024 * 1024;
const UPLOAD_CONCURRENCY = 2;
// 单块上限必须小于免费 Worker 100 MB 请求体；上行慢链路（~1 MB/s）下大块会撞请求超时。
const REQUEST_TIMEOUT_MS = 10 * 60 * 1000;
const DOWNLOAD_WAIT_BUDGET_MS = 30 * 60 * 1000;
const DEFAULT_BASE = 'https://eratw-android.asia';
const DEFAULT_PROJECT = 'dominare/eratw-resources';

function parseArgs(argv) {
  const opts = {
    project: DEFAULT_PROJECT,
    commit: '',
    file: '',
    cacheDir: path.join(tmpdir(), 'baka-snake-package'),
    tokenFile: '',
    base: DEFAULT_BASE,
    downloadOnly: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const take = () => {
      i += 1;
      if (i >= argv.length) throw new Error(`缺少参数值：${arg}`);
      return argv[i];
    };
    if (arg === '--project') opts.project = take();
    else if (arg === '--commit') opts.commit = take();
    else if (arg === '--file') opts.file = take();
    else if (arg === '--cache-dir') opts.cacheDir = take();
    else if (arg === '--token-file') opts.tokenFile = take();
    else if (arg === '--base') opts.base = take();
    else if (arg === '--download-only') opts.downloadOnly = true;
    else if (arg === '-h' || arg === '--help') opts.help = true;
    else throw new Error(`未知参数：${arg}`);
  }
  return opts;
}

function usage() {
  return [
    '用法：node scripts/publish-snake-asset.mjs --commit <40位sha> [--project dominare/eratw-resources]',
    '       [--file <本地 zip>] [--cache-dir <目录>] [--token-file <properties>] [--base <URL>] [--download-only]',
  ].join('\n');
}

function loadToken(opts) {
  if (process.env.CATALOG_PUBLISH_TOKEN && process.env.CATALOG_PUBLISH_TOKEN.trim()) {
    return process.env.CATALOG_PUBLISH_TOKEN.trim();
  }
  if (!opts.tokenFile) throw new Error('缺少发布令牌：用 --token-file 或环境变量 CATALOG_PUBLISH_TOKEN');
  const text = readFileSync(opts.tokenFile, 'utf8');
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith('#')) continue;
    const eq = trimmed.indexOf('=');
    if (eq > 0) {
      const key = trimmed.slice(0, eq).trim().toLowerCase();
      if (key === 'kojo_admin_token' || key === 'catalog_publish_token') return trimmed.slice(eq + 1).trim();
    }
  }
  const whole = text.trim();
  if (whole && !whole.includes('=')) return whole;
  throw new Error(`令牌文件里没有 kojo_admin_token：${opts.tokenFile}`);
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function archiveUrl(project, commit) {
  const repo = project.split('/').filter(Boolean).pop();
  if (!repo) throw new Error(`仓库路径不合法：${project}`);
  return `https://gitgud.io/${project}/-/archive/${commit}/${repo}-${commit}.zip`;
}

function retryAfterMs(res, fallbackMs) {
  const raw = (res.headers.get('retry-after') || '').trim();
  const secs = Number(raw);
  if (Number.isFinite(secs) && secs >= 0) return Math.max(secs * 1000, 250);
  const date = Date.parse(raw);
  if (Number.isFinite(date)) return Math.max(date - Date.now(), 250);
  return fallbackMs;
}

/**
 * 下载入口：优先用系统 curl（经 Clash 代理稳定、自带 429 Retry-After 重试与断点续传）；
 * Node fetch 经 HTTP 代理访问 GitGud 会返回 406，只在没有 curl 的环境兜底。
 * 先写 `<file>.part`，完整结束后再原子改名，避免中断的半个文件被下次误当成品上传。
 */
async function downloadArchive(url, target) {
  if (curlAvailable()) {
    return downloadArchiveWithCurl(url, target);
  }
  const part = `${target}.part`;
  await downloadArchiveWithFetch(url, part);
  renameSync(part, target);
  return target;
}

function curlAvailable() {
  const probe = spawnSync('curl', ['--version'], { stdio: 'ignore' });
  return probe.status === 0;
}

async function downloadArchiveWithCurl(url, target) {
  const proxy =
    process.env.HTTPS_PROXY ||
    process.env.https_proxy ||
    process.env.ALL_PROXY ||
    process.env.all_proxy ||
    process.env.HTTP_PROXY ||
    process.env.http_proxy ||
    '';
  const part = `${target}.part`;
  mkdirSync(path.dirname(target), { recursive: true });
  console.error(`[publish] 用 curl 单连接下载（429/断线自动重试）：${url}`);
  for (let attempt = 1; attempt <= 4; attempt += 1) {
    const args = [
      '--fail',
      '--location',
      '--silent',
      '--show-error',
      '--retry',
      '30',
      '--retry-delay',
      '5',
      '--retry-all-errors',
      '--retry-max-time',
      String(Math.floor(DOWNLOAD_WAIT_BUDGET_MS / 1000)),
      '--connect-timeout',
      '20',
      '--max-time',
      '1800',
      '--create-dirs',
      '--output',
      part,
    ];
    if (proxy) args.push('--proxy', proxy);
    if (existsSync(part)) args.push('--continue-at', '-');
    args.push(url);
    const result = spawnSync('curl', args, { stdio: ['ignore', 'inherit', 'inherit'] });
    if (result.status === 0) {
      renameSync(part, target);
      console.error(`[publish] 下载完成：${statSync(target).size} 字节`);
      return target;
    }
    if (result.status === 33) {
      // 服务端不支持 Range（chunked 整包）：丢弃半截文件，从头下。
      removeIfExists(part);
      continue;
    }
    if (result.error) throw result.error;
    console.error(`[publish] curl 退出码 ${result.status}（第 ${attempt}/4 次），保留断点重试`);
    if (attempt < 4) await sleep(5000);
  }
  throw new Error('curl 下载多次失败；稍后重跑脚本会从断点继续');
}

function removeIfExists(file) {
  try {
    unlinkSync(file);
  } catch {
    // 文件本来就不存在
  }
}

/**
 * 单连接下载归档（无 curl 时的兜底）：断线/429 后用 Range 从已有字节续传；429 按 Retry-After 长退避，
 * 总等待预算 30 分钟。返回本地文件路径。
 */
async function downloadArchiveWithFetch(url, file) {
  await mkdir(path.dirname(file), { recursive: true });
  const started = Date.now();
  let round = 0;
  let waitMs = 5000;
  for (;;) {
    if (Date.now() - started > DOWNLOAD_WAIT_BUDGET_MS + 10 * 60 * 1000) {
      throw new Error('下载等待超过预算，稍后重跑本脚本会从断点继续');
    }
    const existing = await stat(file).then((s) => s.size).catch(() => 0);
    const headers = { 'Accept-Encoding': 'identity' };
    if (existing > 0) headers.Range = `bytes=${existing}-`;
    let res;
    try {
      res = await fetch(url, { headers, redirect: 'follow' });
    } catch (err) {
      round += 1;
      const delay = Math.min(30000, 2000 * circleBackoff(round));
      console.error(`[publish] 连接失败（${err.message}），${Math.round(delay / 1000)}s 后重试`);
      await sleep(delay);
      continue;
    }
    if (res.status === 429) {
      await res.arrayBuffer().catch(() => {});
      round += 1;
      const delay = Math.min(60000, Math.max(retryAfterMs(res, waitMs), 5000));
      waitMs = Math.min(60000, Math.round(waitMs * 1.5));
      if (Date.now() - started > DOWNLOAD_WAIT_BUDGET_MS) {
        throw new Error('GitGud 429 等待超过 30 分钟预算，稍后重跑本脚本会从断点继续');
      }
      console.error(`[publish] GitGud 429（并发槽位被占），${Math.round(delay / 1000)}s 后重试；已有 ${existing} 字节`);
      await sleep(delay);
      continue;
    }
    if (res.status === 404 || res.status === 410) {
      throw new Error(`GitGud 归档不存在（HTTP ${res.status}）：${url}`);
    }
    if (res.status !== 200 && res.status !== 206) {
      await res.arrayBuffer().catch(() => {});
      round += 1;
      const delay = Math.min(30000, 1500 * circleBackoff(round));
      console.error(`[publish] GitGud 返回 HTTP ${res.status}，${Math.round(delay / 1000)}s 后重试`);
      await sleep(delay);
      continue;
    }
    if (res.status === 200 && existing > 0) {
      console.error('[publish] 源忽略了 Range，从头重新下载');
    }
    const append = res.status === 206 && existing > 0;
    const before = append ? existing : 0;
    const declared = Number(res.headers.get('content-length') || 0);
    let received = 0;
    let lastLog = Date.now();
    const counter = new TransformCounter((chunk) => {
      received += chunk.length;
      if (Date.now() - lastLog > 15000) {
        lastLog = Date.now();
        const done = before + received;
        const total = declared > 0 ? before + declared : 0;
        console.error(`[publish] 下载 ${(done / 1048576).toFixed(1)} MB${total ? ` / ${(total / 1048576).toFixed(1)} MB` : ''}`);
      }
    });
    try {
      await pipeline(
        Readable.fromWeb(res.body),
        counter,
        createWriteStream(file, { flags: append ? 'a' : 'w' }),
      );
    } catch (err) {
      console.error(`[publish] 下载中断：${err.message}，重试续传`);
      await sleep(1500);
      continue;
    }
    if (declared > 0 && received < declared) {
      console.error(`[publish] 只收到 ${received}/${declared} 字节，续传补齐`);
      await sleep(1000);
      continue;
    }
    // 非 206 无 Content-Length 的 chunked 响应只能以流结束为准。
    const finalSize = await stat(file).then((s) => s.size);
    console.error(`[publish] 下载完成：${finalSize} 字节`);
    return file;
  }
}

function circleBackoff(round) {
  return Math.min(16, 2 ** Math.min(round, 4));
}

class TransformCounter extends Transform {
  constructor(onChunk) {
    super();
    this.onChunk = onChunk;
  }
  _transform(chunk, _encoding, callback) {
    this.onChunk(chunk);
    callback(null, chunk);
  }
}

async function sha1File(file) {
  const hash = createHash('sha1');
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
        headers: {
          Authorization: `Bearer ${token}`,
          ...(init.headers || {}),
        },
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      });
    } catch (err) {
      lastError = err;
      console.error(`[publish] 请求失败（第 ${attempt}/${retries} 次）：${err.message}`);
      if (attempt < retries) await sleep(1000 * attempt);
      continue;
    }
    if (res.ok) return res;
    const detail = (await res.text().catch(() => '')).slice(0, 300);
    if (res.status >= 500 && attempt < retries) {
      console.error(`[publish] HTTP ${res.status}，第 ${attempt}/${retries} 次重试`);
      await sleep(2000 * attempt);
      continue;
    }
    throw new Error(`HTTP ${res.status} ${url}：${detail}`);
  }
  throw lastError || new Error(`请求失败：${url}`);
}

/**
 * R2 分块上传到 /updates/packages/<key>（Worker 用 BUCKET createMultipartUpload/uploadPart/complete）。
 * 每块 32 MB，远低于免费 Worker 100 MB 请求体上限；两条连接并行。
 */
async function uploadPackage(base, key, file, size, token) {
  const url = `${base}/updates/${key.split('/').map(encodeURIComponent).join('/')}`;
  // 新建一个上传会话：旧会话（上次中断的）留在 R2，等生命周期过期，不混用。
  const created = await authFetch(url, token, { method: 'POST' });
  const { uploadId } = await created.json();
  if (!uploadId) throw new Error('创建分块上传失败：响应缺少 uploadId');
  console.error(`[publish] 创建分块上传 uploadId=${uploadId}，文件 ${size} 字节`);
  const plan = [];
  for (let offset = 0, partNumber = 1; offset < size; offset += PART_BYTES, partNumber += 1) {
    plan.push({ partNumber, offset, length: Math.min(PART_BYTES, size - offset) });
  }
  const parts = new Array(plan.length);
  let next = 0;
  let doneBytes = 0;
  let doneParts = 0;
  const handle = await open(file, 'r');
  const worker = async () => {
    for (;;) {
      const index = next;
      next += 1;
      if (index >= plan.length) return;
      const { partNumber, offset, length } = plan[index];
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
      parts[index] = { partNumber, etag: part.etag };
      doneBytes += length;
      doneParts += 1;
      console.error(`[publish] 分块 ${partNumber} 完成（${doneParts}/${plan.length}，${(doneBytes / 1048576).toFixed(1)} / ${(size / 1048576).toFixed(1)} MB）`);
    }
  };
  try {
    const workers = Array.from({ length: Math.min(UPLOAD_CONCURRENCY, plan.length) }, () => worker());
    await Promise.all(workers);
  } finally {
    await handle.close();
  }
  if (parts.some((part) => !part)) throw new Error('存在未完成的分块');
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

/** 公开回读校验：HEAD 大小一致 + 首段 Range 返回 206。 */
async function verifyPublic(url, size) {
  const head = await fetch(url, { method: 'HEAD' });
  if (head.status !== 200) throw new Error(`回读 HEAD 失败：HTTP ${head.status}`);
  const length = Number(head.headers.get('content-length') || 0);
  if (length !== size) throw new Error(`回读大小不一致：${length} != ${size}`);
  const ranged = await fetch(url, { headers: { Range: 'bytes=0-15' } });
  if (ranged.status !== 206) throw new Error(`回读 Range 失败：HTTP ${ranged.status}`);
  const rangeHeader = ranged.headers.get('content-range') || '';
  await ranged.arrayBuffer();
  if (!rangeHeader.startsWith(`bytes 0-15/${size}`)) {
    throw new Error(`回读 Content-Range 不符：${rangeHeader}`);
  }
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(usage());
    return;
  }
  if (!/^[A-Za-z0-9._-]+\/[A-Za-z0-9._/-]+$/.test(opts.project)) throw new Error(`仓库路径不合法：${opts.project}`);
  if (!/^[0-9a-fA-F]{40}$/.test(opts.commit)) throw new Error('--commit 必须是 40 位十六进制 commit');
  const commit = opts.commit.toLowerCase();
  const repo = opts.project.split('/').filter(Boolean).pop();
  const token = opts.downloadOnly ? '' : loadToken(opts);
  const localFile = opts.file
    ? path.resolve(opts.file)
    : path.join(opts.cacheDir, `${repo}-${commit}.zip`);
  let file = localFile;
  const existing = await stat(localFile).then((s) => s.size).catch(() => 0);
  if (!existing) {
    console.error(`[publish] 从 GitGud 单连接下载：${archiveUrl(opts.project, commit)}`);
    file = await downloadArchive(archiveUrl(opts.project, commit), localFile);
  } else {
    console.error(`[publish] 复用本地文件：${localFile}`);
  }
  const size = await stat(file).then((s) => s.size);
  if (!size) throw new Error('输入文件为空');
  const sha1 = await sha1File(file);
  console.error(`[publish] 大小 ${size} 字节，SHA-1 ${sha1}`);
  if (opts.downloadOnly) {
    console.log(`file  = ${file}`);
    console.log(`size  = ${size}`);
    console.log(`sha1  = ${sha1}`);
    console.log(`catalog.rs → SNAKE_STATIC_CODE / SNAKE_STATIC_FULL_ASSETS：`);
    console.log(`    ("${commit}", "${sha1}"),`);
    return;
  }

  const key = `packages/${repo}-${commit}.zip`;
  const base = opts.base.replace(/\/+$/, '');
  const publicUrl = `${base}/updates/${key}`;
  console.error(`[publish] 上传到 ${publicUrl}`);
  await uploadPackage(base, key, file, size, token);
  await verifyPublic(publicUrl, size);

  console.log('');
  console.log(`url   = ${publicUrl}`);
  console.log(`size  = ${size}`);
  console.log(`sha1  = ${sha1}`);
  console.log(`catalog.rs → SNAKE_STATIC_CODE / SNAKE_STATIC_FULL_ASSETS：`);
  console.log(`    ("${commit}", "${sha1}"),`);
}

main().catch((err) => {
  console.error(`[publish] 失败：${err.message}`);
  process.exit(1);
});