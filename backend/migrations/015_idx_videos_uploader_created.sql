-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_videos_uploader_created ON videos(uploader_id, created_at DESC);
