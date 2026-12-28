-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_playlist_videos_video_id ON playlist_videos(video_id);
