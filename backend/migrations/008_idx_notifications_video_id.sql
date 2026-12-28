-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_video_id ON notifications(video_id);
