-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_watch_later_user_created ON watch_later(user_id, created_at DESC);
