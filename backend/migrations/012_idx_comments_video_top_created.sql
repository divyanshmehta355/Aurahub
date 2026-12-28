-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_comments_video_top_created ON comments(video_id, created_at DESC) WHERE parent_comment_id IS NULL;
