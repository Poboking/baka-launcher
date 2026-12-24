#!/usr/bin/env node
// 在线安装清单快照发布脚本：把 `catalog-snapshot` 生成的 dist 上传到 R2 `catalog/` 前缀，
// 每一步上传后从公开 URL 回读并核对 sha256；`latest.json` 永远最后推。
// 远端 contentHash 未变时整轮跳过，配合客户端「指针未变则不下载快照」的增量路径。
//
// 凭据二选一：
//   - CATALOG_PUBLISH_TOKEN（或 --token-file，properties 键 kojo_admin_token / 纯文本首行）：
//     经 baka-launcher-content 的 Bearer PUT 发布，无需新建 R2 S3 token（免费账号推荐）。
//   - --creds（local.r2.properties）或环境变量 R2_ACCESS_KEY_ID / R2_SECRET_ACCESS_KEY /
//     R2_ACCOUNT_ID（可选 R2_BUCKET，默认 baka-content）：走 S3 API。
// 纯 Node 内置模块，无第三方依赖。
import { createHash, createHmac } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';

const DEFAULT_DIST = 'dist-catalog';
const DEFAULT_BUCKET = 'baka-content';
const DEFAULT_PUBLIC_BASE = 'https://eratw-android.asia/updates/catalog/';
const DEFAULT_KEY_PREFIX = 'catalog/';
const MAX_CATALOG_BYTES = 2 * 1024 * 1024;
const MAX_POINTER_BYTES = 64 * 1024;

const USAGE = `用法：
  node scripts/publish-catalog-snapshot.mjs [--dist <目录>] [--creds <文件>] [--token-file <文件>] [--sync-seed <文件>]
                                            [--public-base <URL>] [--key-prefix <前缀>]
                                            [--readback-retries <N>] [--check]

  --dist <目录>             catalog-snapshot 产物目录，默认 ${DEFAULT_DIST}
  --creds <文件>            R2 S3 凭据 properties（r2_access_key_id / r2_secret_access_key / r2_account_id / r2_bucket）
  --token-file <文件>       发布令牌（properties 的 kojo_admin_token，或整文件即令牌）；也可用环境变量 CATALOG_PUBLISH_TOKEN
  --sync-seed <文件>        发布成功后把快照字节同步写入内置种子（如 src-tauri/data/catalog-seed.v1.json）
  --public-base <URL>       公开只读基址，默认 ${DEFAULT_PUBLIC_BASE}
  --key-prefix <前缀>       R2 对象键前缀，默认 ${DEFAULT_KEY_PREFIX}
  --readback-retries <N>    上传后回读重试次数，默认 5
  --check                   只校验本地 dist 并打印指针，不联网、不写盘
  --help, -h                显示本帮助`;

class UsageError extends Error {}

function parseArgs(argv) {
  const opts = {
    dist: DEFAULT_DIST,
    creds: null,
    tokenFile: null,
    syncSeed: null,
    publicBase: DEFAULT_PUBLIC_BASE,
    keyPrefix: DEFAULT_KEY_PREFIX,
    retries: 5,
    check: false,
    help: false,
  };
  const take = (arg, i) => {
    if (i + 1 >= argv.length) throw new UsageError(`${arg} 缺少值`);
    return [argv[i + 1], i + 1];
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') opts.help = true;
    else if (arg === '--check') opts.check = true;
    else if (arg === '--dist' || arg.startsWith('--dist=')) {
      const [v, ni] = arg.startsWith('--dist=') ? [arg.slice(7), i] : take(arg, i);
      opts.dist = v;
      i = ni;
    } else if (arg === '--creds' || arg.startsWith('--creds=')) {
      const [v, ni] = arg.startsWith('--creds=') ? [arg.slice(8), i] : take(arg, i);
      opts.creds = v;
      i = ni;
    } else if (arg === '--token-file' || arg.startsWith('--token-file=')) {
      const [v, ni] = arg.startsWith('--token-file=') ? [arg.slice(13), i] : take(arg, i);
      opts.tokenFile = v;
      i = ni;
    } else if (arg === '--sync-seed' || arg.startsWith('--sync-seed=')) {
      const [v, ni] = arg.startsWith('--sync-seed=') ? [arg.slice(12), i] : take(arg, i);
      opts.syncSeed = v;
      i = ni;
    } else if (arg === '--public-base' || arg.startsWith('--public-base=')) {
      const [v, ni] = arg.startsWith('--public-base=') ? [arg.slice(14), i] : take(arg, i);
      opts.publicBase = v;
      i = ni;
    } else if (arg === '--key-prefix' || arg.startsWith('--key-prefix=')) {
      const [v, ni] = arg.startsWith('--key-prefix=') ? [arg.slice(13), i] : take(arg, i);
      opts.keyPrefix = v;
      i = ni;
    } else if (arg === '--readback-retries' || arg.startsWith('--readback-retries=')) {
      const [v, ni] = arg.startsWith('--readback-retries=') ? [arg.slice(19), i] : take(arg, i);
      opts.retries = Number(v);
      i = ni;
    } else {
      throw new UsageError(`未知参数：${arg}`);
    }
  }
  if (!Number.isInteger(opts.retries) || opts.retries < 1) {
    throw new UsageError('--readback-retries 必须是正整数');
  }
  return opts;
}

function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

function isHex64(value) {
  return typeof value === 'string' && /^[0-9a-fA-F]{64}$/.test(value.trim());
}

function validSnapshotPath(value) {
  if (typeof value !== 'string' || value.length === 0 || value.length > 160) return false;
  if (!value.startsWith('v1/snapshots/') || !value.endsWith('.json')) return false;
  return value.split('/').every((seg) => seg && seg !== '.' && seg !== '..' && /^[A-Za-z0-9._-]+$/.test(seg));
}

function readDist(opts) {
  const dir = resolve(opts.dist);
  const pointerPath = join(dir, 'latest.json');
  const manifestPath = join(dir, 'v1', 'manifest.json');
  if (!existsSync(pointerPath)) throw new Error(`缺少产物：${pointerPath}`);
  if (!existsSync(manifestPath)) throw new Error(`缺少产物：${manifestPath}`);

  const pointerBytes = readFileSync(pointerPath);
  if (pointerBytes.length > MAX_POINTER_BYTES) throw new Error('latest.json 超过 64 KiB 上限');
  const pointer = JSON.parse(pointerBytes.toString('utf8'));
  if (pointer.schemaVersion !== 1) throw new Error(`latest.json schemaVersion=${pointer.schemaVersion} 不受支持`);
  if (!validSnapshotPath(pointer.path)) throw new Error(`latest.json 快照路径不合法：${pointer.path}`);
  if (!isHex64(pointer.sha256)) throw new Error('latest.json sha256 不合法');
  if (!isHex64(pointer.contentHash)) throw new Error('latest.json contentHash 不合法');
  if (!Number.isInteger(pointer.revision) || pointer.revision < 11) {
    throw new Error(`latest.json revision=${pointer.revision} 不受支持`);
  }

  const snapshotPath = join(dir, ...pointer.path.split('/'));
  if (!existsSync(snapshotPath)) throw new Error(`缺少快照：${snapshotPath}`);
  const snapshotBytes = readFileSync(snapshotPath);
  if (snapshotBytes.length > MAX_CATALOG_BYTES) throw new Error('快照超过 2 MiB 上限');
  if (sha256(snapshotBytes) !== pointer.sha256.trim().toLowerCase()) {
    throw new Error('快照 sha256 与 latest.json 不一致');
  }
  if (pointer.bytes !== undefined && pointer.bytes !== snapshotBytes.length) {
    throw new Error(`快照字节数与 latest.json 不一致：${pointer.bytes} != ${snapshotBytes.length}`);
  }
  const snapshot = JSON.parse(snapshotBytes.toString('utf8'));
  if (snapshot.schemaVersion !== 1) throw new Error('快照 schemaVersion 不受支持');
  if (snapshot.revision !== pointer.revision) throw new Error('快照 revision 与 latest.json 不一致');
  if (!Array.isArray(snapshot.entries) || snapshot.entries.length === 0) {
    throw new Error('快照没有可用条目');
  }

  const directPath = join(dir, 'catalog.v1.json');
  if (!existsSync(directPath)) throw new Error(`缺少直读回退：${directPath}`);
  const directBytes = readFileSync(directPath);
  if (!directBytes.equals(snapshotBytes)) throw new Error('catalog.v1.json 必须与快照字节一致');

  const manifestBytes = readFileSync(manifestPath);
  const manifest = JSON.parse(manifestBytes.toString('utf8'));
  if (manifest.sha256 !== pointer.sha256 || manifest.revision !== pointer.revision) {
    throw new Error('v1/manifest.json 与 latest.json 不一致');
  }

  return {
    dir,
    pointer,
    pointerBytes: Buffer.from(pointerBytes),
    snapshotBytes,
    directBytes: Buffer.from(directBytes),
    manifestBytes: Buffer.from(manifestBytes),
    entryCount: snapshot.entries.length,
  };
}

function loadPublishToken(opts) {
  if (opts.tokenFile) {
    const text = readFileSync(opts.tokenFile, 'utf8');
    for (const line of text.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith('#')) continue;
      const eq = trimmed.indexOf('=');
      if (eq > 0 && trimmed.slice(0, eq).trim().toLowerCase() === 'kojo_admin_token') {
        return trimmed.slice(eq + 1).trim();
      }
    }
    return text.trim();
  }
  const env = (process.env.CATALOG_PUBLISH_TOKEN || '').trim();
  return env || null;
}

async function httpPut(publicBase, relPath, token, body, contentType = 'application/json; charset=utf-8') {
  const res = await fetch(publicBase + relPath, {
    method: 'PUT',
    headers: { Authorization: `Bearer ${token}`, 'Content-Type': contentType },
    body,
    signal: AbortSignal.timeout(60_000),
  });
  if (!res.ok) {
    const detail = (await res.text().catch(() => '')).slice(0, 300);
    throw new Error(`发布 PUT ${relPath} 失败：HTTP ${res.status} ${detail}`);
  }
}

function loadCreds(opts) {
  const props = {};
  if (opts.creds) {
    const text = readFileSync(opts.creds, 'utf8');
    for (const line of text.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith('#')) continue;
      const eq = trimmed.indexOf('=');
      if (eq <= 0) continue;
      props[trimmed.slice(0, eq).trim().toLowerCase()] = trimmed.slice(eq + 1).trim();
    }
  }
  const fromEnv = {
    r2_access_key_id: process.env.R2_ACCESS_KEY_ID,
    r2_secret_access_key: process.env.R2_SECRET_ACCESS_KEY,
    r2_account_id: process.env.R2_ACCOUNT_ID,
    r2_bucket: process.env.R2_BUCKET,
  };
  for (const [key, value] of Object.entries(fromEnv)) {
    if (value && !props[key]) props[key] = value.trim();
  }
  const missing = ['r2_access_key_id', 'r2_secret_access_key', 'r2_account_id'].filter((key) => !props[key]);
  if (missing.length) {
    throw new Error(
      `缺少 R2 凭据：${missing.join(' ')}（用 --creds 指定 local.r2.properties，或设置 R2_ACCESS_KEY_ID / R2_SECRET_ACCESS_KEY / R2_ACCOUNT_ID）`,
    );
  }
  return { ...props, r2_bucket: props.r2_bucket || DEFAULT_BUCKET };
}

function rfc3986(value) {
  return encodeURIComponent(value).replace(/[!'()*]/g, (ch) => `%${ch.charCodeAt(0).toString(16).toUpperCase()}`);
}

function hmac(key, message) {
  return createHmac('sha256', key).update(message, 'utf8').digest();
}

async function s3Put(creds, key, body, contentType = 'application/json; charset=utf-8') {
  const host = `${creds.r2_account_id}.r2.cloudflarestorage.com`;
  const canonicalUri = `/${rfc3986(creds.r2_bucket)}/${key.split('/').map(rfc3986).join('/')}`;
  const now = new Date();
  const amzDate = now.toISOString().replace(/[-:]/g, '').replace(/\.\d{3}Z$/, 'Z');
  const dateStamp = amzDate.slice(0, 8);
  const payloadHash = sha256(body);
  const headers = {
    'content-type': contentType,
    host,
    'x-amz-content-sha256': payloadHash,
    'x-amz-date': amzDate,
  };
  const signedNames = Object.keys(headers).sort();
  const canonicalHeaders = signedNames.map((name) => `${name}:${headers[name].trim()}\n`).join('');
  const signedHeaders = signedNames.join(';');
  const canonicalRequest = ['PUT', canonicalUri, '', canonicalHeaders, signedHeaders, payloadHash].join('\n');
  const scope = `${dateStamp}/auto/s3/aws4_request`;
  const stringToSign = [
    'AWS4-HMAC-SHA256',
    amzDate,
    scope,
    createHash('sha256').update(canonicalRequest, 'utf8').digest('hex'),
  ].join('\n');
  const kDate = hmac(`AWS4${creds.r2_secret_access_key}`, dateStamp);
  const kRegion = hmac(kDate, 'auto');
  const kService = hmac(kRegion, 's3');
  const kSigning = hmac(kService, 'aws4_request');
  const signature = createHmac('sha256', kSigning).update(stringToSign, 'utf8').digest('hex');
  const authorization = `AWS4-HMAC-SHA256 Credential=${creds.r2_access_key_id}/${scope}, SignedHeaders=${signedHeaders}, Signature=${signature}`;

  const res = await fetch(`https://${host}${canonicalUri}`, {
    method: 'PUT',
    headers: {
      Authorization: authorization,
      'Content-Type': contentType,
      'x-amz-content-sha256': payloadHash,
      'x-amz-date': amzDate,
    },
    body,
    signal: AbortSignal.timeout(60_000),
  });
  if (!res.ok) {
    const detail = (await res.text().catch(() => '')).slice(0, 300);
    throw new Error(`R2 PUT ${key} 失败：HTTP ${res.status} ${detail}`);
  }
}

async function readUrl(url, timeoutMs = 30_000) {
  const res = await fetch(url, {
    headers: { 'User-Agent': 'baka-catalog-publisher/1' },
    signal: AbortSignal.timeout(timeoutMs),
  });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return Buffer.from(await res.arrayBuffer());
}

async function readUrlOrNull(url) {
  try {
    return await readUrl(url);
  } catch (err) {
    if (String(err.message).includes('HTTP 404')) return null;
    throw err;
  }
}

async function readRemoteWithRetry(url, retries) {
  let lastError = '';
  for (let attempt = 0; attempt < retries; attempt += 1) {
    try {
      return await readUrl(url);
    } catch (err) {
      lastError = String(err.message || err);
      if (attempt + 1 < retries) await new Promise((r) => setTimeout(r, 2_000 * (attempt + 1)));
    }
  }
  throw new Error(`线上回读失败：${url}（${lastError}）`);
}

async function verifyRemote(url, expectedBytes, retries) {
  const remote = await readRemoteWithRetry(url, retries);
  if (!remote.equals(expectedBytes)) {
    throw new Error(`线上回读内容不一致：${url}（期望 sha256=${sha256(expectedBytes)} 实际=${sha256(remote)}）`);
  }
}

function atomicWrite(path, bytes) {
  const target = resolve(path);
  mkdirSync(dirname(target), { recursive: true });
  const tmp = `${target}.tmp-${process.pid}`;
  writeFileSync(tmp, bytes);
  renameSync(tmp, target);
}

async function main() {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
  } catch (err) {
    console.error(`publish-catalog-snapshot: ${err.message}\n\n${USAGE}`);
    process.exit(1);
  }
  if (opts.help) {
    console.log(USAGE);
    return;
  }

  const dist = readDist(opts);
  const publicBase = opts.publicBase.endsWith('/') ? opts.publicBase : `${opts.publicBase}/`;
  if (!publicBase.startsWith('https://')) throw new Error(`--public-base 必须是 https 地址：${opts.publicBase}`);
  const keyPrefix = opts.keyPrefix.endsWith('/') ? opts.keyPrefix : `${opts.keyPrefix}/`;

  console.log(
    `[catalog] ${dist.entryCount} 条 · ${dist.snapshotBytes.length} B · sha256=${dist.pointer.sha256.slice(0, 12)}… · contentHash=${dist.pointer.contentHash.slice(0, 12)}…`,
  );
  if (opts.check) {
    console.log(JSON.stringify(dist.pointer, null, 2));
    return;
  }

  const publishToken = loadPublishToken(opts);
  let creds = null;
  if (!publishToken) creds = loadCreds(opts);
  const push = async (relPath, body) => {
    if (publishToken) {
      if (keyPrefix !== 'catalog/') throw new Error('HTTP 发布模式只支持 --key-prefix catalog/');
      await httpPut(publicBase, relPath, publishToken, body);
    } else {
      await s3Put(creds, keyPrefix + relPath, body);
    }
  };
  const latestUrl = `${publicBase}latest.json`;
  const remoteLatest = await readUrlOrNull(latestUrl).catch((err) => {
    throw new Error(`读取线上指针失败：${latestUrl}（${err.message}）`);
  });
  if (remoteLatest) {
    let remotePointer = null;
    try {
      remotePointer = JSON.parse(remoteLatest.toString('utf8'));
    } catch {
      // 坏指针不阻止覆盖修复：按内容变化处理，后续上传会替换它。
    }
    if (remotePointer?.contentHash === dist.pointer.contentHash) {
      console.log('[catalog] 线上内容未变化，跳过上传。');
      if (opts.syncSeed) {
        // 种子必须与线上指针指向的那份快照字节一致；沿用本次 dist 会因 fetchedAt 不同
        // 写出与线上 sha256 不符的种子，还会让定时任务每轮都误报种子变更。
        const rel = typeof remotePointer.path === 'string' ? remotePointer.path : '';
        if (!/^v1\/snapshots\/[A-Za-z0-9._-]+\.json$/.test(rel) || rel.includes('..')) {
          throw new Error(`线上指针 path 非法，无法同步种子：${rel}`);
        }
        const remoteSnapshotBytes = await readUrlOrNull(publicBase + rel);
        if (!remoteSnapshotBytes) throw new Error(`线上快照不可读，无法同步种子：${rel}`);
        const remoteSha = createHash('sha256').update(remoteSnapshotBytes).digest('hex');
        if (remoteSha !== remotePointer.sha256 || remoteSnapshotBytes.length !== remotePointer.bytes) {
          throw new Error(`线上快照与指针不符（sha256=${remoteSha}），无法同步种子`);
        }
        syncSeedBytes(opts.syncSeed, remoteSnapshotBytes);
      }
      return;
    }
  }

  const base = publicBase;
  const snapshotUrl = base + dist.pointer.path;
  const manifestUrl = base + 'v1/manifest.json';
  const directUrl = base + 'catalog.v1.json';

  console.log(
    publishToken
      ? `[catalog] 经 HTTP 发布到 ${base}（回读校验）`
      : `[catalog] 上传到 R2：${creds.r2_bucket}/${keyPrefix}（回读 ${base}）`,
  );
  await push(dist.pointer.path, dist.snapshotBytes);
  await verifyRemote(snapshotUrl, dist.snapshotBytes, opts.retries);
  console.log(`  OK 快照 ${dist.pointer.path}`);

  await push('v1/manifest.json', dist.manifestBytes);
  await verifyRemote(manifestUrl, dist.manifestBytes, opts.retries);
  console.log('  OK v1/manifest.json');

  await push('catalog.v1.json', dist.directBytes);
  await verifyRemote(directUrl, dist.directBytes, opts.retries);
  console.log('  OK catalog.v1.json');

  // latest.json 最后推：任一前置对象失败，线上指针都不会指向半成品。
  await push('latest.json', dist.pointerBytes);
  await verifyRemote(latestUrl, dist.pointerBytes, opts.retries);
  console.log('  OK latest.json');

  if (opts.syncSeed) {
    syncSeedBytes(opts.syncSeed, dist.snapshotBytes);
  }
}

function syncSeedBytes(file, bytes) {
  if (existsSync(file) && readFileSync(file).equals(bytes)) {
    console.log('[catalog] 内置种子已是最新。');
    return;
  }
  atomicWrite(file, bytes);
  console.log(`[catalog] 已同步内置种子：${file}`);
}

main().catch((err) => {
  console.error(`publish-catalog-snapshot: ${err.message || err}`);
  process.exit(1);
});