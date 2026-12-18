-- P9-1 口上资源标签与评价（DESIGN.md §22.4）
-- 只向前迁移；D1 绑定 KOJO_DB（wrangler.toml [[d1_databases]]）。
-- 执行：wrangler d1 execute KOJO_DB --file=migrations/0001_kojo_feedback.sql
-- 回滚不在本文件范围：D1 Time Travel 免费保留 7 天，重要操作前先导出。

-- 用户对某目标的标签选择；只存 HMAC 后的匿名键（user_key），不存原始 installId。
CREATE TABLE IF NOT EXISTS tag_votes (
  user_key TEXT NOT NULL,
  target_key TEXT NOT NULL,
  tag_id TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (user_key, target_key, tag_id)
);

-- 聚合计数：随差量同一批更新（原子 UPSERT），避免快照构建全表扫描 tag_votes。
CREATE TABLE IF NOT EXISTS tag_counts (
  target_key TEXT NOT NULL,
  tag_id TEXT NOT NULL,
  n INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (target_key, tag_id)
);

CREATE TABLE IF NOT EXISTS reviews (
  id TEXT PRIMARY KEY,
  user_key TEXT NOT NULL,
  target_key TEXT NOT NULL,
  body TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('pending','published','hidden','deleted')),
  client_event_id TEXT NOT NULL UNIQUE,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  moderation_note TEXT
);
-- 快照构建走这两个索引：每目标最新 published 评价、审核队列按更新时间。
CREATE INDEX IF NOT EXISTS idx_reviews_target_published ON reviews(target_key, status, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_reviews_status_updated ON reviews(status, updated_at DESC);

CREATE TABLE IF NOT EXISTS review_reports (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  review_id TEXT NOT NULL,
  reporter_key TEXT NOT NULL,
  reason TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE(review_id, reporter_key)
);
-- 举报日限频按 reporter_key + created_at 计数。
CREATE INDEX IF NOT EXISTS idx_review_reports_reporter_created ON review_reports(reporter_key, created_at);

-- UTC 日粒度窗口：评价提交 ≤5 次/天（user_key 主键，一行一个当前日窗口）。
CREATE TABLE IF NOT EXISTS rate_limits (
  user_key TEXT PRIMARY KEY,
  window_day TEXT NOT NULL,
  day_count INTEGER NOT NULL DEFAULT 0,
  last_action_at INTEGER NOT NULL
);

-- 标签写入分钟窗口（≤30 次/分钟）：rate_limits 是日粒度且 user_key 主键，
-- 无法同时承载分钟窗与日窗，故单列一张复合主键表。
CREATE TABLE IF NOT EXISTS tag_rate_windows (
  user_key TEXT NOT NULL,
  window_minute TEXT NOT NULL,
  count INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (user_key, window_minute)
);

-- 运维开关等少量键值；enabled=false 时公开写接口 503（Worker 变量 KOJO_FEEDBACK_ENABLED 同级）。
CREATE TABLE IF NOT EXISTS meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
