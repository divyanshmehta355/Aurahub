//! Vault — PostgreSQL connection pool and `sqlx::migrate!` runner.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use redis::AsyncCommands;
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use sha2::{Digest, Sha256};
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection, PgPool};
use tracing::{info, warn};
use uuid::Uuid;

const FEED_GEN_KEY: &str = "feed:gen";
const SEARCH_GEN_KEY: &str = "search:gen";
pub const MAX_CACHED_QUERY_CHARS: usize = 80;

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

/// Connects to Valkey with explicit timeouts and bounded retries.
/// Returns `None` on failure so the API degrades gracefully to PostgreSQL instead of exiting.
pub async fn connect_valkey(valkey_url: &str) -> Option<ConnectionManager> {
    if valkey_url.starts_with("redis://")
        && !valkey_url.contains("://localhost")
        && !valkey_url.contains("://127.0.0.1")
        && !valkey_url.contains("@localhost")
        && !valkey_url.contains("@127.0.0.1")
    {
        warn!(
            "[Valkey] VALKEY_URL uses plaintext redis:// for a non-localhost host; prefer rediss:// with authentication in production."
        );
    }

    let client = match redis::Client::open(valkey_url) {
        Ok(c) => c,
        Err(err) => {
            warn!("[Valkey] Invalid VALKEY_URL; continuing without cache: {err}");
            return None;
        }
    };

    let cfg = ConnectionManagerConfig::new()
        .set_connection_timeout(Duration::from_secs(2))
        .set_response_timeout(Duration::from_secs(1))
        .set_max_delay(2000)
        .set_number_of_retries(2);

    let mut manager = match ConnectionManager::new_with_config(client, cfg).await {
        Ok(m) => m,
        Err(err) => {
            warn!("[Valkey] Could not connect; continuing without cache: {err}");
            return None;
        }
    };

    if let Err(err) = redis::cmd("PING")
        .query_async::<String>(&mut manager)
        .await
    {
        warn!("[Valkey] Initial ping failed; continuing without cache: {err}");
        return None;
    }

    info!("[Valkey] Connected with 2s connect / 1s response timeouts.");
    Some(manager)
}

pub fn thumbnail_key(id: &str) -> String {
    format!("thumbnail:{id}")
}

pub fn stream_url_key(id: &str) -> String {
    format!("stream_url:{id}")
}

/// Short SHA-256 hex digest for cache key segments (prevents delimiter injection and key bloat).
pub fn hash_key_part(raw: &str) -> String {
    let digest = Sha256::digest(raw.as_bytes());
    hex::encode(&digest[..8])
}

/// Adds ±12% jitter to a TTL in seconds to reduce synchronized cache expirations.
pub fn ttl_with_jitter(base_secs: u64) -> u64 {
    if base_secs < 10 {
        return base_secs;
    }
    let spread = (base_secs * 12) / 100;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let offset = nanos % (spread * 2 + 1);
    base_secs.saturating_sub(spread).saturating_add(offset).max(1)
}

pub async fn get_cache_gen(cache: &Option<ConnectionManager>, key: &str) -> u64 {
    let Some(cache) = cache else { return 0 };
    let mut conn = cache.clone();
    conn.get::<_, u64>(key).await.unwrap_or(0)
}

pub async fn get_feed_gen(cache: &Option<ConnectionManager>) -> u64 {
    get_cache_gen(cache, FEED_GEN_KEY).await
}

pub async fn get_search_gen(cache: &Option<ConnectionManager>) -> u64 {
    get_cache_gen(cache, SEARCH_GEN_KEY).await
}

/// Deletes cached thumbnail and stream URL entries for both UUID and Streamtape `file_id`.
pub async fn invalidate_video_cache(
    cache: &Option<ConnectionManager>,
    video_id: &str,
    file_id: &str,
) {
    let Some(cache) = cache else { return };
    let mut keys = Vec::with_capacity(4);
    if !video_id.is_empty() {
        keys.push(thumbnail_key(video_id));
        keys.push(stream_url_key(video_id));
    }
    if !file_id.is_empty() && file_id != video_id {
        keys.push(thumbnail_key(file_id));
        keys.push(stream_url_key(file_id));
    }
    if keys.is_empty() {
        return;
    }
    let mut conn = cache.clone();
    let _: Result<(), _> = conn.del(keys).await;
}

/// Invalidates public feed and search caches in O(1) by bumping generation counters.
/// Superseded keys expire naturally via their TTLs (no keyspace `SCAN` loops).
pub async fn invalidate_feed_cache(cache: &Option<ConnectionManager>) {
    let Some(cache) = cache else { return };
    let mut conn = cache.clone();
    let _: Result<(), _> = redis::pipe()
        .atomic()
        .incr(FEED_GEN_KEY, 1_u64)
        .incr(SEARCH_GEN_KEY, 1_u64)
        .query_async(&mut conn)
        .await;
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
