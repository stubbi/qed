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
    let pool = PgPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(std::time::Duration::from_secs(10))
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

/// Apply the migrations in `migrations/`.
pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::migrate!("../../migrations").run(pool).await?;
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
        let admin = connect(&url, 2, 60_000)
            .await
            .expect("DATABASE_URL is set, so the database must answer");
        sqlx::query("create extension if not exists pg_trgm schema public")
            .execute(&admin)
            .await
            .expect("create pg_trgm");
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
        Some(pool)
    }
}
