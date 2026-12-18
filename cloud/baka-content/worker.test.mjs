/**
 * cloud/baka-content/worker.test.mjs：BaKa 内容 Worker 本地行为自证（node，不部署）。
 * 跑法：node cloud/baka-content/worker.test.mjs
 *
 * 覆盖：/updates/catalog/* 与 /updates/kojo/* 白名单/缓存头、口上标签与评价真实 SQLite D1、
 * 管理面鉴权与审核、Cron 快照写入 BUCKET 且只含 published。
 */
import { readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import worker, { normalizeKojoReviewBody } from "./worker.js";

const SALT = "test-kojo-salt-0123456789abcdef";
const ADMIN = "test-admin-token-never-printed";
const INSTALL = "a".repeat(64);
const MIGRATION = readFileSync(new URL("./migrations/0001_kojo_feedback.sql", import.meta.url), "utf8");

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

function makeR2(initial = {}) {
  const store = new Map();
  for (const [k, v] of Object.entries(initial)) {
    const body = typeof v === "string" ? v : JSON.stringify(v);
    store.set(k, { body, size: new TextEncoder().encode(body).length, httpMetadata: null });
  }
  return {
    store,
    async get(key) {
      const obj = store.get(key);
      if (!obj) return null;
      return {
        body: obj.body,
        size: obj.size,
        httpMetadata: obj.httpMetadata,
        text: async () => obj.body,
      };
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

// ---- 1. 内容面：前缀白名单、缓存头、HEAD ----
const bucket = makeR2({
  "catalog/latest.json": '{"schemaVersion":1}',
  "catalog/catalog.v1.json": '{"schemaVersion":1}',
  "catalog/v1/manifest.json": '{"schemaVersion":1}',
  "catalog/v1/snapshots/a.json": '{"schemaVersion":1}',
  "kojo/feedback.v1.json": '{"schemaVersion":1}',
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

// 清单发布面：Bearer 鉴权 + 键白名单 + 体积上限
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

// ---- 2. 口上标签：真实 SQLite D1 ----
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

// ---- 3. 评价 + 审核 + Cron 快照 ----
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
expect(snapPub.enabled === true && snapPub.schemaVersion === 1 && snapPub.vocabVersion === 1, "快照元字段齐全");
const emptyEnv = makeEnv(makeD1(), makeR2());
await worker.scheduled({}, emptyEnv, {});
expect(JSON.parse(emptyEnv.BUCKET.store.get("kojo/feedback.v1.json").body).targets &&
  Object.keys(JSON.parse(emptyEnv.BUCKET.store.get("kojo/feedback.v1.json").body).targets).length === 0, "空库快照可构建");

// ---- 4. 删除/举报/文案归一化回归 ----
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

console.log(`baka-content.test ok (${checks} checks)`);