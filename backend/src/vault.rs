//! Vault — PostgreSQL connection pool and versioned migration runner.

use std::collections::HashMap;
use std::time::Duration;

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection, PgPool};
use tracing::info;
use uuid::Uuid;

struct Migration {
    version: &'static str,
    sql: &'static str,
}

/// Ordered list of embedded SQL migrations.
/// Prefix a file with `-- no-transaction` for statements like `CREATE INDEX CONCURRENTLY`.
const MIGRATIONS: &[Migration] = &[
    Migration {
        version: "001_initial_schema",
        sql: include_str!("../migrations/001_initial_schema.sql"),
    },
    Migration {
        version: "002_perf_indexes",
        sql: include_str!("../migrations/002_perf_indexes.sql"),
    },
    Migration {
        version: "003_watch_progress",
        sql: include_str!("../migrations/003_watch_progress.sql"),
    },
];

fn is_transactional(sql: &str) -> bool {
    !sql.lines()
        .take(5)
        .any(|line| line.trim().eq_ignore_ascii_case("-- no-transaction"))
}

fn migration_checksum(sql: &str) -> String {
    // Normalize CRLF -> LF so checksums match across Windows and Linux Docker builds.
    let normalized = sql.replace("\r\n", "\n");
    let digest = Sha256::digest(normalized.as_bytes());
    hex::encode(digest)
}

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

/// Runs versioned migrations from `backend/migrations/*.sql` once on a dedicated connection
/// (without the pool's 5s statement timeout). Normal migrations run inside a transaction;
/// files marked `-- no-transaction` (e.g. `CONCURRENTLY`) run statement-by-statement.
pub async fn ensure_schema(database_url: &str) -> Result<(), sqlx::Error> {
    info!("[Database] Verifying database schema and migrations...");
    let mut conn = PgConnection::connect(database_url).await?;

    let result: Result<(), sqlx::Error> = async {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version TEXT PRIMARY KEY,
                checksum TEXT,
                applied_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT CURRENT_TIMESTAMP
            )",
        )
        .execute(&mut conn)
        .await?;
        sqlx::query("ALTER TABLE schema_migrations ADD COLUMN IF NOT EXISTS checksum TEXT")
            .execute(&mut conn)
            .await?;

        let rows: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT version, checksum FROM schema_migrations")
                .fetch_all(&mut conn)
                .await?;
        let applied: HashMap<String, Option<String>> = rows.into_iter().collect();

        for migration in MIGRATIONS {
            let checksum = migration_checksum(migration.sql);
            if let Some(existing) = applied.get(migration.version) {
                match existing {
                    Some(stored) if stored != &checksum => {
                        return Err(sqlx::Error::Protocol(format!(
                            "Migration {} checksum mismatch: expected {stored}, found {checksum}. \
                             Do not modify already-applied migrations; add a new migration file instead.",
                            migration.version
                        )));
                    }
                    None => {
                        sqlx::query(
                            "UPDATE schema_migrations SET checksum = $1 WHERE version = $2",
                        )
                        .bind(&checksum)
                        .bind(migration.version)
                        .execute(&mut conn)
                        .await?;
                    }
                    _ => {}
                }
                continue;
            }

            let stmts = split_sql_statements(migration.sql);
            if is_transactional(migration.sql) {
                info!(
                    "[Database] Applying migration {} (transactional, {} statements)...",
                    migration.version,
                    stmts.len()
                );
                let mut tx = conn.begin().await?;
                for stmt in &stmts {
                    sqlx::query(stmt).execute(&mut *tx).await?;
                }
                sqlx::query(
                    "INSERT INTO schema_migrations (version, checksum) VALUES ($1, $2)",
                )
                .bind(migration.version)
                .bind(&checksum)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
            } else {
                info!(
                    "[Database] Applying migration {} (no-transaction, {} statements)...",
                    migration.version,
                    stmts.len()
                );
                for stmt in &stmts {
                    sqlx::query(stmt).execute(&mut conn).await?;
                }
                sqlx::query(
                    "INSERT INTO schema_migrations (version, checksum) VALUES ($1, $2)",
                )
                .bind(migration.version)
                .bind(&checksum)
                .execute(&mut conn)
                .await?;
            }
        }

        Ok(())
    }
    .await;

    let _ = conn.close().await;
    result?;
    info!("[Database] Database schema verified successfully.");
    Ok(())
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

    #[test]
    fn migrations_are_ordered_unique_and_properly_flagged() {
        let mut prev = "";
        for m in MIGRATIONS {
            assert!(
                m.version > prev,
                "migrations must be strictly sorted: {} <= {}",
                m.version,
                prev
            );
            prev = m.version;
            assert!(!split_sql_statements(m.sql).is_empty());
        }
        assert!(is_transactional(MIGRATIONS[0].sql));
        assert!(!is_transactional(MIGRATIONS[1].sql));
        assert!(is_transactional(MIGRATIONS[2].sql));
    }

    #[test]
    fn checksum_ignores_crlf_differences() {
        assert_eq!(
            migration_checksum("SELECT 1;\r\nSELECT 2;\r\n"),
            migration_checksum("SELECT 1;\nSELECT 2;\n")
        );
    }
}
