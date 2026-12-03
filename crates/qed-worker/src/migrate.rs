//! Applying the migrations at start. A migration that cannot take its locks in time
//! (`3080_statement_constants.sql` waits at most 2 s, so that the site's reads do not queue behind
//! it) or loses a deadlock is tried again in this process, with backoff, until a bound. The worker
//! stays up meanwhile: `/healthz` answers `migrating`, `qed_migration_attempts` counts the failed
//! tries, and each one is a log line that names the oldest open transactions (docs/operations.md,
//! "A migration waits for its locks").

use std::time::{Duration, Instant};

/// How long and how often to try again.
#[derive(Debug, Clone, Copy)]
pub struct Retry {
    /// Give up when the next try would start after this much time.
    pub bound: Duration,
    /// The first wait; each next one doubles, up to `max`, with up to a second of jitter.
    pub first: Duration,
    pub max: Duration,
}

impl Default for Retry {
    fn default() -> Retry {
        Retry {
            bound: Duration::from_secs(15 * 60),
            first: Duration::from_secs(5),
            max: Duration::from_secs(60),
        }
    }
}

/// Whether `e` is a migration that could not take its locks (SQLSTATE 55P03) or lost a deadlock
/// (40P01): the same migration can pass once the other session is done.
pub fn busy(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(
            c.downcast_ref::<sqlx::Error>(),
            Some(sqlx::Error::Database(d)) if matches!(d.code().as_deref(), Some("55P03" | "40P01"))
        )
    })
}

/// The oldest open transactions of the database other than this session's: who may hold the
/// locks a migration waits for. `pid`, age in seconds, state, and the start of the query.
async fn holders(pool: &sqlx::PgPool) -> Vec<(i32, f64, Option<String>, Option<String>)> {
    sqlx::query_as(
        "select pid, extract(epoch from now() - xact_start)::float8, state, left(query, 120)
         from pg_stat_activity
         where datname = current_database() and xact_start is not null and pid <> pg_backend_pid()
         order by xact_start limit 5",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

/// Apply the migrations at `url`, trying again as [`Retry`] says when one is [`busy`]. Each try
/// runs on a new connection: sqlx keeps its session advisory lock after a failed migration, and
/// closing the connection ends it. Returns how many tries it took.
pub async fn run(url: &str, retry: Retry) -> anyhow::Result<u32> {
    let start = Instant::now();
    let mut wait = retry.first;
    let mut attempt = 0;
    crate::metrics::migrating(true);
    loop {
        attempt += 1;
        let pool = qed_core::db::connect(url, 1, 600_000).await?;
        let err = match qed_core::db::migrate(&pool).await {
            Ok(()) => {
                pool.close().await;
                crate::metrics::migrating(false);
                return Ok(attempt);
            }
            Err(e) => e,
        };
        let jitter = Duration::from_millis(rand::random::<u64>() % 1000);
        if !busy(&err) || start.elapsed() + wait > retry.bound {
            tracing::error!(attempt, error = %err, "the migrations failed; the worker stops");
            pool.close().await;
            crate::metrics::migrating(false);
            return Err(err);
        }
        let who = holders(&pool).await;
        pool.close().await;
        crate::metrics::migration_failed();
        tracing::warn!(
            attempt,
            error = %err,
            retry_in_secs = (wait + jitter).as_secs_f64(),
            oldest_transactions = ?who,
            "a migration could not take its locks; trying again"
        );
        tokio::time::sleep(wait + jitter).await;
        wait = (wait * 2).min(retry.max);
    }
}
