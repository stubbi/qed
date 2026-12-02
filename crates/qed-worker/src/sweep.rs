//! Re-verification sweeps: when an environment changes (a new Lean or Mathlib release, a new kernel
//! profile), and a random sample every day, candidates are verified again. A sweep enqueues verify
//! jobs; their runs are new verifications beside the old ones, and nothing earlier is changed.

use qed_core::db::jobs::{self, NewJob};
use serde_json::json;
use sqlx::Row;

use crate::app::App;

/// Enqueue verify jobs for `candidates` (ids), with an idempotency key per sweep.
pub async fn enqueue_verify(
    pool: &sqlx::PgPool,
    candidates: &[uuid::Uuid],
    sweep: &str,
    priority: i32,
) -> anyhow::Result<usize> {
    let mut n = 0;
    for c in candidates {
        let class: String = sqlx::query_scalar("select cost_class from candidates where id = $1")
            .bind(c)
            .fetch_one(pool)
            .await?;
        let mut j = NewJob::new("verify", json!({"candidate": c.to_string()}));
        j.idempotency_key = Some(format!("verify:{c}:{sweep}"));
        j.priority = priority;
        j.cost_class = match class.as_str() {
            "S" => "S",
            "L" => "L",
            "XL" => "XL",
            _ => "M",
        };
        jobs::enqueue(pool, j).await?;
        sqlx::query("update candidates set state = 'queued', updated_at = now() where id = $1 and state in ('new', 'verified', 'failed', 'fault')")
            .bind(c)
            .execute(pool)
            .await?;
        n += 1;
    }
    Ok(n)
}

/// A sweep job: `{"reason": "environment", "environment": "<id>"}` re-verifies every candidate last
/// verified in another environment of the same toolchain family; `{"reason": "sample", "size": N}`
/// re-verifies N random verified candidates.
pub async fn run(app: &App, job: &jobs::Job) -> anyhow::Result<()> {
    let reason = job.payload["reason"].as_str().unwrap_or("sample");
    let ids: Vec<uuid::Uuid> = match reason {
        "environment" => {
            let env = job.payload["environment"].as_str().unwrap_or_default();
            sqlx::query(
                "select distinct c.id from candidates c join verifications v on v.candidate_id = c.id
                 where c.state = 'verified' and v.environment_id <> $1 and v.runner = 'qed'",
            )
            .bind(env)
            .fetch_all(&app.pool)
            .await?
            .iter()
            .map(|r| r.try_get("id"))
            .collect::<Result<_, _>>()?
        }
        _ => {
            let size = job.payload["size"].as_i64().unwrap_or(20);
            sqlx::query(
                "select id from candidates where state = 'verified' order by random() limit $1",
            )
            .bind(size)
            .fetch_all(&app.pool)
            .await?
            .iter()
            .map(|r| r.try_get("id"))
            .collect::<Result<_, _>>()?
        }
    };
    let tag = format!("sweep-{}", job.id);
    let n = enqueue_verify(&app.pool, &ids, &tag, 200).await?;
    tracing::info!(reason, enqueued = n, "sweep");
    jobs::complete(&app.pool, job.id, &app.config.worker_id).await?;
    Ok(())
}
