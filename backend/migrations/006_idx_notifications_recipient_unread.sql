-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_recipient_unread ON notifications(recipient_id) WHERE is_read = false;
