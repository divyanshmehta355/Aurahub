-- no-transaction
-- Versioned performance indexes & redundant-index cleanups run outside transactions (CONCURRENTLY).

-- Reverse & partial FK / lookup indexes
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_subscriptions_subscribed_to_id ON subscriptions(subscribed_to_id);
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_user_activities_video_likes ON user_activities(video_id) WHERE interaction_type = 'like';
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_playlist_videos_video_id ON playlist_videos(video_id);

-- Notifications composite & FK indexes
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_recipient_created ON notifications(recipient_id, created_at DESC);
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_recipient_unread ON notifications(recipient_id) WHERE is_read = false;
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_sender_id ON notifications(sender_id);
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_video_id ON notifications(video_id);
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_comment_id ON notifications(comment_id);

-- Scoped chronological indexes matching WHERE user_id = $1 ORDER BY ... DESC
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_watch_history_user_updated ON watch_history(user_id, updated_at DESC);
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_watch_later_user_created ON watch_later(user_id, created_at DESC);

-- Comments composite & author FK index
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_comments_video_top_created ON comments(video_id, created_at DESC) WHERE parent_comment_id IS NULL;
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_comments_author_id ON comments(author_id);

-- Video feed, creator studio, and Forager normalized-title lookup
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_videos_public_feed ON videos(is_adult, is_short, created_at DESC) WHERE visibility = 'public';
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_videos_uploader_created ON videos(uploader_id, created_at DESC);
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_videos_norm_title ON videos(LOWER(TRIM(title)));

-- Username trigram search for autocomplete
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_users_username_trgm ON users USING GIN (username gin_trgm_ops);

-- Drop unused / superseded single-column indexes
DROP INDEX CONCURRENTLY IF EXISTS idx_videos_description_trgm;
DROP INDEX CONCURRENTLY IF EXISTS idx_watch_history_updated_at;
DROP INDEX CONCURRENTLY IF EXISTS idx_watch_later_created_at;
DROP INDEX CONCURRENTLY IF EXISTS idx_videos_visibility;
