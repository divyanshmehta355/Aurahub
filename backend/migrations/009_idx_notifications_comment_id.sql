-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_comment_id ON notifications(comment_id);
