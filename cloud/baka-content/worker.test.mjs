/**
 * cloud/baka-content/worker.test.mjs：BaKa 内容 Worker 本地行为自证（node，不部署）。
 * 跑法：node cloud/baka-content/worker.test.mjs
 *
 * 覆盖：/updates/catalog/* 与 /updates/kojo/* 白名单/缓存头、口上标签与评价真实 SQLite D1、
 * 管理面鉴权与审核、Cron 快照写入 BUCKET 且只含 published。
 */
import { readFileSync, readdirSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import worker, { normalizeKojoReviewBody, KOJO_FEEDBACK_SCHEMA } from "./worker.js";

const SALT = "test-kojo-salt-0123456789abcdef";
const ADMIN = "test-admin-token-never-printed";
const INSTALL = "a".repeat(64);
// 迁移按文件名顺序全量执行：新增预算表/索引只加文件，不再改这里。
const MIGRATIONS_DIR = new URL("./migrations/", import.meta.url);
const MIGRATION = readdirSync(MIGRATIONS_DIR)
  .filter((name) => name.endsWith(".sql"))
  .sort()
  .map((name) => readFileSync(new URL(name, MIGRATIONS_DIR), "utf8"))
  .join("\n");

let checks = 0;
let last = "";
function expect(cond, label) {
  last = label;
  if (!cond) throw new Error(`baka-content.test 失败：${label}（已过 ${checks} 项，上一条 ${last}）`);
  checks += 1;
}

function makeD1() {
  const db = new DatabaseSync(":memory:");
  db.exec(MIGRATION);
  const prepare = (sql) => {
    const stmt = db.prepare(sql);
    let args = [];
    const api = {
      bind(...a) { args = a; return api; },
      async first() { return stmt.get(...args) ?? null; },
      async all() { return { results: stmt.all(...args) }; },
      async run() {
        const info = stmt.run(...args);
        return { success: true, meta: { changes: info.changes, last_row_id: info.lastInsertRowid } };
      },
    };
    return api;
  };
  return {
    _db: db,
    prepare,
    async batch(stmts) {
      db.exec("BEGIN");
      try {
        for (const s of stmts) await s.run();
        db.exec("COMMIT");
      } catch (e) {
        try { db.exec("ROLLBACK"); } catch { /* 已回滚 */ }
        throw e;
      }
    },
  };
}

// 默认目录：快照构建现在要求目录可读（读不到宁可停更一轮，也不发布未校验 target）。
const DEFAULT_CATALOG = JSON.stringify({
  schemaVersion: 1,
  resources: [
    { id: "kojo:9876351692", links: [{ linkId: "l0123456789ab" }] },
    { id: "kojo:1", links: [] },
    { id: "patch:55550000", links: [] },
  ],
});

function makeR2(initial = {}, { withCatalog = true } = {}) {
  const store = new Map();
  if (withCatalog && !("kojo/kojo-catalog.v1.json" in initial)) {
    initial = { ...initial, "kojo/kojo-catalog.v1.json": DEFAULT_CATALOG };
  }
  for (const [k, v] of Object.entries(initial)) {
    const body = typeof v === "string" ? v : JSON.stringify(v);
    store.set(k, { body, size: new TextEncoder().encode(body).length, httpMetadata: null });
  }
  const multiparts = new Map();
  let uploadSeq = 0;
  const asBytes = async (value) => {
    if (typeof value === "string") return new TextEncoder().encode(value);
    if (value instanceof Uint8Array) return value;
    return new Uint8Array(await new Response(value).arrayBuffer());
  };
  const uploadHandle = (key, uploadId) => {
    const rec = () => {
      const found = multiparts.get(uploadId);
      if (!found || found.key !== key) throw new Error("no such multipart upload");
      return found;
    };
    return {
      uploadId,
      async uploadPart(partNumber, value) {
        const bytes = await asBytes(value);
        rec().parts.set(partNumber, bytes);
        return { partNumber, etag: `etag-${partNumber}` };
      },
      async complete(list) {
        const found = rec();
        const parts = [...list].sort((a, b) => a.partNumber - b.partNumber);
        const chunks = parts.map((p) => {
          if (p.etag !== `etag-${p.partNumber}`) throw new Error("bad etag");
          const chunk = found.parts.get(p.partNumber);
          if (!chunk) throw new Error("missing part");
          return chunk;
        });
        const total = chunks.reduce((n, c) => n + c.length, 0);
        const out = new Uint8Array(total);
        let offset = 0;
        for (const chunk of chunks) { out.set(chunk, offset); offset += chunk.length; }
        store.set(key, {
          body: out,
          size: out.length,
          httpMetadata: found.options?.httpMetadata || null,
          httpEtag: '"mp-etag"',
        });
        multiparts.delete(uploadId);
        return { size: out.length, httpEtag: '"mp-etag"' };
      },
    };
  };
  return {
    store,
    multiparts,
    async createMultipartUpload(key, options) {
      uploadSeq += 1;
      const uploadId = `up-${uploadSeq}`;
      multiparts.set(uploadId, { key, options: options || {}, parts: new Map() });
      return uploadHandle(key, uploadId);
    },
    resumeMultipartUpload(key, uploadId) {
      return uploadHandle(key, uploadId);
    },
    async get(key, options) {
      const obj = store.get(key);
      if (!obj) return null;
      let body = obj.body;
      if (options?.range) {
        const bytes = typeof body === "string" ? new TextEncoder().encode(body) : body;
        body = bytes.slice(options.range.offset, options.range.offset + options.range.length);
      }
      return {
        body,
        size: obj.size,
        httpMetadata: obj.httpMetadata,
        httpEtag: obj.httpEtag,
        etag: obj.etag,
        text: async () => (typeof body === "string" ? body : new TextDecoder().decode(body)),
      };
    },
    async head(key) {
      const obj = store.get(key);
      if (!obj) return null;
      return { size: obj.size, httpMetadata: obj.httpMetadata, httpEtag: obj.httpEtag, etag: obj.etag };
    },
    async put(key, value, options) {
      const body = typeof value === "string"
        ? value
        : (value instanceof ArrayBuffer ? new TextDecoder().decode(value) : String(value));
      store.set(key, {
        body,
        size: new TextEncoder().encode(body).length,
        httpMetadata: options?.httpMetadata || null,
      });
    },
  };
}

function makeEnv(d1 = makeD1(), bucket = makeR2(), extra = {}) {
  return {
    BUCKET: bucket,
    KOJO_DB: d1,
    KOJO_ID_SALT: SALT,
    KOJO_ADMIN_TOKEN: ADMIN,
    KOJO_FEEDBACK_ENABLED: "true",
    ...extra,
  };
}

async function call(env, method, path, body, headers = {}) {
  const init = { method, headers: { ...headers } };
  if (body !== undefined) {
    init.headers["content-type"] = "application/json; charset=utf-8";
    init.body = typeof body === "string" ? body : JSON.stringify(body);
  }
  const res = await worker.fetch(new Request(`https://eratw-android.asia${path}`, init), env);
  const text = await res.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* 非 JSON */ }
  return { status: res.status, json, text, headers: res.headers };
}

async function rawCall(env, method, path, headers = {}) {
  const res = await worker.fetch(new Request(`https://eratw-android.asia${path}`, { method, headers }), env);
  const bytes = new Uint8Array(await res.arrayBuffer());
  return { status: res.status, headers: res.headers, bytes };
}

const bucket = makeR2({
  "catalog/latest.json": '{"schemaVersion":1}',
  "catalog/catalog.v1.json": '{"schemaVersion":1}',
  "catalog/v1/manifest.json": '{"schemaVersion":1}',
  "catalog/v1/snapshots/a.json": '{"schemaVersion":1}',
  "kojo/feedback.v1.json": '{"schemaVersion":1}',
  "kojo/feedback-schema.v1.json": '{"vocabVersion":3}',
  "site/rollup.json": '{"days":{}}',
  "market/pending/x.json": "{}",
  "player/abc": "2026-12-18",
});
const env0 = makeEnv(makeD1(), bucket);
const latest = await call(env0, "GET", "/updates/catalog/latest.json");
expect(latest.status === 200 && latest.headers.get("cache-control") === "no-store", "目录指针 200 + no-store");
const manifestHead = await call(env0, "GET", "/updates/catalog/v1/manifest.json");
expect(manifestHead.status === 200 && manifestHead.headers.get("cache-control") === "no-store", "v1/manifest.json 200 + no-store");
expect(latest.headers.get("access-control-allow-origin") === "*", "内容面 CORS 全开");
const direct = await call(env0, "GET", "/updates/catalog/catalog.v1.json");
expect(direct.status === 200 && direct.headers.get("cache-control") === "no-store", "目录直读回退 200 + no-store");
const snap = await call(env0, "GET", "/updates/catalog/v1/snapshots/a.json");
expect(snap.status === 200 &&
  snap.headers.get("cache-control") === "public, max-age=31536000, immutable", "不可变快照长缓存");
const kojoSnap = await call(env0, "GET", "/updates/kojo/feedback.v1.json");
expect(kojoSnap.status === 200 && kojoSnap.headers.get("cache-control") === "no-store", "口上快照 no-store");
const kojoSchema = await call(env0, "GET", "/updates/kojo/feedback-schema.v1.json");
expect(kojoSchema.status === 200 && kojoSchema.headers.get("cache-control") === "public, max-age=300",
  "口上词表短缓存（省重复回源）");
const head = await call(env0, "HEAD", "/updates/catalog/latest.json");
expect(head.status === 200 && head.text === "" && head.headers.get("content-length") === "19", "HEAD 无 body 带长度");
for (const p of ["/updates/site/rollup.json", "/updates/market/pending/x.json", "/updates/player/abc", "/updates/other.json"]) {
  const res = await call(env0, "GET", p);
  expect(res.status === 404, `非内容前缀拒收 404：${p}`);
}
const traversal = await call(env0, "GET", "/updates/catalog/%2e%2e%2fkojo%2feedback.v1.json");
expect(traversal.status === 400, "解码后 .. 路径 400");
const missing = await call(env0, "GET", "/updates/catalog/nope.json");
expect(missing.status === 404, "不存在对象 404");
const postContent = await call(env0, "POST", "/updates/catalog/latest.json", {});
expect(postContent.status === 405, "内容面 POST 405");
const optContent = await call(env0, "OPTIONS", "/updates/catalog/latest.json");
expect(optContent.status === 204, "内容面 OPTIONS 204");

const pkgBytes = new Uint8Array(1024).map((_, i) => (i * 7) % 251);
const PKG_PATH = "/updates/packages/eratw-resources-abc.zip";
bucket.store.set("packages/eratw-resources-abc.zip", {
  body: pkgBytes,
  size: pkgBytes.length,
  httpMetadata: { contentType: "application/zip" },
  httpEtag: '"pkg-etag"',
});
const pkgFull = await rawCall(env0, "GET", PKG_PATH);
expect(pkgFull.status === 200 && pkgFull.bytes.length === 1024 &&
  pkgFull.headers.get("content-length") === "1024" &&
  pkgFull.headers.get("content-type") === "application/zip" &&
  pkgFull.headers.get("cache-control") === "public, max-age=31536000, immutable" &&
  pkgFull.headers.get("accept-ranges") === "bytes" &&
  pkgFull.headers.get("etag") === '"pkg-etag"' &&
  pkgFull.bytes.every((b, i) => b === pkgBytes[i]), "静态包整包 200 + 不可变缓存头");
const pkgRange = await rawCall(env0, "GET", PKG_PATH, { range: "bytes=100-199" });
expect(pkgRange.status === 206 && pkgRange.headers.get("content-range") === "bytes 100-199/1024" &&
  pkgRange.headers.get("content-length") === "100" &&
  pkgRange.bytes.length === 100 && pkgRange.bytes.every((b, i) => b === pkgBytes[100 + i]), "Range 区间 206");
const pkgOpen = await rawCall(env0, "GET", PKG_PATH, { range: "bytes=1000-" });
expect(pkgOpen.status === 206 && pkgOpen.headers.get("content-range") === "bytes 1000-1023/1024" &&
  pkgOpen.bytes.length === 24 && pkgOpen.bytes[0] === pkgBytes[1000], "开放区间到文件尾");
const pkgSuffix = await rawCall(env0, "GET", PKG_PATH, { range: "bytes=-10" });
expect(pkgSuffix.status === 206 && pkgSuffix.headers.get("content-range") === "bytes 1014-1023/1024" &&
  pkgSuffix.bytes.length === 10 && pkgSuffix.bytes[0] === pkgBytes[1014], "后缀区间");
const pkgClamp = await rawCall(env0, "GET", PKG_PATH, { range: "bytes=1000-99999" });
expect(pkgClamp.status === 206 && pkgClamp.headers.get("content-range") === "bytes 1000-1023/1024" &&
  pkgClamp.bytes.length === 24, "超长尾端夹到文件尾");
const pkgBad = await rawCall(env0, "GET", PKG_PATH, { range: "bytes=2048-" });
expect(pkgBad.status === 416 && pkgBad.headers.get("content-range") === "bytes */1024" &&
  pkgBad.headers.get("content-length") === "0", "越界 Range 416");
const pkgIfRangeOk = await rawCall(env0, "GET", PKG_PATH, { range: "bytes=0-9", "if-range": '"pkg-etag"' });
expect(pkgIfRangeOk.status === 206 && pkgIfRangeOk.bytes.length === 10, "If-Range 一致走 206");
const pkgIfRangeStale = await rawCall(env0, "GET", PKG_PATH, { range: "bytes=0-9", "if-range": '"old-etag"' });
expect(pkgIfRangeStale.status === 200 && pkgIfRangeStale.bytes.length === 1024 &&
  pkgIfRangeStale.headers.get("content-range") === null, "If-Range 过期回 200 整包");
const pkgMulti = await rawCall(env0, "GET", PKG_PATH, { range: "bytes=0-1,4-5" });
expect(pkgMulti.status === 200 && pkgMulti.bytes.length === 1024, "多区间忽略 Range 回 200 整包");
const pkgHead = await rawCall(env0, "HEAD", PKG_PATH, { range: "bytes=0-9" });
expect(pkgHead.status === 206 && pkgHead.bytes.length === 0 &&
  pkgHead.headers.get("content-length") === "10" &&
  pkgHead.headers.get("content-range") === "bytes 0-9/1024", "HEAD Range 206 无 body");
const pkgHeadFull = await rawCall(env0, "HEAD", PKG_PATH);
expect(pkgHeadFull.status === 200 && pkgHeadFull.bytes.length === 0 &&
  pkgHeadFull.headers.get("content-length") === "1024", "HEAD 整包 200 无 body");
const pkgMissing = await rawCall(env0, "GET", "/updates/packages/nope.zip");
expect(pkgMissing.status === 404, "不存在的静态包 404");
const pkgPut = await call(env0, "PUT", PKG_PATH, "{}", { authorization: `Bearer ${ADMIN}` });
expect(pkgPut.status === 400, "管理员 PUT 但缺 uploadId/partNumber 400");
const pkgPutAnon = await call(env0, "PUT", PKG_PATH, "{}");
expect(pkgPutAnon.status === 403, "匿名写入静态包 403");
const pkgPostAnon = await call(env0, "POST", PKG_PATH, undefined);
expect(pkgPostAnon.status === 403, "匿名创建分块上传 403");
const pkgBadKeyUpload = await call(env0, "POST", "/updates/packages/..%2fevil.zip", undefined, { authorization: `Bearer ${ADMIN}` });
expect(pkgBadKeyUpload.status === 400 || pkgBadKeyUpload.status === 403, "越界包名拒绝上传");
const upCreate = await call(env0, "POST", "/updates/packages/eratw-resources-upload.zip", undefined,
  { authorization: `Bearer ${ADMIN}` });
expect(upCreate.status === 201 && typeof upCreate.json.uploadId === "string", "创建分块上传 201");
const uploadPath = "/updates/packages/eratw-resources-upload.zip";
const putPart = async (n, bytes) => {
  const res = await worker.fetch(new Request(`https://eratw-android.asia${uploadPath}?uploadId=${upCreate.json.uploadId}&partNumber=${n}`, {
    method: "PUT",
    headers: { authorization: `Bearer ${ADMIN}` },
    body: bytes,
  }), env0);
  return { status: res.status, json: JSON.parse(await res.text()) };
};
const partA = pkgBytes.slice(0, 600);
const partB = pkgBytes.slice(600);
const uploadedPart1 = await putPart(1, partA);
const uploadedPart2 = await putPart(2, partB);
expect(uploadedPart1.status === 200 && uploadedPart1.json.partNumber === 1 && uploadedPart1.json.etag === "etag-1",
  "分块 1 上传 200");
expect(uploadedPart2.status === 200 && uploadedPart2.json.partNumber === 2, "分块 2 上传 200");
const badPartNumber = await call(env0, "PUT", `${uploadPath}?uploadId=${upCreate.json.uploadId}&partNumber=0`, "x",
  { authorization: `Bearer ${ADMIN}` });
expect(badPartNumber.status === 400, "非法 partNumber 400");
const completeUpload = await call(env0, "POST", `${uploadPath}?uploadId=${upCreate.json.uploadId}`, {
  parts: [uploadedPart2.json, uploadedPart1.json],
}, { authorization: `Bearer ${ADMIN}` });
expect(completeUpload.status === 200 && completeUpload.json.ok === true && completeUpload.json.size === 1024,
  "分块乱序提交也能按 partNumber 合并");
const uploadedRead = await rawCall(env0, "GET", uploadPath);
expect(uploadedRead.status === 200 && uploadedRead.bytes.length === 1024 &&
  uploadedRead.bytes.every((b, i) => b === pkgBytes[i]) &&
  uploadedRead.headers.get("content-type") === "application/zip" &&
  uploadedRead.headers.get("cache-control") === "public, max-age=31536000, immutable", "分块上传后可读回原字节");
const badComplete = await call(env0, "POST", `${uploadPath}?uploadId=${upCreate.json.uploadId}`, { parts: [] },
  { authorization: `Bearer ${ADMIN}` });
expect(badComplete.status === 400, "空分块清单 400");
bucket.store.set("packages/fake.txt", { body: "x", size: 1, httpMetadata: null, httpEtag: '"e"' });
const pkgNoType = await rawCall(env0, "GET", "/updates/packages/fake.txt");
expect(pkgNoType.status === 200 && pkgNoType.headers.get("content-type") === "application/octet-stream",
  "缺 contentType 回退 octet-stream");
const exeCreate = await call(env0, "POST", "/updates/packages/Baka.Launcher_0.1.17_x64-setup.exe", undefined,
  { authorization: `Bearer ${ADMIN}` });
expect(exeCreate.status === 201 && typeof exeCreate.json.uploadId === "string",
  "自更新安装包 .exe 允许创建分块上传 201");
const exeOtherExt = await call(env0, "POST", "/updates/packages/Baka.Launcher_0.1.17_x64-setup.zip.txt", undefined,
  { authorization: `Bearer ${ADMIN}` });
expect(exeOtherExt.status === 403, "zip/exe 之外的扩展名仍拒绝上传 403");

const noAuthPut = await call(env0, "PUT", "/updates/catalog/latest.json", { revision: 99 });
expect(noAuthPut.status === 403, "无令牌 PUT 清单 403");
const wrongAuthPut = await call(env0, "PUT", "/updates/catalog/latest.json", { revision: 99 },
  { authorization: "Bearer wrong" });
expect(wrongAuthPut.status === 403, "错令牌 PUT 清单 403");
const putSnapshot = await call(env0, "PUT", "/updates/catalog/v1/snapshots/b.json", '{"schemaVersion":1,"rev":2}',
  { authorization: `Bearer ${ADMIN}` });
expect(putSnapshot.status === 201 && putSnapshot.json.ok === true, "令牌 PUT 新快照 201");
const getSnapshotB = await call(env0, "GET", "/updates/catalog/v1/snapshots/b.json");
expect(getSnapshotB.status === 200 && JSON.parse(getSnapshotB.text).rev === 2, "PUT 后公开可读新快照");
const putLatest = await call(env0, "PUT", "/updates/catalog/latest.json", '{"revision":2}',
  { authorization: `Bearer ${ADMIN}` });
expect(putLatest.status === 201 && JSON.parse(bucket.store.get("catalog/latest.json").body).revision === 2,
  "令牌 PUT latest.json 201 并覆盖对象");
const putBadKey = await call(env0, "PUT", "/updates/catalog/evil.json", "{}",
  { authorization: `Bearer ${ADMIN}` });
expect(putBadKey.status === 403, "非白名单 catalog 键拒绝发布 403");
const putKojo = await call(env0, "PUT", "/updates/kojo/feedback.v1.json", "{}",
  { authorization: `Bearer ${ADMIN}` });
expect(putKojo.status === 405, "kojo 快照只读，PUT 405");
const noTokenEnv = makeEnv(makeD1(), bucket, { KOJO_ADMIN_TOKEN: "" });
const putNoToken = await call(noTokenEnv, "PUT", "/updates/catalog/latest.json", "{}",
  { authorization: "Bearer anything" });
expect(putNoToken.status === 503, "未配置发布令牌 503");

const d1 = makeD1();
const env = makeEnv(d1, bucket);
const tags = (tagIds) => call(env, "PUT", "/kojo/feedback/tags", {
  schemaVersion: 1, installId: INSTALL, targetKey: "kojo:9876351692", tagIds,
});
const t1 = await tags(["pure_love", "ntr"]);
expect(t1.status === 200, "标签写入 200");
const counts = () => Object.fromEntries(d1._db.prepare(
  "SELECT tag_id, n FROM tag_counts WHERE target_key=? AND n > 0 ORDER BY tag_id",
).all("kojo:9876351692").map((r) => [r.tag_id, r.n]));
expect(JSON.stringify(counts()) === JSON.stringify({ ntr: 1, pure_love: 1 }), "两个标签计数各 1");
const voteRows = d1._db.prepare("SELECT user_key FROM tag_votes WHERE target_key=?").all("kojo:9876351692");
expect(voteRows.length === 2 && voteRows.every((r) => r.user_key.startsWith("u") && !r.user_key.includes(INSTALL)),
  "只存 HMAC user_key，不存原始 installId");
const t1dup = await tags(["pure_love", "ntr"]);
expect(t1dup.status === 200 && JSON.stringify(counts()) === JSON.stringify({ ntr: 1, pure_love: 1 }), "同集合重复提交幂等");
const t1change = await tags(["pure_love"]);
expect(t1change.status === 200 && JSON.stringify(counts()) === JSON.stringify({ pure_love: 1 }), "整组覆盖递减计数");
const unknown = await tags(["nope"]);
expect(unknown.status === 400 && unknown.json.code === "tag_unknown", "未知标签 400");
const wrongCat = await tags(["valid"]);
expect(wrongCat.status === 400 && wrongCat.json.code === "tag_unknown", "错类目标签 400");
const disabledEnv = makeEnv(makeD1(), bucket, { KOJO_FEEDBACK_ENABLED: "false" });
const disabledRes = await call(disabledEnv, "PUT", "/kojo/feedback/tags", {
  schemaVersion: 1, installId: INSTALL, targetKey: "kojo:1", tagIds: ["pure_love"],
});
expect(disabledRes.status === 503 && disabledRes.json.code === "feedback_disabled", "开关关闭写接口 503");
const noSalt = makeEnv(makeD1(), bucket, { KOJO_ID_SALT: "" });
const noSaltRes = await call(noSalt, "PUT", "/kojo/feedback/tags", {
  schemaVersion: 1, installId: INSTALL, targetKey: "kojo:1", tagIds: ["pure_love"],
});
expect(noSaltRes.status === 503 && noSaltRes.json.code === "feedback_not_configured", "缺盐 503");
const noDb = makeEnv(null, bucket);
const noDbRes = await call(noDb, "PUT", "/kojo/feedback/tags", {
  schemaVersion: 1, installId: INSTALL, targetKey: "kojo:1", tagIds: ["pure_love"],
});
expect(noDbRes.status === 503 && noDbRes.json.code === "feedback_unavailable", "无 D1 503 不崩");

const REVIEW_ID = "11111111-1111-4111-8111-111111111111";
const created = await call(env, "POST", "/kojo/feedback/reviews", {
  schemaVersion: 1, installId: INSTALL, targetKey: "kojo:9876351692",
  id: REVIEW_ID, clientEventId: "evt-1", body: "很纯爱，文本稳定。",
});
expect(created.status === 201, "评价提交 201（待审核）");
const pending = await call(env, "GET", "/kojo/feedback/admin/pending", undefined, { authorization: `Bearer ${ADMIN}` });
expect(pending.status === 200 && pending.json.total === 1 && pending.json.reviews[0].id === REVIEW_ID, "管理待审列表可见");
const unauthorized = await call(env, "GET", "/kojo/feedback/admin/pending", undefined, { authorization: "Bearer wrong" });
expect(unauthorized.status === 401, "管理接口错令牌 401");
await worker.scheduled({}, env, {});
const snapPending = JSON.parse(bucket.store.get("kojo/feedback.v1.json").body);
expect(snapPending.targets["kojo:9876351692"].reviewTotal === 0 &&
  snapPending.targets["kojo:9876351692"].reviews.length === 0, "待审评价不进快照");
const approve = await call(env, "POST", `/kojo/feedback/admin/reviews/${REVIEW_ID}/status`, { status: "published" },
  { authorization: `Bearer ${ADMIN}` });
expect(approve.status === 200, "管理审核通过 200");
await worker.scheduled({}, env, {});
const snapObj = bucket.store.get("kojo/feedback.v1.json");
const snapPub = JSON.parse(snapObj.body);
const target = snapPub.targets["kojo:9876351692"];
expect(target.reviewTotal === 1 && target.reviews.length === 1 && target.reviews[0].id === REVIEW_ID &&
  target.reviews[0].body === "很纯爱，文本稳定。" && target.reviews[0].createdAt > 0, "审核通过后快照含最新 published 评价");
expect(target.tags.some((x) => x.id === "pure_love" && x.n === 1), "快照标签计数正确");
expect(snapObj.httpMetadata?.contentType === "application/json; charset=utf-8", "快照 contentType 正确");
expect(snapPub.enabled === true && snapPub.schemaVersion === 1 &&
  snapPub.vocabVersion === KOJO_FEEDBACK_SCHEMA.vocabVersion, "快照元字段齐全且词表版本同源");
const emptyEnv = makeEnv(makeD1(), makeR2());
await worker.scheduled({}, emptyEnv, {});
expect(JSON.parse(emptyEnv.BUCKET.store.get("kojo/feedback.v1.json").body).targets &&
  Object.keys(JSON.parse(emptyEnv.BUCKET.store.get("kojo/feedback.v1.json").body).targets).length === 0, "空库快照可构建");

const del = await call(env, "POST", `/kojo/feedback/reviews/${REVIEW_ID}/delete`, {
  schemaVersion: 1, installId: INSTALL, targetKey: "kojo:9876351692",
});
expect(del.status === 200, "作者删除评价 200");
await worker.scheduled({}, env, {});
expect(JSON.parse(bucket.store.get("kojo/feedback.v1.json").body).targets["kojo:9876351692"].reviewTotal === 0,
  "删除评价不再进快照");
expect(normalizeKojoReviewBody("好".repeat(300)).body.length === 300 &&
  normalizeKojoReviewBody("好".repeat(301)).error === "body_too_long" &&
  normalizeKojoReviewBody("HTTP://X").error === "body_url_not_allowed", "正文归一化边界保持");
const notFound = await call(env, "GET", "/unknown");
expect(notFound.status === 404, "未知路径 404");
const optKojo = await call(env, "OPTIONS", "/kojo/feedback/tags");
expect(optKojo.status === 204, "口上 CORS 预检 204");

// ---- 云资源防护：目录白名单 / 写入预算 / 过期清理 ----
const CATALOG = JSON.stringify({
  schemaVersion: 1,
  resources: [
    { id: "kojo:9876351692", links: [{ linkId: "l0123456789ab" }] },
    { id: "patch:55550000", links: [] },
  ],
});
const tagCall = (target, tagIds, targetEnv = env) => call(targetEnv, "PUT", "/kojo/feedback/tags", {
  schemaVersion: 1, installId: INSTALL, targetKey: target, tagIds,
}, {});

const wlEnv = makeEnv(makeD1(), makeR2({ "kojo/kojo-catalog.v1.json": CATALOG }));
const wlOk = await tagCall("kojo:9876351692", ["pure_love"], wlEnv);
expect(wlOk.status === 200, "目录内资源 target 放行");
const wlLink = await tagCall("link:kojo:9876351692:l0123456789ab", ["valid"], wlEnv);
expect(wlLink.status === 200, "目录内链接 target 放行");
const wlOff = await tagCall("kojo:1111111111", ["pure_love"], wlEnv);
expect(wlOff.status === 400 && wlOff.json.code === "target_invalid", "目录外 target 拒绝落库");
const wlOffLink = await tagCall("link:kojo:9876351692:lffffffffffff", ["valid"], wlEnv);
expect(wlOffLink.status === 400 && wlOffLink.json.code === "target_invalid", "目录外链接 target 拒绝");

const minEnv = makeEnv(makeD1(), makeR2(), { KOJO_WRITE_GLOBAL_PER_MINUTE: "2", KOJO_GUARD_COOLDOWN_MS: "0" });
expect((await tagCall("kojo:1", ["pure_love"], minEnv)).status === 200, "分钟预算内第 1 次放行");
expect((await tagCall("kojo:1", ["pure_love"], minEnv)).status === 200, "分钟预算内第 2 次放行");
const minLimited = await tagCall("kojo:1", ["pure_love"], minEnv);
expect(minLimited.status === 429 && minLimited.json.code === "rate_limited" &&
  Number(minLimited.headers.get("retry-after")) >= 1, "全局分钟预算超限 429 + Retry-After");

const dayEnv = makeEnv(makeD1(), makeR2(), { KOJO_WRITE_GLOBAL_PER_DAY: "1", KOJO_GUARD_COOLDOWN_MS: "0" });
expect((await tagCall("kojo:1", ["pure_love"], dayEnv)).status === 200, "日预算内第 1 次放行");
const dayLimited = await tagCall("kojo:1", ["pure_love"], dayEnv);
expect(dayLimited.status === 503 && dayLimited.json.code === "feedback_unavailable", "全局日预算超限 503");
const unknownRoute = await call(dayEnv, "POST", "/kojo/feedback/unknown", {
  schemaVersion: 1, installId: INSTALL,
}, {});
expect(unknownRoute.status === 404, "未知写路由 404，不白吃全局写预算");
const offBeforeBudget = await tagCall("kojo:9999999999", ["pure_love"], dayEnv);
expect(offBeforeBudget.status === 400 && offBeforeBudget.json.code === "target_invalid",
  "目录外 target 在扣预算前拒绝（伪造 target 不能吃全局额度）");

const guardDb = makeD1();
guardDb._db.exec("INSERT INTO tag_counts(target_key, tag_id, n) VALUES('kojo:9876351692','pure_love',2)");
guardDb._db.exec("INSERT INTO tag_counts(target_key, tag_id, n) VALUES('kojo:9876351692','k_miko',9)");
guardDb._db.exec("INSERT INTO tag_counts(target_key, tag_id, n) VALUES('kojo:9999999999','pure_love',5)");
guardDb._db.exec("INSERT INTO tag_votes(user_key, target_key, tag_id, updated_at) VALUES('uold','kojo:9876351692','k_miko',1)");
guardDb._db.exec("INSERT INTO tag_rate_windows(user_key, window_minute, count, updated_at) VALUES('uold','m:2000-01-01T00:00',3,1)");
guardDb._db.exec("INSERT INTO kojo_guard_windows(bucket_key, window_key, count, updated_at) VALUES('all','m:2000-01-01T00:00',3,1)");
const guardBucket = makeR2({ "kojo/kojo-catalog.v1.json": CATALOG });
await worker.scheduled({}, makeEnv(guardDb, guardBucket), {});
const guardSnap = JSON.parse(guardBucket.store.get("kojo/feedback.v1.json").body);
expect(!guardSnap.targets["kojo:9999999999"], "目录外 target 不进快照");
expect(!(guardSnap.targets["kojo:9876351692"]?.tags || []).some((t) => t.id === "k_miko"), "下线标签不进快照");
expect(guardDb._db.prepare("SELECT COUNT(*) AS n FROM tag_votes WHERE tag_id='k_miko'").get().n === 0,
  "下线标签的票按词表版本清理");
expect(guardDb._db.prepare("SELECT COUNT(*) AS n FROM tag_rate_windows WHERE user_key='uold'").get().n === 0,
  "过期分钟窗口被清理");
expect(guardDb._db.prepare("SELECT COUNT(*) AS n FROM kojo_guard_windows WHERE bucket_key='all'").get().n === 0,
  "过期预算窗口被清理");
const guardMeta = guardDb._db.prepare("SELECT value FROM meta WHERE key='tag_vocab_version'").get();
expect(guardMeta && guardMeta.value === String(KOJO_FEEDBACK_SCHEMA.vocabVersion), "清理后记录词表版本，避免每次全表扫");

// 风险：服务端内嵌词表与启动器种子漂移（曾出现服务端只有 14 条、客户端 202 条），
// 客户端提交的合法标签会被服务端 400 tag_unknown 静默拒绝。两者必须逐字段一致。
const desktopSchema = JSON.parse(
  readFileSync(new URL("../../src-tauri/data/feedback-schema.v1.json", import.meta.url), "utf8"),
);
const vocabShape = (schema) => JSON.stringify(
  schema.categories.map((c) => [c.id, c.label, c.tags.map((t) => [t.id, t.label, t.group, t.mode, !!t.retired])]),
);
expect(vocabShape(KOJO_FEEDBACK_SCHEMA) === vocabShape(desktopSchema), "服务端词表与启动器种子逐字段一致");
expect(KOJO_FEEDBACK_SCHEMA.vocabVersion === desktopSchema.vocabVersion, "词表版本两端一致");

const noCatalogEnv = makeEnv(makeD1(), makeR2({}, { withCatalog: false }));
const noCatalogRes = await worker.scheduled({}, noCatalogEnv, {});
expect(noCatalogRes === undefined && !noCatalogEnv.BUCKET.store.get("kojo/feedback.v1.json"),
  "目录不可读时快照停更一轮，不发布未校验 target");

// 无 content-length 的 chunked 大包：必须在读流时中止，不能先 request.text() 占满内存。
const oversized = JSON.stringify({
  schemaVersion: 1, installId: INSTALL, targetKey: "kojo:9876351692", tagIds: ["pure_love"],
  pad: "x".repeat(5000),
});
const oversizedReq = new Request("https://content.example/kojo/feedback/tags", {
  method: "PUT",
  headers: { "content-type": "application/json" },
  body: new ReadableStream({
    start(controller) {
      controller.enqueue(new TextEncoder().encode(oversized));
      controller.close();
    },
  }),
  duplex: "half",
});
const oversizedRes = await worker.fetch(oversizedReq, env);
expect(oversizedRes.status === 413 && oversizedRes.headers.get("content-type").includes("application/json"),
  "chunked 超限请求 413，且不落库");

console.log(`baka-content.test ok (${checks} checks)`);