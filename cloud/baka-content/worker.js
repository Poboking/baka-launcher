/**
 * baka-launcher-content：BaKa 启动器云端内容 Worker。
 *
 *   - R2 桶 baka-content（绑定 BUCKET）：catalog/ 在线安装清单、kojo/ 口上反馈快照
 *   - D1 库 baka-kojo-feedback（绑定 KOJO_DB）：标签计数 / 评价 / 管理
 * 路由（同一域名 eratw-android.asia 的 Workers Routes）：
 *   GET|HEAD /updates/catalog/*   目录指针、直读回退与内容寻址快照
 *   GET|HEAD /updates/packages/*  已发布静态分发包（大文件，支持 Range 断点续传）
 *   GET|HEAD /updates/kojo/*      口上标签/评价聚合快照
 *   *        /kojo/feedback*      公开标签/评价读写与 Bearer 管理接口
 * Cron（*\/15 * * * *）构建 kojo/feedback.v1.json 写入 BUCKET。
 *
 * 凭据边界：KOJO_ID_SALT / KOJO_ADMIN_TOKEN 只放本 Worker secret；不使用 Android 的
 * REPORT_TOKEN / REPORTS KV / eratw-* R2 桶。
 */
const CONTENT_PREFIX = "/updates/";
// packages/ 是启动器的静态分发（839 MB 的 eraTW 全量素材 zip 与自更新安装包 exe）：
// 只读、不可变、按文件名里的 commit/版本永久缓存；写入走下面的 Bearer 分块上传。
const CONTENT_KEY_PREFIXES = ["catalog/", "kojo/", "packages/"];
const PACKAGE_PREFIX = "packages/";
const PACKAGE_CACHE_CONTROL = "public, max-age=31536000, immutable";
// packages/ 上传走 R2 分块（multipart）：免费版 Worker 单请求体上限 100 MB，
// 839 MB 的素材归档必须拆块上传；只有持有管理令牌的发布脚本能调用。
// 安装包 exe 也放这里：自有 CDN 给 latest.json 的安装包地址托底，旧客户端不依赖 GitHub 直连。
const PACKAGE_KEY_RE = /^[A-Za-z0-9][A-Za-z0-9._-]*\.(?:zip|exe)$/i;

function contentJson(obj, status) {
  return new Response(JSON.stringify(obj, null, 2), {
    status,
    headers: { "content-type": "application/json; charset=utf-8" },
  });
}

function contentCorsPreflight() {
  return new Response(null, {
    status: 204,
    headers: {
      "Access-Control-Allow-Origin": "*",
      "Access-Control-Allow-Methods": "GET, HEAD, PUT, OPTIONS",
      "Access-Control-Allow-Headers": "Range, Authorization, Content-Type",
      "Access-Control-Max-Age": "86400",
    },
  });
}

function timingSafeEqualText(a, b) {
  if (typeof a !== "string" || typeof b !== "string") return false;
  const len = Math.max(a.length, b.length);
  let diff = a.length ^ b.length;
  for (let i = 0; i < len; i += 1) {
    diff |= (a.charCodeAt(i) || 0) ^ (b.charCodeAt(i) || 0);
  }
  return diff === 0;
}

/** 清单发布只允许这四个键；快照文件名只允许字母数字._-，防路径注入。
 *  复用 KOJO_ADMIN_TOKEN 作 Bearer 发布凭据，避免为免费账号再建桶级 R2 S3 token。 */
function isCatalogPublishKey(key) {
  if (key === "catalog/latest.json" || key === "catalog/catalog.v1.json" || key === "catalog/v1/manifest.json") {
    return true;
  }
  if (!key.startsWith("catalog/v1/snapshots/")) return false;
  const name = key.slice("catalog/v1/snapshots/".length);
  return name.endsWith(".json") && /^[A-Za-z0-9._-]+$/.test(name) && !name.includes("..");
}

async function handleCatalogPut(request, env, key) {
  if (!env.KOJO_ADMIN_TOKEN) return contentJson({ error: "发布未配置" }, 503);
  const auth = request.headers.get("authorization") || "";
  const token = auth.startsWith("Bearer ") ? auth.slice(7) : (request.headers.get("x-publish-token") || "");
  if (!timingSafeEqualText(token, env.KOJO_ADMIN_TOKEN)) {
    return contentJson({ error: "unauthorized" }, 403);
  }
  if (!isCatalogPublishKey(key)) return contentJson({ error: "路径不允许发布" }, 403);
  const maxBytes = key.endsWith("latest.json") ? 64 * 1024 : 2 * 1024 * 1024;
  const declared = Number(request.headers.get("content-length") || 0);
  if (declared > maxBytes) return contentJson({ error: "对象过大" }, 413);
  const bytes = await request.arrayBuffer();
  if (bytes.byteLength > maxBytes) return contentJson({ error: "对象过大" }, 413);
  try {
    await env.BUCKET.put(key, bytes, {
      httpMetadata: { contentType: "application/json; charset=utf-8" },
    });
  } catch {
    return contentJson({ error: "存储暂时不可用" }, 503);
  }
  return contentJson({ ok: true, key, bytes: bytes.byteLength }, 201);
}

function toHex(buffer) {
  return [...new Uint8Array(buffer)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** 对象 ETag 的 HTTP 形态（带引号）；R2 的 httpEtag 已是该形态，旧桶/模拟桶可能只有 etag。 */
function objectEtag(obj) {
  if (typeof obj.httpEtag === "string" && obj.httpEtag) return obj.httpEtag;
  if (typeof obj.etag === "string" && obj.etag) return `"${obj.etag.replace(/^"|"$/g, "")}"`;
  return "";
}

/**
 * 解析单区间 `Range: bytes=a-b | a- | -n`。
 * 返回 null 表示没有可用区间（忽略 Range，回 200 整包）；`{ unsatisfiable: true }` 回 416。
 * 多区间请求按忽略处理：下载器只需要单区间续传，多段 multipart 只会徒增复杂度。
 */
function parseSingleRange(raw, total) {
  if (!raw) return null;
  const value = raw.trim().toLowerCase();
  if (!value.startsWith("bytes=")) return null;
  const spec = value.slice("bytes=".length).trim();
  if (!spec || spec.includes(",")) return null;
  const match = /^(\d*)-(\d*)$/.exec(spec);
  if (!match) return null;
  const [, startText, endText] = match;
  if (startText === "" && endText === "") return null;
  if (total <= 0) return { unsatisfiable: true };
  if (startText === "") {
    const suffix = Number(endText);
    if (!Number.isSafeInteger(suffix)) return null;
    if (suffix <= 0) return { unsatisfiable: true };
    const length = Math.min(suffix, total);
    return { offset: total - length, length, total };
  }
  const start = Number(startText);
  if (!Number.isSafeInteger(start) || start < 0) return null;
  if (start >= total) return { unsatisfiable: true };
  let end = total - 1;
  if (endText !== "") {
    const parsedEnd = Number(endText);
    if (!Number.isSafeInteger(parsedEnd)) return null;
    if (parsedEnd < start) return { unsatisfiable: true };
    end = Math.min(parsedEnd, end);
  }
  return { offset: start, length: end - start + 1, total };
}

/**
 * /updates/packages/*：静态分发包（不可变、大文件）。
 * GET/HEAD 支持单区间 Range（206 + Content-Range）与 If-Range；不满足回 416。
 * R2 的 range 读取需要先 head 拿总长（2 次子请求，远低于免费额度 50 次上限）。
 */
async function handlePackageGet(request, env, key) {
  const isHead = request.method === "HEAD";
  let meta;
  try {
    meta = await env.BUCKET.head(key);
  } catch {
    return contentJson({ error: "存储暂时不可用" }, 503);
  }
  if (!meta) return contentJson({ error: "对象不存在" }, 404);
  const total = Number(meta.size) || 0;
  const etag = objectEtag(meta);
  const baseHeaders = {
    "Access-Control-Allow-Origin": "*",
    "Accept-Ranges": "bytes",
    "Content-Type": meta.httpMetadata?.contentType || "application/octet-stream",
    "Cache-Control": PACKAGE_CACHE_CONTROL,
  };
  if (etag) baseHeaders.ETag = etag;

  const ifRange = request.headers.get("if-range");
  // If-Range 只认强校验器 ETag：与当前对象不一致说明客户端手里是旧字节，必须回 200 整包。
  const ifRangeMatches = !ifRange || (etag !== "" && ifRange.trim() === etag);
  const range = ifRangeMatches ? parseSingleRange(request.headers.get("range"), total) : null;

  if (range && range.unsatisfiable) {
    return new Response(null, {
      status: 416,
      headers: {
        "Access-Control-Allow-Origin": "*",
        "Accept-Ranges": "bytes",
        "Content-Range": `bytes */${total}`,
        "Content-Length": "0",
      },
    });
  }
  if (range) {
    const end = range.offset + range.length - 1;
    const headers = {
      ...baseHeaders,
      "Content-Length": String(range.length),
      "Content-Range": `bytes ${range.offset}-${end}/${total}`,
    };
    if (isHead) return new Response(null, { status: 206, headers });
    let obj;
    try {
      obj = await env.BUCKET.get(key, { range: { offset: range.offset, length: range.length } });
    } catch {
      return contentJson({ error: "存储暂时不可用" }, 503);
    }
    if (!obj) return contentJson({ error: "对象不存在" }, 404);
    return new Response(obj.body, { status: 206, headers });
  }

  const headers = { ...baseHeaders, "Content-Length": String(total) };
  if (isHead) return new Response(null, { status: 200, headers });
  let obj;
  try {
    obj = await env.BUCKET.get(key);
  } catch {
    return contentJson({ error: "存储暂时不可用" }, 503);
  }
  if (!obj) return contentJson({ error: "对象不存在" }, 404);
  return new Response(obj.body, { status: 200, headers });
}

/**
 * /updates/packages/* 的发布接口（Bearer `KOJO_ADMIN_TOKEN`）：
 *   POST  <key>                              → 创建 R2 分块上传，返回 { uploadId }
 *   PUT   <key>?uploadId=<id>&partNumber=<n> → 上传一块（body 为二进制，≤100 MB/块）
 *   POST  <key>?uploadId=<id>                → 提交 { parts: [{ partNumber, etag }] } 完成合并
 * 只允许 `packages/<安全文件名>.zip` 或 `.exe`；GET/HEAD 不走这里（公开只读）。
 */
async function handlePackageUpload(request, env, key, url) {
  if (!env.KOJO_ADMIN_TOKEN) return contentJson({ error: "发布未配置" }, 503);
  const auth = request.headers.get("authorization") || "";
  const token = auth.startsWith("Bearer ") ? auth.slice(7) : (request.headers.get("x-publish-token") || "");
  if (!timingSafeEqualText(token, env.KOJO_ADMIN_TOKEN)) {
    return contentJson({ error: "unauthorized" }, 403);
  }
  const name = key.slice(PACKAGE_PREFIX.length);
  if (!PACKAGE_KEY_RE.test(name) || name.includes("..")) {
    return contentJson({ error: "路径不允许发布" }, 403);
  }
  const contentType = name.toLowerCase().endsWith(".zip") ? "application/zip" : "application/octet-stream";
  const uploadId = url.searchParams.get("uploadId") || "";
  const partRaw = url.searchParams.get("partNumber");
  if (request.method === "POST" && !uploadId) {
    try {
      const upload = await env.BUCKET.createMultipartUpload(key, {
        httpMetadata: { contentType, cacheControl: PACKAGE_CACHE_CONTROL },
      });
      return contentJson({ key, uploadId: upload.uploadId }, 201);
    } catch {
      return contentJson({ error: "存储暂时不可用" }, 503);
    }
  }
  if (!uploadId || uploadId.length > 512 || !/^[A-Za-z0-9._~-]+$/.test(uploadId)) {
    return contentJson({ error: "uploadId 不合法" }, 400);
  }
  if (request.method === "PUT" && partRaw !== null) {
    const partNumber = Number(partRaw);
    if (!Number.isInteger(partNumber) || partNumber < 1 || partNumber > 10000) {
      return contentJson({ error: "partNumber 不合法" }, 400);
    }
    if (!request.body) return contentJson({ error: "缺少分块内容" }, 400);
    try {
      const upload = env.BUCKET.resumeMultipartUpload(key, uploadId);
      const part = await upload.uploadPart(partNumber, request.body);
      return contentJson({ partNumber: part.partNumber, etag: part.etag }, 200);
    } catch {
      return contentJson({ error: "存储暂时不可用" }, 503);
    }
  }
  if (request.method === "POST" && partRaw === null) {
    let payload;
    try {
      payload = await request.json();
    } catch {
      return contentJson({ error: "请求格式不正确" }, 400);
    }
    const parts = Array.isArray(payload?.parts) ? payload.parts : [];
    if (
      !parts.length ||
      parts.some((p) => !Number.isInteger(p?.partNumber) || p.partNumber < 1 || typeof p?.etag !== "string" || !p.etag)
    ) {
      return contentJson({ error: "分块清单不合法" }, 400);
    }
    try {
      const upload = env.BUCKET.resumeMultipartUpload(key, uploadId);
      const obj = await upload.complete(parts.map((p) => ({ partNumber: p.partNumber, etag: p.etag })));
      return contentJson({ ok: true, key, size: obj.size, etag: objectEtag(obj) }, 200);
    } catch {
      return contentJson({ error: "存储暂时不可用" }, 503);
    }
  }
  return contentJson({ error: "上传请求不合法" }, 400);
}

/**
 * /updates/catalog/* 与 /updates/kojo/* 只读内容面。
 * 先解码再校验前缀与 ..；除 catalog/、kojo/ 外的任何键（含 site/player/active/market/meta）
 * 一律 404，避免把桶内非目录对象当公开内容暴露。
 */
async function handleContent(request, env, url) {
  if (request.method === "OPTIONS") return contentCorsPreflight();
  const method = request.method;
  if (method !== "GET" && method !== "HEAD" && method !== "PUT" && method !== "POST") {
    return contentJson({ error: "只支持 GET/PUT" }, 405);
  }
  if (!env.BUCKET) {
    return contentJson({ error: "BUCKET R2 未绑定：检查 wrangler.toml [[r2_buckets]]" }, 500);
  }
  let key;
  try {
    key = decodeURIComponent(url.pathname.slice(CONTENT_PREFIX.length));
  } catch {
    return contentJson({ error: "路径不合法" }, 400);
  }
  if (!key || key.includes("..") || key.includes("\0")) {
    return contentJson({ error: "路径不合法" }, 400);
  }
  if (!CONTENT_KEY_PREFIXES.some((prefix) => key.startsWith(prefix))) {
    return contentJson({ error: "对象不存在" }, 404);
  }
  if (key.startsWith(PACKAGE_PREFIX)) {
    if (method === "GET" || method === "HEAD") return handlePackageGet(request, env, key);
    return handlePackageUpload(request, env, key, url);
  }
  if (request.method === "PUT") {
    if (!key.startsWith("catalog/")) return contentJson({ error: "只读内容" }, 405);
    return handleCatalogPut(request, env, key);
  }
  if (method !== "GET" && method !== "HEAD") {
    return contentJson({ error: "只支持 GET/PUT" }, 405);
  }
  let obj;
  try {
    obj = await env.BUCKET.get(key);
  } catch (err) {
    return contentJson({ error: "存储暂时不可用" }, 503);
  }
  if (!obj) return contentJson({ error: "对象不存在" }, 404);

  const headers = {
    "Access-Control-Allow-Origin": "*",
    "Accept-Ranges": "bytes",
    "Content-Type": obj.httpMetadata?.contentType || "application/octet-stream",
    "Content-Length": String(obj.size),
  };
  if (key === KOJO_SNAPSHOT_KEY) {
    headers["Cache-Control"] = "no-store";
  } else if (key.startsWith("catalog/")) {
    if (
      key === "catalog/latest.json" ||
      key === "catalog/catalog.v1.json" ||
      key === "catalog/v1/manifest.json"
    ) {
      headers["Cache-Control"] = "no-store";
    } else if (key.startsWith("catalog/v1/snapshots/")) {
      headers["Cache-Control"] = "public, max-age=31536000, immutable";
    }
  }
  return new Response(request.method === "HEAD" ? null : obj.body, { status: 200, headers });
}

export const KOJO_FEEDBACK_SCHEMA = {
  schemaVersion: 1,
  vocabVersion: 1,
  categories: [
    {
      id: "kojo", label: "口上",
      tags: [
        { id: "pure_love", label: "纯爱", group: "tone", mode: "multi" },
        { id: "ntr", label: "NTR", group: "tone", mode: "multi" },
        { id: "harem", label: "后宫", group: "tone", mode: "multi" },
        { id: "daily", label: "日常", group: "tone", mode: "multi" },
        { id: "story", label: "剧情", group: "tone", mode: "multi" },
        { id: "gameplay_expansion", label: "玩法扩展", group: "content", mode: "multi" },
        { id: "other", label: "其他", group: "other", mode: "multi" },
      ],
    },
    {
      id: "patch", label: "补丁",
      tags: [
        { id: "recommend", label: "推荐", group: "verdict", mode: "multi" },
        { id: "easy_to_use", label: "好用", group: "quality", mode: "multi" },
        { id: "stable", label: "稳定", group: "stability", mode: "single" },
        { id: "buggy", label: "BUG多", group: "stability", mode: "single" },
        { id: "compatible", label: "兼容性好", group: "quality", mode: "multi" },
      ],
    },
    {
      id: "link", label: "链接",
      tags: [
        { id: "valid", label: "有效", group: "state", mode: "single" },
        { id: "dead", label: "已失效", group: "state", mode: "single" },
      ],
    },
  ],
  targets: [
    { id: "kojo", category: "kojo", prefix: "kojo:" },
    { id: "patch", category: "patch", prefix: "patch:" },
    { id: "link", category: "link", prefix: "link:" },
  ],
};
const KOJO_FEEDBACK_VOCAB_VERSION = 1;
const KOJO_FEEDBACK_SCHEMA_VERSION = 1;
const KOJO_MAX_BODY_BYTES = 4 * 1024;
const KOJO_MAX_TAGS = 16;
const KOJO_TAG_LIMIT_PER_MINUTE = 30;
const KOJO_REVIEW_LIMIT_PER_DAY = 5;
const KOJO_REPORT_LIMIT_PER_DAY = 10;
const KOJO_REPORT_THRESHOLD = 3;
const KOJO_REVIEW_MAX_CODEPOINTS = 300;
const KOJO_REVIEW_MAX_UTF8_BYTES = 1800;
const KOJO_SNAPSHOT_KEY = "kojo/feedback.v1.json";
const KOJO_MAX_SNAPSHOT_BYTES = 512 * 1024;
const KOJO_INSTALL_ID_RE = /^[0-9a-f]{64}$/;
const KOJO_UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const KOJO_TID_RE = /^[0-9]{1,20}$/;

const KOJO_CATEGORY_BY_ID = new Map(KOJO_FEEDBACK_SCHEMA.categories.map((c) => [c.id, c]));
export const KOJO_TAG_INDEX = new Map();
for (const cat of KOJO_FEEDBACK_SCHEMA.categories) {
  for (const tag of cat.tags) KOJO_TAG_INDEX.set(tag.id, { category: cat.id, tag });
}

const KOJO_MESSAGES = {
  bad_content_type: "请求格式不正确",
  body_too_large: "请求内容过大",
  invalid_json: "请求格式不正确",
  bad_schema: "版本不支持，请更新启动器",
  bad_install_id: "身份信息无效",
  target_invalid: "目标不存在",
  tags_invalid: "标签数据无效",
  tags_too_many: "标签数量超出限制",
  tag_invalid: "标签数据无效",
  tag_unknown: "存在不支持的标签",
  tag_retired: "标签已下线",
  tag_group_conflict: "同一组标签只能选择一项",
  review_id_invalid: "评价标识无效",
  client_event_invalid: "请求标识无效",
  body_invalid: "评价内容无效",
  body_empty: "评价内容不能为空",
  body_control_char: "评价内容含非法字符",
  body_too_long: "评价内容过长",
  body_url_not_allowed: "评价中不能包含链接",
  rate_limited: "操作过于频繁，请稍后再试",
  not_owner: "只能操作自己的评价",
  review_not_found: "评价不存在",
  reason_invalid: "举报原因无效",
  feedback_disabled: "反馈功能暂未开放",
  feedback_unavailable: "反馈服务暂不可用",
  feedback_not_configured: "反馈服务未配置",
  admin_not_configured: "管理接口未配置",
  unauthorized: "无管理权限",
  method_not_allowed: "不支持的请求方法",
  not_found: "接口不存在",
  id_conflict: "评价标识冲突",
  empty_body: "评价内容不能为空",
  bad_status: "审核状态无效",
  review_deleted: "评价已删除，不能恢复",
  note_invalid: "审核备注无效",
  report_self_not_allowed: "不能举报自己的评价",
};

function kojoMessage(code) {
  return KOJO_MESSAGES[code] || "请求未被接受";
}

function kojoCorsHeaders() {
  return {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Allow-Methods": "GET, POST, PUT, OPTIONS",
    "Access-Control-Allow-Headers": "content-type, authorization",
    "Access-Control-Expose-Headers": "Retry-After",
    "Access-Control-Max-Age": "86400",
  };
}

function kojoJson(code, status, extra = {}) {
  const headers = {
    "content-type": "application/json; charset=utf-8",
    "cache-control": "no-store",
    ...kojoCorsHeaders(),
  };
  // 限频响应必须带 Retry-After 头（DESIGN.md §22.5）；body 里同时保留一份方便客户端读取。
  if (extra.retryAfter !== undefined) headers["Retry-After"] = String(extra.retryAfter);
  return new Response(JSON.stringify({ code, message: kojoMessage(code), ...extra }), { status, headers });
}

// 细节日志只记 code/状态/计数，绝不记 body 或 installId（DESIGN.md §22.8 #16）。
function kojoLog(code, status, detail = "") {
  try {
    console.error(`[kojo-feedback] ${code} status=${status}${detail ? ` ${detail}` : ""}`);
  } catch (_) {
  }
}

/** 解析 targetKey：kojo:<tid> / patch:<tid> / link:<kojo|patch>:<tid>:l<12hex>。 */
function parseKojoTarget(targetKey) {
  if (typeof targetKey !== "string") return null;
  let m = targetKey.match(/^(kojo|patch):([0-9]{1,20})$/);
  if (m) return { vocabCategory: m[1], kind: "resource", resourceId: targetKey, linkId: null };
  m = targetKey.match(/^link:(kojo|patch):([0-9]{1,20}):(l[0-9a-f]{12})$/);
  if (m) return { vocabCategory: "link", kind: "link", resourceId: `${m[1]}:${m[2]}`, linkId: m[3] };
  return null;
}

/** 词表权威校验：类目匹配、未退役、数量 ≤16、single 组互斥；未知 tagId 一律 400。 */
function validateKojoTagIds(targetKey, tagIds) {
  const parsed = parseKojoTarget(targetKey);
  if (!parsed) return { error: "target_invalid" };
  if (!Array.isArray(tagIds)) return { error: "tags_invalid" };
  if (tagIds.length > KOJO_MAX_TAGS) return { error: "tags_too_many" };
  const singleGroups = new Set();
  const deduped = [];
  const seen = new Set();
  for (const id of tagIds) {
    if (typeof id !== "string") return { error: "tag_invalid" };
    if (seen.has(id)) continue;
    const entry = KOJO_TAG_INDEX.get(id);
    if (!entry || entry.category !== parsed.vocabCategory) return { error: "tag_unknown" };
    if (entry.tag.retired === true) return { error: "tag_retired" };
    if (entry.tag.mode === "single") {
      if (singleGroups.has(entry.tag.group)) return { error: "tag_group_conflict" };
      singleGroups.add(entry.tag.group);
    }
    seen.add(id);
    deduped.push(id);
  }
  return { parsed, tagIds: deduped };
}

async function kojoUserKey(salt, installId) {
  const key = await crypto.subtle.importKey(
    "raw", new TextEncoder().encode(salt), { name: "HMAC", hash: "SHA-256" }, false, ["sign"],
  );
  const sig = await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(installId));
  return `u${toHex(sig)}`;
}

async function readKojoJson(request) {
  const contentType = request.headers.get("content-type") || "";
  if (!contentType.includes("application/json")) return { error: "bad_content_type" };
  const declared = Number(request.headers.get("content-length") || 0);
  if (declared > KOJO_MAX_BODY_BYTES) return { error: "body_too_large" };
  const raw = await request.text();
  if (new TextEncoder().encode(raw).length > KOJO_MAX_BODY_BYTES) return { error: "body_too_large" };
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (_) {
    return { error: "invalid_json" };
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return { error: "invalid_json" };
  return { value: parsed };
}

/** 开关：Worker 变量 KOJO_FEEDBACK_ENABLED=false 或 meta.enabled=false 时关闭公开写入口。 */
async function kojoWritesEnabled(env, db) {
  if (env.KOJO_FEEDBACK_ENABLED === "false") return false;
  try {
    const row = await db.prepare("SELECT value FROM meta WHERE key = ?").bind("enabled").first();
    if (row && row.value === "false") return false;
  } catch (_) {
    // meta 表尚未迁移时不阻断：后续写操作会因缺表如实失败。
  }
  return true;
}

/**
 * 标签写入分钟窗口（≤30 次/分钟）。
 * 原子 UPSERT 自增并 RETURNING：并发请求不会都读到旧值而绕过上限；
 * 被拒请求也计入窗口（计数只增不减，窗口自然过期），Retry-After 到本分钟边界。
 */
async function checkKojoTagRate(db, userKey) {
  const minute = new Date().toISOString().slice(0, 16);
  const row = await db.prepare(
    `INSERT INTO tag_rate_windows(user_key, window_minute, count, updated_at) VALUES(?,?,1,?)
     ON CONFLICT(user_key, window_minute) DO UPDATE SET count = tag_rate_windows.count + 1, updated_at = excluded.updated_at
     RETURNING count`,
  ).bind(userKey, minute, Date.now()).first();
  const used = row ? Number(row.count) || 0 : 0;
  if (used > KOJO_TAG_LIMIT_PER_MINUTE) {
    return { limited: true, retryAfter: Math.max(1, 60 - new Date().getUTCSeconds()) };
  }
  return { limited: false };
}

/** 评价提交 UTC 日窗口（≤5 次/天），rate_limits 单行当前日窗口；原子 UPSERT 自增。 */
async function checkKojoReviewRate(db, userKey) {
  const day = new Date().toISOString().slice(0, 10);
  const row = await db.prepare(
    `INSERT INTO rate_limits(user_key, window_day, day_count, last_action_at) VALUES(?,?,1,?)
     ON CONFLICT(user_key) DO UPDATE SET
       window_day = excluded.window_day,
       day_count = CASE WHEN rate_limits.window_day = excluded.window_day THEN rate_limits.day_count + 1 ELSE 1 END,
       last_action_at = excluded.last_action_at
     RETURNING day_count`,
  ).bind(userKey, day, Date.now()).first();
  const used = row ? Number(row.day_count) || 0 : 0;
  if (used > KOJO_REVIEW_LIMIT_PER_DAY) {
    const now = new Date();
    const midnight = Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate() + 1);
    return { limited: true, retryAfter: Math.max(1, Math.ceil((midnight - now.getTime()) / 1000)) };
  }
  return { limited: false };
}

/** 举报日窗口到 UTC 午夜的剩余秒数（429 Retry-After）。 */
function kojoReportRetryAfter() {
  const now = new Date();
  const midnight = Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate() + 1);
  return Math.max(1, Math.ceil((midnight - now.getTime()) / 1000));
}

/**
 * 孤立代理项检测：JSON 字符串里的 \uD800 等转义会解析成 lone surrogate，
 * 直接入库可能被驱动编码成 U+FFFD 或抛错；一律按非法正文拒绝（不做静默替换）。
 */
function kojoHasLoneSurrogate(s) {
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c >= 0xd800 && c <= 0xdbff) {
      const next = s.charCodeAt(i + 1);
      if (!(next >= 0xdc00 && next <= 0xdfff)) return true;
      i++;
    } else if (c >= 0xdc00 && c <= 0xdfff) {
      return true;
    }
  }
  return false;
}

/**
 * 评价正文规范化与安全校验，口径与 Rust normalize_review_body 逐项对齐：
 * trim、CRLF/孤立 CR→LF、≤300 Unicode 码位（Array.from）、≤1800 UTF-8 字节（TextEncoder）、
 * 拒除 \n 外全部控制字符（含 U+007F–U+009F C1）、拒 http(s):// 与 `<` 后接字母/`/` 的标签。
 * 服务端放行集合 ⊇ 客户端放行集合：客户端能过的服务端必过。
 */
export function normalizeKojoReviewBody(raw) {
  if (typeof raw !== "string") return { error: "body_invalid" };
  if (kojoHasLoneSurrogate(raw)) return { error: "body_invalid" };
  const body = raw.replace(/\r\n?/g, "\n").trim();
  if (!body) return { error: "body_empty" };
  // \n(0x0A) 放行；\t(0x09) 等其余 C0、DEL、C1 全部拒绝（与 Rust char::is_control 一致）。
  if (/[\x00-\x09\x0b\x0c\x0e-\x1f\x7f-\x9f]/.test(body)) return { error: "body_control_char" };
  if ([...body].length > KOJO_REVIEW_MAX_CODEPOINTS) return { error: "body_too_long" };
  if (new TextEncoder().encode(body).length > KOJO_REVIEW_MAX_UTF8_BYTES) return { error: "body_too_long" };
  if (/https?:\/\//i.test(body)) return { error: "body_url_not_allowed" };
  // 与 Rust 相同：只看 `<` 后第一个字符是否为 ASCII 字母或 `/`（不要求闭合 `>`）。
  if (/<[a-z/]/i.test(body)) return { error: "body_url_not_allowed" };
  return { body };
}

/** 举报理由：trim、≤200 码位、拒控制字符（含 C1）与孤立代理项；不做静默替换。 */
function normalizeKojoReason(raw) {
  if (typeof raw !== "string") return { error: "reason_invalid" };
  if (kojoHasLoneSurrogate(raw)) return { error: "reason_invalid" };
  const reason = raw.trim();
  if (!reason || [...reason].length > 200) return { error: "reason_invalid" };
  if (/[\x00-\x09\x0b\x0c\x0e-\x1f\x7f-\x9f]/.test(reason)) return { error: "reason_invalid" };
  return { reason };
}

function kojoAdminAuthorized(request, env) {
  const secret = env.KOJO_ADMIN_TOKEN;
  if (!secret) return { configured: false, ok: false };
  // 严格解析：scheme 大小写不敏感、仅一个空格分隔、token 为非空白串；
  // 畸形头（Basic、缺 token、多段、尾部空格）一律 401，不做宽松截取。
  const raw = (request.headers.get("authorization") || "").trim();
  const match = raw.match(/^bearer[ \t]+(\S+)$/i);
  if (!match) return { configured: true, ok: false };
  const provided = new TextEncoder().encode(match[1]);
  const expected = new TextEncoder().encode(secret);
  if (provided.length !== expected.length) return { configured: true, ok: false };
  let diff = 0;
  for (let i = 0; i < provided.length; i++) diff |= provided[i] ^ expected[i];
  return { configured: true, ok: diff === 0 };
}

async function handleKojoTags(request, env, db, userKey, body) {
  const checked = validateKojoTagIds(body.targetKey, body.tagIds);
  if (checked.error) return kojoJson(checked.error, 400);
  const rate = await checkKojoTagRate(db, userKey);
  if (rate.limited) {
    return kojoJson("rate_limited", 429, { retryAfter: rate.retryAfter });
  }
  const tagIds = checked.tagIds;
  const now = Date.now();
  // 单 batch 事务（D1 batch 原子提交）：
  // 1) 清空该用户在本 target 的旧票；2) 写入整组新票（INSERT OR IGNORE 幂等）；
  // 3) 以 tag_votes 为唯一真相，先删该 target 全部计数，再按票 GROUP BY 重算。
  // 这样并发请求交错时不会出现双增/双减、计数为负或票与计数漂移；
  // 其他用户的票在重算 SELECT 中保留，零票标签的计数行被 DELETE 自然清除。
  const batch = [
    db.prepare("DELETE FROM tag_votes WHERE user_key = ? AND target_key = ?")
      .bind(userKey, body.targetKey),
  ];
  for (const id of tagIds) {
    batch.push(db.prepare(
      "INSERT OR IGNORE INTO tag_votes(user_key, target_key, tag_id, updated_at) VALUES(?,?,?,?)",
    ).bind(userKey, body.targetKey, id, now));
  }
  batch.push(db.prepare("DELETE FROM tag_counts WHERE target_key = ?").bind(body.targetKey));
  batch.push(db.prepare(
    `INSERT INTO tag_counts(target_key, tag_id, n)
     SELECT target_key, tag_id, COUNT(*) FROM tag_votes WHERE target_key = ? GROUP BY target_key, tag_id`,
  ).bind(body.targetKey));
  await db.batch(batch);
  return kojoJson("ok", 200, { ok: true, targetKey: body.targetKey, tagIds });
}

async function handleKojoReviewCreate(request, env, db, userKey, body) {
  if (!parseKojoTarget(body.targetKey)) return kojoJson("target_invalid", 400);
  if (!KOJO_UUID_RE.test(body.id || "")) return kojoJson("review_id_invalid", 400);
  if (typeof body.clientEventId !== "string" || !body.clientEventId.trim() || body.clientEventId.length > 128) {
    return kojoJson("client_event_invalid", 400);
  }
  const normalized = normalizeKojoReviewBody(body.body);
  if (normalized.error) return kojoJson(normalized.error, 400);
  // 幂等：同 id 或同 client_event_id 重试返回同一评价，不重复插行。
  const existing = await db.prepare(
    "SELECT id, user_key, status FROM reviews WHERE id = ? OR client_event_id = ?",
  ).bind(body.id, body.clientEventId).first();
  if (existing) {
    if (existing.user_key !== userKey) return kojoJson("id_conflict", 409);
    return kojoJson("ok", 200, { ok: true, id: existing.id, status: existing.status, duplicated: true });
  }
  const rate = await checkKojoReviewRate(db, userKey);
  if (rate.limited) return kojoJson("rate_limited", 429, { retryAfter: rate.retryAfter });
  const now = Date.now();
  try {
    await db.prepare(
      `INSERT INTO reviews(id, user_key, target_key, body, status, client_event_id, created_at, updated_at)
       VALUES(?,?,?,?, 'pending', ?, ?, ?)`,
    ).bind(body.id, userKey, body.targetKey, normalized.body, body.clientEventId, now, now).run();
  } catch (err) {
    // 并发唯一约束竞争：回查幂等结果，不把约束异常抛成 500。
    const race = await db.prepare(
      "SELECT id, user_key, status FROM reviews WHERE id = ? OR client_event_id = ?",
    ).bind(body.id, body.clientEventId).first();
    if (race && race.user_key === userKey) {
      return kojoJson("ok", 200, { ok: true, id: race.id, status: race.status, duplicated: true });
    }
    throw err;
  }
  return kojoJson("ok", 201, { ok: true, id: body.id, status: "pending" });
}

async function handleKojoReviewEdit(request, env, db, userKey, reviewId, body) {
  if (!KOJO_UUID_RE.test(reviewId)) return kojoJson("review_id_invalid", 400);
  const normalized = normalizeKojoReviewBody(body.body);
  if (normalized.error) return kojoJson(normalized.error, 400);
  const row = await db.prepare("SELECT user_key, status FROM reviews WHERE id = ?").bind(reviewId).first();
  if (!row) return kojoJson("review_not_found", 404);
  if (row.user_key !== userKey) return kojoJson("not_owner", 403);
  // deleted 是终态墓碑：编辑必须拒绝，否则会把已删除评价复活成 pending。
  if (row.status === "deleted") return kojoJson("review_not_found", 404);
  // 编辑一律退回 pending：旧公开副本立即不再进快照（快照只读 published）。
  await db.prepare(
    "UPDATE reviews SET body = ?, status = 'pending', updated_at = ? WHERE id = ? AND user_key = ? AND status <> 'deleted'",
  ).bind(normalized.body, Date.now(), reviewId, userKey).run();
  return kojoJson("ok", 200, { ok: true, id: reviewId, status: "pending" });
}

async function handleKojoReviewDelete(request, env, db, userKey, reviewId) {
  if (!KOJO_UUID_RE.test(reviewId)) return kojoJson("review_id_invalid", 400);
  const row = await db.prepare("SELECT user_key FROM reviews WHERE id = ?").bind(reviewId).first();
  if (!row) return kojoJson("review_not_found", 404);
  if (row.user_key !== userKey) return kojoJson("not_owner", 403);
  // 删除置 deleted 并清空正文，保留审计 id 与时间。
  await db.prepare(
    "UPDATE reviews SET status = 'deleted', body = '', updated_at = ? WHERE id = ? AND user_key = ?",
  ).bind(Date.now(), reviewId, userKey).run();
  return kojoJson("ok", 200, { ok: true, id: reviewId, status: "deleted" });
}

async function handleKojoReviewReport(request, env, db, userKey, reviewId, body) {
  if (!KOJO_UUID_RE.test(reviewId)) return kojoJson("review_id_invalid", 400);
  const normalizedReason = normalizeKojoReason(body.reason);
  if (normalizedReason.error) return kojoJson(normalizedReason.error, 400);
  const reason = normalizedReason.reason;
  const review = await db.prepare("SELECT id, user_key, status FROM reviews WHERE id = ?").bind(reviewId).first();
  if (!review) return kojoJson("review_not_found", 404);
  // deleted 是终态墓碑，不再接受举报（玩家侧等价于不存在）。
  if (review.status === "deleted") return kojoJson("review_not_found", 404);
  // 作者不能举报自己的评价。
  if (review.user_key === userKey) return kojoJson("report_self_not_allowed", 400);
  const existing = await db.prepare(
    "SELECT 1 AS one FROM review_reports WHERE review_id = ? AND reporter_key = ?",
  ).bind(reviewId, userKey).first();
  if (existing) return kojoJson("ok", 200, { ok: true, duplicated: true });
  // 原子限频：单条 INSERT...SELECT 仅在当日举报数 < 上限时写入，并发不会绕过；
  // changes=0 可能是限频或唯一约束竞争，后者回查去重，其余按 429。
  const now = Date.now();
  const dayStart = Date.UTC(new Date().getUTCFullYear(), new Date().getUTCMonth(), new Date().getUTCDate());
  let inserted;
  try {
    inserted = await db.prepare(
      `INSERT INTO review_reports(review_id, reporter_key, reason, created_at)
       SELECT ?, ?, ?, ?
       WHERE (SELECT COUNT(*) FROM review_reports WHERE reporter_key = ? AND created_at >= ?) < ?`,
    ).bind(reviewId, userKey, reason, now, userKey, dayStart, KOJO_REPORT_LIMIT_PER_DAY).run();
  } catch (_) {
    const race = await db.prepare(
      "SELECT 1 AS one FROM review_reports WHERE review_id = ? AND reporter_key = ?",
    ).bind(reviewId, userKey).first();
    if (race) return kojoJson("ok", 200, { ok: true, duplicated: true });
    throw _;
  }
  if (!inserted.meta || inserted.meta.changes === 0) {
    return kojoJson("rate_limited", 429, { retryAfter: kojoReportRetryAfter() });
  }
  const countRow = await db.prepare(
    "SELECT COUNT(*) AS n FROM review_reports WHERE review_id = ?",
  ).bind(reviewId).first();
  const reportCount = Number(countRow && countRow.n) || 0;
  let hidden = false;
  if (reportCount >= KOJO_REPORT_THRESHOLD && (review.status === "pending" || review.status === "published")) {
    await db.prepare(
      "UPDATE reviews SET status = 'hidden', updated_at = ? WHERE id = ? AND status IN ('pending','published')",
    ).bind(now, reviewId).run();
    hidden = true;
  }
  return kojoJson("ok", 200, { ok: true, hidden });
}

function kojoClampInt(value, min, max, fallback) {
  const n = Number(value);
  if (!Number.isFinite(n)) return fallback;
  return Math.min(max, Math.max(min, Math.floor(n)));
}

async function handleKojoAdminPending(env, db, url) {
  // 分页：默认 100、上限 200；offset 上限 100000，防止深翻页拖库。
  const limit = kojoClampInt(url.searchParams.get("limit"), 1, 200, 100);
  const offset = kojoClampInt(url.searchParams.get("offset"), 0, 100000, 0);
  const rows = await db.prepare(
    `SELECT id, target_key, body, status, created_at, updated_at, client_event_id
     FROM reviews WHERE status = 'pending' ORDER BY created_at ASC, id ASC LIMIT ? OFFSET ?`,
  ).bind(limit, offset).all();
  const totalRow = await db.prepare(
    "SELECT COUNT(*) AS n FROM reviews WHERE status = 'pending'",
  ).first();
  return new Response(JSON.stringify({
    reviews: rows.results || [],
    limit,
    offset,
    total: Number(totalRow && totalRow.n) || 0,
  }, null, 2), {
    status: 200,
    headers: { "content-type": "application/json; charset=utf-8", "cache-control": "no-store", ...kojoCorsHeaders() },
  });
}

async function handleKojoAdminStatus(env, db, reviewId, body) {
  if (!KOJO_UUID_RE.test(reviewId)) return kojoJson("review_id_invalid", 400);
  const allowed = new Set(["published", "hidden", "pending", "deleted"]);
  if (!allowed.has(body.status)) return kojoJson("bad_status", 400);
  const row = await db.prepare("SELECT id, body, status FROM reviews WHERE id = ?").bind(reviewId).first();
  if (!row) return kojoJson("review_not_found", 404);
  if (body.status === "published" && !row.body) return kojoJson("empty_body", 400);
  // deleted 是终态：管理面也不能把它改回其它状态（防止空壳被复活）。
  if (row.status === "deleted" && body.status !== "deleted") return kojoJson("review_deleted", 409);
  let note = null;
  if (body.note !== undefined && body.note !== null) {
    if (typeof body.note !== "string" || [...body.note].length > 500) return kojoJson("note_invalid", 400);
    if (/[\x00-\x09\x0b\x0c\x0e-\x1f\x7f-\x9f]/.test(body.note)) return kojoJson("note_invalid", 400);
    note = body.note;
  }
  const now = Date.now();
  // 管理员置 deleted 时同步清空正文（与作者删除一致），快照只读 published 不会带出。
  await db.prepare(
    `UPDATE reviews SET status = ?, moderation_note = ?, updated_at = ?,
       body = CASE WHEN ? = 'deleted' THEN '' ELSE body END
     WHERE id = ?`,
  ).bind(body.status, note, now, body.status, reviewId).run();
  return kojoJson("ok", 200, { ok: true, id: reviewId, status: body.status });
}

async function handleKojoFeedback(request, env, url) {
  if (request.method === "OPTIONS") {
    return new Response(null, { status: 204, headers: kojoCorsHeaders() });
  }
  const path = url.pathname;

  // 管理接口：Bearer 令牌 + D1；缺 secret 回 503（不暴露其它面）。
  if (path === "/kojo/feedback/admin/pending" && request.method === "GET") {
    if (!env.KOJO_DB) return kojoJson("feedback_unavailable", 503);
    const auth = kojoAdminAuthorized(request, env);
    if (!auth.configured) return kojoJson("admin_not_configured", 503);
    if (!auth.ok) return kojoJson("unauthorized", 401);
    try {
      return await handleKojoAdminPending(env, env.KOJO_DB, url);
    } catch (err) {
      kojoLog("admin_pending_failed", 500);
      return kojoJson("feedback_unavailable", 500);
    }
  }
  const adminStatus = path.match(/^\/kojo\/feedback\/admin\/reviews\/([^/]+)\/status$/);
  if (adminStatus && request.method === "POST") {
    if (!env.KOJO_DB) return kojoJson("feedback_unavailable", 503);
    const auth = kojoAdminAuthorized(request, env);
    if (!auth.configured) return kojoJson("admin_not_configured", 503);
    if (!auth.ok) return kojoJson("unauthorized", 401);
    const parsed = await readKojoJson(request);
    if (parsed.error) return kojoJson(parsed.error, parsed.error === "body_too_large" ? 413 : 400);
    try {
      return await handleKojoAdminStatus(env, env.KOJO_DB, adminStatus[1], parsed.value);
    } catch (err) {
      kojoLog("admin_status_failed", 500);
      return kojoJson("feedback_unavailable", 500);
    }
  }

  // 公开写接口：只接受 PUT/POST，且必须有 D1 与 HMAC 盐。
  if (request.method !== "PUT" && request.method !== "POST") {
    return kojoJson("method_not_allowed", 405);
  }
  if (!env.KOJO_DB) return kojoJson("feedback_unavailable", 503);
  if (!env.KOJO_ID_SALT) return kojoJson("feedback_not_configured", 503);
  const db = env.KOJO_DB;
  const enabled = await kojoWritesEnabled(env, db);
  if (!enabled) return kojoJson("feedback_disabled", 503);

  const parsed = await readKojoJson(request);
  if (parsed.error) return kojoJson(parsed.error, parsed.error === "body_too_large" ? 413 : 400);
  const body = parsed.value;
  if (body.schemaVersion !== KOJO_FEEDBACK_SCHEMA_VERSION) return kojoJson("bad_schema", 400);
  if (typeof body.installId !== "string" || !KOJO_INSTALL_ID_RE.test(body.installId)) {
    return kojoJson("bad_install_id", 400);
  }
  const userKey = await kojoUserKey(env.KOJO_ID_SALT, body.installId);

  try {
    if (path === "/kojo/feedback/tags" && request.method === "PUT") {
      return await handleKojoTags(request, env, db, userKey, body);
    }
    if (path === "/kojo/feedback/reviews" && request.method === "POST") {
      return await handleKojoReviewCreate(request, env, db, userKey, body);
    }
    const editMatch = path.match(/^\/kojo\/feedback\/reviews\/([^/]+)\/edit$/);
    if (editMatch && request.method === "POST") {
      return await handleKojoReviewEdit(request, env, db, userKey, editMatch[1], body);
    }
    const deleteMatch = path.match(/^\/kojo\/feedback\/reviews\/([^/]+)\/delete$/);
    if (deleteMatch && request.method === "POST") {
      return await handleKojoReviewDelete(request, env, db, userKey, deleteMatch[1]);
    }
    const reportMatch = path.match(/^\/kojo\/feedback\/reviews\/([^/]+)\/report$/);
    if (reportMatch && request.method === "POST") {
      return await handleKojoReviewReport(request, env, db, userKey, reportMatch[1], body);
    }
    return kojoJson("not_found", 404);
  } catch (_) {
    // 细节只进日志：固定 code 与状态，不记 err.message（D1 错误可能含绑定参数），更不含 body/installId。
    kojoLog("write_failed", 500);
    return kojoJson("feedback_unavailable", 500);
  }
}

/**
 * Cron 聚合快照（P9-2，DESIGN.md §22.4/§22.5）：只读 tag_counts 与 published 评价（走索引），
 * 拼装后先校验 schema 与 512KB 硬上限，再一次 R2 PUT 原子覆盖；失败保留旧对象、不静默截断。
 * 开关关闭时仍构建并发布 enabled:false 快照（客户端据此隐藏投稿入口），写接口继续 503、管理面不受影响。
 * 乱序保护：PUT 前读旧对象 generatedAt，旧快照更新（重叠/重试）时跳过，避免后写覆盖新快照。
 */
async function buildKojoFeedbackSnapshot(env) {
  const db = env.KOJO_DB;
  if (!db) return { ok: false, reason: "no_db" };
  let metaDisabled = false;
  try {
    const metaRow = await db.prepare("SELECT value FROM meta WHERE key = ?").bind("enabled").first();
    metaDisabled = !!(metaRow && metaRow.value === "false");
  } catch (_) {
    // meta 表缺失不阻断空库构建。
  }
  const enabled = env.KOJO_FEEDBACK_ENABLED !== "false" && !metaDisabled;

  const tagRows = await db.prepare("SELECT target_key, tag_id, n FROM tag_counts WHERE n > 0").all();
  const totalRows = await db.prepare(
    "SELECT target_key, COUNT(*) AS n FROM reviews WHERE status = 'published' GROUP BY target_key",
  ).all();
  // 窗口函数每目标取最新 5 条；测试桩不支持窗口函数时返回全部 published，JS 侧再 slice 兜底。
  const reviewRows = await db.prepare(
    `SELECT id, target_key, body, created_at FROM (
       SELECT id, target_key, body, created_at,
         ROW_NUMBER() OVER (PARTITION BY target_key ORDER BY created_at DESC, id DESC) AS rn
       FROM reviews WHERE status = 'published'
     ) WHERE rn <= 5`,
  ).all();

  const targets = {};
  const ensureTarget = (key) => {
    if (!targets[key]) targets[key] = { tags: [], reviewTotal: 0, reviews: [] };
    return targets[key];
  };
  for (const row of tagRows.results || []) {
    ensureTarget(row.target_key).tags.push({ id: row.tag_id, n: Number(row.n) || 0 });
  }
  for (const row of totalRows.results || []) {
    ensureTarget(row.target_key).reviewTotal = Number(row.n) || 0;
  }
  const reviewsByTarget = new Map();
  for (const row of reviewRows.results || []) {
    if (!reviewsByTarget.has(row.target_key)) reviewsByTarget.set(row.target_key, []);
    const list = reviewsByTarget.get(row.target_key);
    if (list.length < 5) {
      list.push({ id: row.id, body: row.body, createdAt: Number(row.created_at) });
    }
  }
  for (const [key, reviews] of reviewsByTarget) {
    ensureTarget(key).reviews = reviews;
  }
  for (const target of Object.values(targets)) {
    target.tags.sort((a, b) => b.n - a.n || a.id.localeCompare(b.id));
  }

  const snapshot = {
    schemaVersion: KOJO_FEEDBACK_SCHEMA_VERSION,
    vocabVersion: KOJO_FEEDBACK_VOCAB_VERSION,
    generatedAt: new Date().toISOString(),
    enabled,
    targets,
  };
  const bytes = new TextEncoder().encode(JSON.stringify(snapshot)).length;
  const maxBytes = Number(env.KOJO_MAX_SNAPSHOT_BYTES) || KOJO_MAX_SNAPSHOT_BYTES;
  if (bytes > maxBytes) {
    // 超限：不 PUT，旧 R2 对象原样保留；不静默截断评价。
    console.error(`[kojo-feedback] snapshot too large: ${bytes} > ${maxBytes}; previous object kept`);
    return { ok: false, reason: "too_large", bytes, maxBytes };
  }
  // 乱序/重叠保护：旧对象 generatedAt 不早于本次构建则跳过（ISO UTC 字符串字典序即时间序）。
  try {
    const existing = await env.BUCKET.get(KOJO_SNAPSHOT_KEY);
    if (existing) {
      const old = JSON.parse(await existing.text());
      if (old && typeof old.generatedAt === "string" && old.generatedAt >= snapshot.generatedAt) {
        return { ok: true, skipped: "stale", bytes, targets: Object.keys(targets).length, enabled };
      }
    }
  } catch (_) {
    // 旧对象缺失/损坏/读取失败：不阻断本次覆盖。
  }
  await env.BUCKET.put(KOJO_SNAPSHOT_KEY, JSON.stringify(snapshot), {
    httpMetadata: { contentType: "application/json; charset=utf-8" },
  });
  return { ok: true, bytes, targets: Object.keys(targets).length, enabled };
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (url.pathname.startsWith(CONTENT_PREFIX)) {
      return handleContent(request, env, url);
    }
    if (url.pathname === "/kojo/feedback" || url.pathname.startsWith("/kojo/feedback/")) {
      return handleKojoFeedback(request, env, url);
    }
    return contentJson({ error: "not found" }, 404);
  },

  // Cron Trigger（wrangler.toml [triggers] crons = ["*/15 * * * *"]）：
  // 聚合 D1 标签计数与 published 评价到 R2 kojo/feedback.v1.json；失败保留旧对象。
  async scheduled(event, env, ctx) {
    try {
      const result = await buildKojoFeedbackSnapshot(env);
      if (result.ok) {
        console.log(`[kojo-feedback] snapshot ${result.skipped ? `skipped(${result.skipped})` : "built"}: ${result.bytes} B, ${result.targets} targets, enabled=${result.enabled}`);
      } else {
        console.warn(`[kojo-feedback] snapshot skipped: ${result.reason}`);
      }
    } catch (err) {
      console.error(`[kojo-feedback] scheduled failed: ${err && err.message ? err.message : "unknown"}`);
    }
  },
};
