-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_recipient_created ON notifications(recipient_id, created_at DESC);
