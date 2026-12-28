//! Vault — PostgreSQL connection pool and schema keeper.

use std::time::Duration;

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection, PgPool};
use tracing::info;
use uuid::Uuid;

const SCHEMA_SQL: &str = include_str!("../schema.sql");

/// Versioned performance indexes & redundant-index cleanups run outside transactions (`CONCURRENTLY`).
const PERF_INDEX_STATEMENTS: &[&str] = &[
    // Reverse & partial FK / lookup indexes
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_subscriptions_subscribed_to_id ON subscriptions(subscribed_to_id)",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_user_activities_video_likes ON user_activities(video_id) WHERE interaction_type = 'like'",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_playlist_videos_video_id ON playlist_videos(video_id)",
    // Notifications composite & FK indexes
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_recipient_created ON notifications(recipient_id, created_at DESC)",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_recipient_unread ON notifications(recipient_id) WHERE is_read = false",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_sender_id ON notifications(sender_id)",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_video_id ON notifications(video_id)",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_notifications_comment_id ON notifications(comment_id)",
    // Scoped chronological indexes matching WHERE user_id = $1 ORDER BY ... DESC
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_watch_history_user_updated ON watch_history(user_id, updated_at DESC)",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_watch_later_user_created ON watch_later(user_id, created_at DESC)",
    // Comments composite & author FK index
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_comments_video_top_created ON comments(video_id, created_at DESC) WHERE parent_comment_id IS NULL",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_comments_author_id ON comments(author_id)",
    // Video feed, creator studio, and Forager normalized-title lookup
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_videos_public_feed ON videos(is_adult, is_short, created_at DESC) WHERE visibility = 'public'",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_videos_uploader_created ON videos(uploader_id, created_at DESC)",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_videos_norm_title ON videos(LOWER(TRIM(title)))",
    // Username trigram search for autocomplete
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_users_username_trgm ON users USING GIN (username gin_trgm_ops)",
    // Drop unused / superseded single-column indexes
    "DROP INDEX CONCURRENTLY IF EXISTS idx_videos_description_trgm",
    "DROP INDEX CONCURRENTLY IF EXISTS idx_watch_history_updated_at",
    "DROP INDEX CONCURRENTLY IF EXISTS idx_watch_later_created_at",
    "DROP INDEX CONCURRENTLY IF EXISTS idx_videos_visibility",
];

pub async fn connect_postgres(database_url: &str) -> Result<PgPool, sqlx::Error> {
    let connect_opts: PgConnectOptions = database_url.parse()?;
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .min_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .idle_timeout(Duration::from_secs(300))
        .max_lifetime(Duration::from_secs(1800))
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                conn.execute(
                    "SET statement_timeout = '5s'; \
                     SET lock_timeout = '2s'; \
                     SET idle_in_transaction_session_timeout = '10s';",
                )
                .await?;
                Ok(())
            })
        })
        .connect_with(connect_opts)
        .await?;

    sqlx::query("SELECT 1").execute(&pool).await?;
    Ok(pool)
}

/// Runs versioned migrations once on a dedicated connection (without the pool's 5s statement timeout)
/// so `ALTER TABLE` never runs on every boot and `CREATE INDEX CONCURRENTLY` does not block writes.
pub async fn ensure_schema(database_url: &str) -> Result<(), sqlx::Error> {
    info!("[Database] Verifying database schema and migrations...");
    // Run a direct connection check first so DNS/TLS/auth errors surface immediately
    // and migrations run outside the pooled 5s statement_timeout.
    let mut conn = PgConnection::connect(database_url).await?;

    let result: Result<(), sqlx::Error> = async {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version TEXT PRIMARY KEY,
                applied_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT CURRENT_TIMESTAMP
            )",
        )
        .execute(&mut conn)
        .await?;

        if !is_migration_applied(&mut conn, "001_initial_schema").await? {
            info!("[Database] Applying migration 001_initial_schema...");
            for stmt in split_sql_statements(SCHEMA_SQL) {
                sqlx::query(&stmt).execute(&mut conn).await?;
            }
            sqlx::query(
                "INSERT INTO schema_migrations (version) VALUES ($1) ON CONFLICT DO NOTHING",
            )
            .bind("001_initial_schema")
            .execute(&mut conn)
            .await?;
        }

        if !is_migration_applied(&mut conn, "002_perf_indexes").await? {
            info!("[Database] Applying migration 002_perf_indexes (CONCURRENTLY)...");
            for stmt in PERF_INDEX_STATEMENTS {
                sqlx::query(stmt).execute(&mut conn).await?;
            }
            sqlx::query(
                "INSERT INTO schema_migrations (version) VALUES ($1) ON CONFLICT DO NOTHING",
            )
            .bind("002_perf_indexes")
            .execute(&mut conn)
            .await?;
        }

        if !is_migration_applied(&mut conn, "003_watch_progress").await? {
            info!("[Database] Applying migration 003_watch_progress...");
            for stmt in [
                "ALTER TABLE watch_history ADD COLUMN IF NOT EXISTS position_seconds DOUBLE PRECISION NOT NULL DEFAULT 0",
                "ALTER TABLE watch_history ADD COLUMN IF NOT EXISTS duration_seconds DOUBLE PRECISION NOT NULL DEFAULT 0",
                "ALTER TABLE watch_history ADD COLUMN IF NOT EXISTS completed BOOLEAN NOT NULL DEFAULT FALSE",
            ] {
                sqlx::query(stmt).execute(&mut conn).await?;
            }
            sqlx::query(
                "INSERT INTO schema_migrations (version) VALUES ($1) ON CONFLICT DO NOTHING",
            )
            .bind("003_watch_progress")
            .execute(&mut conn)
            .await?;
        }

        Ok(())
    }
    .await;

    let _ = conn.close().await;
    result?;
    info!("[Database] Database schema verified successfully.");
    Ok(())
}

async fn is_migration_applied(conn: &mut PgConnection, version: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = $1)",
    )
    .bind(version)
    .fetch_one(conn)
    .await
}

/// Splits raw SQL into executable statements while preserving DO $$ ... $$ blocks.
pub fn split_sql_statements(sql: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut in_dollar_quote = false;

    for line in sql.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("--") {
            continue;
        }
        if line.matches("$$").count() % 2 == 1 {
            in_dollar_quote = !in_dollar_quote;
        }
        current.push_str(line);
        current.push('\n');

        if !in_dollar_quote && trimmed.ends_with(';') {
            let stmt = current.trim().trim_end_matches(';').trim();
            if !stmt.is_empty() {
                statements.push(stmt.to_string());
            }
            current.clear();
        }
    }

    let leftover = current.trim();
    if !leftover.is_empty() {
        statements.push(leftover.to_string());
    }
    statements
}

/// Resolves a video UUID from either a UUID string or a Streamtape `file_id`.
pub async fn resolve_video_uuid(pool: &PgPool, identifier: &str) -> Option<Uuid> {
    if let Ok(id) = Uuid::parse_str(identifier) {
        return Some(id);
    }
    sqlx::query_scalar::<_, Uuid>("SELECT id FROM videos WHERE file_id = $1")
        .bind(identifier)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}

/// Clears cached public feeds and search entries in Valkey.
pub async fn invalidate_feed_cache(cache: &Option<ConnectionManager>) {
    let Some(cache) = cache else { return };
    let mut conn = cache.clone();
    for pattern in [
        "feed:videos:*",
        "search:*",
        "search:auto:*",
        "autocomplete:*",
    ] {
        let mut cursor: u64 = 0;
        loop {
            let res: Result<(u64, Vec<String>), _> = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(pattern)
                .arg("COUNT")
                .arg(100)
                .query_async(&mut conn)
                .await;
            let Ok((next, keys)) = res else { break };
            if !keys.is_empty() {
                let _: Result<(), _> = conn.del(keys).await;
            }
            if next == 0 {
                break;
            }
            cursor = next;
        }
    }
}

/// Clamps pagination parameters to sane bounds.
pub fn page_limit(
    page: Option<i64>,
    limit: Option<i64>,
    default_limit: i64,
    max_limit: i64,
) -> (i64, i64) {
    let p = page.unwrap_or(1).max(1);
    let l = limit.unwrap_or(default_limit).clamp(1, max_limit);
    (p, l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_dollar_quoted_do_blocks() {
        let sample = r#"
-- comment
DO $$ BEGIN CREATE TYPE foo AS ENUM ('a', 'b'); EXCEPTION WHEN duplicate_object THEN NULL; END $$;
CREATE TABLE IF NOT EXISTS bar (id INT);
"#;
        let stmts = split_sql_statements(sample);
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].starts_with("DO $$"));
        assert!(stmts[0].ends_with("END $$"));
        assert!(stmts[1].starts_with("CREATE TABLE"));
    }
}
