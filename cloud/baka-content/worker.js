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
  const isHead = request.method === "HEAD";
  let obj;
  try {
    // HEAD 用 head() 元数据查询，不为只读响应头拉取整对象 body。
    obj = isHead ? await env.BUCKET.head(key) : await env.BUCKET.get(key);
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
  } else if (key.startsWith("kojo/")) {
    // 词表/目录更新以天计；让客户端与中间缓存复用 5 分钟，省掉重复回源 R2。
    headers["Cache-Control"] = "public, max-age=300";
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
  return new Response(isHead ? null : obj.body, { status: 200, headers });
}

export const KOJO_FEEDBACK_SCHEMA = {
  schemaVersion: 1,
  vocabVersion: 3,
  categories: [
    {
      id: "kojo", label: "口上",
      tags: [
        { id: "pure_love", label: "纯爱", group: "核心题材", mode: "multi" },
        { id: "ntr", label: "NTR", group: "核心题材", mode: "multi" },
        { id: "harem", label: "后宫", group: "核心题材", mode: "multi" },
        { id: "daily", label: "日常", group: "核心题材", mode: "multi" },
        { id: "story", label: "剧情", group: "核心题材", mode: "multi" },
        { id: "gameplay_expansion", label: "玩法扩展", group: "核心题材", mode: "multi" },
        { id: "other", label: "其他", group: "核心题材", mode: "multi" },
        { id: "k_yuri", label: "百合", group: "核心题材", mode: "multi" },
        { id: "k_bl", label: "耽美", group: "核心题材", mode: "multi" },
        { id: "k_reverse_harem", label: "逆后宫", group: "核心题材", mode: "multi" },
        { id: "k_crossdress", label: "伪娘", group: "核心题材", mode: "multi" },
        { id: "k_dress_up", label: "女装", group: "核心题材", mode: "multi" },
        { id: "k_gender_bender", label: "性转", group: "核心题材", mode: "multi" },
        { id: "k_immoral", label: "背德", group: "核心题材", mode: "multi" },
        { id: "k_love_triangle", label: "三角关系", group: "核心题材", mode: "multi" },
        { id: "k_romcom", label: "恋爱喜剧", group: "核心题材", mode: "multi" },
        { id: "k_youth", label: "青春", group: "核心题材", mode: "multi" },
        { id: "k_ensemble", label: "群像", group: "核心题材", mode: "multi" },
        { id: "k_episodic", label: "单元剧", group: "核心题材", mode: "multi" },
        { id: "k_comedy", label: "搞笑", group: "核心题材", mode: "multi" },
        { id: "k_healing", label: "治愈", group: "核心题材", mode: "multi" },
        { id: "k_depressing", label: "致郁", group: "核心题材", mode: "multi" },
        { id: "k_tragedy", label: "悲剧", group: "核心题材", mode: "multi" },
        { id: "k_sweet", label: "甜蜜", group: "核心题材", mode: "multi" },
        { id: "k_dark", label: "黑暗", group: "核心题材", mode: "multi" },
        { id: "k_wholesome", label: "温馨", group: "核心题材", mode: "multi" },
        { id: "k_tsundere", label: "傲娇", group: "性格特质", mode: "multi" },
        { id: "k_yandere", label: "病娇", group: "性格特质", mode: "multi" },
        { id: "k_haraguro", label: "腹黑", group: "性格特质", mode: "multi" },
        { id: "k_airhead", label: "天然呆", group: "性格特质", mode: "multi" },
        { id: "k_kuudere", label: "三无", group: "性格特质", mode: "multi" },
        { id: "k_genki", label: "元气", group: "性格特质", mode: "multi" },
        { id: "k_gentle", label: "温柔", group: "性格特质", mode: "multi" },
        { id: "k_strong", label: "强气", group: "性格特质", mode: "multi" },
        { id: "k_shy", label: "害羞", group: "性格特质", mode: "multi" },
        { id: "k_sharp_tongue", label: "毒舌", group: "性格特质", mode: "multi" },
        { id: "k_lazy", label: "懒散", group: "性格特质", mode: "multi" },
        { id: "k_cool", label: "高冷", group: "性格特质", mode: "multi" },
        { id: "k_innocent", label: "纯情", group: "性格特质", mode: "multi" },
        { id: "k_devoted", label: "专一", group: "性格特质", mode: "multi" },
        { id: "k_little_devil", label: "小恶魔", group: "性格特质", mode: "multi" },
        { id: "k_loyal", label: "忠犬", group: "性格特质", mode: "multi" },
        { id: "k_infatuated", label: "痴情", group: "性格特质", mode: "multi" },
        { id: "k_calm", label: "冷静", group: "性格特质", mode: "multi" },
        { id: "k_hotblooded", label: "热血", group: "性格特质", mode: "multi" },
        { id: "k_pessimistic", label: "悲观", group: "性格特质", mode: "multi" },
        { id: "k_optimistic", label: "乐观", group: "性格特质", mode: "multi" },
        { id: "k_new_game_plus", label: "多周目", group: "玩法与系统", mode: "multi" },
        { id: "k_multi_ending", label: "多结局", group: "玩法与系统", mode: "multi" },
        { id: "k_route_branch", label: "路线分支", group: "玩法与系统", mode: "multi" },
        { id: "k_affection", label: "好感度", group: "玩法与系统", mode: "multi" },
        { id: "k_dialogue_choice", label: "对话选项", group: "玩法与系统", mode: "multi" },
        { id: "k_raising", label: "养成", group: "玩法与系统", mode: "multi" },
        { id: "k_sim_management", label: "模拟经营", group: "玩法与系统", mode: "multi" },
        { id: "k_strategy", label: "策略", group: "玩法与系统", mode: "multi" },
        { id: "k_exploration", label: "探索", group: "玩法与系统", mode: "multi" },
        { id: "k_puzzle", label: "解谜", group: "玩法与系统", mode: "multi" },
        { id: "k_collection", label: "收集", group: "玩法与系统", mode: "multi" },
        { id: "k_time_management", label: "时间管理", group: "玩法与系统", mode: "multi" },
        { id: "k_resource_management", label: "资源管理", group: "玩法与系统", mode: "multi" },
        { id: "k_random_event", label: "随机事件", group: "玩法与系统", mode: "multi" },
        { id: "k_part_time", label: "打工", group: "玩法与系统", mode: "multi" },
        { id: "k_dress_system", label: "换装", group: "玩法与系统", mode: "multi" },
        { id: "k_sprite_variation", label: "立绘差分", group: "玩法与系统", mode: "multi" },
        { id: "k_live2d", label: "动态立绘", group: "玩法与系统", mode: "multi" },
        { id: "k_full_voice", label: "全语音", group: "玩法与系统", mode: "multi" },
        { id: "k_voice", label: "配音", group: "玩法与系统", mode: "multi" },
        { id: "k_dynamic_cg", label: "动态CG", group: "玩法与系统", mode: "multi" },
        { id: "k_recollection", label: "回想模式", group: "玩法与系统", mode: "multi" },
        { id: "k_achievement", label: "成就系统", group: "玩法与系统", mode: "multi" },
        { id: "k_free_route", label: "自由攻略", group: "玩法与系统", mode: "multi" },
        { id: "k_sandbox", label: "沙盒", group: "玩法与系统", mode: "multi" },
        { id: "k_roguelike", label: "肉鸽", group: "玩法与系统", mode: "multi" },
        { id: "k_turn_based", label: "回合制", group: "玩法与系统", mode: "multi" },
        { id: "k_real_time", label: "即时战斗", group: "玩法与系统", mode: "multi" },
        { id: "k_love_sim", label: "恋爱模拟", group: "玩法与系统", mode: "multi" },
        { id: "k_slg", label: "SLG", group: "玩法与系统", mode: "multi" },
        { id: "k_rpg", label: "RPG", group: "玩法与系统", mode: "multi" },
        { id: "k_adv", label: "ADV", group: "玩法与系统", mode: "multi" },
        { id: "k_dungeon", label: "迷宫探索", group: "玩法与系统", mode: "multi" },
        { id: "k_short", label: "短篇", group: "节奏与篇幅", mode: "multi" },
        { id: "k_medium", label: "中篇", group: "节奏与篇幅", mode: "multi" },
        { id: "k_long", label: "长篇", group: "节奏与篇幅", mode: "multi" },
        { id: "k_slow_burn", label: "慢热", group: "节奏与篇幅", mode: "multi" },
        { id: "k_fast_paced", label: "快节奏", group: "节奏与篇幅", mode: "multi" },
        { id: "k_single_line", label: "单线", group: "节奏与篇幅", mode: "multi" },
        { id: "k_multi_line", label: "多线", group: "节奏与篇幅", mode: "multi" },
        { id: "k_completed", label: "完结", group: "节奏与篇幅", mode: "multi" },
        { id: "k_all_ages", label: "全年龄", group: "节奏与篇幅", mode: "multi" },
        { id: "k_adult", label: "成人向", group: "节奏与篇幅", mode: "multi" },
        { id: "k_story_heavy", label: "重剧情", group: "节奏与篇幅", mode: "multi" },
        { id: "k_gameplay_heavy", label: "重玩法", group: "节奏与篇幅", mode: "multi" },
        { id: "k_light_story", label: "轻剧情", group: "节奏与篇幅", mode: "multi" },
        { id: "k_heavy_lore", label: "重设定", group: "节奏与篇幅", mode: "multi" },
        { id: "k_open_ending", label: "开放结局", group: "节奏与篇幅", mode: "multi" },
        { id: "k_true_ending", label: "真结局", group: "节奏与篇幅", mode: "multi" },
        { id: "k_hidden_ending", label: "隐藏结局", group: "节奏与篇幅", mode: "multi" },
        { id: "k_heartwarming", label: "暖心", group: "氛围与演出", mode: "multi" },
        { id: "k_heartache", label: "虐心", group: "氛围与演出", mode: "multi" },
        { id: "k_heavy", label: "沉重", group: "氛围与演出", mode: "multi" },
        { id: "k_wacky", label: "无厘头", group: "氛围与演出", mode: "multi" },
        { id: "k_tearjerker", label: "催泪", group: "氛围与演出", mode: "multi" },
        { id: "k_oppressive", label: "压抑", group: "氛围与演出", mode: "multi" },
        { id: "k_relaxed", label: "轻松", group: "氛围与演出", mode: "multi" },
        { id: "k_plot_twist", label: "反转", group: "氛围与演出", mode: "multi" },
        { id: "k_foreshadowing", label: "伏笔", group: "氛围与演出", mode: "multi" },
        { id: "k_romantic", label: "恋爱氛围", group: "氛围与演出", mode: "multi" },
        { id: "k_immersive", label: "沉浸感", group: "氛围与演出", mode: "multi" },
        { id: "k_atmospheric", label: "氛围感", group: "氛围与演出", mode: "multi" },
        { id: "k_good_art", label: "立绘精美", group: "质量与体验", mode: "multi" },
        { id: "k_rich_cg", label: "CG丰富", group: "质量与体验", mode: "multi" },
        { id: "k_good_music", label: "音乐出色", group: "质量与体验", mode: "multi" },
        { id: "k_good_writing", label: "剧本优秀", group: "质量与体验", mode: "multi" },
        { id: "k_good_translation", label: "汉化完整", group: "质量与体验", mode: "multi" },
        { id: "k_rich_voice", label: "语音丰富", group: "质量与体验", mode: "multi" },
        { id: "k_smooth_ui", label: "界面流畅", group: "质量与体验", mode: "multi" },
        { id: "k_optimized", label: "优化良好", group: "质量与体验", mode: "multi" },
        { id: "k_content_rich", label: "内容量大", group: "质量与体验", mode: "multi" },
        { id: "k_frequent_update", label: "更新频繁", group: "质量与体验", mode: "multi" },
        { id: "k_dedicated_author", label: "作者用心", group: "质量与体验", mode: "multi" },
        { id: "k_stable_release", label: "完结稳定", group: "质量与体验", mode: "multi" },
      ],
    },
    {
      id: "patch", label: "补丁",
      tags: [
        { id: "patch_content", label: "内容扩展", group: "补丁类型", mode: "multi" },
        { id: "patch_story_add", label: "剧情增补", group: "补丁类型", mode: "multi" },
        { id: "patch_char_add", label: "角色追加", group: "补丁类型", mode: "multi" },
        { id: "patch_cg_add", label: "新CG", group: "补丁类型", mode: "multi" },
        { id: "patch_voice_add", label: "新语音", group: "补丁类型", mode: "multi" },
        { id: "patch_gameplay", label: "玩法扩展", group: "补丁类型", mode: "multi" },
        { id: "patch_balance", label: "平衡调整", group: "补丁类型", mode: "multi" },
        { id: "patch_numbers", label: "数值修改", group: "补丁类型", mode: "multi" },
        { id: "patch_difficulty", label: "难度调整", group: "补丁类型", mode: "multi" },
        { id: "patch_bugfix", label: "修复BUG", group: "补丁类型", mode: "multi" },
        { id: "patch_perf", label: "性能优化", group: "补丁类型", mode: "multi" },
        { id: "patch_compat_fix", label: "兼容修复", group: "补丁类型", mode: "multi" },
        { id: "patch_translation", label: "汉化补丁", group: "补丁类型", mode: "multi" },
        { id: "patch_translation_fix", label: "翻译修正", group: "补丁类型", mode: "multi" },
        { id: "patch_font_fix", label: "字体修复", group: "补丁类型", mode: "multi" },
        { id: "patch_runtime", label: "运行库", group: "补丁类型", mode: "multi" },
        { id: "patch_ui", label: "界面优化", group: "补丁类型", mode: "multi" },
        { id: "patch_sprite_replace", label: "立绘替换", group: "补丁类型", mode: "multi" },
        { id: "patch_music_replace", label: "音乐替换", group: "补丁类型", mode: "multi" },
        { id: "patch_cheat", label: "作弊功能", group: "补丁类型", mode: "multi" },
        { id: "patch_save_edit", label: "存档修改", group: "补丁类型", mode: "multi" },
        { id: "patch_unlock", label: "解锁内容", group: "补丁类型", mode: "multi" },
        { id: "recommend", label: "推荐", group: "质量与兼容", mode: "multi" },
        { id: "easy_to_use", label: "好用", group: "质量与兼容", mode: "multi" },
        { id: "stable", label: "稳定", group: "稳定性", mode: "single" },
        { id: "buggy", label: "BUG多", group: "稳定性", mode: "single" },
        { id: "compatible", label: "兼容性好", group: "质量与兼容", mode: "multi" },
        { id: "patch_easy_install", label: "安装简单", group: "质量与兼容", mode: "multi" },
        { id: "patch_hard_install", label: "安装复杂", group: "质量与兼容", mode: "multi" },
        { id: "patch_clear_docs", label: "说明清晰", group: "质量与兼容", mode: "multi" },
        { id: "patch_updated", label: "更新及时", group: "质量与兼容", mode: "multi" },
        { id: "patch_for_snake", label: "适配蛇版", group: "适配范围", mode: "multi" },
        { id: "patch_for_original", label: "适配原版", group: "适配范围", mode: "multi" },
        { id: "patch_for_both", label: "蛇版原版通用", group: "适配范围", mode: "multi" },
        { id: "patch_save_compatible", label: "存档兼容", group: "质量与兼容", mode: "multi" },
        { id: "patch_new_game_required", label: "需要新开档", group: "质量与兼容", mode: "multi" },
        { id: "patch_uninstallable", label: "可卸载", group: "质量与兼容", mode: "multi" },
        { id: "patch_low_usage", label: "资源占用低", group: "质量与兼容", mode: "multi" },
        { id: "patch_faster_load", label: "加载更快", group: "质量与兼容", mode: "multi" },
        { id: "patch_good_translation", label: "翻译质量高", group: "质量与兼容", mode: "multi" },
        { id: "patch_stiff_translation", label: "翻译生硬", group: "质量与兼容", mode: "multi" },
        { id: "patch_manual_setup", label: "需要手动配置", group: "质量与兼容", mode: "multi" },
        { id: "patch_highly_recommend", label: "强烈推荐", group: "体验反馈", mode: "multi" },
        { id: "patch_worth_try", label: "值得一试", group: "体验反馈", mode: "multi" },
        { id: "patch_spoiler", label: "含剧透", group: "体验反馈", mode: "multi" },
        { id: "patch_breaks_balance", label: "破坏平衡", group: "体验反馈", mode: "multi" },
        { id: "patch_alters_original", label: "改动原版", group: "体验反馈", mode: "multi" },
        { id: "patch_big_change", label: "改动较大", group: "体验反馈", mode: "multi" },
        { id: "patch_conservative", label: "改动克制", group: "体验反馈", mode: "multi" },
        { id: "patch_install_failed", label: "安装失败", group: "体验反馈", mode: "multi" },
      ],
    },
    {
      id: "link", label: "链接",
      tags: [
        { id: "valid", label: "有效", group: "链接状态", mode: "single" },
        { id: "dead", label: "已失效", group: "链接状态", mode: "single" },
      ],
    },
  ],
  targets: [
    { id: "kojo", category: "kojo", prefix: "kojo:" },
    { id: "patch", category: "patch", prefix: "patch:" },
    { id: "link", category: "link", prefix: "link:" },
  ],
};
const KOJO_FEEDBACK_VOCAB_VERSION = KOJO_FEEDBACK_SCHEMA.vocabVersion;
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
// 目录白名单：只允许公开目录里真实存在的 targetKey 落库，凭空 target 会把 tag_votes/tag_counts 撑爆。
// R2 目录在 isolate 内缓存 10 分钟；读不到目录时放行（不因存储抖动阻断投稿），由下面的全局预算兜底。
const KOJO_CATALOG_KEY = "kojo/kojo-catalog.v1.json";
const KOJO_TARGET_CACHE_MS = 10 * 60 * 1000;
const KOJO_CATALOG_MAX_BYTES = 4 * 1024 * 1024;
// 全局写预算：匿名 installId 由客户端随意生成，per-user 限流挡不住换身份刷写；
// 全局分钟/日两层把总成本封顶（D1 免费额度按行写计费）。IP 级防护按 DESIGN.md 交给 Cloudflare 边缘，不落 D1。
const KOJO_WRITE_GLOBAL_PER_MINUTE = 120;
const KOJO_WRITE_GLOBAL_PER_DAY = 5000;
const KOJO_GUARD_COOLDOWN_MS = 30 * 1000;
const KOJO_WRITE_FLAG_TTL_MS = 5 * 1000;

// isolate 级缓存与熔断位：只省热路径的 D1/R2 往返，不落盘。
let kojoTargetCache = { at: 0, keys: null };
let kojoGuardBlockedUntil = 0;
let kojoWriteFlag = { at: 0, enabled: true };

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

function kojoNumberLimit(env, name, fallback) {
  const value = Number(env && env[name]);
  return Number.isFinite(value) && value > 0 ? Math.floor(value) : fallback;
}

/**
 * 目录 targetKey 白名单（R2 `kojo/kojo-catalog.v1.json`，isolate 缓存 10 分钟）。
 * 返回 null 表示目录不可读：调用方放行并依赖全局预算，不把存储抖动变成"投稿全挂"。
 */
async function kojoCatalogTargets(env) {
  const now = Date.now();
  // 旧缓存只对同一个桶有效：换绑定的环境不能读到别人的目录。
  const stale = kojoTargetCache.bucket === env.BUCKET ? kojoTargetCache.keys : null;
  if (stale && now - kojoTargetCache.at < KOJO_TARGET_CACHE_MS) return stale;
  try {
    const obj = await env.BUCKET.get(KOJO_CATALOG_KEY);
    if (!obj) return stale;
    if (Number(obj.size) > KOJO_CATALOG_MAX_BYTES) return stale;
    const parsed = JSON.parse(await obj.text());
    const keys = new Set();
    for (const res of Array.isArray(parsed.resources) ? parsed.resources : []) {
      if (typeof res.id !== "string" || !parseKojoTarget(res.id)) continue;
      if (parseKojoTarget(res.id).kind !== "resource") continue;
      keys.add(res.id);
      for (const link of Array.isArray(res.links) ? res.links : []) {
        if (typeof link.linkId === "string" && /^l[0-9a-f]{12}$/.test(link.linkId)) {
          keys.add(`link:${res.id}:${link.linkId}`);
        }
      }
    }
    if (keys.size === 0) return stale;
    kojoTargetCache = { at: now, bucket: env.BUCKET, keys };
    return keys;
  } catch (_) {
    return stale;
  }
}

async function kojoTargetKnown(env, targetKey) {
  const keys = await kojoCatalogTargets(env);
  return keys ? keys.has(targetKey) : true;
}

function kojoWindowMinute(now = new Date()) {
  return `m:${now.toISOString().slice(0, 16)}`;
}

function kojoWindowDay(now = new Date()) {
  return `d:${now.toISOString().slice(0, 10)}`;
}

function kojoGuardRetryAfter(windowKey) {
  const now = Date.now();
  if (windowKey.startsWith("d:")) {
    const today = new Date(now);
    const midnight = Date.UTC(today.getUTCFullYear(), today.getUTCMonth(), today.getUTCDate() + 1);
    return Math.max(1, Math.ceil((midnight - now) / 1000));
  }
  return Math.max(1, 60 - new Date(now).getUTCSeconds());
}

/** 读-判-写：超限路径不产生 D1 写，攻击打不进写额度；并发下允许小幅超出（预算本身是软熔断）。 */
async function kojoGuardAllows(db, bucketKey, windowKey, limit) {
  const row = await db.prepare(
    "SELECT count FROM kojo_guard_windows WHERE bucket_key = ? AND window_key = ?",
  ).bind(bucketKey, windowKey).first();
  if ((Number(row && row.count) || 0) >= limit) return false;
  await db.prepare(
    `INSERT INTO kojo_guard_windows(bucket_key, window_key, count, updated_at) VALUES(?,?,1,?)
     ON CONFLICT(bucket_key, window_key) DO UPDATE SET
       count = kojo_guard_windows.count + 1, updated_at = excluded.updated_at`,
  ).bind(bucketKey, windowKey, Date.now()).run();
  return true;
}

/** 写预算：全局分钟 → 全局日。任一超限即拒，并给出对应重试时刻。
 * 只按全局维度计数（DESIGN.md §22.4：不把 IP 写进 D1，IP 级防护交给 Cloudflare 边缘/WAF）；
 * 匿名 installId 可被随意生成，per-user 限流挡不住换身份刷写，全局两层是成本兜底。
 * 日预算超限回 503：此时不是"太快"，而是当天 D1 写额度接近见底，继续放行只会把库写坏。
 */
async function kojoWriteBudget(request, db, env) {
  const now = Date.now();
  const cooldown = Number(env && env.KOJO_GUARD_COOLDOWN_MS);
  const blockedFor = Number.isFinite(cooldown) && cooldown >= 0 ? cooldown : KOJO_GUARD_COOLDOWN_MS;
  if (now < kojoGuardBlockedUntil) {
    return {
      code: "rate_limited",
      status: 429,
      retryAfter: Math.max(1, Math.ceil((kojoGuardBlockedUntil - now) / 1000)),
    };
  }
  const minute = kojoWindowMinute();
  const day = kojoWindowDay();
  const globalMinute = kojoNumberLimit(env, "KOJO_WRITE_GLOBAL_PER_MINUTE", KOJO_WRITE_GLOBAL_PER_MINUTE);
  if (!(await kojoGuardAllows(db, "all", minute, globalMinute))) {
    kojoGuardBlockedUntil = now + blockedFor;
    return { code: "rate_limited", status: 429, retryAfter: kojoGuardRetryAfter(minute) };
  }
  const globalDay = kojoNumberLimit(env, "KOJO_WRITE_GLOBAL_PER_DAY", KOJO_WRITE_GLOBAL_PER_DAY);
  if (!(await kojoGuardAllows(db, "all", day, globalDay))) {
    kojoGuardBlockedUntil = now + blockedFor;
    return { code: "feedback_unavailable", status: 503, retryAfter: kojoGuardRetryAfter(day) };
  }
  return null;
}

async function readKojoJson(request) {
  const contentType = request.headers.get("content-type") || "";
  if (!contentType.includes("application/json")) return { error: "bad_content_type" };
  const declared = Number(request.headers.get("content-length") || 0);
  if (declared > KOJO_MAX_BODY_BYTES) return { error: "body_too_large" };
  // 没有 content-length（chunked）时不能 request.text() 一把读完：大包会先占满内存再被判超限。
  // 这里按块限长读，超限立刻断开并回 413。
  let raw;
  if (!request.body) {
    raw = "";
  } else {
    const reader = request.body.getReader();
    const chunks = [];
    let total = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.byteLength;
      if (total > KOJO_MAX_BODY_BYTES) {
        try {
          await reader.cancel();
        } catch (_) {
          // 取消失败也不影响本次判定。
        }
        return { error: "body_too_large" };
      }
      chunks.push(value);
    }
    const merged = new Uint8Array(total);
    let offset = 0;
    for (const chunk of chunks) {
      merged.set(chunk, offset);
      offset += chunk.byteLength;
    }
    raw = new TextDecoder().decode(merged);
  }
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

/** 开关：Worker 变量 KOJO_FEEDBACK_ENABLED=false 或 meta.enabled=false 时关闭公开写入口。
 *  开启态缓存 5s（每写省一次 D1 读）；关闭态不缓存。紧急止血优先用 Worker 变量（即时）。 */
async function kojoWritesEnabled(env, db) {
  if (env.KOJO_FEEDBACK_ENABLED === "false") return false;
  const now = Date.now();
  if (kojoWriteFlag.enabled && now - kojoWriteFlag.at < KOJO_WRITE_FLAG_TTL_MS) return true;
  let enabled = true;
  try {
    const row = await db.prepare("SELECT value FROM meta WHERE key = ?").bind("enabled").first();
    if (row && row.value === "false") enabled = false;
  } catch (_) {
    // meta 表尚未迁移时不阻断：后续写操作会因缺表如实失败。
  }
  kojoWriteFlag = enabled ? { at: now, enabled: true } : { at: 0, enabled: false };
  return enabled;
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
  // 目录里没有的 target 不落库：否则任意数字 id 都能堆 tag_votes / tag_counts。
  if (!(await kojoTargetKnown(env, body.targetKey))) return kojoJson("target_invalid", 400);
  const rate = await checkKojoTagRate(db, userKey);
  if (rate.limited) {
    return kojoJson("rate_limited", 429, { retryAfter: rate.retryAfter });
  }
  const tagIds = checked.tagIds;
  const now = Date.now();
  // 单 batch 事务（D1 batch 原子提交）：
  // 1) 清空该用户在本 target 的旧票；2) 写入整组新票（INSERT OR IGNORE 幂等）；
  // 3) 以 tag_votes 为唯一真相重算计数——只写"当前有票"的标签行，零票行删除。
  // 旧实现 `DELETE FROM tag_counts WHERE target_key = ?` 会按词表规模放大行写（171 行/次），
  // 这里把范围收紧到有票标签，行写只跟真实被选标签数走；并发请求也仍以票为准，不会双增双减。
  const batch = [
    db.prepare("DELETE FROM tag_votes WHERE user_key = ? AND target_key = ?")
      .bind(userKey, body.targetKey),
  ];
  for (const id of tagIds) {
    batch.push(db.prepare(
      "INSERT OR IGNORE INTO tag_votes(user_key, target_key, tag_id, updated_at) VALUES(?,?,?,?)",
    ).bind(userKey, body.targetKey, id, now));
  }
  batch.push(db.prepare(
    `DELETE FROM tag_counts WHERE target_key = ?
       AND tag_id NOT IN (SELECT tag_id FROM tag_votes WHERE target_key = ?)`,
  ).bind(body.targetKey, body.targetKey));
  batch.push(db.prepare(
    `INSERT INTO tag_counts(target_key, tag_id, n)
     SELECT target_key, tag_id, COUNT(*) FROM tag_votes WHERE target_key = ? GROUP BY target_key, tag_id
     ON CONFLICT(target_key, tag_id) DO UPDATE SET n = excluded.n`,
  ).bind(body.targetKey));
  await db.batch(batch);
  return kojoJson("ok", 200, { ok: true, targetKey: body.targetKey, tagIds });
}

async function handleKojoReviewCreate(request, env, db, userKey, body) {
  if (!parseKojoTarget(body.targetKey)) return kojoJson("target_invalid", 400);
  if (!(await kojoTargetKnown(env, body.targetKey))) return kojoJson("target_invalid", 400);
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

  // 预算放在身份解析之后、业务之前：换 installId 绕不过全局/单 IP 两层。
  // 先确认是已知写路由再扣预算，随机路径不能白吃全局写额度。
  const knownWriteRoute =
    (path === "/kojo/feedback/tags" && request.method === "PUT") ||
    (path === "/kojo/feedback/reviews" && request.method === "POST") ||
    (request.method === "POST" && /^\/kojo\/feedback\/reviews\/[^/]+\/(edit|delete|report)$/.test(path));
  if (!knownWriteRoute) return kojoJson("not_found", 404);
  // 目录外 target 在扣预算前就拒：否则伪造 target 的请求能白吃全局写额度（预算 DoS）。
  // 目录命中走 isolate 缓存，不产生 R2 往返。
  if (path === "/kojo/feedback/tags" || path === "/kojo/feedback/reviews") {
    const targetKey = typeof body.targetKey === "string" ? body.targetKey : "";
    if (!(await kojoTargetKnown(env, targetKey))) return kojoJson("target_invalid", 400);
  }
  const budget = await kojoWriteBudget(request, db, env);
  if (budget) return kojoJson(budget.code, budget.status, { retryAfter: budget.retryAfter });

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
 * 窗口表清理：tag_rate_windows 是"每身份每分钟一行"，不清理会单调增长；
 * rate_limits 是日窗口单行/身份，保留一周足够（更旧的窗口再也不会被命中）。
 */
async function pruneKojoWindows(db) {
  const now = Date.now();
  const dayAgo = now - 24 * 3600 * 1000;
  const weekAgo = now - 7 * 24 * 3600 * 1000;
  await db.batch([
    db.prepare("DELETE FROM tag_rate_windows WHERE updated_at < ?").bind(dayAgo),
    db.prepare("DELETE FROM kojo_guard_windows WHERE updated_at < ?").bind(dayAgo),
    db.prepare("DELETE FROM rate_limits WHERE last_action_at < ?").bind(weekAgo),
  ]);
}

/**
 * 词表下线清理：词表版本变化时才扫一次（平时零成本），删掉 tag_votes / tag_counts 里
 * 已不在词表的 tag_id。删除词条后服务端不再认识这些 id，历史票如果留着只会白占快照体积。
 */
async function pruneKojoStaleTags(db) {
  const version = String(KOJO_FEEDBACK_VOCAB_VERSION);
  const row = await db.prepare("SELECT value FROM meta WHERE key = ?").bind("tag_vocab_version").first();
  if (row && row.value === version) return { pruned: false };
  let deleted = 0;
  // 先读出现存 tag_id 再按 IN 分批删：NOT IN 分批会互相误删（前一批认为"其余"都要删）。
  for (const table of ["tag_votes", "tag_counts"]) {
    const rows = await db.prepare(`SELECT DISTINCT tag_id FROM ${table}`).all();
    const stale = (rows.results || [])
      .map((item) => item.tag_id)
      .filter((id) => typeof id === "string" && !KOJO_TAG_INDEX.has(id));
    // D1 单语句绑定参数上限 100：按 90 个一批。
    for (let i = 0; i < stale.length; i += 90) {
      const chunk = stale.slice(i, i + 90);
      const placeholders = chunk.map(() => "?").join(",");
      const result = await db.prepare(
        `DELETE FROM ${table} WHERE tag_id IN (${placeholders})`,
      ).bind(...chunk).run();
      deleted += Number(result && result.meta && result.meta.changes) || 0;
    }
  }
  await db.prepare(
    "INSERT INTO meta(key, value) VALUES('tag_vocab_version', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
  ).bind(version).run();
  return { pruned: true, deleted };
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

  // 发布前过滤：下线/未知 tag 与目录外 target 一律不进快照。
  // 前者防删词表后旧计数白占 512KB 预算，后者防伪造 target 把快照撑爆（构建失败=全员停更）。
  // 目录读不到时宁可本轮不发布：保留上一份干净快照，好过把未校验的 target 播出去。
  const catalog = await kojoCatalogTargets(env);
  if (!catalog) {
    console.warn("[kojo-feedback] catalog unavailable; snapshot skipped to keep last verified copy");
    return { ok: false, reason: "catalog_unavailable" };
  }
  const keepTarget = (key) => catalog.has(key);
  const targets = {};
  const ensureTarget = (key) => {
    if (!targets[key]) targets[key] = { tags: [], reviewTotal: 0, reviews: [] };
    return targets[key];
  };
  for (const row of tagRows.results || []) {
    if (!KOJO_TAG_INDEX.has(row.tag_id)) continue;
    if (!keepTarget(row.target_key)) continue;
    ensureTarget(row.target_key).tags.push({ id: row.tag_id, n: Number(row.n) || 0 });
  }
  for (const row of totalRows.results || []) {
    if (!keepTarget(row.target_key)) continue;
    ensureTarget(row.target_key).reviewTotal = Number(row.n) || 0;
  }
  const reviewsByTarget = new Map();
  for (const row of reviewRows.results || []) {
    if (!keepTarget(row.target_key)) continue;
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
    // 清理先行：窗口表/下线标签的残留不阻断快照构建，失败只记日志。
    if (env.KOJO_DB) {
      try {
        const pruned = await pruneKojoStaleTags(env.KOJO_DB);
        if (pruned.pruned) console.log(`[kojo-feedback] vocab pruned: ${pruned.deleted || 0} rows`);
      } catch (err) {
        console.error(`[kojo-feedback] vocab prune failed: ${err && err.message ? err.message : "unknown"}`);
      }
      try {
        await pruneKojoWindows(env.KOJO_DB);
      } catch (err) {
        console.error(`[kojo-feedback] window prune failed: ${err && err.message ? err.message : "unknown"}`);
      }
    }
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
