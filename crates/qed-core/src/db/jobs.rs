//! The job queue in Postgres.
//!
//! A worker claims the next ready job with `FOR UPDATE SKIP LOCKED` and holds it with a lease,
//! which it renews while it works. A job whose lease runs out (its worker died) is ready again.
//! A failed attempt waits with exponential backoff; after `max_attempts` the job is `failed` and
//! says why. An idempotency key makes enqueueing the same work twice a no-op. Each function here
//! that ends or puts back a worker's job matches the job's `locked_by` and `running` in the
//! statement that writes it, so a worker whose lease ran out never changes a later claim's job.
//!
//! Some things put a job back without using an attempt, because nothing was judged: the cluster
//! had no room for its run ([`wait_for_room`]), or its worker stopped, told to ([`release_held`])
//! or killed ([`release_expired`], up to [`MAX_INTERRUPTIONS`] times). A trigger
//! (`migrations/0006_engine_room_waits.sql`) ends a job's wait for room whenever the job ends or a
//! run of it ends any other way. When the quotas leave room for no run, no verify job is claimed;
//! the worker's room loop records that per cost class ([`note_room`]), and a queued job shows it
//! when it is read ([`room_reading`]). Nothing ends such a job: an alert does.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

mod elastic;
pub use elastic::{ElasticClaim, ElasticClasses, claim_elastic, claim_elastic_reserving};
mod group;
pub use group::{GroupKey, claim_group, group_key, leave_group, requeue_alone};
mod lane;
pub use lane::{CHECK_CHANNEL, INTERACTIVE_CHANNEL};

/// The room loop's current reading of no room for the class of a ready, queued verify job `j`, if
/// any, as `rr.full_since` and `rr.why`: a join on `jobs j` by the reading's key (SQL).
macro_rules! room_reading {
    () => {
        "left join room_readings rr on rr.cost_class = j.cost_class and rr.full_since is not null
            and rr.fresh_until > now() and j.state = 'queued' and j.kind = 'verify'
            and j.run_after <= now()"
    };
}
pub(crate) use room_reading;

/// Since when a queued job `j` waits for room (SQL over `jobs j` and [`room_reading`]): its own
/// refusal's time, else since the quotas have left room for no run of its class.
macro_rules! room_wait_since {
    () => {
        "case when j.state = 'queued' then coalesce(j.waiting_since,
              case when rr.full_since is not null then greatest(rr.full_since, j.run_after) end) end"
    };
}
pub(crate) use room_wait_since;

/// Why a queued job `j` that no room keeps back waits (SQL, as [`room_wait_since`]); null for one
/// that a refusal put back, whose candidate says why.
macro_rules! room_hold_why {
    () => {
        "case when j.state = 'queued' and j.waiting_since is null and rr.full_since is not null
              then 'waiting for room in QED''s cluster: ' || rr.why end"
    };
}
pub(crate) use room_hold_why;

#[derive(Debug, Clone)]
pub struct Job {
    pub id: Uuid,
    pub kind: String,
    pub payload: Value,
    pub attempts: i32,
    pub max_attempts: i32,
    /// The suspended run this job takes up (ADR 0053): its worker stopped, and the next worker
    /// may adopt the step Jobs it left. The claimant resumes it or abandons it ([`super::runs::take_up`]).
    pub resume_run: Option<Uuid>,
    /// When this claim took the job, on the database's clock: the claim's own mark. A lease
    /// renewal, a record and a failure match it, so a task whose lease ran out writes nothing once
    /// the job is claimed again, by this worker too.
    pub locked_at: Option<DateTime<Utc>>,
    /// When this worker asked for the claim, on its own clock. The lease runs from no earlier.
    pub claimed: Option<std::time::Instant>,
}

/// The priority of a verify job that a person waits for at the screen: a course check, or a draft
/// sent from the workspace, the API or the MCP server (`native::enqueue`). A priority below zero
/// marks a job interactive. Batch work is queued at zero or more, from 50 for an operator's
/// `submit-project` to 300 for a sweep job; the registry's at 100. `prioritize-batch` takes 0 to
/// 1000. Interactive jobs are claimed first, except for one turn of batch work ([`BATCH_TURN`]).
pub const INTERACTIVE_PRIORITY: i32 = -100;

/// The priority of a sender's interactive verify job past their share: after every job within
/// its sender's share, and still before all batch work. A share is the jobs one sender may have
/// queued or running at [`INTERACTIVE_PRIORITY`] at once: three for a draft's owner
/// (`native::OWNER_SHARE`), two for a learner (`learn::LEARNER_SHARE`). So one sender cannot
/// push every other person's checks back. Not batch priority: elastic claims order batch work
/// across classes by ready time, so a job at 0 would wait behind the older registry backlog.
pub const OVERFLOW_PRIORITY: i32 = -50;

/// The priority of a sender's next interactive verify job, who has `active` of them queued or
/// running at a priority below zero, with a share of `share` ([`OVERFLOW_PRIORITY`]).
pub fn share_priority(active: i64, share: i64) -> i32 {
    if active < share {
        INTERACTIVE_PRIORITY
    } else {
        OVERFLOW_PRIORITY
    }
}

/// The interactive verify jobs queued or running, with their payloads (SQL, a subquery): read
/// along `jobs_ready` and `jobs_running_kind`, so its cost follows the interactive jobs and not
/// the batch backlog. A sender's share counts its rows.
macro_rules! interactive_active {
    () => {
        "(select payload from jobs where state = 'queued' and kind = 'verify' and priority < 0
          union all
          select payload from jobs where state = 'running' and kind = 'verify' and priority < 0)"
    };
}
pub(crate) use interactive_active;

/// Verify jobs of drafts that a site of the release before interactive checks queued as batch
/// work: course checks at 300, drafts at 100. Migration 0438 moved those queued when it ran, but
/// old site pods serve until the new ones are ready (docs/deployment.md, "Migrations"), so the
/// worker runs this again for the first hour after it starts. Every job a site queues says `via:
/// native` and is small; no job of this release says so at zero or more, so this never undoes a
/// share. A sweep's job of a draft keeps its priority even when a resend marked it a course job.
/// Idempotent; it reads the small jobs that are queued as batch work.
pub const RAISE_EARLIER_DRAFTS: &str = "update jobs set priority = -100, updated_at = now()
    where state = 'queued' and kind = 'verify' and cost_class = 'S' and priority >= 0
      and payload->>'via' = 'native'";

/// Run [`RAISE_EARLIER_DRAFTS`]; returns how many jobs moved.
pub async fn raise_earlier_drafts(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(RAISE_EARLIER_DRAFTS)
        .execute(pool)
        .await?
        .rows_affected())
}

#[derive(Debug, Clone)]
pub struct NewJob<'a> {
    pub kind: &'a str,
    pub payload: Value,
    /// Lower runs first; below zero is [`INTERACTIVE_PRIORITY`]'s band.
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

/// Enqueue a job. With an idempotency key some job already has, returns that job's id and
/// enqueues nothing.
pub async fn enqueue(pool: &PgPool, job: NewJob<'_>) -> anyhow::Result<Uuid> {
    Ok(enqueue_new(pool, job).await?.0)
}

/// Enqueue a job, and say whether it is new: false when a job with its idempotency key exists, in
/// any state, whose id is returned.
pub async fn enqueue_new(pool: &PgPool, job: NewJob<'_>) -> anyhow::Result<(Uuid, bool)> {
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
        return Ok((r.try_get("id")?, true));
    }
    let r = sqlx::query("select id from jobs where idempotency_key = $1")
        .bind(&job.idempotency_key)
        .fetch_one(pool)
        .await?;
    Ok((r.try_get("id")?, false))
}

/// Claim the next ready job of one of `kinds` and cost `classes` for `worker`, with a lease of
/// `lease_secs`. Cheaper classes go first at equal priority, so one large project never holds up
/// the small ones. Interactive jobs go first ([`INTERACTIVE_PRIORITY`]).
pub async fn claim(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &[String],
    lease_secs: i64,
) -> anyhow::Result<Option<Job>> {
    claim_within(pool, worker, kinds, classes, lease_secs, None).await
}

/// The advisory lock that claims within a budget hold, so that two workers never both take the
/// last place.
pub const CLAIM_LOCK: &str = "qed:claim-verify";

async fn lock_claim(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(CLAIM_LOCK)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Whether batch verify work goes before interactive work in this claim: no batch verify job
/// runs, and the verify job that ended last was interactive (SQL, a boolean). Otherwise
/// interactive jobs go first. A stream of interactive jobs then keeps batch work at no run for at
/// most the one interactive job that ends next, and an interactive job waits for at most one
/// batch job to end. Batch work that cannot be claimed leaves the slot to interactive work. The
/// end is the job's, not its run's: a job can end without a run, and a fault retried is no end.
/// The running verify jobs are few, and the last end is one backward read of `jobs_verify_ended`.
pub const BATCH_TURN: &str = "select not exists (
        select 1 from jobs where state = 'running' and kind = 'verify' and priority >= 0)
    and coalesce((select priority < 0 from jobs
                  where kind = 'verify' and state in ('done', 'failed') and finished_at is not null
                  order by finished_at desc limit 1), false)";

async fn batch_turn(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(BATCH_TURN).fetch_one(&mut **tx).await
}

// Choose the eligible queue before scanning it. When verify jobs cannot be claimed, the extra
// predicate uses the partial index on other ready work, regardless of the verify backlog.
macro_rules! claim_sql {
    ($extra:literal) => {
        concat!(
            "update jobs set state = 'running', locked_by = $1, locked_at = statement_timestamp(),
                    lease_expires_at = statement_timestamp() + make_interval(secs => $3), attempts = attempts + 1,
                    waiting_since = null, run_group = null, updated_at = statement_timestamp()
             where id = (
                 select id from jobs
                 where state = 'queued' and run_after <= statement_timestamp()
                   and kind = any($2) and cost_class = any($4) ",
            $extra,
            " order by priority, cost_class, run_after
                 for update skip locked
                 limit 1)
             returning id, kind, payload, attempts, max_attempts, resume_run, locked_at"
        )
    };
}

const CLAIM_ANY: &str = claim_sql!("");
const CLAIM_WITHOUT_VERIFY: &str = claim_sql!("and kind <> 'verify'");
const CLAIM_BATCH: &str = claim_sql!("and priority >= 0");
/// A job that takes up a suspended run. It goes before every other job of its classes,
/// interactive ones too, whenever there is room for it: it can be adopted only until
/// `QED_ADOPT_SECS` after its worker stopped, and its run holds its volume and step Jobs until then
/// (ADR 0053).
pub(crate) const CLAIM_RESUME: &str = claim_sql!("and resume_run is not null");
/// [`CLAIM_RESUME`] for checks alone, while batch work holds its whole part of the room: a resumed
/// batch run counts against batch work's part, so the room held for checks stays theirs.
pub(crate) const CLAIM_RESUME_CHECK: &str =
    claim_sql!("and resume_run is not null and priority < 0");
// Only interactive verify jobs, along `jobs_interactive_ready` (migration 0441).
const CLAIM_INTERACTIVE: &str = claim_sql!("and kind = 'verify' and priority < 0");
// Only jobs of the kinds asked for whose priority is a check's.
const CLAIM_CHECKS: &str = claim_sql!("and priority < 0");

/// Whether the room has a place for one more run (`$1`, the budget) and for one more batch run
/// (`$2`, the budget less what is held for checks), counting the runs that run now: verify runs, a
/// pair group as one, and checks of submitted exports, whose step pods hold a run's volume and its
/// share of the quotas (ADR 0056, decision 12). A job at a priority below 0 is a check of either
/// kind; the rest is batch work.
pub const RUNS_WITHIN: &str = "with held as (
        select count(*) as n from pair_diagnostics where active_until > statement_timestamp()
    )
    select count(distinct coalesce(run_group, id)) + (select n from held) < $1,
            count(distinct coalesce(run_group, id)) filter (where priority >= 0) + (select n from held) < $2
     from jobs where state = 'running' and kind in ('verify', 'export_check')";

/// Claim a job of `kinds`, the checks of submitted exports (ADR 0056), within the same room as
/// verify runs ([`claim_within_reserving`]): a job at a priority below 0 while fewer than
/// `budget` runs run, a batch item while fewer than `budget - for_checks` do, by [`RUNS_WITHIN`].
/// `None` sets no budget. Among the jobs it may take, the lowest priority goes first; the intake
/// ranks each account's checks by priority, so places go to accounts in turn.
pub async fn claim_counted(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &[String],
    lease_secs: i64,
    budget: Option<i64>,
    for_checks: i64,
) -> anyhow::Result<Option<Job>> {
    anyhow::ensure!(for_checks >= 0, "negative room for checks");
    let asked = std::time::Instant::now();
    let mut tx = pool.begin().await?;
    lock_claim(&mut tx).await?;
    let (within, batch_within): (bool, bool) = match budget {
        Some(budget) => {
            sqlx::query_as(RUNS_WITHIN)
                .bind(budget)
                .bind(budget - for_checks)
                .fetch_one(&mut *tx)
                .await?
        }
        None => (true, true),
    };
    if !within {
        tx.commit().await?;
        return Ok(None);
    }
    let statement = if batch_within {
        CLAIM_ANY
    } else {
        CLAIM_CHECKS
    };
    let row = sqlx::query(statement)
        .bind(worker)
        .bind(kinds)
        .bind(lease_secs as f64)
        .bind(classes)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    claimed_job(row, asked)
}

/// [`claim`], taking a `verify` job only while fewer than `verify_budget` verify runs run, across
/// all workers: the room the cluster's quotas leave for runs. The members of a pair group are one
/// run ([`claim_group`]). `None` sets no budget. Other kinds are claimed either way. On batch
/// work's turn ([`BATCH_TURN`]) a batch job goes first, and an interactive one when there is none.
pub async fn claim_within(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &[String],
    lease_secs: i64,
    verify_budget: Option<i64>,
) -> anyhow::Result<Option<Job>> {
    claim_within_reserving(pool, worker, kinds, classes, lease_secs, verify_budget, 0).await
}

/// [`claim_within`] with `for_checks` of `verify_budget` held for interactive jobs (ADR 0055,
/// decision 1; docs/verification.md, "Room held for checks"): a batch verify job is taken only
/// while fewer than `verify_budget - for_checks` batch verify runs run, and an interactive one while
/// fewer than `verify_budget` verify runs run, as in [`claim_within`]. Zero holds nothing, which is
/// [`claim_within`]. A check still borrows any slot batch work leaves, under the same rules.
pub async fn claim_within_reserving(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &[String],
    lease_secs: i64,
    verify_budget: Option<i64>,
    for_checks: i64,
) -> anyhow::Result<Option<Job>> {
    anyhow::ensure!(for_checks >= 0, "negative room for checks");
    let asked = std::time::Instant::now();
    let mut tx = pool.begin().await?;
    // An unbounded fixed-class claim also participates in the shared lock.
    lock_claim(&mut tx).await?;
    let (within, batch_within) = if let Some(budget) = verify_budget {
        // Read the counts after the lock, so they see every claim committed under it.
        sqlx::query_as(RUNS_WITHIN)
            .bind(budget)
            .bind(budget - for_checks)
            .fetch_one(&mut *tx)
            .await?
    } else {
        (true, true)
    };
    // A job that takes up a suspended run is a verify job, and goes first whenever there is room
    // for it: before interactive work, and on batch work's turn too. A resumed batch run takes
    // only batch work's part of the room; the rest is held for checks (ADR 0053, decision 1).
    let resume = if batch_within {
        CLAIM_RESUME
    } else {
        CLAIM_RESUME_CHECK
    };
    if within
        && let Some(row) = sqlx::query(resume)
            .bind(worker)
            .bind(kinds)
            .bind(lease_secs as f64)
            .bind(classes)
            .fetch_optional(&mut *tx)
            .await?
    {
        tx.commit().await?;
        return claimed_job(Some(row), asked);
    }
    let statements: &[&str] = if !within {
        &[CLAIM_WITHOUT_VERIFY]
    } else if !batch_within {
        // The rest of the room is held for checks: a check, else work that is not a run.
        &[CLAIM_INTERACTIVE, CLAIM_WITHOUT_VERIFY]
    } else if kinds.iter().any(|k| k == "verify") && batch_turn(&mut tx).await? {
        &[CLAIM_BATCH, CLAIM_ANY]
    } else {
        &[CLAIM_ANY]
    };
    let mut row = None;
    for &statement in statements {
        row = sqlx::query(statement)
            .bind(worker)
            .bind(kinds)
            .bind(lease_secs as f64)
            .bind(classes)
            .fetch_optional(&mut *tx)
            .await?;
        if row.is_some() {
            break;
        }
    }
    tx.commit().await?;
    claimed_job(row, asked)
}

/// The job a claim returned, asked for at `asked`.
fn claimed_job(
    row: Option<sqlx::postgres::PgRow>,
    asked: std::time::Instant,
) -> anyhow::Result<Option<Job>> {
    row.map(|r| {
        Ok(Job {
            id: r.try_get("id")?,
            kind: r.try_get("kind")?,
            payload: r.try_get("payload")?,
            attempts: r.try_get("attempts")?,
            max_attempts: r.try_get("max_attempts")?,
            resume_run: r.try_get("resume_run")?,
            locked_at: r.try_get("locked_at")?,
            claimed: Some(asked),
        })
    })
    .transpose()
}

/// Renew a lease. False when the job is no longer this worker's under the claim of `locked_at`
/// ([`Job::locked_at`]; `None` matches any claim): its lease ran out and it was claimed again, by
/// another worker or by this one. The caller must stop and write nothing.
pub async fn heartbeat(
    pool: &PgPool,
    id: Uuid,
    worker: &str,
    locked_at: Option<DateTime<Utc>>,
    lease_secs: i64,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "update jobs set lease_expires_at = now() + make_interval(secs => $3), updated_at = now()
         where id = $1 and locked_by = $2 and state = 'running'
           and ($4::timestamptz is null or locked_at = $4)",
    )
    .bind(id)
    .bind(worker)
    .bind(lease_secs as f64)
    .bind(locked_at)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Lock the job while recording its result, before taking the candidate lock, when it is still
/// `worker`'s under the claim of `locked_at` ([`Job::locked_at`]; `None` matches any). The lease
/// reaper uses the same order to abandon the job and update its candidate.
pub async fn lock_running(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    worker: &str,
    locked_at: Option<DateTime<Utc>>,
) -> anyhow::Result<bool> {
    let locked: Option<Uuid> = sqlx::query_scalar(
        "select id from jobs where id = $1 and locked_by = $2 and state = 'running'
           and ($3::timestamptz is null or locked_at = $3)
         for update",
    )
    .bind(id)
    .bind(worker)
    .bind(locked_at)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(locked.is_some())
}

/// Lock the job in `tx` and renew its lease, when it is still `worker`'s under the claim of
/// `locked_at` ([`Job::locked_at`]; `None` matches any) and its lease has not run out. What the
/// transaction then makes of the job's run is made under a lease that runs at least `lease_secs`
/// past the transaction's start, so the lease expiry ([`release_expired`]) does not take the job
/// back without seeing it. False when the claim lost the job, or its lease ran out, and nothing
/// may be made under it.
pub async fn hold_lease(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    worker: &str,
    locked_at: Option<DateTime<Utc>>,
    lease_secs: i64,
) -> anyhow::Result<bool> {
    let held: Option<Uuid> = sqlx::query_scalar(
        "update jobs set updated_at = now(),
                lease_expires_at = greatest(lease_expires_at, now() + make_interval(secs => $4))
         where id = $1 and locked_by = $2 and state = 'running'
           and ($3::timestamptz is null or locked_at = $3)
           and lease_expires_at > now()
         returning id",
    )
    .bind(id)
    .bind(worker)
    .bind(locked_at)
    .bind(lease_secs as f64)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(held.is_some())
}

/// Mark a job done, in the caller's transaction when it has one.
pub async fn complete<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    worker: &str,
) -> anyhow::Result<bool> {
    complete_claimed(exec, id, worker, None).await
}

/// Mark a job done when it is still `worker`'s under the claim of `locked_at` ([`Job::locked_at`];
/// `None` matches any), in the caller's transaction when it has one. False when it is not.
pub async fn complete_claimed<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    worker: &str,
    locked_at: Option<DateTime<Utc>>,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "update jobs set state = 'done', finished_at = now(), lease_expires_at = null, updated_at = now(), last_error = null
         where id = $1 and locked_by = $2 and state = 'running'
           and ($3::timestamptz is null or locked_at = $3)",
    )
    .bind(id)
    .bind(worker)
    .bind(locked_at)
    .execute(exec)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// The backoff before the next attempt of a job `j` that used `j.attempts` (SQL, an interval):
/// 30 s, 1 min, 2 min, … capped at 1 hour.
macro_rules! backoff {
    () => {
        "make_interval(secs => least(3600, 30 * power(2, greatest(j.attempts, 1) - 1)))"
    };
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
    let r = sqlx::query(concat!(
        "update jobs j set
            state = case when j.attempts < j.max_attempts then 'queued' else 'done' end,
            run_after = case when j.attempts < j.max_attempts then now() + ",
        backoff!(),
        " else j.run_after end,
            finished_at = case when j.attempts < j.max_attempts then null else now() end,
            locked_by = null, lease_expires_at = null, last_error = $3, updated_at = now()
         where j.id = $1 and j.locked_by = $2 and j.state = 'running'"
    ))
    .bind(id)
    .bind(worker)
    .bind(&reason)
    .execute(exec)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Finish a job whose run QED's own policy refused (`crate::refusal`). Like any fault it is no
/// verdict, and the job keeps the reason. Its inputs are refused again under the same policy and
/// verifier, so the job is done now, whatever attempts it has left; only a new policy or verifier
/// runs them again (`input_refusals`). Returns false when the lease was lost.
pub async fn finish_refused<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    worker: &str,
    reason: &str,
) -> anyhow::Result<bool> {
    let reason: String = reason.chars().take(4000).collect();
    let r = sqlx::query(
        "update jobs j set state = 'done', finished_at = now(), locked_by = null,
            lease_expires_at = null, last_error = $3, updated_at = now()
         where j.id = $1 and j.locked_by = $2 and j.state = 'running'",
    )
    .bind(id)
    .bind(worker)
    .bind(&reason)
    .execute(exec)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// The candidate, at the job's input generation, that a job row `$j` names (SQL, a condition on
/// `candidates c`). It looks the candidate up by its UUID primary key, never by a cast of every
/// candidate's id. A job need not name a candidate, and an older payload may hold an invalid id,
/// so only a value PostgreSQL accepts as a UUID is cast.
macro_rules! named_candidate {
    ($j:literal) => {
        concat!(
            "c.id = case when pg_input_is_valid(",
            $j,
            ".payload->>'candidate', 'uuid') then (",
            $j,
            ".payload->>'candidate')::uuid end
             and c.input_generation::text = coalesce(",
            $j,
            ".payload->>'input_generation', '0')"
        )
    };
}

// A failed attempt is one guarded statement: the job, the run it was making and the candidate it
// names change only when the job is still the worker's. The candidate is queued again, or ends
// in `fault` with the error after the last attempt. Every failure ends in a recorded state.
const FAIL_SQL: &str = concat!(
    "with failed as (
        update jobs j set
            state = case when j.attempts >= j.max_attempts then 'failed' else 'queued' end,
            last_error = $3,
            finished_at = case when j.attempts >= j.max_attempts then now() else j.finished_at end,
            locked_by = case when j.attempts >= j.max_attempts then j.locked_by end,
            run_after = case when j.attempts >= j.max_attempts then j.run_after else now() + ",
    backoff!(),
    " end,
            lease_expires_at = null, updated_at = now()
        where j.id = $1 and j.locked_by = $2 and j.state = 'running'
          and ($4::timestamptz is null or j.locked_at = $4)
        returning j.id, j.state, j.payload
     ), left_behind as (
        update runs set state = 'abandoned', finished_at = now(), updated_at = now()
        where state = 'running' and job_id in (select id from failed)
        returning id
     ), candidate as (
        update candidates c set
           state = case when f.state = 'failed' then 'fault' else 'queued' end,
           reason = case when f.state = 'failed' then $3
                         else 'a run stopped and is tried again: ' || $3 end,
           updated_at = now()
        from failed f
        where ",
    named_candidate!("f"),
    " and c.state in ('queued', 'running')
        returning c.id
     )
     select count(*) from failed"
);

/// Record a failed attempt: queued again after a backoff, or `failed` after the last attempt. The
/// run the job was making is abandoned and its candidate queued again, or a `fault` with the error
/// after the last attempt. Returns false, and changes nothing, when the job is no longer
/// `worker`'s under the claim of `locked_at` ([`Job::locked_at`]; `None` matches any): its lease
/// ran out, and it may be claimed again by now.
pub async fn fail(
    pool: &PgPool,
    id: Uuid,
    worker: &str,
    locked_at: Option<DateTime<Utc>>,
    error: &str,
) -> anyhow::Result<bool> {
    let error: String = error.chars().take(4000).collect();
    let n: i64 = sqlx::query_scalar(FAIL_SQL)
        .bind(id)
        .bind(worker)
        .bind(&error)
        .bind(locked_at)
        .fetch_one(pool)
        .await?;
    Ok(n == 1)
}

/// Lease expiries of a job that use no attempt. A worker that is killed (out of memory, a failed
/// liveness probe, a node that goes away) leaves its jobs to the lease expiry ([`release_expired`]).
/// That says nothing about a job, so the job goes back with the attempt it was claimed for, and
/// counts an interruption; it stays a first attempt and may join a pair group (ADR 0046). Once its
/// interruptions are used, each lease expiry uses an attempt, so a job that itself kills its worker
/// ends `failed` after `MAX_INTERRUPTIONS + max_attempts` runs. A stop the worker was told of
/// ([`release_held`]) never uses an attempt, and still counts.
///
/// Twenty is a backstop sized for the restarts measured. If restarts come at random at a mean
/// interval `m`, a run of `d` minutes is cut off with probability `1 - exp(-d / m)`, and a job with
/// five attempts fails after 25 runs cut off. In December 2026 the worker restarted every 21.5 to
/// 30 minutes. At 21.5 minutes a run of 10 to 20 minutes is cut off with probability 0.37 to 0.61,
/// and its job fails 1 time in 55 billion to 1 time in 280,000. A job that kills its worker costs
/// at most 25 restarts, fewer than a library replay root's 40 interruptions
/// (`library_replay::MAX_INTERRUPTIONS`), so one such job cannot make a root use an attempt.
pub const MAX_INTERRUPTIONS: i32 = 20;

/// The runs a released job leaves: suspended when the release named the run for the job to take
/// up (`released.resume_run`), and abandoned otherwise. A part of a `with` statement whose
/// `released` part returns the jobs' `id` and new `resume_run`.
macro_rules! left_behind {
    () => {
        "update runs r set
                state = case when r.id in (select resume_run from released) then 'suspended'
                             else 'abandoned' end,
                suspended_at = case when r.id in (select resume_run from released) then now() end,
                finished_at = case when r.id in (select resume_run from released) then null
                                   else now() end,
                updated_at = now()
            where r.state = 'running' and r.job_id in (select id from released)
            returning r.id
         ),"
    };
}

/// The reason a job whose lease ran out, and its candidate, show.
const LEASE_RAN_OUT: &str = "the worker stopped renewing its lease";

const RELEASE_EXPIRED_SQL: &str = concat!(
    "with released as (
        update jobs j set
            state = case when j.interruptions >= $1 and j.attempts >= j.max_attempts
                         then 'failed' else 'queued' end,
            -- Only an expiry that uses no attempt resumes the run: another attempt is a run of
            -- its own (ADR 0025, decision 4).
            resume_run = case when $3 and j.run_group is null and j.interruptions < $1
                              then (select r.id from runs r where r.job_id = j.id
                                      and r.state = 'running' order by r.started_at desc limit 1)
                         end,
            attempts = case when j.interruptions < $1 then greatest(j.attempts - 1, 0)
                            else j.attempts end,
            interruptions = j.interruptions + 1,
            finished_at = case when j.interruptions >= $1 and j.attempts >= j.max_attempts
                               then now() end,
            last_error = $2, locked_by = null, lease_expires_at = null, run_after = now(),
            updated_at = now()
        where j.state = 'running' and j.lease_expires_at < now()
        returning j.id, j.state, j.payload, j.resume_run
     ), left_behind as (",
    left_behind!(),
    " candidates_left as (
        -- Every part of one statement reads the same snapshot, so the job's new state comes
        -- from `released`, never from `jobs` (COR2-04).
        update candidates c set
           state = case when r.state = 'failed' then 'fault' else 'queued' end,
           reason = $2, updated_at = now()
        from released r
        where ",
    named_candidate!("r"),
    " and c.state in ('queued', 'running')
        returning c.id
     )
     select count(*) from released"
);

/// Put jobs whose lease ran out back in the queue, and abandon the runs their workers left behind,
/// or, with `suspend`, suspend those the next worker may take up (ADR 0053): the run of a job that
/// goes back to the queue on the same attempt and ran in no pair group. Each counts an
/// interruption, and uses no attempt while the job has interruptions left ([`MAX_INTERRUPTIONS`]);
/// after that it uses one, and its next attempt is a run of its own. A job on its last attempt is
/// `failed`, its run abandoned and its candidate a `fault`. Returns how many were released.
pub async fn release_expired(pool: &PgPool, suspend: bool) -> anyhow::Result<u64> {
    let n: i64 = sqlx::query_scalar(RELEASE_EXPIRED_SQL)
        .bind(MAX_INTERRUPTIONS)
        .bind(LEASE_RAN_OUT)
        .bind(suspend)
        .fetch_one(pool)
        .await?;
    Ok(n as u64)
}

/// What a wait for room did with a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomWait {
    /// Queued again, to be claimed after this many seconds.
    Queued { after_secs: i64 },
    /// The wait budget cannot fit another backoff: the job is `failed`, and its candidate a
    /// `fault` that says why.
    Ended,
}

const WAIT_FOR_ROOM_SQL: &str = concat!(
    "with next as (
            update jobs j set
                state = case when w.ended then 'failed' else 'queued' end,
                attempts = greatest(j.attempts - 1, 0),
                waiting_since = coalesce(j.waiting_since, now()),
                room_waits = j.room_waits + 1,
                room_waited_secs = w.waited + case when w.ended then 0 else w.backoff end,
                run_after = case when w.ended then now()
                                 else now() + make_interval(secs => w.backoff) end,
                finished_at = case when w.ended then now() end,
                last_error = case when w.ended then $6 else $5 end,
                locked_by = null, lease_expires_at = null, updated_at = now()
            from (
                select id, waited, backoff, waited >= $4 - backoff as ended
                from (
                    select id, room_waited_secs + $3 as waited,
                           least(300, 30 * power(2, least(room_waits, 4)))::bigint as backoff
                    from jobs
                    where id = $1
                ) budget
            ) w
            where j.id = w.id and j.locked_by = $2 and j.state = 'running'
              and ($7::timestamptz is null or j.locked_at = $7)
            returning j.id, j.state, j.payload, j.run_after
         ), left_behind as (
            update runs set state = 'abandoned', finished_at = now(), updated_at = now()
            where state = 'running' and job_id in (select id from next)
            returning id
         ), candidate as (
            update candidates c set
               state = case when n.state = 'failed' then 'fault' else 'queued' end,
               reason = case when n.state = 'failed' then $6 else $5 end, updated_at = now()
            from next n
            where ",
    named_candidate!("n"),
    " and c.state in ('queued', 'running')
            returning c.id
         )
         select state, ceil(extract(epoch from run_after - now()))::bigint from next"
);

/// Put back a job whose run the cluster had no room for; `why` says what it refused, and the
/// refused step waited `refused_secs` for room. Nothing was judged, so the attempt the job was
/// claimed for does not count. The run is abandoned and the candidate queued again. The job waits
/// 30 s, then twice as long after each refusal, at most 5 minutes.
///
/// A wait counts only the time refusals took: each refused step's own wait and each backoff, never
/// the time the job spent queued. It lasts until a run of the job ends any other way or the job is
/// put back. If the next backoff would reach or exceed `limit_secs`, the job ends `failed`
/// and its candidate `fault`, without charging that backoff. A job may end up to five minutes
/// before the limit. Returns `None` when the lease was lost.
pub async fn wait_for_room(
    pool: &PgPool,
    id: Uuid,
    worker: &str,
    why: &str,
    refused_secs: i64,
    limit_secs: i64,
) -> anyhow::Result<Option<RoomWait>> {
    wait_for_room_claimed(pool, id, worker, None, why, refused_secs, limit_secs).await
}

/// [`wait_for_room`] for a job that is still `worker`'s under the claim of `locked_at`
/// ([`Job::locked_at`]; `None` matches any). Returns `None` when it is not: the claim's lease was
/// lost, and the job and its run are left to whoever has them.
pub async fn wait_for_room_claimed(
    pool: &PgPool,
    id: Uuid,
    worker: &str,
    locked_at: Option<DateTime<Utc>>,
    why: &str,
    refused_secs: i64,
    limit_secs: i64,
) -> anyhow::Result<Option<RoomWait>> {
    let why: String = why.chars().take(3800).collect();
    let waiting = format!("waiting for room in QED's cluster: {why}");
    let ended = format!(
        "QED cannot retry within its limit of {} spent waiting for room in its cluster: {why}",
        span(limit_secs)
    );
    let row: Option<(String, i64)> = sqlx::query_as(WAIT_FOR_ROOM_SQL)
        .bind(id)
        .bind(worker)
        .bind(refused_secs.max(0))
        .bind(limit_secs)
        .bind(&waiting)
        .bind(&ended)
        .bind(locked_at)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|(state, after_secs)| match state.as_str() {
        "failed" => RoomWait::Ended,
        _ => RoomWait::Queued { after_secs },
    }))
}

/// Record the room loop's reading for each of `classes`: no room for a run, because of `why`, or
/// room (`None`). A reading stays current for `fresh_secs`; a reading of no room keeps the time it
/// began while the readings go on without a gap. One row per class, and nothing on any job. Returns
/// whether a QED verify job runs: a reading of no room without one means something else holds the
/// room.
pub async fn note_room(
    pool: &PgPool,
    classes: &[String],
    why: Option<&str>,
    fresh_secs: f64,
) -> anyhow::Result<bool> {
    let qed_runs: bool = sqlx::query_scalar(
        "select exists (select 1 from jobs where state = 'running' and kind = 'verify')",
    )
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "insert into room_readings as r (cost_class, full_since, why, qed_runs, read_at, fresh_until)
         select class, case when $2::text is null then null else clock_timestamp() end, $2, $4,
                clock_timestamp(), clock_timestamp() + make_interval(secs => $3)
         from unnest($1::text[]) class
         on conflict (cost_class) do update set
            full_since = case
                when excluded.why is null then null
                when r.full_since is not null and r.fresh_until > clock_timestamp() then r.full_since
                else excluded.full_since end,
            why = excluded.why, qed_runs = excluded.qed_runs, read_at = excluded.read_at,
            fresh_until = excluded.fresh_until",
    )
    .bind(classes)
    .bind(why)
    .bind(fresh_secs)
    .bind(qed_runs)
    .execute(pool)
    .await?;
    Ok(qed_runs)
}

/// What a waiting job shows: since when, and why.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Shown {
    pub since: DateTime<Utc>,
    pub why: Option<String>,
}

/// What job `id` shows of a wait for room, if it waits: the time and, for a job no room keeps
/// back, the reading's reason. A refused job's reason is its candidate's.
pub async fn room_wait_shown(pool: &PgPool, id: Uuid) -> anyhow::Result<Option<Shown>> {
    let row: Option<(Option<DateTime<Utc>>, Option<String>)> = sqlx::query_as(concat!(
        "select ",
        room_wait_since!(),
        ", ",
        room_hold_why!(),
        " from jobs j ",
        room_reading!(),
        " where j.id = $1"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(since, why)| since.map(|since| Shown { since, why })))
}

/// `secs` in words: whole hours from two hours on, else minutes from two minutes on, else seconds.
fn span(secs: i64) -> String {
    match secs {
        s if s >= 7200 && s % 3600 == 0 => format!("{} hours", s / 3600),
        s if s >= 120 => format!("{} minutes", s / 60),
        1 => "1 second".into(),
        s => format!("{s} seconds"),
    }
}

const RELEASE_HELD_SQL: &str = concat!(
    "with released as (
            update jobs j set state = 'queued', attempts = greatest(attempts - 1, 0), run_after = now(),
                   interruptions = interruptions + 1,
                   locked_by = null, lease_expires_at = null, last_error = $2,
                   alone_only = alone_only or id = any($3), updated_at = now(),
                   resume_run = case when $4 and j.run_group is null
                                     then (select r.id from runs r where r.job_id = j.id
                                             and r.state = 'running'
                                           order by r.started_at desc limit 1)
                                end
            where locked_by = $1 and state = 'running'
            returning id, payload, resume_run
         ), left_behind as (",
    left_behind!(),
    " candidates_left as (
            update candidates c set state = 'queued', reason = $2, updated_at = now()
            from released r
            where ",
    named_candidate!("r"),
    " and c.state in ('queued', 'running')
            returning c.id
         )
         select count(*) from released"
);

/// Put back every job `worker` holds, without counting the attempts they were claimed for: the
/// worker is stopping, and its runs did not end. Each counts an interruption, with or without
/// interruptions left ([`MAX_INTERRUPTIONS`]): the stop is not the job's. Their runs are abandoned,
/// or with `suspend` those outside pair groups suspended for the next worker to take up (ADR 0053),
/// and their candidates queued again with `why`. The jobs in `alone`, members a pair group sent to
/// run alone, go back marked so, and no job loses that mark (ADR 0046). Returns how many jobs went
/// back.
pub async fn release_held(
    pool: &PgPool,
    worker: &str,
    why: &str,
    alone: &[Uuid],
    suspend: bool,
) -> anyhow::Result<u64> {
    let n: i64 = sqlx::query_scalar(RELEASE_HELD_SQL)
        .bind(worker)
        .bind(why)
        .bind(alone)
        .bind(suspend)
        .fetch_one(pool)
        .await?;
    Ok(n as u64)
}

/// Queued jobs of some cost classes that wait for room in the cluster: refused, or kept back while
/// the quotas leave room for no run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct RoomWaits {
    pub waiting: i64,
    /// The longest of their waits as the limit counts it: the time refusals took; 0 when none was
    /// refused.
    pub longest_seconds: i64,
}

pub async fn room_waits(pool: &PgPool, classes: &[String]) -> Result<RoomWaits, sqlx::Error> {
    sqlx::query_as(concat!(
        "select count(*) as waiting, coalesce(max(j.room_waited_secs), 0)::bigint as longest_seconds
         from jobs j ",
        room_reading!(),
        " where j.state = 'queued' and j.cost_class = any($1)
           and (j.waiting_since is not null or rr.full_since is not null)"
    ))
    .bind(classes)
    .fetch_one(pool)
    .await
}

#[derive(sqlx::FromRow)]
pub struct MetricGroup {
    pub kind: String,
    pub state: String,
    pub count: i64,
    pub oldest_queued_seconds: i64,
}

/// Queue metrics for the cost classes a worker takes. Delayed jobs count as queued, and
/// their wait starts when they are eligible to be claimed.
pub async fn metric_groups(
    pool: &PgPool,
    classes: &[String],
) -> Result<Vec<MetricGroup>, sqlx::Error> {
    sqlx::query_as(
        "select kind, state, count(*) as count,
                greatest(0, floor(extract(epoch from now() -
                    (min(greatest(created_at, run_after))
                     filter (where state = 'queued' and run_after <= now())))))::bigint
                    as oldest_queued_seconds
         from jobs where cost_class = any($1) group by kind, state",
    )
    .bind(classes)
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::runs::TakeUp;
    use serde_json::json;

    /// The claim `job` is, by `worker`, renewed for a minute.
    fn claimed<'a>(job: &Job, worker: &'a str) -> crate::db::runs::Claim<'a> {
        crate::db::runs::Claim {
            job: job.id,
            worker,
            locked_at: job.locked_at,
            lease_secs: 60,
        }
    }

    #[tokio::test]
    async fn queue_metrics_age_only_enabled_ready_jobs() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            return Ok(());
        };
        sqlx::query(
            "insert into jobs (kind, state, cost_class, created_at, run_after) values
             ('verify', 'queued', 'S', now() - interval '30 min', now() - interval '90 s'),
             ('verify', 'queued', 'S', now() - interval '20 min', now() + interval '20 min'),
             ('verify', 'queued', 'XL', now() - interval '1 h', now() - interval '1 h'),
             ('verify', 'queued', 'L', now() - interval '1 h', now() - interval '1 h'),
             ('sweep', 'done', 'M', now() - interval '3 h', now() - interval '3 h')",
        )
        .execute(&pool)
        .await?;

        let classes = ["S".into(), "M".into()];
        let groups = metric_groups(&pool, &classes).await?;
        assert_eq!(groups.len(), 2);
        let queued = groups.iter().find(|g| g.state == "queued").unwrap();
        assert_eq!((queued.kind.as_str(), queued.count), ("verify", 2));
        assert!((90..150).contains(&queued.oldest_queued_seconds));
        let done = groups.iter().find(|g| g.state == "done").unwrap();
        assert_eq!(
            (done.kind.as_str(), done.count, done.oldest_queued_seconds),
            ("sweep", 1, 0)
        );
        assert!(metric_groups(&pool, &[]).await?.is_empty());

        sqlx::query("delete from jobs where cost_class = 'S' and run_after <= now()")
            .execute(&pool)
            .await?;
        let groups = metric_groups(&pool, &classes).await?;
        let delayed = groups.iter().find(|g| g.state == "queued").unwrap();
        assert_eq!((delayed.count, delayed.oldest_queued_seconds), (1, 0));
        Ok(())
    }

    #[tokio::test]
    async fn backoff_doubles_and_is_capped() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            return Ok(());
        };
        let secs: Vec<f64> = sqlx::query_scalar(concat!(
            "select extract(epoch from ",
            backoff!(),
            ")::float8 from (values (0), (1), (2), (3), (10)) as j(attempts) order by j.attempts"
        ))
        .fetch_all(&pool)
        .await?;
        assert_eq!(secs, [30.0, 30.0, 60.0, 120.0, 3600.0]);
        Ok(())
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
        assert!(heartbeat(&pool, a, "w1", None, 60).await.unwrap());
        assert!(!heartbeat(&pool, a, "w2", None, 60).await.unwrap());
        fail(&pool, a, "w1", None, "boom").await.unwrap();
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
        // the lease runs out with the job's interruptions used: the job is released, and as it
        // was the last attempt, it fails
        sqlx::query("update jobs set interruptions = $2 where id = $1")
            .bind(a)
            .bind(MAX_INTERRUPTIONS)
            .execute(&pool)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert_eq!(release_expired(&pool, false).await.unwrap(), 1);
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

    /// A job that fails for good leaves no run and no candidate `running`: the run is abandoned and
    /// the candidate ends in `fault` with the error. An attempt that will be retried queues it.
    #[tokio::test]
    async fn a_failed_job_leaves_a_recorded_state() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(&pool)
            .await
            .unwrap();
        let empty = json!({});
        let none = json!([]);
        crate::db::registry::upsert_environment(
            &pool,
            &crate::db::registry::EnvironmentRow {
                id: "e",
                toolchain: "t",
                packages: &empty,
                image_digest: None,
                kernels: &none,
                kernel_profile: "p",
                reference_sha256: "r",
            },
        )
        .await
        .unwrap();
        let kinds = vec!["verify".to_string()];
        let classes = vec!["M".to_string()];
        for max_attempts in [1, 2] {
            let c: Uuid = sqlx::query_scalar(
                "insert into candidates (source_id, external_id, kind, payload, state)
                 values ('s', $1, 'pair', '{}', 'running') returning id",
            )
            .bind(format!("x{max_attempts}"))
            .fetch_one(&pool)
            .await
            .unwrap();
            let mut j = NewJob::new("verify", json!({"candidate": c.to_string()}));
            j.max_attempts = max_attempts;
            let id = enqueue(&pool, j).await.unwrap();
            claim(&pool, "w", &kinds, &classes, 60)
                .await
                .unwrap()
                .unwrap();
            let run = Uuid::new_v4();
            crate::db::runs::create_run(&pool, run, Some(c), Some(id), "pair", "qed", "e")
                .await
                .unwrap();
            fail(&pool, id, "w", None, "Not a directory (os error 20)")
                .await
                .unwrap();
            let (cand, reason): (String, Option<String>) =
                sqlx::query_as("select state, reason from candidates where id = $1")
                    .bind(c)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let run_state: String = sqlx::query_scalar("select state from runs where id = $1")
                .bind(run)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(run_state, "abandoned");
            assert!(reason.unwrap_or_default().contains("os error 20"));
            if max_attempts == 1 {
                assert_eq!(cand, "fault", "the last attempt failed");
            } else {
                assert_eq!(cand, "queued", "another attempt follows");
            }
        }
        // A lease that runs out once the job's interruptions are used does the same: on the last
        // attempt the candidate is a fault, never left queued with nothing to run it (COR2-04).
        for max_attempts in [1, 2] {
            let c: Uuid = sqlx::query_scalar(
                "insert into candidates (source_id, external_id, kind, payload, state)
                 values ('s', $1, 'pair', '{}', 'running') returning id",
            )
            .bind(format!("lease{max_attempts}"))
            .fetch_one(&pool)
            .await
            .unwrap();
            let mut j = NewJob::new("verify", json!({"candidate": c.to_string()}));
            j.max_attempts = max_attempts;
            let id = enqueue(&pool, j).await.unwrap();
            claim(&pool, "w", &kinds, &classes, 60)
                .await
                .unwrap()
                .unwrap();
            let run = Uuid::new_v4();
            crate::db::runs::create_run(&pool, run, Some(c), Some(id), "pair", "qed", "e")
                .await
                .unwrap();
            sqlx::query(
                "update jobs set lease_expires_at = now() - interval '1 minute', interruptions = $2
                 where id = $1",
            )
            .bind(id)
            .bind(MAX_INTERRUPTIONS)
            .execute(&pool)
            .await
            .unwrap();
            assert_eq!(release_expired(&pool, false).await.unwrap(), 1);
            let (job, cand): (String, String) = sqlx::query_as(
                "select j.state, c.state from jobs j, candidates c where j.id = $1 and c.id = $2",
            )
            .bind(id)
            .bind(c)
            .fetch_one(&pool)
            .await
            .unwrap();
            if max_attempts == 1 {
                assert_eq!((job.as_str(), cand.as_str()), ("failed", "fault"));
            } else {
                assert_eq!((job.as_str(), cand.as_str()), ("queued", "queued"));
            }
            let run_state: String = sqlx::query_scalar("select state from runs where id = $1")
                .bind(run)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(run_state, "abandoned");
        }
    }

    #[tokio::test]
    async fn stale_job_failures_and_expired_leases_leave_newer_inputs_running() -> anyhow::Result<()>
    {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return Ok(());
        };
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(&pool)
            .await?;
        let kinds = ["verify".to_owned()];
        let classes = ["M".to_owned()];
        for expired in [false, true] {
            let id: Uuid = sqlx::query_scalar(
                "insert into candidates (source_id, external_id, kind, payload, state)
                 values ('s', $1, 'build', '{}', 'running') returning id",
            )
            .bind(expired.to_string())
            .fetch_one(&pool)
            .await?;
            let mut job = NewJob::new("verify", json!({"candidate": id, "input_generation": 0}));
            job.max_attempts = 1;
            let job = enqueue(&pool, job).await?;
            assert_eq!(
                claim(&pool, "w", &kinds, &classes, 60).await?.unwrap().id,
                job
            );
            sqlx::query("update candidates set payload = '{\"spec\": \"changed\"}' where id = $1")
                .bind(id)
                .execute(&pool)
                .await?;
            if expired {
                sqlx::query(
                    "update jobs set lease_expires_at = now() - interval '1 second' where id = $1",
                )
                .bind(job)
                .execute(&pool)
                .await?;
                assert_eq!(release_expired(&pool, false).await?, 1);
            } else {
                fail(&pool, job, "w", None, "old inputs failed").await?;
            }
            let state: (String, i64) =
                sqlx::query_as("select state, input_generation from candidates where id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(state, ("running".into(), 1));
        }
        Ok(())
    }

    /// A source, an environment, and for each name a `running` candidate with a verify job.
    async fn verify_jobs(pool: &PgPool, names: &[&str]) -> Vec<(Uuid, Uuid)> {
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(pool)
            .await
            .unwrap();
        let (empty, none) = (json!({}), json!([]));
        crate::db::registry::upsert_environment(
            pool,
            &crate::db::registry::EnvironmentRow {
                id: "e",
                toolchain: "t",
                packages: &empty,
                image_digest: None,
                kernels: &none,
                kernel_profile: "p",
                reference_sha256: "r",
            },
        )
        .await
        .unwrap();
        let mut out = Vec::new();
        for name in names {
            let c: Uuid = sqlx::query_scalar(
                "insert into candidates (source_id, external_id, kind, payload, state)
                 values ('s', $1, 'pair', '{}', 'running') returning id",
            )
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap();
            let mut j = NewJob::new("verify", json!({"candidate": c.to_string()}));
            j.max_attempts = 2;
            out.push((c, enqueue(pool, j).await.unwrap()));
        }
        out
    }

    async fn job_row(pool: &PgPool, id: Uuid) -> (String, i32, f64, Option<String>) {
        sqlx::query_as(
            "select state, attempts, extract(epoch from run_after - now())::float8, last_error
             from jobs where id = $1",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn candidate_row(pool: &PgPool, id: Uuid) -> (String, String) {
        sqlx::query_as("select state, coalesce(reason, '') from candidates where id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn ready(pool: &PgPool, id: Uuid) {
        sqlx::query("update jobs set run_after = now() where id = $1")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }

    /// A worker that stops puts its jobs back with their running runs suspended when its executor
    /// can adopt their Jobs (ADR 0053), and abandons them otherwise. The next claims take those
    /// jobs first. A claim takes up the run it names within the window and under the same
    /// environment, and abandons it otherwise; a run suspended for longer expires, and the
    /// journal of a run that no longer runs goes.
    #[tokio::test]
    async fn a_stopped_workers_runs_are_suspended_and_taken_up_first() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let jobs = verify_jobs(&pool, &["old", "a", "b", "c"]).await;
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        // Each job is claimed once it is made ready.
        sqlx::query("update jobs set run_after = now() + interval '1 hour'")
            .execute(&pool)
            .await
            .unwrap();
        let state = |run: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (String, i32, bool)>(
                    "select state, resumes, suspended_at is not null from runs where id = $1",
                )
                .bind(run)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let mut runs = Vec::new();
        for &(candidate, job) in &jobs[1..] {
            ready(&pool, job).await;
            let claimed = claim(&pool, "w", &kinds, &classes, 60)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(claimed.id, job);
            let run = Uuid::new_v4();
            crate::db::runs::create_run(&pool, run, Some(candidate), Some(job), "pair", "qed", "e")
                .await
                .unwrap();
            runs.push(run);
        }
        assert_eq!(
            release_held(&pool, "w", "the worker stopped", &[], true)
                .await
                .unwrap(),
            3
        );
        for &run in &runs {
            assert_eq!(state(run).await, ("suspended".into(), 0, true));
        }
        let running: Vec<String> = sqlx::query_scalar(crate::db::runs::RUNNING_SQL)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(
            runs.iter().all(|r| running.contains(&r.to_string())),
            "the reaper keeps them"
        );
        // `old` has waited longest, so that a plain claim would take it first.
        sqlx::query("update jobs set run_after = now() - interval '1 hour' where id = $1")
            .bind(jobs[0].1)
            .execute(&pool)
            .await
            .unwrap();

        // The jobs that resume are claimed before `old`.
        let a = claim(&pool, "w2", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(a.resume_run, Some(runs[a_index(&jobs, a.id)]));
        let ra = a.resume_run.unwrap();
        assert_eq!(
            crate::db::runs::take_up(&pool, claimed(&a, "w2"), ra, "e", 1800)
                .await
                .unwrap(),
            TakeUp::Resumed(1)
        );
        assert_eq!(state(ra).await, ("running".into(), 1, false));

        let b = claim(&pool, "w2", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        let rb = b.resume_run.expect("the second run resumes too");
        assert_eq!(
            crate::db::runs::take_up(&pool, claimed(&b, "w2"), rb, "another", 1800)
                .await
                .unwrap(),
            TakeUp::Abandoned,
            "another environment"
        );
        assert_eq!(state(rb).await.0, "abandoned");

        // The third waits too long.
        let rc = *runs.iter().find(|r| **r != ra && **r != rb).unwrap();
        sqlx::query("update runs set suspended_at = now() - interval '2 hours' where id = $1")
            .bind(rc)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            crate::db::runs::expire_suspended(&pool, 1800)
                .await
                .unwrap(),
            1
        );
        assert_eq!(state(rc).await.0, "abandoned");
        let c = claim(&pool, "w2", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(c.resume_run, Some(rc), "the job still names it");
        assert_eq!(
            crate::db::runs::take_up(&pool, claimed(&c, "w2"), rc, "e", 1800)
                .await
                .unwrap(),
            TakeUp::Abandoned
        );
        assert_eq!(
            claim(&pool, "w2", &kinds, &classes, 60)
                .await
                .unwrap()
                .unwrap()
                .id,
            jobs[0].1,
            "then the others"
        );

        // The journal keeps an attempt's first entry, while the run runs.
        let id = "a".repeat(64);
        for n in [1, 2] {
            crate::db::runs::journal(&pool, ra, &id, &json!({ "n": n }))
                .await
                .unwrap();
        }
        assert_eq!(
            crate::db::runs::journal_entry(&pool, ra, &id)
                .await
                .unwrap(),
            Some(json!({"n": 1}))
        );
        crate::db::runs::journal(&pool, rb, &id, &json!({}))
            .await
            .unwrap();
        assert_eq!(crate::db::runs::forget_journals(&pool).await.unwrap(), 1);
        assert!(
            crate::db::runs::journal_entry(&pool, ra, &id)
                .await
                .unwrap()
                .is_some()
        );

        // Without adoption a stop abandons the run, as before.
        let a_again = release_held(&pool, "w2", "the worker stopped", &[], false)
            .await
            .unwrap();
        assert!(a_again >= 1);
        assert_eq!(state(ra).await.0, "abandoned");
        let resumes: Vec<Option<Uuid>> =
            sqlx::query_scalar("select resume_run from jobs where state = 'queued'")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert!(resumes.iter().all(Option::is_none), "{resumes:?}");
    }

    /// The index in `jobs[1..]`, as the runs were made, of the job `id`.
    fn a_index(jobs: &[(Uuid, Uuid)], id: Uuid) -> usize {
        jobs[1..].iter().position(|(_, j)| *j == id).unwrap()
    }

    /// A lease that ran out suspends the job's run the same way, when the worker that notices can
    /// adopt.
    #[tokio::test]
    async fn a_lease_that_ran_out_suspends_its_run() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let [(candidate, id)] = verify_jobs(&pool, &["pair"]).await[..] else {
            unreachable!()
        };
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        ready(&pool, id).await;
        claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        let run = Uuid::new_v4();
        crate::db::runs::create_run(&pool, run, Some(candidate), Some(id), "pair", "qed", "e")
            .await
            .unwrap();
        sqlx::query("update jobs set lease_expires_at = now() - interval '1 second' where id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(release_expired(&pool, true).await.unwrap(), 1);
        let (state, resume): (String, Option<Uuid>) = sqlx::query_as(
            "select r.state, j.resume_run from runs r join jobs j on j.id = r.job_id
             where r.id = $1",
        )
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((state.as_str(), resume), ("suspended", Some(run)));
    }

    /// A claim whose lease ran out writes nothing once the job is claimed again, by the same
    /// worker too: no renewal, no record, no failure, and the run the later claim took up stays
    /// its own (ADR 0053, decision 10).
    #[tokio::test]
    async fn a_claim_whose_lease_ran_out_writes_nothing_once_claimed_again() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let [(candidate, id)] = verify_jobs(&pool, &["pair"]).await[..] else {
            unreachable!()
        };
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        ready(&pool, id).await;
        let first = claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert!(first.locked_at.is_some() && first.claimed.is_some());
        let run = Uuid::new_v4();
        crate::db::runs::create_run(&pool, run, Some(candidate), Some(id), "pair", "qed", "e")
            .await
            .unwrap();
        sqlx::query("update jobs set lease_expires_at = now() - interval '1 second' where id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(release_expired(&pool, true).await.unwrap(), 1);
        let later = claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((later.id, later.resume_run), (id, Some(run)));
        assert_ne!(later.locked_at, first.locked_at);
        assert_eq!(
            crate::db::runs::take_up(&pool, claimed(&later, "w"), run, "e", 1800)
                .await
                .unwrap(),
            TakeUp::Resumed(1)
        );

        assert!(
            !heartbeat(&pool, id, "w", first.locked_at, 60)
                .await
                .unwrap()
        );
        assert!(
            heartbeat(&pool, id, "w", later.locked_at, 60)
                .await
                .unwrap()
        );
        let mut tx = pool.begin().await.unwrap();
        assert!(
            !lock_running(&mut tx, id, "w", first.locked_at)
                .await
                .unwrap()
        );
        assert!(
            lock_running(&mut tx, id, "w", later.locked_at)
                .await
                .unwrap()
        );
        tx.rollback().await.unwrap();
        crate::db::runs::abandon_claimed(&pool, run, id, first.locked_at)
            .await
            .unwrap();
        let state = || async {
            sqlx::query_scalar::<_, String>("select state from runs where id = $1")
                .bind(run)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        assert_eq!(state().await, "running", "the later claim's");
        assert!(!fail(&pool, id, "w", first.locked_at, "late").await.unwrap());
        assert_eq!(job_row(&pool, id).await.0, "running");
        assert_eq!(state().await, "running");
        crate::db::runs::abandon_claimed(&pool, run, id, later.locked_at)
            .await
            .unwrap();
        assert_eq!(state().await, "abandoned");
    }

    /// A claim whose lease ran out takes up no run and makes none: a run it made `running` would
    /// be found by no lease expiry, kept from the reaper and counted as running for good. Taking
    /// up and making a run renew the lease of a claim that holds the job, and a claim whose lease
    /// ran out completes nothing and waits for no room (ADR 0053, decision 10).
    #[tokio::test]
    async fn a_claim_whose_lease_ran_out_takes_up_no_run_and_makes_none() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let [(candidate, id)] = verify_jobs(&pool, &["pair"]).await[..] else {
            unreachable!()
        };
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        let run_ran_out = |job: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "update jobs set lease_expires_at = now() - interval '1 second' where id = $1",
                )
                .bind(job)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        let run_state = |run: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, String>("select state from runs where id = $1")
                    .bind(run)
                    .fetch_optional(&pool)
                    .await
                    .unwrap()
            }
        };
        ready(&pool, id).await;
        let first = claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        let run = Uuid::new_v4();
        assert!(
            crate::db::runs::create_claimed_run(
                &pool,
                claimed(&first, "w"),
                run,
                Some(candidate),
                "pair",
                "qed",
                "e"
            )
            .await
            .unwrap()
        );
        run_ran_out(id).await;
        assert_eq!(release_expired(&pool, true).await.unwrap(), 1);
        assert_eq!(run_state(run).await.as_deref(), Some("suspended"));

        // The next claim's lease runs out before it takes the run up, and before the lease
        // expiry puts the job back: it neither takes the run up nor makes one.
        let second = claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.resume_run, Some(run));
        run_ran_out(id).await;
        assert_eq!(
            crate::db::runs::take_up(&pool, claimed(&second, "w"), run, "e", 1800)
                .await
                .unwrap(),
            TakeUp::Lost
        );
        assert_eq!(run_state(run).await.as_deref(), Some("suspended"));
        let made = Uuid::new_v4();
        assert!(
            !crate::db::runs::create_claimed_run(
                &pool,
                claimed(&second, "w"),
                made,
                Some(candidate),
                "pair",
                "qed",
                "e"
            )
            .await
            .unwrap()
        );
        assert_eq!(run_state(made).await, None);

        // The lease expiry puts the job back; the suspended run, which the job names no more,
        // is abandoned, and nothing of the job runs.
        assert_eq!(release_expired(&pool, true).await.unwrap(), 1);
        assert_eq!(
            crate::db::runs::take_up(&pool, claimed(&second, "w"), run, "e", 1800)
                .await
                .unwrap(),
            TakeUp::Lost
        );
        assert_eq!(
            crate::db::runs::expire_suspended(&pool, 1800)
                .await
                .unwrap(),
            1
        );
        assert_eq!(run_state(run).await.as_deref(), Some("abandoned"));
        let running: Vec<String> = sqlx::query_scalar(crate::db::runs::RUNNING_SQL)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(running.is_empty(), "{running:?}");

        // A claim that holds the job makes its run, and its lease then runs a minute on.
        let third = claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        sqlx::query(
            "update jobs set lease_expires_at = now() + interval '5 seconds' where id = $1",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            crate::db::runs::create_claimed_run(
                &pool,
                claimed(&third, "w"),
                made,
                Some(candidate),
                "pair",
                "qed",
                "e"
            )
            .await
            .unwrap()
        );
        assert_eq!(run_state(made).await.as_deref(), Some("running"));
        let renewed: bool = sqlx::query_scalar(
            "select lease_expires_at > now() + interval '50 seconds' from jobs where id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(renewed, "the lease runs a minute from the run's making");

        // The claims before it complete nothing and wait for no room; it does.
        for stale in [&first, &second] {
            assert!(
                !complete_claimed(&pool, id, "w", stale.locked_at)
                    .await
                    .unwrap()
            );
            assert_eq!(
                wait_for_room_claimed(&pool, id, "w", stale.locked_at, "no room", 0, 3600)
                    .await
                    .unwrap(),
                None
            );
        }
        assert_eq!(run_state(made).await.as_deref(), Some("running"));
        assert!(matches!(
            wait_for_room_claimed(&pool, id, "w", third.locked_at, "no room", 0, 3600)
                .await
                .unwrap(),
            Some(RoomWait::Queued { .. })
        ));
        assert_eq!(run_state(made).await.as_deref(), Some("abandoned"));
        ready(&pool, id).await;
        let fourth = claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !complete_claimed(&pool, id, "w", third.locked_at)
                .await
                .unwrap()
        );
        assert!(
            complete_claimed(&pool, id, "w", fourth.locked_at)
                .await
                .unwrap()
        );
    }

    /// A job that takes up a suspended run is claimed first, but only within the verify budget:
    /// it runs a verification as any other does.
    #[tokio::test]
    async fn a_resume_claim_waits_for_the_verify_budget() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let jobs = verify_jobs(&pool, &["busy", "resumes"]).await;
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        sqlx::query("update jobs set run_after = now() + interval '1 hour'")
            .execute(&pool)
            .await
            .unwrap();
        ready(&pool, jobs[0].1).await;
        let busy = claim_within(&pool, "w", &kinds, &classes, 60, Some(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(busy.id, jobs[0].1);
        let (candidate, id) = jobs[1];
        let run = Uuid::new_v4();
        crate::db::runs::create_run(&pool, run, Some(candidate), Some(id), "pair", "qed", "e")
            .await
            .unwrap();
        sqlx::query("update runs set state = 'suspended', suspended_at = now() where id = $1")
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("update jobs set resume_run = $2, run_after = now() where id = $1")
            .bind(id)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            claim_within(&pool, "w2", &kinds, &classes, 60, Some(1))
                .await
                .unwrap()
                .is_none(),
            "the budget is used"
        );
        let resumed = claim_within(&pool, "w2", &kinds, &classes, 60, Some(2))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((resumed.id, resumed.resume_run), (id, Some(run)));
    }

    /// A job that takes up a suspended run goes before a check a person waits for, by both claim
    /// paths, and on batch work's turn too: its run holds its volume and step Jobs only until
    /// `QED_ADOPT_SECS` after its worker stopped. The check within its sender's share goes next,
    /// then the one past it.
    #[tokio::test]
    async fn a_resumed_run_goes_before_interactive_work() {
        for (elastic, batch_turn) in [(false, false), (false, true), (true, false), (true, true)] {
            let Some(pool) = crate::db::testdb::pool().await else {
                eprintln!("DATABASE_URL not set; skipped");
                return;
            };
            let jobs = verify_jobs(&pool, &["resumes"]).await;
            let (candidate, id) = jobs[0];
            let run = Uuid::new_v4();
            crate::db::runs::create_run(&pool, run, Some(candidate), Some(id), "pair", "qed", "e")
                .await
                .unwrap();
            sqlx::query("update runs set state = 'suspended', suspended_at = now() where id = $1")
                .bind(run)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
                "update jobs set resume_run = $2, run_after = now(), cost_class = 'S' where id = $1",
            )
            .bind(id)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
            let mut check = NewJob::new("verify", json!({"via": "native", "course": true}));
            check.cost_class = "S";
            check.priority = INTERACTIVE_PRIORITY;
            let check = enqueue(&pool, check).await.unwrap();
            let mut overflow = NewJob::new("verify", json!({"via": "native"}));
            overflow.cost_class = "S";
            overflow.priority = OVERFLOW_PRIORITY;
            let overflow = enqueue(&pool, overflow).await.unwrap();
            if batch_turn {
                // The verify job that ended last was interactive, and no batch job runs.
                sqlx::query(
                    "insert into jobs (kind, state, priority, finished_at)
                     values ('verify', 'done', $1, now())",
                )
                .bind(INTERACTIVE_PRIORITY)
                .execute(&pool)
                .await
                .unwrap();
            }
            let claim = || async {
                if elastic {
                    let classes = ElasticClasses::new(&std::collections::BTreeMap::from([
                        ("S".into(), 1),
                        ("M".into(), 6),
                    ]))
                    .unwrap();
                    claim_elastic(&pool, "w", &["verify".into()], &classes, 60, Some(3))
                        .await
                        .unwrap()
                        .map(|c| c.job)
                } else {
                    claim_within(&pool, "w", &["verify".into()], &["S".into()], 60, Some(3))
                        .await
                        .unwrap()
                }
            };
            let first = claim().await.unwrap();
            assert_eq!(
                (first.id, first.resume_run),
                (id, Some(run)),
                "elastic {elastic}, batch turn {batch_turn}"
            );
            if !elastic {
                // The S class has one slot in the elastic claim, which the resumed run holds.
                assert_eq!(claim().await.unwrap().id, check);
                assert_eq!(claim().await.unwrap().id, overflow);
            }
        }
    }

    /// A suspended run of `job`, of `candidate`, which the job takes up when it is claimed.
    async fn suspended(pool: &PgPool, candidate: Uuid, job: Uuid) -> Uuid {
        let run = Uuid::new_v4();
        crate::db::runs::create_run(pool, run, Some(candidate), Some(job), "pair", "qed", "e")
            .await
            .unwrap();
        sqlx::query("update runs set state = 'suspended', suspended_at = now() where id = $1")
            .bind(run)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("update jobs set resume_run = $2, run_after = now() where id = $1")
            .bind(job)
            .bind(run)
            .execute(pool)
            .await
            .unwrap();
        run
    }

    /// A verify claim of classes S and M within a room of 3 runs, `held` of them for checks, by
    /// the elastic claim or the fixed-class one.
    async fn claim_held(pool: &PgPool, elastic: bool, held: i64) -> Option<Job> {
        let kinds = ["verify".to_string()];
        if elastic {
            let classes = ElasticClasses::new(&std::collections::BTreeMap::from([
                ("S".into(), 1),
                ("M".into(), 6),
            ]))
            .unwrap();
            claim_elastic_reserving(pool, "w", &kinds, &classes, 60, Some(3), held)
                .await
                .unwrap()
                .map(|c| c.job)
        } else {
            let classes = ["S".to_string(), "M".to_string()];
            claim_within_reserving(pool, "w", &kinds, &classes, 60, Some(3), held)
                .await
                .unwrap()
        }
    }

    /// Two batch runs of a room of 3 with one run held for checks: batch work holds its whole
    /// part. `jobs` other than the first two are not due.
    async fn batch_at_its_share(pool: &PgPool, elastic: bool, jobs: &[(Uuid, Uuid)]) -> [Uuid; 2] {
        sqlx::query("update jobs set run_after = now() + interval '1 hour'")
            .execute(pool)
            .await
            .unwrap();
        let mut running = [Uuid::nil(); 2];
        for (i, (_, id)) in jobs[..2].iter().enumerate() {
            ready(pool, *id).await;
            running[i] = claim_held(pool, elastic, 1).await.unwrap().id;
            assert_eq!(running[i], *id);
        }
        running
    }

    /// While batch work holds its whole part of the room, a check whose worker stopped is taken up
    /// before every other check, by both claim paths, in the run held for checks: its run waits
    /// only `QED_ADOPT_SECS`. Here the other check is in its sender's share (-100) and the resumed
    /// one past it (-50), so the bands alone would take the other first.
    #[tokio::test]
    async fn a_checks_run_is_resumed_first_when_batch_work_is_at_its_share() {
        for elastic in [false, true] {
            let Some(pool) = crate::db::testdb::pool().await else {
                eprintln!("DATABASE_URL not set; skipped");
                return;
            };
            let jobs = verify_jobs(&pool, &["a", "b", "resumes", "backlog"]).await;
            batch_at_its_share(&pool, elastic, &jobs).await;
            let (candidate, id) = jobs[2];
            sqlx::query("update jobs set priority = $2, cost_class = 'S' where id = $1")
                .bind(id)
                .bind(OVERFLOW_PRIORITY)
                .execute(&pool)
                .await
                .unwrap();
            let run = suspended(&pool, candidate, id).await;
            ready(&pool, jobs[3].1).await;
            let mut other = NewJob::new("verify", json!({"via": "native", "course": true}));
            other.cost_class = "S";
            other.priority = INTERACTIVE_PRIORITY;
            other.run_after = Some(Utc::now() - chrono::Duration::hours(1));
            let other = enqueue(&pool, other).await.unwrap();
            let first = claim_held(&pool, elastic, 1).await.unwrap();
            assert_eq!(
                (first.id, first.resume_run),
                (id, Some(run)),
                "elastic {elastic}"
            );
            assert!(
                claim_held(&pool, elastic, 1).await.is_none(),
                "the room is full; elastic {elastic}"
            );
            assert!(complete(&pool, id, "w").await.unwrap());
            assert_eq!(
                claim_held(&pool, elastic, 1).await.map(|j| j.id),
                Some(other),
                "elastic {elastic}"
            );
        }
    }

    /// A batch run whose worker stopped is taken up only within batch work's part of the room, by
    /// both claim paths: the run held for checks (`QED_INTERACTIVE_RESERVED_RUNS`) stays free for
    /// a check. Once a batch run ends, it goes first again, before the rest of batch work.
    #[tokio::test]
    async fn a_resumed_batch_run_leaves_the_run_held_for_checks() {
        for elastic in [false, true] {
            let Some(pool) = crate::db::testdb::pool().await else {
                eprintln!("DATABASE_URL not set; skipped");
                return;
            };
            let jobs = verify_jobs(&pool, &["a", "b", "resumes", "backlog"]).await;
            let running = batch_at_its_share(&pool, elastic, &jobs).await;
            let (candidate, id) = jobs[2];
            let run = suspended(&pool, candidate, id).await;
            ready(&pool, jobs[3].1).await;
            assert!(
                claim_held(&pool, elastic, 1).await.is_none(),
                "the held run stays free for checks; elastic {elastic}"
            );
            let mut check = NewJob::new("verify", json!({"via": "native", "course": true}));
            check.cost_class = "S";
            check.priority = INTERACTIVE_PRIORITY;
            let check = enqueue(&pool, check).await.unwrap();
            assert_eq!(
                claim_held(&pool, elastic, 1).await.map(|j| j.id),
                Some(check),
                "elastic {elastic}"
            );
            assert!(claim_held(&pool, elastic, 1).await.is_none());
            assert!(complete(&pool, running[0], "w").await.unwrap());
            let resumed = claim_held(&pool, elastic, 1).await.unwrap();
            assert_eq!(
                (resumed.id, resumed.resume_run),
                (id, Some(run)),
                "elastic {elastic}"
            );
        }
    }

    /// Taking a run up waits for a write of its live record that is still open, and clears what
    /// that write commits: a write whose worker's fence held when it was made, and whose commit
    /// came late, leaves nothing in the run the next worker took up (ADR 0053, decision 10).
    #[tokio::test]
    async fn taking_a_run_up_waits_for_an_open_live_write() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let jobs = verify_jobs(&pool, &["stalls"]).await;
        let (candidate, id) = jobs[0];
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        let first = claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.id, id);
        let run = Uuid::new_v4();
        crate::db::runs::create_run(&pool, run, Some(candidate), Some(id), "pair", "qed", "e")
            .await
            .unwrap();
        // The earlier worker's write: it holds the run's row, as every live write does, and has
        // written a step the next worker never runs.
        let mut late = pool.begin().await.unwrap();
        sqlx::query("select 1 from runs where id = $1 for key share")
            .bind(run)
            .execute(&mut *late)
            .await
            .unwrap();
        sqlx::query(
            "insert into run_steps (run_id, idx, name, kind, state, command, started_at)
             values ($1, 7, 'build:late', 'build', 'running', '{}', now())",
        )
        .bind(run)
        .execute(&mut *late)
        .await
        .unwrap();
        assert_eq!(
            release_held(&pool, "w", "the worker stopped", &[], true)
                .await
                .unwrap(),
            1
        );
        let next = claim(&pool, "w2", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.resume_run, Some(run));
        let taking = tokio::spawn({
            let pool = pool.clone();
            async move {
                crate::db::runs::take_up(&pool, claimed(&next, "w2"), run, "e", 1800)
                    .await
                    .unwrap()
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!taking.is_finished(), "taking up waits for the open write");
        late.commit().await.unwrap();
        assert_eq!(taking.await.unwrap(), TakeUp::Resumed(1));
        let steps: i64 = sqlx::query_scalar("select count(*) from run_steps where run_id = $1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(steps, 0, "the late write is cleared with the rest");
    }

    /// An expiry that uses an attempt does not resume the job's run: the next attempt is a run of
    /// its own (ADR 0025, decision 4).
    #[tokio::test]
    async fn an_expiry_that_uses_an_attempt_abandons_its_run() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let [(candidate, id)] = verify_jobs(&pool, &["pair"]).await[..] else {
            unreachable!()
        };
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        ready(&pool, id).await;
        claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        let run = Uuid::new_v4();
        crate::db::runs::create_run(&pool, run, Some(candidate), Some(id), "pair", "qed", "e")
            .await
            .unwrap();
        sqlx::query(
            "update jobs set lease_expires_at = now() - interval '1 second', interruptions = $2
             where id = $1",
        )
        .bind(id)
        .bind(MAX_INTERRUPTIONS)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(release_expired(&pool, true).await.unwrap(), 1);
        let (job_state, attempts, resume, run_state): (String, i32, Option<Uuid>, String) =
            sqlx::query_as(
                "select j.state, j.attempts, j.resume_run, r.state from runs r
                 join jobs j on j.id = r.job_id where r.id = $1",
            )
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            (job_state.as_str(), attempts, resume, run_state.as_str()),
            ("queued", 1, None, "abandoned")
        );
    }

    const QUOTA: &str = "persistentvolumeclaims \"qed-run-1\" is forbidden: exceeded quota: \
        qed-verify, requested: persistentvolumeclaims=1, used: persistentvolumeclaims=8, \
        limited: persistentvolumeclaims=8";

    /// On 7 Dec 2026, 90 and later 76 pairs ended `fault` after five attempts that the quota had
    /// refused. A refusal is no attempt: however often the cluster has no room, the job is queued
    /// again after a backoff with its attempts as they were, unless the wait budget is exhausted.
    #[tokio::test]
    async fn a_refusal_for_room_uses_no_attempt() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let [(c, id)] = verify_jobs(&pool, &["pair"]).await[..] else {
            unreachable!()
        };
        let kinds = vec!["verify".to_string()];
        let classes = vec!["M".to_string()];
        let limit = 6 * 3600;
        let mut backoffs = Vec::new();
        // More refusals than the job has attempts.
        for _ in 0..4 {
            let got = claim(&pool, "w", &kinds, &classes, 60).await.unwrap();
            assert_eq!(got.map(|j| (j.id, j.attempts)), Some((id, 1)));
            let run = Uuid::new_v4();
            crate::db::runs::create_run(&pool, run, Some(c), Some(id), "pair", "qed", "e")
                .await
                .unwrap();
            let waited = wait_for_room(&pool, id, "w", QUOTA, 0, limit)
                .await
                .unwrap();
            let Some(RoomWait::Queued { after_secs }) = waited else {
                panic!("{waited:?}")
            };
            let (state, attempts, wait, error) = job_row(&pool, id).await;
            assert_eq!((state.as_str(), attempts), ("queued", 0));
            assert!(
                (wait - after_secs as f64).abs() <= 1.0,
                "{wait} {after_secs}"
            );
            assert!(
                error
                    .unwrap()
                    .starts_with("waiting for room in QED's cluster: ")
            );
            backoffs.push(after_secs);
            let run_state: String = sqlx::query_scalar("select state from runs where id = $1")
                .bind(run)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(run_state, "abandoned");
            let (cand, reason) = candidate_row(&pool, c).await;
            assert_eq!(cand, "queued");
            assert!(
                reason.ends_with("limited: persistentvolumeclaims=8"),
                "{reason}"
            );
            assert!(
                claim(&pool, "w", &kinds, &classes, 60)
                    .await
                    .unwrap()
                    .is_none(),
                "it waits before it is claimed again"
            );
            ready(&pool, id).await;
        }
        assert_eq!(backoffs, vec![30, 60, 120, 240]);
        let waits = room_waits(&pool, &classes).await.unwrap();
        assert_eq!(
            waits,
            RoomWaits {
                waiting: 1,
                longest_seconds: 450
            },
            "the backoffs"
        );
        assert!(room_waits(&pool, &["S".into()]).await.unwrap() == RoomWaits::default());

        // However many runs it refuses, the wait's time carries over, so the limit bounds all of
        // it. The visible wait is the job's current one: a claim clears it.
        let since = |pool: PgPool| async move {
            sqlx::query_scalar::<_, Option<chrono::DateTime<Utc>>>(
                "select waiting_since from jobs where id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        assert!(since(pool.clone()).await.is_some());
        claim(&pool, "w", &kinds, &classes, 60).await.unwrap();
        assert_eq!(
            since(pool.clone()).await,
            None,
            "a claim clears the visible wait"
        );
        let again = wait_for_room(&pool, id, "w", QUOTA, 5, limit)
            .await
            .unwrap();
        assert_eq!(again, Some(RoomWait::Queued { after_secs: 300 }));
        assert!(since(pool.clone()).await.is_some());
        let waits = room_waits(&pool, &classes).await.unwrap();
        assert_eq!(
            waits.longest_seconds,
            450 + 5 + 300,
            "the refused step's wait counts"
        );

        // A wait whose budget is exhausted ends the job, and the candidate says why.
        sqlx::query("update jobs set room_waited_secs = $2 - 10 where id = $1")
            .bind(id)
            .bind(limit)
            .execute(&pool)
            .await
            .unwrap();
        ready(&pool, id).await;
        claim(&pool, "w", &kinds, &classes, 60).await.unwrap();
        assert_eq!(
            wait_for_room(&pool, id, "w2", QUOTA, 20, limit)
                .await
                .unwrap(),
            None,
            "a worker that lost the lease writes nothing"
        );
        assert_eq!(
            wait_for_room(&pool, id, "w", QUOTA, 20, limit)
                .await
                .unwrap(),
            Some(RoomWait::Ended)
        );
        let (state, attempts, _, _) = job_row(&pool, id).await;
        assert_eq!((state.as_str(), attempts), ("failed", 0));
        let (cand, reason) = candidate_row(&pool, c).await;
        assert_eq!(cand, "fault");
        assert!(
            reason.starts_with("QED cannot retry within its limit of 6 hours spent waiting for room in its cluster: "),
            "{reason}"
        );
    }

    /// Returning a refused run, a stopped worker's run, a failed attempt or a run whose lease ran
    /// out must find its candidate by id, independently of how many other candidates are waiting.
    #[tokio::test]
    async fn returning_jobs_does_not_scan_the_candidate_backlog() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            return Ok(());
        };
        let names = ["refused", "released", "failed", "expired"];
        let jobs = verify_jobs(&pool, &names).await;
        sqlx::query(
            "insert into candidates (source_id, external_id, kind, payload, state)
             select 's', 'waiting-' || n, 'pair', '{}', 'queued' from generate_series(1, 100000) n",
        )
        .execute(&pool)
        .await?;
        sqlx::query("analyze candidates").execute(&pool).await?;

        let kinds = ["verify".into()];
        let classes = ["M".into()];
        let mut plans = Vec::new();
        // Each job is claimed in turn: the ones before it wait for a backoff, or were queued
        // again after it was enqueued.
        for (name, (candidate, job)) in names.into_iter().zip(jobs) {
            assert_eq!(
                claim(&pool, "w", &kinds, &classes, 60).await?.unwrap().id,
                job,
                "{name}"
            );
            let explain = |sql: &str| format!("explain (analyze, buffers, format json) {sql}");
            let plan: Value = match name {
                "refused" => {
                    sqlx::query_scalar(&explain(WAIT_FOR_ROOM_SQL))
                        .bind(job)
                        .bind("w")
                        .bind(0_i64)
                        .bind(3600_i64)
                        .bind("waiting for room")
                        .bind("room wait budget exhausted")
                        .bind(None::<DateTime<Utc>>)
                        .fetch_one(&pool)
                        .await?
                }
                "released" => {
                    sqlx::query_scalar(&explain(RELEASE_HELD_SQL))
                        .bind("w")
                        .bind("worker stopped")
                        .bind(&[] as &[Uuid])
                        .bind(true)
                        .fetch_one(&pool)
                        .await?
                }
                "failed" => {
                    sqlx::query_scalar(&explain(FAIL_SQL))
                        .bind(job)
                        .bind("w")
                        .bind("the store did not answer")
                        .bind(None::<DateTime<Utc>>)
                        .fetch_one(&pool)
                        .await?
                }
                _ => {
                    set(&pool, job, "lease_expires_at = now() - interval '1 second'").await;
                    sqlx::query_scalar(&explain(RELEASE_EXPIRED_SQL))
                        .bind(MAX_INTERRUPTIONS)
                        .bind(LEASE_RAN_OUT)
                        .bind(true)
                        .fetch_one(&pool)
                        .await?
                }
            };
            assert_eq!(candidate_row(&pool, candidate).await.0, "queued", "{name}");
            plans.push((name, plan));
        }
        // The top-level CTE scan excludes buffer accesses by the sibling update CTE.
        let buffers = |plan: &Value| {
            let update = plan[0]["Plan"]["Plans"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["Relation Name"] == "candidates" && p["Operation"] == "Update")
                .expect("candidate update CTE");
            update["Shared Hit Blocks"].as_u64().unwrap()
                + update["Shared Read Blocks"].as_u64().unwrap()
        };
        for (name, plan) in &plans {
            let n = buffers(plan);
            eprintln!("returning jobs: {name} {n} buffers");
            assert!(n < 200, "{name} {n}: {plan}");
        }
        Ok(())
    }

    /// Older payloads without a usable candidate id did not update any candidate. A UUID lookup
    /// must preserve that behavior and still return the job itself.
    #[tokio::test]
    async fn returning_jobs_tolerates_missing_or_malformed_candidate_ids() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            return Ok(());
        };
        let [(candidate, _)] = verify_jobs(&pool, &["unrelated"]).await[..] else {
            unreachable!()
        };
        for payload in [json!({}), json!({"candidate": "not a uuid"})] {
            let refuse: Uuid = sqlx::query_scalar(
                "insert into jobs (kind, state, locked_by, attempts, payload)
                 values ('verify', 'running', 'w', 1, $1) returning id",
            )
            .bind(&payload)
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                wait_for_room(&pool, refuse, "w", QUOTA, 0, 3600).await?,
                Some(RoomWait::Queued { after_secs: 30 })
            );
            sqlx::query(
                "insert into jobs (kind, state, locked_by, attempts, payload)
                 values ('verify', 'running', 'w', 1, $1)",
            )
            .bind(&payload)
            .execute(&pool)
            .await?;
        }
        assert_eq!(
            release_held(&pool, "w", "worker stopped", &[], false).await?,
            2
        );
        assert_eq!(candidate_row(&pool, candidate).await.0, "running");
        Ok(())
    }

    /// A refusal must not queue another retry whose backoff would exhaust the wait budget.
    #[tokio::test]
    async fn a_backoff_that_would_exhaust_the_wait_budget_ends_the_job() -> anyhow::Result<()> {
        let kinds = ["verify".to_string()];
        let classes = ["M".to_string()];
        for limit in [90, 89] {
            let Some(pool) = crate::db::testdb::pool().await else {
                return Ok(());
            };
            let [(candidate, id)] = verify_jobs(&pool, &["pair"]).await[..] else {
                unreachable!()
            };
            let claimed = claim(&pool, "w", &kinds, &classes, 60).await?.unwrap();
            assert_eq!(claimed.id, id);
            assert_eq!(
                wait_for_room(&pool, id, "w", QUOTA, 0, limit).await?,
                Some(RoomWait::Queued { after_secs: 30 })
            );
            ready(&pool, id).await;
            assert_eq!(
                claim(&pool, "w", &kinds, &classes, 60).await?.unwrap().id,
                id
            );
            // 30 seconds have counted. The next backoff is 60 seconds, so a retry would
            // exhaust the budget exactly (90 seconds), or exceed it (89 seconds).
            assert_eq!(
                wait_for_room(&pool, id, "w", QUOTA, 0, limit).await?,
                Some(RoomWait::Ended)
            );
            let (state, attempts, _, _) = job_row(&pool, id).await;
            assert_eq!((state.as_str(), attempts), ("failed", 0));
            assert_eq!(candidate_row(&pool, candidate).await.0, "fault");
            ready(&pool, id).await;
            assert!(claim(&pool, "w", &kinds, &classes, 60).await?.is_none());
        }
        Ok(())
    }

    /// A run that ends any other way ends the wait: a fault was an attempt, and a job put back
    /// for another reason no longer waits for room. The next refusal starts a new wait.
    #[tokio::test]
    async fn a_run_that_ends_otherwise_ends_the_wait_for_room() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let [(_, id)] = verify_jobs(&pool, &["pair"]).await[..] else {
            unreachable!()
        };
        sqlx::query("update jobs set max_attempts = 10 where id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        let (kinds, classes) = (&kinds, &classes);
        let wait = |pool: PgPool| async move {
            sqlx::query_as::<_, (Option<chrono::DateTime<Utc>>, i32, i64)>(
                "select waiting_since, room_waits, room_waited_secs from jobs where id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let refuse = |pool: PgPool| async move {
            ready(&pool, id).await;
            claim(&pool, "w", kinds, classes, 60)
                .await
                .unwrap()
                .unwrap();
            wait_for_room(&pool, id, "w", QUOTA, 5, 3600)
                .await
                .unwrap()
                .unwrap();
            assert!(wait(pool.clone()).await.0.is_some());
            ready(&pool, id).await;
            claim(&pool, "w", kinds, classes, 60)
                .await
                .unwrap()
                .unwrap();
        };

        refuse(pool.clone()).await;
        assert!(
            retry_fault(&pool, id, "w", "a kernel crashed")
                .await
                .unwrap()
        );
        assert_eq!(wait(pool.clone()).await, (None, 0, 0), "retry_fault");
        assert_eq!(job_row(&pool, id).await.1, 1, "the fault was an attempt");

        refuse(pool.clone()).await;
        fail(&pool, id, "w", None, "the store did not answer")
            .await
            .unwrap();
        assert_eq!(wait(pool.clone()).await, (None, 0, 0), "fail");

        refuse(pool.clone()).await;
        release_held(&pool, "w", "the worker stopped", &[], false)
            .await
            .unwrap();
        assert_eq!(wait(pool.clone()).await, (None, 0, 0), "release_held");

        refuse(pool.clone()).await;
        sqlx::query("update jobs set lease_expires_at = now() - interval '1 second' where id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(release_expired(&pool, false).await.unwrap(), 1);
        assert_eq!(wait(pool.clone()).await, (None, 0, 0), "release_expired");

        // Every end ends the wait, so a retry from the end, as learn's of a faulted draft, starts
        // with none: one short refusal must not end it as if six hours had passed.
        let from_the_end = |pool: PgPool| async move {
            sqlx::query(
                "update jobs set state = 'queued', attempts = 0, run_after = now(),
                        finished_at = null, locked_by = null, lease_expires_at = null,
                        updated_at = now()
                 where id = $1 and state in ('done', 'failed')",
            )
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        };
        refuse(pool.clone()).await;
        assert!(complete(&pool, id, "w").await.unwrap());
        assert_eq!(wait(pool.clone()).await, (None, 0, 0), "complete");
        from_the_end(pool.clone()).await;
        refuse(pool.clone()).await;
        let ended = wait_for_room(&pool, id, "w", QUOTA, 5, 0).await.unwrap();
        assert_eq!(ended, Some(RoomWait::Ended));
        assert_eq!(
            wait(pool.clone()).await,
            (None, 0, 0),
            "a wait past its limit"
        );
        from_the_end(pool.clone()).await;
        refuse(pool.clone()).await;
        sqlx::query("update jobs set attempts = max_attempts where id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        fail(&pool, id, "w", None, "the store did not answer")
            .await
            .unwrap();
        assert_eq!(job_row(&pool, id).await.0, "failed");
        assert_eq!(
            wait(pool.clone()).await,
            (None, 0, 0),
            "fail after the last attempt"
        );
        from_the_end(pool.clone()).await;
        ready(&pool, id).await;
        claim(&pool, "w", kinds, classes, 60)
            .await
            .unwrap()
            .unwrap();
        let again = wait_for_room(&pool, id, "w", QUOTA, 1, 3600).await.unwrap();
        assert_eq!(again, Some(RoomWait::Queued { after_secs: 30 }));
    }

    /// A refused job queues behind the jobs that were ready before its backoff ended, as a faulted
    /// one does. That queue time is no wait for room: only refusals count toward the limit and the
    /// metric, so a job refused twice behind a backlog of hours does not end "after 6 hours".
    #[tokio::test]
    async fn time_queued_behind_others_is_no_wait_for_room() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let jobs = verify_jobs(&pool, &["first", "second", "third"]).await;
        let ids: Vec<Uuid> = jobs.iter().map(|(_, j)| *j).collect();
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        let limit = 6 * 3600;
        let take = || async {
            claim(&pool, "w", &kinds, &classes, 60)
                .await
                .unwrap()
                .unwrap()
                .id
        };
        assert_eq!(take().await, ids[0]);
        wait_for_room(&pool, ids[0], "w", QUOTA, 2, limit)
            .await
            .unwrap()
            .unwrap();
        // Seven hours in the queue, behind the others, since that refusal.
        sqlx::query("update jobs set waiting_since = now() - interval '7 hours' where id = $1")
            .bind(ids[0])
            .execute(&pool)
            .await
            .unwrap();
        ready(&pool, ids[0]).await;
        assert_eq!(
            [take().await, take().await, take().await],
            [ids[1], ids[2], ids[0]]
        );
        let again = wait_for_room(&pool, ids[0], "w", QUOTA, 3, limit)
            .await
            .unwrap();
        assert_eq!(again, Some(RoomWait::Queued { after_secs: 60 }));
        let waits = room_waits(&pool, &classes).await.unwrap();
        assert_eq!(waits.longest_seconds, 2 + 30 + 3 + 60);
    }

    async fn set(pool: &PgPool, id: Uuid, columns: &str) {
        sqlx::query(&format!("update jobs set {columns} where id = $1"))
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }

    /// While the quotas leave room for no run, a ready, queued verify job of a class without room
    /// shows since when and why, read when asked. A job in a backoff, a running job and a job of
    /// another class show nothing. A reading keeps its start while readings go on, starts again
    /// after a gap, and shows nothing once the room is back or no reading is current.
    #[tokio::test]
    async fn a_reading_of_no_room_shows_on_the_jobs_it_keeps_back() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let jobs = verify_jobs(&pool, &["ready", "backoff", "runs"]).await;
        let [(_, ready), (_, backoff), (_, runs)] = jobs[..] else {
            unreachable!()
        };
        let mut other = NewJob::new("verify", json!({}));
        other.cost_class = "S";
        let other = enqueue(&pool, other).await.unwrap();
        let sweep = enqueue(&pool, NewJob::new("sweep", json!({})))
            .await
            .unwrap();
        let classes = vec!["M".to_string()];
        set(&pool, ready, "run_after = now() - interval '1 hour'").await;
        set(&pool, backoff, "run_after = now() + interval '1 minute'").await;
        set(
            &pool,
            runs,
            "state = 'running', locked_by = 'w', lease_expires_at = now() + interval '1 hour'",
        )
        .await;

        assert!(
            note_room(&pool, &classes, Some("full"), 25.0)
                .await
                .unwrap(),
            "a QED verify job runs"
        );
        let shown = room_wait_shown(&pool, ready).await.unwrap().unwrap();
        assert_eq!(
            shown.why.as_deref(),
            Some("waiting for room in QED's cluster: full")
        );
        for id in [backoff, runs, other, sweep] {
            assert_eq!(room_wait_shown(&pool, id).await.unwrap(), None, "{id}");
        }
        assert_eq!(
            room_waits(&pool, &classes).await.unwrap(),
            RoomWaits {
                waiting: 1,
                longest_seconds: 0
            },
            "held time is no refusal"
        );

        // The readings go on: the wait keeps its start.
        note_room(&pool, &classes, Some("full"), 25.0)
            .await
            .unwrap();
        let again = room_wait_shown(&pool, ready).await.unwrap().unwrap();
        assert_eq!(again.since, shown.since);
        // A gap: the next reading starts a new wait.
        sqlx::query("update room_readings set fresh_until = now() - interval '1 second'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            room_wait_shown(&pool, ready).await.unwrap(),
            None,
            "a lapsed reading"
        );
        note_room(&pool, &classes, Some("full"), 25.0)
            .await
            .unwrap();
        let after = room_wait_shown(&pool, ready).await.unwrap().unwrap();
        assert!(after.since > shown.since);
        // The room comes back.
        note_room(&pool, &classes, None, 25.0).await.unwrap();
        assert_eq!(room_wait_shown(&pool, ready).await.unwrap(), None);
    }

    /// The room loop writes one row per class and nothing on any job, however long the queue; and
    /// only a verify job running is a QED run.
    #[tokio::test]
    async fn a_reading_writes_one_row_per_class_and_nothing_on_a_job() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        verify_jobs(&pool, &["a", "b", "c"]).await;
        let sweep = enqueue(&pool, NewJob::new("sweep", json!({})))
            .await
            .unwrap();
        let kinds = vec!["sweep".to_string()];
        let classes = vec!["M".to_string()];
        assert_eq!(
            claim(&pool, "w", &kinds, &classes, 60)
                .await
                .unwrap()
                .unwrap()
                .id,
            sweep
        );
        let jobs = |pool: PgPool| async move {
            sqlx::query_scalar::<_, String>(
                "select string_agg(to_jsonb(j)::text, ',' order by id) from jobs j",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let before = jobs(pool.clone()).await;
        let both = vec!["M".to_string(), "S".to_string()];
        for why in [Some("full"), Some("full"), None, Some("full")] {
            let qed_runs = note_room(&pool, &both, why, 25.0).await.unwrap();
            assert!(!qed_runs, "a running sweep is no QED verify run");
        }
        assert_eq!(jobs(pool.clone()).await, before);
        let rows: i64 = sqlx::query_scalar("select count(*) from room_readings")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 2);
    }

    /// Verify jobs are leased only while fewer than the budget run, across workers; other kinds
    /// are not held back.
    #[tokio::test]
    async fn claims_stay_within_the_verify_budget() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let jobs = verify_jobs(&pool, &["a", "b", "c"]).await;
        enqueue(&pool, NewJob::new("sweep", json!({})))
            .await
            .unwrap();
        let kinds: Vec<String> = ["verify", "sweep"].map(String::from).into();
        let classes = vec!["M".to_string()];
        let take = |worker: &'static str, budget: Option<i64>| {
            let (pool, kinds, classes) = (pool.clone(), kinds.clone(), classes.clone());
            async move {
                claim_within(&pool, worker, &kinds, &classes, 60, budget)
                    .await
                    .unwrap()
                    .map(|j| j.kind)
            }
        };
        assert_eq!(take("w1", Some(2)).await.as_deref(), Some("verify"));
        assert_eq!(take("w2", Some(2)).await.as_deref(), Some("verify"));
        assert_eq!(
            take("w1", Some(2)).await.as_deref(),
            Some("sweep"),
            "the budget holds back verify jobs only"
        );
        assert_eq!(take("w2", Some(2)).await, None);
        let done: Uuid = sqlx::query_scalar(
            "select id from jobs where kind = 'verify' and locked_by = 'w1' limit 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(complete(&pool, done, "w1").await.unwrap());
        assert_eq!(take("w2", Some(2)).await.as_deref(), Some("verify"));
        let left: i64 = sqlx::query_scalar("select count(*) from jobs where state = 'queued'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!((left, jobs.len()), (0, 3));
    }

    /// A worker at its verify budget finds other work without reading the verification backlog.
    #[tokio::test]
    async fn claims_without_room_do_not_scan_the_verify_backlog() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            return Ok(());
        };
        sqlx::query(
            "insert into jobs (kind, state)
             select 'verify', 'queued' from generate_series(1, 100000)",
        )
        .execute(&pool)
        .await?;
        sqlx::query("analyze jobs").execute(&pool).await?;
        let kinds = ["verify", "sweep", "ingest"].map(String::from);
        let classes = ["M".to_string()];
        let plan: Value = sqlx::query_scalar(&format!(
            "explain (analyze, buffers, format json) {CLAIM_WITHOUT_VERIFY}"
        ))
        .bind("w")
        .bind(&kinds[..])
        .bind(60.0)
        .bind(&classes[..])
        .fetch_one(&pool)
        .await?;
        let root = &plan[0]["Plan"];
        let buffers = root["Shared Hit Blocks"].as_u64().unwrap()
            + root["Shared Read Blocks"].as_u64().unwrap();
        assert!(buffers < 100, "{buffers} buffers: {plan}");
        assert!(
            claim_within(&pool, "w", &kinds, &classes, 60, Some(0))
                .await?
                .is_none()
        );
        enqueue(&pool, NewJob::new("sweep", json!({}))).await?;
        assert_eq!(
            claim_within(&pool, "w", &kinds, &classes, 60, Some(0))
                .await?
                .unwrap()
                .kind,
            "sweep"
        );
        Ok(())
    }

    /// Two workers that claim at once cannot both take the last place: a claim within a budget
    /// waits for the lock another claim holds.
    #[tokio::test]
    async fn a_claim_within_a_budget_waits_for_the_one_before() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        verify_jobs(&pool, &["a"]).await;
        let mut other = pool.begin().await.unwrap();
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(CLAIM_LOCK)
            .execute(&mut *other)
            .await
            .unwrap();
        let claimer = {
            let pool = pool.clone();
            tokio::spawn(async move {
                let (kinds, classes) = (["verify".to_string()], ["M".to_string()]);
                claim_within(&pool, "w", &kinds, &classes, 60, Some(1)).await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!claimer.is_finished(), "the claim waits for the lock");
        other.commit().await.unwrap();
        assert!(claimer.await.unwrap().unwrap().is_some());
    }

    /// A worker that stops puts back what it holds: no attempt is used, an interruption is
    /// counted, the runs are abandoned, and the candidates are queued with the reason. Another
    /// worker's jobs stay as they are.
    #[tokio::test]
    async fn release_held_puts_back_what_a_stopping_worker_holds() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let jobs = verify_jobs(&pool, &["a", "b", "c"]).await;
        let kinds = vec!["verify".to_string()];
        let classes = vec!["M".to_string()];
        let mut runs = Vec::new();
        for worker in ["w1", "w1", "w2"] {
            let job = claim(&pool, worker, &kinds, &classes, 60)
                .await
                .unwrap()
                .unwrap();
            let (c, _) = jobs.iter().find(|(_, j)| *j == job.id).unwrap();
            let run = Uuid::new_v4();
            crate::db::runs::create_run(&pool, run, Some(*c), Some(job.id), "pair", "qed", "e")
                .await
                .unwrap();
            runs.push((worker, *c, job.id, run));
        }
        let why = "the worker stopped before the run ended";
        // The first job's member was sent to run alone; the third is another worker's.
        let alone = [runs[0].2, runs[2].2];
        assert_eq!(
            release_held(&pool, "w1", why, &alone, false).await.unwrap(),
            2
        );
        for (k, (worker, c, job, run)) in runs.into_iter().enumerate() {
            let alone_only: bool = sqlx::query_scalar("select alone_only from jobs where id = $1")
                .bind(job)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(alone_only, k == 0, "job {k}");
            let (state, attempts, wait, error) = job_row(&pool, job).await;
            let run_state: String = sqlx::query_scalar("select state from runs where id = $1")
                .bind(run)
                .fetch_one(&pool)
                .await
                .unwrap();
            let candidate = candidate_row(&pool, c).await;
            assert_eq!(interruptions(&pool, job).await, i32::from(worker == "w1"));
            if worker == "w1" {
                assert_eq!((state.as_str(), attempts), ("queued", 0));
                assert!(wait <= 0.0);
                assert_eq!(error.as_deref(), Some(why));
                assert_eq!(run_state, "abandoned");
                assert_eq!(candidate, ("queued".into(), why.into()));
            } else {
                assert_eq!((state.as_str(), attempts), ("running", 1));
                assert_eq!(run_state, "running");
                assert_eq!(candidate.0, "running");
            }
        }
    }

    async fn interruptions(pool: &PgPool, id: Uuid) -> i32 {
        sqlx::query_scalar("select interruptions from jobs where id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// Claim job `id` of `candidate` for worker `w` with a run, and let the lease run out as when
    /// the worker is killed. Returns the attempt the job was claimed for.
    async fn cut_off(pool: &PgPool, candidate: Uuid, id: Uuid) -> i32 {
        let job = claim(pool, "w", &["verify".into()], &["M".into()], 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.id, id);
        let run = Uuid::new_v4();
        crate::db::runs::create_run(pool, run, Some(candidate), Some(id), "pair", "qed", "e")
            .await
            .unwrap();
        set(pool, id, "lease_expires_at = now() - interval '1 second'").await;
        assert_eq!(release_expired(pool, false).await.unwrap(), 1);
        let run_state: String = sqlx::query_scalar("select state from runs where id = $1")
            .bind(run)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(run_state, "abandoned");
        job.attempts
    }

    /// The worker restarted about every 30 minutes in December 2026, and each lease that ran out
    /// used one of a job's attempts. Now the first `MAX_INTERRUPTIONS` give the attempt back: the
    /// job is queued at once on its first attempt, which a pair group may take, its run abandoned
    /// and its candidate queued. After that each lease that runs out uses an attempt, and the last
    /// one fails the job and makes its candidate a fault.
    #[tokio::test]
    async fn lease_expiries_use_no_attempt_until_the_interruptions_are_used() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let [(c, id)] = verify_jobs(&pool, &["pair"]).await[..] else {
            unreachable!()
        };
        for n in 1..=MAX_INTERRUPTIONS {
            assert_eq!(cut_off(&pool, c, id).await, 1, "a first attempt again");
            let (state, attempts, wait, error) = job_row(&pool, id).await;
            assert_eq!(
                (state.as_str(), attempts),
                ("queued", 0),
                "interruption {n}"
            );
            assert!(wait <= 0.0, "it is ready at once");
            assert_eq!(error.as_deref(), Some(LEASE_RAN_OUT));
            assert_eq!(interruptions(&pool, id).await, n);
            assert_eq!(
                candidate_row(&pool, c).await,
                ("queued".into(), LEASE_RAN_OUT.into())
            );
        }
        assert_eq!(cut_off(&pool, c, id).await, 1);
        let (state, attempts, _, _) = job_row(&pool, id).await;
        assert_eq!((state.as_str(), attempts), ("queued", 1), "past the cap");
        assert_eq!(cut_off(&pool, c, id).await, 2);
        let (state, attempts, _, _) = job_row(&pool, id).await;
        assert_eq!(
            (state.as_str(), attempts),
            ("failed", 2),
            "the last attempt"
        );
        assert_eq!(interruptions(&pool, id).await, MAX_INTERRUPTIONS + 2);
        assert_eq!(candidate_row(&pool, c).await.0, "fault");
    }

    /// A stop the worker was told of never uses an attempt, even once a job's interruptions are
    /// used: the stop is not the job's. It still counts.
    #[tokio::test]
    async fn a_stop_the_worker_was_told_of_never_uses_an_attempt() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let [(_, id)] = verify_jobs(&pool, &["pair"]).await[..] else {
            unreachable!()
        };
        set(&pool, id, &format!("interruptions = {MAX_INTERRUPTIONS}")).await;
        let job = claim(&pool, "w", &["verify".into()], &["M".into()], 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((job.id, job.attempts), (id, 1));
        assert_eq!(
            release_held(&pool, "w", "stopped", &[], false)
                .await
                .unwrap(),
            1
        );
        let (state, attempts, _, _) = job_row(&pool, id).await;
        assert_eq!((state.as_str(), attempts), ("queued", 0));
        assert_eq!(interruptions(&pool, id).await, MAX_INTERRUPTIONS + 1);
    }

    /// A worker whose lease ran out may still fail its job: its run went on, or its error came
    /// late. That write changes nothing once another worker holds the job: not the job, not the
    /// other worker's run, not the candidate. This holds also when the stale write already waits
    /// for the job's row while the other claim commits.
    #[tokio::test]
    async fn a_stale_fail_leaves_a_later_claim_alone() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            return Ok(());
        };
        let [(c, id)] = verify_jobs(&pool, &["pair"]).await[..] else {
            unreachable!()
        };
        let (kinds, classes) = (["verify".to_string()], ["M".to_string()]);
        let held = |pool: PgPool, run: Uuid| async move {
            let job: (String, Option<String>, Option<String>) =
                sqlx::query_as("select state, locked_by, last_error from jobs where id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let run: String = sqlx::query_scalar("select state from runs where id = $1")
                .bind(run)
                .fetch_one(&pool)
                .await
                .unwrap();
            (job, run, candidate_row(&pool, c).await.0)
        };
        assert_eq!(
            claim(&pool, "w1", &kinds, &classes, 60).await?.unwrap().id,
            id
        );
        set(&pool, id, "lease_expires_at = now() - interval '1 second'").await;
        assert_eq!(release_expired(&pool, false).await?, 1);
        assert_eq!(
            claim(&pool, "w2", &kinds, &classes, 60).await?.unwrap().id,
            id
        );
        sqlx::query("update candidates set state = 'running' where id = $1")
            .bind(c)
            .execute(&pool)
            .await?;
        let second = Uuid::new_v4();
        crate::db::runs::create_run(&pool, second, Some(c), Some(id), "pair", "qed", "e").await?;
        let before = held(pool.clone(), second).await;
        assert!(!fail(&pool, id, "w1", None, "the first worker's late error").await?);
        assert_eq!(held(pool.clone(), second).await, before);
        assert_eq!(before.0.1.as_deref(), Some("w2"));

        // Another worker takes the job over in a transaction that holds its row, while w2's
        // failure waits for that row.
        let mut takeover = pool.begin().await?;
        sqlx::query("select id from jobs where id = $1 for update")
            .bind(id)
            .execute(&mut *takeover)
            .await?;
        let stale = {
            let pool = pool.clone();
            tokio::spawn(async move { fail(&pool, id, "w2", None, "w2's late error").await })
        };
        // Wait until the failure waits for the row (or 5 s, should it not get there).
        for _ in 0..100 {
            let waits: bool = sqlx::query_scalar(
                "select exists (select 1 from pg_stat_activity
                                where wait_event_type = 'Lock' and pid <> pg_backend_pid()
                                  and query like '%with failed as%')",
            )
            .fetch_one(&pool)
            .await?;
            if waits {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let third = Uuid::new_v4();
        sqlx::query(
            "update jobs set locked_by = 'w3', attempts = attempts + 1, locked_at = now(),
                    lease_expires_at = now() + interval '1 minute', updated_at = now()
             where id = $1",
        )
        .bind(id)
        .execute(&mut *takeover)
        .await?;
        sqlx::query("update runs set state = 'abandoned' where id = $1")
            .bind(second)
            .execute(&mut *takeover)
            .await?;
        sqlx::query(
            "insert into runs (id, candidate_id, job_id, kind, environment_id)
             values ($1, $2, $3, 'pair', 'e')",
        )
        .bind(third)
        .bind(c)
        .bind(id)
        .execute(&mut *takeover)
        .await?;
        takeover.commit().await?;
        assert!(!stale.await??, "the failure found the job another worker's");
        let ((state, worker, error), run, candidate) = held(pool.clone(), third).await;
        assert_eq!(
            (
                state.as_str(),
                worker.as_deref(),
                run.as_str(),
                candidate.as_str()
            ),
            ("running", Some("w3"), "running", "running")
        );
        assert_eq!(error.as_deref(), Some(LEASE_RAN_OUT));
        Ok(())
    }

    /// `jobs` held 366,260 rows in production. A check added with its column, or without
    /// `not valid`, scans the table under the `alter`'s lock, and every claim waits for it.
    #[test]
    fn the_interruptions_migration_adds_its_check_without_a_scan() {
        let sql = include_str!("../../../../migrations/0434_job_interruptions.sql");
        let code = sql
            .lines()
            .filter(|l| !l.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        let checks = |s: &str| s.split_whitespace().any(|w| w == "check" || w == "check(");
        let mut added = 0;
        for statement in code.split(';').map(str::trim) {
            if !statement.starts_with("alter table") {
                continue;
            }
            if statement.contains("add column") {
                assert!(!checks(statement), "{statement}");
            }
            if statement.contains("add constraint") && checks(statement) {
                assert!(statement.ends_with("not valid"), "{statement}");
                added += 1;
            }
        }
        assert_eq!(added, 1, "the check on interruptions");
    }

    #[test]
    fn spans_read_as_words() {
        assert_eq!(span(21_600), "6 hours");
        assert_eq!(span(5400), "90 minutes");
        assert_eq!(span(600), "10 minutes");
        assert_eq!(span(1), "1 second");
        assert_eq!(span(0), "0 seconds");
    }

    #[tokio::test]
    async fn enqueue_says_whether_the_job_is_new() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let mut j = NewJob::new("verify", json!({"candidate": "c"}));
        j.idempotency_key = Some("verify:c:submit:aaaa".into());
        let (a, new) = enqueue_new(&pool, j.clone()).await.unwrap();
        assert!(new);
        let (b, again) = enqueue_new(&pool, j).await.unwrap();
        assert_eq!((a, again), (b, false));
    }
}

#[cfg(test)]
mod elastic_tests;

#[cfg(test)]
mod interactive_tests;
