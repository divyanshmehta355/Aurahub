-- no-transaction
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_subscriptions_subscribed_to_id ON subscriptions(subscribed_to_id);
