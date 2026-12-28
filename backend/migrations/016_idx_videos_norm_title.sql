-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_videos_norm_title ON videos(LOWER(TRIM(title)));
