-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_user_activities_video_likes ON user_activities(video_id) WHERE interaction_type = 'like';
