-- 0002 口上反馈：写入预算表与按 target 的索引（DESIGN.md §22.4/§22.5）
-- 只向前迁移；执行：wrangler d1 execute KOJO_DB --file=migrations/0002_kojo_feedback_guard.sql
-- 回滚不在本文件范围：D1 Time Travel 免费保留 7 天，重要操作前先导出。

-- 每次标签写入都按 target 重算计数：没有这个索引就是全表扫 tag_votes。
CREATE INDEX IF NOT EXISTS idx_tag_votes_target ON tag_votes(target_key);

-- 分钟/日窗口清理按 updated_at 扫，避免 DELETE 全表。
CREATE INDEX IF NOT EXISTS idx_tag_rate_windows_updated ON tag_rate_windows(updated_at);

-- 全局写预算（匿名 installId 可被客户端随意生成，per-user 限流挡不住换身份刷写）。
-- bucket_key 固定 'all'；window_key：'m:YYYY-MM-DDTHH:MM' 或 'd:YYYY-MM-DD'。
-- 不落 IP（DESIGN.md §22.4）：来源级防护交给 Cloudflare 边缘/WAF。
CREATE TABLE IF NOT EXISTS kojo_guard_windows (
  bucket_key TEXT NOT NULL,
  window_key TEXT NOT NULL,
  count INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (bucket_key, window_key)
);
CREATE INDEX IF NOT EXISTS idx_kojo_guard_windows_updated ON kojo_guard_windows(updated_at);