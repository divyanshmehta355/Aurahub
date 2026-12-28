-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_videos_public_feed ON videos(is_adult, is_short, created_at DESC) WHERE visibility = 'public';
