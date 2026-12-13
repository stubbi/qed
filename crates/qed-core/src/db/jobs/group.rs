//! Claiming a pair group (ADR 0046). A worker that claimed a verify job may claim more ready
//! verify jobs to run with it as one group run: private statement pairs of one account's
//! verification batches, in one environment and cost class, each on its first attempt. Every
//! member keeps its own job and lease; `run_group` names the group, so that a group run counts as
//! one run against the cluster's room and its volume as one running run's.

use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{Job, claimed_job, lock_claim};

/// What the members of a group share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupKey {
    pub owner: Uuid,
    pub environment: String,
    pub cost_class: String,
}

/// The verify jobs a group may hold, over `jobs j`, `verification_batch_items i` and
/// `candidates c` (SQL). A job a sweep made names its environment and re-checks a verdict; a
/// registry recapture names its retry; neither is grouped.
macro_rules! groupable {
    () => {
        "j.kind = 'verify' and not (j.payload ? 'environment')
           and not (j.payload ? 'registry_capture_retry')
           and c.visibility = 'private' and c.owner_id is not null
           and c.payload->'spec'->>'kind' = 'pair'
           and coalesce(c.payload->'spec'->>'style', 'statement') = 'statement'
           and c.payload->>'environment' is not null"
    };
}

const LEAD: &str = concat!(
    "select c.owner_id, c.payload->>'environment' as environment, j.cost_class
     from jobs j
     join verification_batch_items i on i.job_id = j.id
     join candidates c on c.id = i.candidate_id
     where j.id = $1 and j.locked_by = $2 and j.state = 'running' and j.attempts = 1 and ",
    groupable!()
);

const FOLLOWERS: &str = concat!(
    "update jobs set state = 'running', locked_by = $1, locked_at = statement_timestamp(),
            lease_expires_at = statement_timestamp() + make_interval(secs => $3),
            attempts = attempts + 1, waiting_since = null, updated_at = statement_timestamp(),
            run_group = $2
     where id = any(array(
         select j.id from jobs j
         join verification_batch_items i on i.job_id = j.id
         join candidates c on c.id = i.candidate_id
         where j.state = 'queued' and j.run_after <= statement_timestamp() and j.attempts = 0
           and j.cost_class = $4 and c.owner_id = $5 and c.payload->>'environment' = $6 and ",
    groupable!(),
    " order by j.priority, j.run_after, j.id
         for update of j skip locked
         limit $7))
     returning id, kind, payload, attempts, max_attempts"
);

/// The key `lead` groups by: `None` unless `worker` holds it on its first attempt and it may be
/// grouped at all.
pub async fn group_key(
    pool: &PgPool,
    worker: &str,
    lead: &Job,
) -> anyhow::Result<Option<GroupKey>> {
    let row = sqlx::query(LEAD)
        .bind(lead.id)
        .bind(worker)
        .fetch_optional(pool)
        .await?;
    row.map(|r| {
        Ok(GroupKey {
            owner: r.try_get("owner_id")?,
            environment: r.try_get("environment")?,
            cost_class: r.try_get("cost_class")?,
        })
    })
    .transpose()
}

/// Claim up to `limit` followers of `lead` that share `key`, and mark the lead and them as
/// members of `group`. Returns the followers; none when `worker` no longer holds the lead.
pub async fn claim_group(
    pool: &PgPool,
    worker: &str,
    lead: Uuid,
    key: &GroupKey,
    group: Uuid,
    limit: i64,
    lease_secs: i64,
) -> anyhow::Result<Vec<Job>> {
    let mut tx = pool.begin().await?;
    lock_claim(&mut tx).await?;
    let held = sqlx::query(
        "update jobs set run_group = $3, updated_at = statement_timestamp()
         where id = $1 and locked_by = $2 and state = 'running'",
    )
    .bind(lead)
    .bind(worker)
    .bind(group)
    .execute(&mut *tx)
    .await?;
    if held.rows_affected() != 1 || limit <= 0 {
        tx.commit().await?;
        return Ok(vec![]);
    }
    let rows = sqlx::query(FOLLOWERS)
        .bind(worker)
        .bind(group)
        .bind(lease_secs as f64)
        .bind(&key.cost_class)
        .bind(key.owner)
        .bind(&key.environment)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut followers = Vec::with_capacity(rows.len());
    for row in rows {
        followers.extend(claimed_job(Some(row))?);
    }
    Ok(followers)
}

/// The running runs' ids as the reaper and the room see them: every running run, and every
/// running group, whose volume is named after the group (SQL).
pub const RUNNING_RUNS: &str = "select id::text from runs where state = 'running'
     union select distinct run_group::text from jobs where state = 'running' and run_group is not null";

#[cfg(test)]
#[path = "group_tests.rs"]
mod tests;
