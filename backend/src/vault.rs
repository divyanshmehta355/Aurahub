//! Vault — PostgreSQL connection pool and `sqlx::migrate!` runner.

use std::time::Duration;

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection, PgPool};
use tracing::info;
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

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

/// Runs embedded `backend/migrations/*.sql` migrations via `sqlx::migrate!` on a direct
/// connection (outside the pool's 5s `statement_timeout`).
pub async fn ensure_schema(database_url: &str) -> Result<(), sqlx::Error> {
    info!("[Database] Verifying database schema and migrations...");
    let mut conn = PgConnection::connect(database_url).await?;
    let result = MIGRATOR
        .run(&mut conn)
        .await
        .map_err(|err| sqlx::Error::Migrate(Box::new(err)));
    let _ = conn.close().await;
    result?;
    info!("[Database] Database schema verified successfully.");
    Ok(())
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
    fn embedded_migrations_are_valid_and_no_tx_are_single_statement() {
        let mut prev = 0_i64;
        for m in MIGRATOR.iter() {
            assert!(m.version > prev, "versions must be strictly increasing");
            prev = m.version;
            if m.no_tx {
                let stmts = m
                    .sql
                    .lines()
                    .filter(|l| !l.trim().is_empty() && !l.trim().starts_with("--"))
                    .collect::<Vec<_>>();
                assert_eq!(
                    stmts.len(),
                    1,
                    "migration {} is -- no-transaction and must hold a single statement for sqlx/PostgreSQL",
                    m.version
                );
            }
        }
    }
}
