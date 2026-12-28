-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_watch_history_user_updated ON watch_history(user_id, updated_at DESC);
