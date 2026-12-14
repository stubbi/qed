//! The job queue in Postgres.
//!
//! A worker claims the next ready job with `FOR UPDATE SKIP LOCKED` and holds it with a lease,
//! which it renews while it works. A job whose lease runs out (its worker died) is ready again.
//! A failed attempt waits with exponential backoff; after `max_attempts` the job is `failed` and
//! says why. An idempotency key makes enqueueing the same work twice a no-op.
//!
//! Two things put a job back without using an attempt, because nothing was judged: the cluster
//! had no room for its run ([`wait_for_room`]), or its worker stopped ([`release_held`]). A trigger
//! (`migrations/0006_engine_room_waits.sql`) ends a job's wait for room whenever the job ends or a
//! run of it ends any other way. When the quotas leave room for no run, no verify job is claimed;
//! the worker's room loop records that per cost class ([`note_room`]), and a queued job shows it
//! when it is read ([`room_reading`]). Nothing ends such a job: an alert does.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

mod elastic;
pub use elastic::{ElasticClaim, ElasticClasses, claim_elastic};
mod group;
pub use group::{GroupKey, claim_group, group_key, leave_group, requeue_alone};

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
/// the small ones.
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
             returning id, kind, payload, attempts, max_attempts"
        )
    };
}

const CLAIM_ANY: &str = claim_sql!("");
const CLAIM_WITHOUT_VERIFY: &str = claim_sql!("and kind <> 'verify'");

/// [`claim`], taking a `verify` job only while fewer than `verify_budget` verify runs run, across
/// all workers: the room the cluster's quotas leave for runs. The members of a pair group are one
/// run ([`claim_group`]). `None` sets no budget. Other kinds are claimed either way.
pub async fn claim_within(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &[String],
    lease_secs: i64,
    verify_budget: Option<i64>,
) -> anyhow::Result<Option<Job>> {
    let mut tx = pool.begin().await?;
    // An unbounded fixed-class claim also participates in the shared lock.
    lock_claim(&mut tx).await?;
    let statement = if let Some(budget) = verify_budget {
        // Read the count after the lock, so it sees every claim committed under it.
        let within: bool = sqlx::query_scalar(
            "select count(distinct coalesce(run_group, id)) < $1 from jobs
             where state = 'running' and kind = 'verify'",
        )
        .bind(budget)
        .fetch_one(&mut *tx)
        .await?;
        if within {
            CLAIM_ANY
        } else {
            CLAIM_WITHOUT_VERIFY
        }
    } else {
        CLAIM_ANY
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

fn claimed_job(row: Option<sqlx::postgres::PgRow>) -> anyhow::Result<Option<Job>> {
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

/// Lock the job while recording its result, before taking the candidate lock. The lease
/// reaper uses the same order to abandon the job and update its candidate.
pub async fn lock_running(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    worker: &str,
) -> anyhow::Result<bool> {
    let locked: Option<Uuid> = sqlx::query_scalar(
        "select id from jobs where id = $1 and locked_by = $2 and state = 'running' for update",
    )
    .bind(id)
    .bind(worker)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(locked.is_some())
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

/// What a job's failed attempt leaves: the run it was making is abandoned, and the candidate it
/// names is queued again, or ends in `fault` with the error after the last attempt. Every failure
/// ends in a recorded state.
const LEFT_BEHIND: &str = "with run as (
        update runs set state = 'abandoned', finished_at = now(), updated_at = now()
        where state = 'running' and job_id = $1
        returning id
     )
     update candidates c set
        state = case when $3 then 'fault' else 'queued' end,
        reason = case when $3 then $2 else 'a run stopped and is tried again: ' || $2 end,
        updated_at = now()
     from jobs j
     where j.id = $1 and c.id::text = j.payload->>'candidate'
       and c.input_generation::text = coalesce(j.payload->>'input_generation', '0')
       and c.state in ('queued', 'running')";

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
    sqlx::query(LEFT_BEHIND)
        .bind(id)
        .bind(&error)
        .bind(attempts >= max)
        .execute(pool)
        .await?;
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
            returning id, state, payload
         ), left_behind as (
            update runs set state = 'abandoned', finished_at = now(), updated_at = now()
            where state = 'running' and job_id in (select id from released)
            returning id
         ), candidates_left as (
            -- Every part of one statement reads the same snapshot, so the job's new state comes
            -- from `released`, never from `jobs` (COR2-04).
            update candidates c set
               state = case when r.state = 'failed' then 'fault' else 'queued' end,
               reason = 'the worker stopped renewing its lease', updated_at = now()
            from released r
            where c.id::text = r.payload->>'candidate' and c.state in ('queued', 'running')
              and c.input_generation::text = coalesce(r.payload->>'input_generation', '0')
            returning c.id
         )
         select count(*) from released",
    )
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

// Look up candidates by their UUID primary key. A job need not name a candidate, and an
// older payload may contain an invalid id, so only cast a value PostgreSQL accepts as a UUID.
const WAIT_FOR_ROOM_SQL: &str = "with next as (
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
            where c.id = case
                      when pg_input_is_valid(n.payload->>'candidate', 'uuid')
                      then (n.payload->>'candidate')::uuid end
              and c.state in ('queued', 'running')
              and c.input_generation::text = coalesce(n.payload->>'input_generation', '0')
            returning c.id
         )
         select state, ceil(extract(epoch from run_after - now()))::bigint from next";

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

// As in WAIT_FOR_ROOM_SQL, a guarded UUID cast keeps candidate lookups indexed.
const RELEASE_HELD_SQL: &str = "with released as (
            update jobs set state = 'queued', attempts = greatest(attempts - 1, 0), run_after = now(),
                   locked_by = null, lease_expires_at = null, last_error = $2,
                   alone_only = alone_only or id = any($3), updated_at = now()
            where locked_by = $1 and state = 'running'
            returning id, payload
         ), left_behind as (
            update runs set state = 'abandoned', finished_at = now(), updated_at = now()
            where state = 'running' and job_id in (select id from released)
            returning id
         ), candidates_left as (
            update candidates c set state = 'queued', reason = $2, updated_at = now()
            from released r
            where c.id = case
                      when pg_input_is_valid(r.payload->>'candidate', 'uuid')
                      then (r.payload->>'candidate')::uuid end
              and c.state in ('queued', 'running')
              and c.input_generation::text = coalesce(r.payload->>'input_generation', '0')
            returning c.id
         )
         select count(*) from released";

/// Put back every job `worker` holds, without counting the attempts they were claimed for: the
/// worker is stopping, and its runs did not end. Their runs are abandoned and their candidates
/// queued again with `why`. The jobs in `alone`, members a pair group sent to run alone, go back
/// marked so, and no job loses that mark (ADR 0046). Returns how many jobs went back.
pub async fn release_held(
    pool: &PgPool,
    worker: &str,
    why: &str,
    alone: &[Uuid],
) -> anyhow::Result<u64> {
    let n: i64 = sqlx::query_scalar(RELEASE_HELD_SQL)
        .bind(worker)
        .bind(why)
        .bind(alone)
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
    use serde_json::json;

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
            fail(&pool, id, "w", "Not a directory (os error 20)")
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
        // A lease that runs out does the same: on the last attempt the candidate is a fault, never
        // left queued with nothing to run it (COR2-04).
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
                "update jobs set lease_expires_at = now() - interval '1 minute' where id = $1",
            )
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
            assert_eq!(release_expired(&pool).await.unwrap(), 1);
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
                assert_eq!(release_expired(&pool).await?, 1);
            } else {
                fail(&pool, job, "w", "old inputs failed").await?;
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

    /// Returning a refused run or a stopped worker's run must find its candidate by id,
    /// independently of how many other candidates are waiting.
    #[tokio::test]
    async fn returning_jobs_does_not_scan_the_candidate_backlog() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            return Ok(());
        };
        let [(refused_candidate, refused), (released_candidate, released)] =
            verify_jobs(&pool, &["refused", "released"]).await[..]
        else {
            unreachable!()
        };
        sqlx::query(
            "insert into candidates (source_id, external_id, kind, payload, state)
             select 's', 'waiting-' || n, 'pair', '{}', 'queued' from generate_series(1, 100000) n",
        )
        .execute(&pool)
        .await?;
        sqlx::query("analyze candidates").execute(&pool).await?;

        let kinds = ["verify".into()];
        let classes = ["M".into()];
        assert_eq!(
            claim(&pool, "w", &kinds, &classes, 60).await?.unwrap().id,
            refused
        );
        let refusal_plan: Value = sqlx::query_scalar(&format!(
            "explain (analyze, buffers, format json) {WAIT_FOR_ROOM_SQL}"
        ))
        .bind(refused)
        .bind("w")
        .bind(0_i64)
        .bind(3600_i64)
        .bind("waiting for room")
        .bind("room wait budget exhausted")
        .fetch_one(&pool)
        .await?;
        assert_eq!(candidate_row(&pool, refused_candidate).await.0, "queued");

        assert_eq!(
            claim(&pool, "w", &kinds, &classes, 60).await?.unwrap().id,
            released
        );
        let release_plan: Value = sqlx::query_scalar(&format!(
            "explain (analyze, buffers, format json) {RELEASE_HELD_SQL}"
        ))
        .bind("w")
        .bind("worker stopped")
        .bind(&[] as &[Uuid])
        .fetch_one(&pool)
        .await?;
        assert_eq!(candidate_row(&pool, released_candidate).await.0, "queued");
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
        let (refusal_buffers, release_buffers) = (buffers(&refusal_plan), buffers(&release_plan));
        eprintln!(
            "returning jobs: refusal {refusal_buffers} buffers, release {release_buffers} buffers"
        );
        assert!(
            refusal_buffers < 200 && release_buffers < 200,
            "refusal {refusal_buffers}, release {release_buffers}: {refusal_plan}; {release_plan}"
        );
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
        assert_eq!(release_held(&pool, "w", "worker stopped", &[]).await?, 2);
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
        fail(&pool, id, "w", "the store did not answer")
            .await
            .unwrap();
        assert_eq!(wait(pool.clone()).await, (None, 0, 0), "fail");

        refuse(pool.clone()).await;
        release_held(&pool, "w", "the worker stopped", &[])
            .await
            .unwrap();
        assert_eq!(wait(pool.clone()).await, (None, 0, 0), "release_held");

        refuse(pool.clone()).await;
        sqlx::query("update jobs set lease_expires_at = now() - interval '1 second' where id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(release_expired(&pool).await.unwrap(), 1);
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
        fail(&pool, id, "w", "the store did not answer")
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

    /// A worker that stops puts back what it holds: no attempt is used, the runs are abandoned, and
    /// the candidates are queued with the reason. Another worker's jobs stay as they are.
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
        assert_eq!(release_held(&pool, "w1", why, &alone).await.unwrap(), 2);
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
