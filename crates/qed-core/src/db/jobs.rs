//! The job queue in Postgres.
//!
//! A worker claims the next ready job with `FOR UPDATE SKIP LOCKED` and holds it with a lease,
//! which it renews while it works. A job whose lease runs out (its worker died) is ready again.
//! A failed attempt waits with exponential backoff; after `max_attempts` the job is `failed` and
//! says why. An idempotency key makes enqueueing the same work twice a no-op.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct Job {
    pub id: Uuid,
    pub kind: String,
    pub payload: Value,
    pub attempts: i32,
    pub max_attempts: i32,
}

#[derive(Debug, Clone)]
pub struct NewJob<'a> {
    pub kind: &'a str,
    pub payload: Value,
    /// Lower runs first.
    pub priority: i32,
    pub idempotency_key: Option<String>,
    pub run_after: Option<DateTime<Utc>>,
    pub max_attempts: i32,
    /// `S`, `M`, `L` or `XL`; workers take only the classes they have room for.
    pub cost_class: &'a str,
}

impl<'a> NewJob<'a> {
    pub fn new(kind: &'a str, payload: Value) -> NewJob<'a> {
        NewJob {
            kind,
            payload,
            priority: 100,
            idempotency_key: None,
            run_after: None,
            max_attempts: 5,
            cost_class: "M",
        }
    }
}

/// Enqueue a job. With an idempotency key already used by a job that is not finished, returns
/// that job's id and enqueues nothing.
pub async fn enqueue(pool: &PgPool, job: NewJob<'_>) -> anyhow::Result<Uuid> {
    let row = sqlx::query(
        "insert into jobs (kind, payload, priority, idempotency_key, run_after, max_attempts, cost_class)
         values ($1, $2, $3, $4, coalesce($5, now()), $6, $7)
         on conflict (idempotency_key) where idempotency_key is not null do nothing
         returning id",
    )
    .bind(job.kind)
    .bind(&job.payload)
    .bind(job.priority)
    .bind(&job.idempotency_key)
    .bind(job.run_after)
    .bind(job.max_attempts)
    .bind(job.cost_class)
    .fetch_optional(pool)
    .await?;
    if let Some(r) = row {
        return Ok(r.try_get("id")?);
    }
    let r = sqlx::query("select id from jobs where idempotency_key = $1")
        .bind(&job.idempotency_key)
        .fetch_one(pool)
        .await?;
    Ok(r.try_get("id")?)
}

/// Claim the next ready job of one of `kinds` and cost `classes` for `worker`, with a lease of
/// `lease_secs`. Cheaper classes go first at equal priority, so one large project never holds up
/// the small ones.
pub async fn claim(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &[String],
    lease_secs: i64,
) -> anyhow::Result<Option<Job>> {
    let row = sqlx::query(
        "update jobs set state = 'running', locked_by = $1, locked_at = now(),
                lease_expires_at = now() + make_interval(secs => $3), attempts = attempts + 1, updated_at = now()
         where id = (
             select id from jobs
             where state = 'queued' and run_after <= now() and kind = any($2) and cost_class = any($4)
             order by priority, cost_class, run_after
             for update skip locked
             limit 1)
         returning id, kind, payload, attempts, max_attempts",
    )
    .bind(worker)
    .bind(kinds)
    .bind(lease_secs as f64)
    .bind(classes)
    .fetch_optional(pool)
    .await?;
    row.map(|r| {
        Ok(Job {
            id: r.try_get("id")?,
            kind: r.try_get("kind")?,
            payload: r.try_get("payload")?,
            attempts: r.try_get("attempts")?,
            max_attempts: r.try_get("max_attempts")?,
        })
    })
    .transpose()
}

/// Renew a lease. False when the job is no longer this worker's (its lease ran out and another
/// worker took it): the caller must stop and write nothing.
pub async fn heartbeat(
    pool: &PgPool,
    id: Uuid,
    worker: &str,
    lease_secs: i64,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "update jobs set lease_expires_at = now() + make_interval(secs => $3), updated_at = now()
         where id = $1 and locked_by = $2 and state = 'running'",
    )
    .bind(id)
    .bind(worker)
    .bind(lease_secs as f64)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Mark a job done, in the caller's transaction when it has one.
pub async fn complete<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    worker: &str,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "update jobs set state = 'done', finished_at = now(), lease_expires_at = null, updated_at = now(), last_error = null
         where id = $1 and locked_by = $2 and state = 'running'",
    )
    .bind(id)
    .bind(worker)
    .execute(exec)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Finish a job whose run ended in a fault. A fault is no verdict, so the job is queued again after
/// a backoff while attempts remain, and done after the last one. Returns false when the lease was
/// lost.
pub async fn retry_fault<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    worker: &str,
    reason: &str,
) -> anyhow::Result<bool> {
    let reason: String = reason.chars().take(4000).collect();
    let r = sqlx::query(
        "update jobs set
            state = case when attempts < max_attempts then 'queued' else 'done' end,
            run_after = case when attempts < max_attempts
                then now() + make_interval(secs => least(3600, 30 * power(2, greatest(attempts, 1) - 1)))
                else run_after end,
            finished_at = case when attempts < max_attempts then null else now() end,
            locked_by = null, lease_expires_at = null, last_error = $3, updated_at = now()
         where id = $1 and locked_by = $2 and state = 'running'",
    )
    .bind(id)
    .bind(worker)
    .bind(&reason)
    .execute(exec)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Backoff before attempt `attempts + 1`: 30 s, 1 min, 2 min, … capped at 1 hour.
pub fn backoff_secs(attempts: i32) -> i64 {
    let a = attempts.clamp(1, 20) as u32;
    (30i64 << (a - 1)).min(3600)
}

/// Record a failed attempt: queued again after a backoff, or `failed` after the last attempt.
pub async fn fail(pool: &PgPool, id: Uuid, worker: &str, error: &str) -> anyhow::Result<()> {
    let row = sqlx::query("select attempts, max_attempts from jobs where id = $1 and locked_by = $2 and state = 'running'")
        .bind(id)
        .bind(worker)
        .fetch_optional(pool)
        .await?;
    let Some(row) = row else { return Ok(()) };
    let attempts: i32 = row.try_get("attempts")?;
    let max: i32 = row.try_get("max_attempts")?;
    let error: String = error.chars().take(4000).collect();
    if attempts >= max {
        sqlx::query(
            "update jobs set state = 'failed', last_error = $2, finished_at = now(), lease_expires_at = null, updated_at = now()
             where id = $1",
        )
        .bind(id)
        .bind(&error)
        .execute(pool)
        .await?;
    } else {
        sqlx::query(
            "update jobs set state = 'queued', last_error = $2, locked_by = null, lease_expires_at = null,
                    run_after = now() + make_interval(secs => $3), updated_at = now()
             where id = $1",
        )
        .bind(id)
        .bind(&error)
        .bind(backoff_secs(attempts) as f64)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Put jobs whose lease ran out back in the queue (or fail them after their last attempt).
/// Returns how many were released.
pub async fn release_expired(pool: &PgPool) -> anyhow::Result<u64> {
    // The runs those workers left behind are abandoned in the same statement.
    let n: i64 = sqlx::query_scalar(
        "with released as (
            update jobs set state = case when attempts >= max_attempts then 'failed' else 'queued' end,
                   last_error = 'the worker stopped renewing its lease', locked_by = null, lease_expires_at = null,
                   finished_at = case when attempts >= max_attempts then now() else null end,
                   run_after = now(), updated_at = now()
            where state = 'running' and lease_expires_at < now()
            returning id
         ), left_behind as (
            update runs set state = 'abandoned', finished_at = now(), updated_at = now()
            where state = 'running' and job_id in (select id from released)
            returning id
         )
         select count(*) from released",
    )
    .fetch_one(pool)
    .await?;
    Ok(n as u64)
}

/// Counts by state, for metrics.
pub async fn counts(pool: &PgPool) -> anyhow::Result<Vec<(String, String, i64)>> {
    let rows = sqlx::query("select kind, state, count(*) as n from jobs group by kind, state")
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("kind")?, r.try_get("state")?, r.try_get("n")?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn backoff_doubles_and_is_capped() {
        assert_eq!(backoff_secs(1), 30);
        assert_eq!(backoff_secs(2), 60);
        assert_eq!(backoff_secs(3), 120);
        assert_eq!(backoff_secs(10), 3600);
        assert_eq!(backoff_secs(0), 30);
    }

    #[tokio::test]
    async fn claim_lease_retry_and_idempotency() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let mut j = NewJob::new("verify", json!({"candidate": 1}));
        j.idempotency_key = Some("verify:1".into());
        j.max_attempts = 2;
        let a = enqueue(&pool, j.clone()).await.unwrap();
        let b = enqueue(&pool, j.clone()).await.unwrap();
        assert_eq!(a, b, "the same key enqueues once");
        let kinds = vec!["verify".to_string()];
        let classes = vec!["S".to_string(), "M".to_string()];
        let got = claim(&pool, "w1", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((got.id, got.attempts), (a, 1));
        assert!(
            claim(&pool, "w2", &kinds, &classes, 60)
                .await
                .unwrap()
                .is_none(),
            "a claimed job is not handed out twice"
        );
        assert!(heartbeat(&pool, a, "w1", 60).await.unwrap());
        assert!(!heartbeat(&pool, a, "w2", 60).await.unwrap());
        fail(&pool, a, "w1", "boom").await.unwrap();
        // backoff: not ready yet
        assert!(
            claim(&pool, "w2", &kinds, &classes, 60)
                .await
                .unwrap()
                .is_none()
        );
        sqlx::query("update jobs set run_after = now() where id = $1")
            .bind(a)
            .execute(&pool)
            .await
            .unwrap();
        let again = claim(&pool, "w2", &kinds, &classes, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.attempts, 2);
        // the lease runs out: the job is released, and as it was the last attempt, it fails
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert_eq!(release_expired(&pool).await.unwrap(), 1);
        let state: String = sqlx::query_scalar("select state from jobs where id = $1")
            .bind(a)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(state, "failed");
        assert!(
            !complete(&pool, a, "w2").await.unwrap(),
            "a worker that lost its lease writes nothing"
        );
        // a class the worker does not take stays queued
        let mut xl = NewJob::new("verify", json!({}));
        xl.cost_class = "XL";
        enqueue(&pool, xl).await.unwrap();
        assert!(
            claim(&pool, "w3", &kinds, &classes, 60)
                .await
                .unwrap()
                .is_none()
        );
        // a fault is retried after a backoff while attempts remain, then the job is done
        let mut f = NewJob::new("verify", json!({"candidate": 2}));
        f.max_attempts = 2;
        let f = enqueue(&pool, f).await.unwrap();
        claim(&pool, "w4", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert!(retry_fault(&pool, f, "w4", "out of memory").await.unwrap());
        let (state, wait): (String, f64) = sqlx::query_as(
            "select state, extract(epoch from run_after - now())::float8 from jobs where id = $1",
        )
        .bind(f)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(state, "queued");
        assert!(wait > 20.0, "it waits before the next attempt");
        sqlx::query("update jobs set run_after = now() where id = $1")
            .bind(f)
            .execute(&pool)
            .await
            .unwrap();
        claim(&pool, "w4", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert!(retry_fault(&pool, f, "w4", "out of memory").await.unwrap());
        let state: String = sqlx::query_scalar("select state from jobs where id = $1")
            .bind(f)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(state, "done", "after the last attempt the fault stands");
    }
}
