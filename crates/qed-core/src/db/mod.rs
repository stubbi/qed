//! The engine's database access: the job queue, candidates, runs and steps, sealed verifications,
//! the log and its heads, witness runs, and the "proved already?" lookup.
//!
//! Queries are checked by the integration tests against a real Postgres (`DATABASE_URL`); see
//! `docs/engine-status.md` for why they are not yet compile-time checked.

pub mod jobs;
pub mod log;
pub mod lookup;
pub mod record;
pub mod registry;
pub mod runs;
pub mod witness;

use sqlx::postgres::{PgPool, PgPoolOptions};

/// Open a pool. `max` connections; every statement times out after `statement_timeout_ms`.
pub async fn connect(url: &str, max: u32, statement_timeout_ms: u64) -> anyhow::Result<PgPool> {
    connect_with(url, max, 10, statement_timeout_ms).await
}

/// [`connect`], waiting at most `acquire_secs` for a free connection.
pub async fn connect_with(
    url: &str,
    max: u32,
    acquire_secs: u64,
    statement_timeout_ms: u64,
) -> anyhow::Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(std::time::Duration::from_secs(acquire_secs))
        .after_connect(move |conn, _| {
            Box::pin(async move {
                sqlx::query(&format!("set statement_timeout = {statement_timeout_ms}"))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(url)
        .await?;
    Ok(pool)
}

/// Apply the migrations in `migrations/`. A database that a later release migrated further still
/// starts this one: migrations are additive, and a rollback runs the previous binary against the
/// newer schema (docs/deployment.md).
pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    let mut m = sqlx::migrate!("../../migrations");
    m.set_ignore_missing(true);
    m.run(pool).await?;
    Ok(())
}

/// The advisory lock that serializes [`create_trgm`]; the test set-ups of qed-doi and qed-review
/// take the same one.
pub const EXTENSION_LOCK: i64 = 7340;

/// Create pg_trgm in `public` when it is missing, one caller at a time. Two concurrent
/// `create extension if not exists` on a database without it collide on pg_extension's unique
/// index; tests that set up schemas of one database in parallel call this first.
pub async fn create_trgm(pool: &PgPool) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(EXTENSION_LOCK)
        .execute(&mut *tx)
        .await?;
    sqlx::query("create extension if not exists pg_trgm schema public")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod testdb {
    use super::*;

    /// A pool on a fresh schema of the database at `DATABASE_URL`, or `None` when it is not set
    /// (the test is skipped). A database that does not answer, or a migration that fails, fails the
    /// test instead of skipping it.
    pub async fn pool() -> Option<PgPool> {
        let url = std::env::var("DATABASE_URL").ok()?;
        Some(pool_at(&url).await)
    }

    /// A pool on a fresh schema of the database at `url`, with every migration applied.
    pub async fn pool_at(url: &str) -> PgPool {
        let admin = connect(url, 2, 60_000)
            .await
            .expect("DATABASE_URL is set, so the database must answer");
        create_trgm(&admin).await.expect("create pg_trgm");
        let schema = format!("t_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("create schema {schema}"))
            .execute(&admin)
            .await
            .expect("create the test's schema");
        let url2 = if url.contains('?') {
            format!("{url}&options=-csearch_path%3D{schema},public")
        } else {
            format!("{url}?options=-csearch_path%3D{schema},public")
        };
        let pool = connect(&url2, 4, 60_000)
            .await
            .expect("connect to the test's schema");
        migrate(&pool)
            .await
            .expect("the migrations apply to a fresh schema");
        pool
    }

    /// Tests set up their schemas in parallel, the first ones on a database that has no pg_trgm
    /// yet, as in CI. Run on a new database, so that the extension is missing.
    #[tokio::test]
    async fn many_test_schemas_set_up_at_once_on_a_new_database() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let admin = connect(&url, 1, 60_000).await.expect("connect");
        let name = format!("qed_race_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("create database {name}"))
            .execute(&admin)
            .await
            .expect("create a database");
        let mut u = url.clone();
        let path_start = u.find("://").map(|i| i + 3).unwrap_or(0);
        let slash = u[path_start..]
            .find('/')
            .map(|i| i + path_start)
            .expect("a database in the URL");
        let end = u[slash..].find('?').map(|i| i + slash).unwrap_or(u.len());
        u.replace_range(slash..end, &format!("/{name}"));
        let tasks: Vec<_> = (0..16)
            .map(|_| {
                let u = u.clone();
                tokio::spawn(async move { pool_at(&u).await.close().await })
            })
            .collect();
        let mut failed = 0;
        for t in tasks {
            failed += usize::from(t.await.is_err());
        }
        sqlx::query(&format!("drop database {name} with (force)"))
            .execute(&admin)
            .await
            .expect("drop the database");
        assert_eq!(failed, 0, "{failed} of 16 set-ups failed");
    }

    /// Rolling back a release runs the older binary against a schema that a newer release
    /// migrated. The older binary must start: migrations are additive (docs/deployment.md).
    #[tokio::test]
    async fn a_database_migrated_by_a_later_release_still_starts() {
        let Some(pool) = pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        sqlx::query(
            "insert into _sqlx_migrations (version, description, success, checksum, execution_time)
             values (99999, 'a later release', true, '\\x00', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        migrate(&pool)
            .await
            .expect("an unknown later migration does not stop the start");
    }
}
