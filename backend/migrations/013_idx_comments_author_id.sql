-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_comments_author_id ON comments(author_id);
