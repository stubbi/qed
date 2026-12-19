//! The interactive lane (ADR 0055, decision 1; docs/verification.md, "The interactive lane").
//!
//! With the lane on, interactive verify jobs ([`super::INTERACTIVE_PRIORITY`]'s band) have a claim
//! and a room of their own. [`claim_interactive`] takes only them, within the lane's room, under a
//! lock of its own; the batch claims take only batch work, within what the room leaves after the
//! lane ([`claim_batch_within`], [`super::claim_elastic_batch`]). A check then never waits for a
//! batch run to end, and batch work never waits for a check. A new interactive job wakes the lane's
//! claim at once through `NOTIFY` on [`INTERACTIVE_CHANNEL`] (migration 0441).

use sqlx::PgPool;

use super::{CLAIM_BATCH, CLAIM_WITHOUT_VERIFY, Job, claimed_job, lock_claim};

/// The channel a queued interactive verify job is announced on, with its id as the payload. A
/// trigger on `jobs` sends it (migration 0441), so every way a job becomes queued and interactive
/// sends it: `native::enqueue`, a resend that raises a draft's job, a course check's retry.
pub const INTERACTIVE_CHANNEL: &str = "qed_interactive_job";

/// The channel a change a person follows is announced on: a candidate's state, or a step of one of
/// its runs. The payload is the candidate's id (migration 0441).
pub const CHECK_CHANNEL: &str = "qed_check";

/// The advisory lock the lane's claims hold, so that two workers never both take the lane's last
/// place. Batch claims hold [`super::CLAIM_LOCK`]; neither waits for the other.
pub const LANE_LOCK: &str = "qed:claim-interactive";

/// Interactive verify jobs that run (SQL, a count). The members of a pair group are one run.
pub const LANE_RUNNING: &str = "select count(distinct coalesce(run_group, id)) from jobs
     where state = 'running' and kind = 'verify' and priority < 0";

/// Batch verify jobs that run (SQL, a count), as [`LANE_RUNNING`].
pub const BATCH_RUNNING: &str = "select count(distinct coalesce(run_group, id)) from jobs
     where state = 'running' and kind = 'verify' and priority >= 0";

/// Take the next ready interactive verify job in claim order (priority, then the time it was due,
/// then its id), along `jobs_interactive_ready`. `waited_ms` is how long it was ready before this
/// claim: since it was queued or due, whichever is later.
const CLAIM_INTERACTIVE: &str = "
    update jobs set state = 'running', locked_by = $1, locked_at = statement_timestamp(),
                    lease_expires_at = statement_timestamp() + make_interval(secs => $2),
                    attempts = attempts + 1, waiting_since = null, run_group = null,
                    updated_at = statement_timestamp()
    where id = (
        select id from jobs
        where state = 'queued' and kind = 'verify' and priority < 0
          and run_after <= statement_timestamp()
        order by priority, run_after, id
        for update skip locked
        limit 1)
    returning id, kind, payload, attempts, max_attempts,
              greatest(0, floor(extract(epoch from
                  statement_timestamp() - greatest(created_at, run_after)) * 1000))::bigint
                  as waited_ms";

/// A job the lane claimed, and how long it was ready before the claim.
#[derive(Debug)]
pub struct LaneClaim {
    pub job: Job,
    pub waited_ms: i64,
}

/// Claim the next ready interactive verify job for `worker`, with a lease of `lease_secs`, while
/// fewer than `room` interactive runs run across all workers (`None`: no limit). Batch work is
/// never taken here, and nothing here waits for a batch claim's lock.
pub async fn claim_interactive(
    pool: &PgPool,
    worker: &str,
    lease_secs: i64,
    room: Option<i64>,
) -> anyhow::Result<Option<LaneClaim>> {
    anyhow::ensure!(room.is_none_or(|n| n >= 0), "negative interactive room");
    let mut tx = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(LANE_LOCK)
        .execute(&mut *tx)
        .await?;
    if let Some(room) = room {
        // Read after the lock, so that the count sees every claim committed under it.
        let running: i64 = sqlx::query_scalar(LANE_RUNNING).fetch_one(&mut *tx).await?;
        if running >= room {
            tx.commit().await?;
            return Ok(None);
        }
    }
    let row = sqlx::query(CLAIM_INTERACTIVE)
        .bind(worker)
        .bind(lease_secs as f64)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    let waited_ms = match &row {
        Some(r) => sqlx::Row::try_get(r, "waited_ms")?,
        None => 0,
    };
    Ok(claimed_job(row)?.map(|job| LaneClaim { job, waited_ms }))
}

/// [`super::claim_within`] with the lane on: batch work only, `verify` jobs while fewer than
/// `verify_budget` batch verify runs run. The lane's runs count against the lane's room, not this
/// budget, and an interactive job is never taken here, so there is no batch turn.
pub async fn claim_batch_within(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &[String],
    lease_secs: i64,
    verify_budget: Option<i64>,
) -> anyhow::Result<Option<Job>> {
    let mut tx = pool.begin().await?;
    lock_claim(&mut tx).await?;
    let within = match verify_budget {
        Some(budget) => {
            let running: i64 = sqlx::query_scalar(BATCH_RUNNING)
                .fetch_one(&mut *tx)
                .await?;
            running < budget
        }
        None => true,
    };
    let statement = if within {
        CLAIM_BATCH
    } else {
        CLAIM_WITHOUT_VERIFY
    };
    let row = sqlx::query(statement)
        .bind(worker)
        .bind(kinds)
        .bind(lease_secs as f64)
        .bind(classes)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    claimed_job(row)
}

#[cfg(test)]
#[path = "lane_tests.rs"]
mod tests;
