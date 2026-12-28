-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_sender_id ON notifications(sender_id);
