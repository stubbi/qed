//! Claiming a pair group (ADR 0046). A worker that claimed a verify job may claim more ready
//! verify jobs to run with it as one group run: private statement pairs of one account's
//! verification batches, in one environment, cost class and priority, each on its first attempt.
//! A run cut off because its worker stopped uses no attempt while the job has interruptions left
//! ([`super::MAX_INTERRUPTIONS`]), so a job whose group run was cut off joins a group again.
//! Every member keeps its own job and lease; `run_group` names the group, so that a group run
//! counts as one run against the cluster's room and its volume as one running run's. A member
//! that leaves the group before its verdict goes back to the queue to run alone
//! ([`requeue_alone`]), and a lead left without followers leaves its group ([`leave_group`]), so
//! that every run alone counts as the run it is.

use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{Job, claimed_job, lock_claim};

/// What the members of a group share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupKey {
    pub owner: Uuid,
    pub environment: String,
    pub cost_class: String,
    /// Followers have the lead's priority, so that a group never mixes items an operator moved
    /// ahead with the backlog behind them.
    pub priority: i32,
}

/// The jobs `j` a group may hold (SQL): a verify job with a group key that may still join a
/// group, made by no sweep (which names its environment) and no registry recapture (which names
/// its retry), whose batch item is a private statement pair of that account in that environment.
/// The key is set when the batch is accepted; the candidate is checked again here, for each job
/// read, by a scalar subquery (a job has at most one batch item), which the planner keeps per
/// row: an `exists` would become a join over every item of the account.
macro_rules! groupable {
    () => {
        "j.kind = 'verify' and j.group_owner is not null and not j.alone_only
           and not (j.payload ? 'environment')
           and not (j.payload ? 'registry_capture_retry')
           and coalesce((
               select c.visibility = 'private' and c.owner_id = j.group_owner
                      and c.payload->'spec'->>'kind' = 'pair'
                      and coalesce(c.payload->'spec'->>'style', 'statement') = 'statement'
                      and c.payload->>'environment' = j.group_environment
               from verification_batch_items i
               join candidates c on c.id = i.candidate_id
               where i.job_id = j.id), false)"
    };
}

const LEAD: &str = concat!(
    "select j.group_owner, j.group_environment, j.cost_class, j.priority
     from jobs j
     where j.id = $1 and j.locked_by = $2 and j.state = 'running' and j.attempts = 1 and ",
    groupable!()
);

/// The ids of a group's followers (SQL, with the placeholders of cost class, owner, environment,
/// limit and priority), read through `jobs_groupable` in claim order and no further than the
/// limit, locked as they are read.
macro_rules! follower_ids {
    ($class:literal, $owner:literal, $environment:literal, $limit:literal, $priority:literal) => {
        concat!(
            "select j.id from jobs j
             where j.group_owner = ",
            $owner,
            " and j.group_environment = ",
            $environment,
            " and j.cost_class = ",
            $class,
            " and j.priority = ",
            $priority,
            " and j.state = 'queued' and j.attempts = 0 and j.resume_run is null
               and j.run_after <= statement_timestamp() and ",
            groupable!(),
            " order by j.run_after, j.id
             for update of j skip locked
             limit ",
            $limit
        )
    };
}

const FOLLOWERS: &str = concat!(
    "update jobs set state = 'running', locked_by = $1, locked_at = statement_timestamp(),
            lease_expires_at = statement_timestamp() + make_interval(secs => $3),
            attempts = attempts + 1, waiting_since = null, updated_at = statement_timestamp(),
            run_group = $2
     where id = any(array(",
    follower_ids!("$4", "$5", "$6", "$7", "$8"),
    "))
     returning id, kind, payload, attempts, max_attempts, resume_run, locked_at"
);

#[cfg(test)]
const FOLLOWER_IDS: &str = follower_ids!("$1", "$2", "$3", "$4", "$5");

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
            owner: r.try_get("group_owner")?,
            environment: r.try_get("group_environment")?,
            cost_class: r.try_get("cost_class")?,
            priority: r.try_get("priority")?,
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
    let asked = std::time::Instant::now();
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
        .bind(key.priority)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut followers = Vec::with_capacity(rows.len());
    for row in rows {
        followers.extend(claimed_job(Some(row), asked)?);
    }
    Ok(followers)
}

/// The lead of a group that found no follower runs alone: it leaves its group, so that it counts
/// as the run it is. Returns whether `worker` still held it.
pub async fn leave_group(pool: &PgPool, job: Uuid, worker: &str) -> anyhow::Result<bool> {
    let left = sqlx::query(
        "update jobs set run_group = null, updated_at = statement_timestamp()
         where id = $1 and locked_by = $2 and state = 'running'",
    )
    .bind(job)
    .bind(worker)
    .execute(pool)
    .await?;
    Ok(left.rows_affected() == 1)
}

const REQUEUE_ALONE: &str = "with back as (
        update jobs set state = 'queued', attempts = greatest(attempts - 1, 0),
               run_after = least(run_after, statement_timestamp()), locked_by = null,
               lease_expires_at = null, run_group = null, alone_only = true,
               updated_at = statement_timestamp()
        where id = $1 and locked_by = $2 and state = 'running' and run_group = $3
        returning id, payload
     ), left_behind as (
        update runs set state = 'abandoned', finished_at = now(), updated_at = now()
        where state = 'running' and job_id in (select id from back)
        returning id
     ), candidate as (
        update candidates c set state = 'queued', updated_at = now()
        from back b
        where c.id = case
                  when pg_input_is_valid(b.payload->>'candidate', 'uuid')
                  then (b.payload->>'candidate')::uuid end
          and c.state = 'running'
          and c.input_generation::text = coalesce(b.payload->>'input_generation', '0')
        returning c.id
     )
     select count(*) from back";

/// Put back a member that leaves its group before its verdict, to run alone: it could not run in
/// the group, or a batch that shared a sandbox gave it no outcome of its own. It goes back to the
/// queue without using the attempt it was claimed for, its run in the group is abandoned, and it
/// never joins a group again. It keeps its place in the queue, so its run alone waits for no item
/// accepted after it. The normal claim then runs it as a run of its own, within the room and a
/// slot of the worker that claims it. Returns whether `worker` still held it in `group`: a claim
/// of the job alone, even by the same worker, is never put back.
pub async fn requeue_alone(
    pool: &PgPool,
    job: Uuid,
    worker: &str,
    group: Uuid,
) -> anyhow::Result<bool> {
    let back: i64 = sqlx::query_scalar(REQUEUE_ALONE)
        .bind(job)
        .bind(worker)
        .bind(group)
        .fetch_one(pool)
        .await?;
    Ok(back == 1)
}

#[cfg(test)]
#[path = "group_tests.rs"]
mod tests;
