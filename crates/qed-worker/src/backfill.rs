//! Statement constants for theorems recorded before QED kept them (`migrations/3080`).
//!
//! `mentions:` searches the statement constants each run writes from the exported type. A theorem
//! recorded earlier has none, so `mentions:` never lists it. Two automatic paths fill them, both
//! exact:
//!
//! 1. **This job**, daily: a declaration with recorded constants and the same `statement_sha256`
//!    has exactly the same ones, because the hash covers the sorted names of every constant the
//!    type mentions (docs/verification.md, "Hashes"). It copies them to the theorem's latest
//!    declaration and to the theorem. Only declarations of public QED project runs are copied
//!    from: a pair records the constants of the statement its page shows, which for a
//!    `def … : Prop` target are the value's, not the type's, and a private run's must not show
//!    through a public theorem.
//! 2. **The `statement_constants` sweep** (`sweep::run`) queues a new run, within a daily budget,
//!    for candidates whose listed theorems still have none. A run records them as every run does.
//!
//! Stored exports are not read: a project's export holds `Init`, `Std` and `Lean`, about 330 MiB
//! on Lean 4.36, above `QED_KEEP_EXPORTS_UP_TO` (256 MiB), so none is kept to read from. Nothing is
//! guessed from the printed statement or from `uses`, which mixes in the proof.
//!
//! The job reads only data QED wrote and holds no verdict. It walks the listed theorems in id
//! order, a batch per job. Each job queues the next, keyed by its own id, in the transaction that
//! completes it, so a batch that runs twice queues one successor and fills nothing twice. A job
//! that fails is retried by the queue; the next day's job walks again from the start, so nothing
//! waits for a person.

use qed_core::db::jobs::{self, NewJob};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::app::App;

/// The job's kind in the queue.
pub const KIND: &str = "statement_constants";

/// Theorems per job.
const BATCH: i64 = 500;

/// What one batch did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Batch {
    /// The last theorem the batch looked at: where the next one starts. None when there was
    /// nothing left to look at.
    pub last: Option<Uuid>,
    /// Listed theorems without statement constants that the batch looked at.
    pub seen: usize,
    /// Of those, filled from a declaration with the same statement hash.
    pub filled: usize,
}

/// Queue today's walk: one per `every` seconds (a day by default), whatever the number of workers.
pub async fn schedule(pool: &PgPool, every: u64) -> anyhow::Result<bool> {
    let every = every.max(60);
    let slot = chrono::Utc::now().timestamp() / every as i64;
    let mut j = NewJob::new(KIND, json!({"filled": 0, "left": 0}));
    j.idempotency_key = Some(format!("{KIND}:{every}:{slot}"));
    j.cost_class = "S";
    j.priority = 400;
    Ok(jobs::enqueue_new(pool, j).await?.1)
}

/// Run one job: renew the lease, fill a batch, then queue the next with the cursor and the
/// running totals and complete this one, in one transaction.
pub async fn run(app: &App, job: &jobs::Job) -> anyhow::Result<()> {
    let worker = &app.config.worker_id;
    anyhow::ensure!(
        jobs::heartbeat(&app.pool, job.id, worker, app.config.lease_secs).await?,
        "the lease of job {} was lost",
        job.id
    );
    let after: Option<Uuid> = job.payload["after"].as_str().and_then(|s| s.parse().ok());
    let b = fill_batch(&app.pool, after, BATCH).await?;
    let filled = job.payload["filled"].as_u64().unwrap_or(0) + b.filled as u64;
    let left = job.payload["left"].as_u64().unwrap_or(0) + (b.seen - b.filled) as u64;
    tracing::info!(
        seen = b.seen,
        filled = b.filled,
        filled_so_far = filled,
        left_so_far = left,
        "statement constants copied by statement hash"
    );
    let mut tx = app.pool.begin().await?;
    if let Some(last) = b.last {
        enqueue_next(&mut tx, job.id, last, filled, left).await?;
    }
    anyhow::ensure!(
        jobs::complete(&mut *tx, job.id, worker).await?,
        "the lease of job {} was lost",
        job.id
    );
    tx.commit().await?;
    Ok(())
}

/// Queue the job after `current`, keyed by `current`'s id: a batch that runs again queues the
/// same successor, so the walk never forks.
pub async fn enqueue_next(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    current: Uuid,
    last: Uuid,
    filled: u64,
    left: u64,
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into jobs (kind, payload, priority, idempotency_key, cost_class)
         values ($1, $2, 400, $3, 'S')
         on conflict (idempotency_key) where idempotency_key is not null do nothing",
    )
    .bind(KIND)
    .bind(json!({"after": last, "filled": filled, "left": left}))
    .bind(format!("{KIND}:after:{current}"))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Fill the statement constants of up to `limit` listed theorems of public projects after
/// `after` (in id order) that have none, from declarations of project runs with the same
/// statement hash. Only a declaration of a project run is filled: a pair records the statement
/// its page shows, which for a `def … : Prop` target is not the statement its hash covers.
pub async fn fill_batch(pool: &PgPool, after: Option<Uuid>, limit: i64) -> anyhow::Result<Batch> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "select t.id from theorems t
         where ($1::uuid is null or t.id > $1) and t.statement_constants is null
           and t.status in ('verified', 'conditional') and t.visibility = 'public'
           and exists (select 1 from projects p where p.id = t.project_id and p.visibility = 'public')
         order by t.id limit $2",
    )
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let mut b = Batch {
        last: ids.last().copied(),
        seen: ids.len(),
        filled: 0,
    };
    if ids.is_empty() {
        return Ok(b);
    }
    let mut tx = pool.begin().await?;
    sqlx::query(
        "update declarations d set statement_constants = peer.statement_constants
         from (select distinct on (d0.id) d0.id, x.statement_constants
               from theorems t
               join declarations d0 on d0.id = t.latest_declaration_id
               join verifications v0 on v0.id = d0.verification_id and v0.kind = 'project'
               join declarations x on x.statement_sha256 = d0.statement_sha256
                                  and x.statement_constants is not null
               join verifications vx on vx.id = x.verification_id and vx.kind = 'project'
                                    and vx.visibility = 'public' and vx.runner = 'qed'
               where t.id = any($1) and d0.statement_constants is null and d0.statement_sha256 <> ''
               order by d0.id, x.id) peer
         where d.id = peer.id and d.statement_constants is null",
    )
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    b.filled = sqlx::query(
        "update theorems t set statement_constants = d.statement_constants
         from declarations d
         where d.id = t.latest_declaration_id and t.id = any($1)
           and t.statement_constants is null and d.statement_constants is not null",
    )
    .bind(&ids)
    .execute(&mut *tx)
    .await?
    .rows_affected() as usize;
    tx.commit().await?;
    Ok(b)
}
