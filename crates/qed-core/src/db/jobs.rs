//! The job queue in Postgres.
//!
//! A worker claims the next ready job with `FOR UPDATE SKIP LOCKED` and holds it with a lease,
//! which it renews while it works. A job whose lease runs out (its worker died) is ready again.
//! A failed attempt waits with exponential backoff; after `max_attempts` the job is `failed` and
//! says why. An idempotency key makes enqueueing the same work twice a no-op.
//!
//! Two things put a job back without using an attempt, because nothing was judged: the cluster
//! had no room for its run ([`wait_for_room`]), or its worker stopped ([`release_held`]). When the
//! quotas leave room for no run, the worker's room loop records a hold ([`note_room`]) and ends the
//! jobs it kept back too long ([`end_held_waits`]); what a job shows comes from the hold when it is
//! read ([`current_hold`]). A trigger (`migrations/0006_engine_room_waits.sql`) ends a job's wait
//! for room whenever the job ends or a run of it ends any other way.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// The seconds the `outside` holds of a job's cost class kept it back between `$start` and
/// `$end`, SQL over two of the job's columns (or `now()`) and its cost class column.
macro_rules! held_between {
    ($start:literal, $end:literal, $class:literal) => {
        concat!(
            "coalesce((select sum(ceil(extract(epoch from least(h.seen_at, ",
            $end,
            ") - greatest(h.since, ",
            $start,
            "))))::bigint
              from room_holds h
              where h.outside and h.seen_at > ",
            $start,
            " and h.since < ",
            $end,
            " and ",
            $class,
            " = any(h.classes)), 0)"
        )
    };
}

/// The hold a queued job `j` waits in now, if any, as `hold.since` and `hold.why`: a lateral join
/// on `jobs j` (SQL). A current hold, when the job is a ready verify job of the hold's classes.
macro_rules! current_hold {
    () => {
        "left join lateral (
            select h.since, h.why from room_holds h
            where h.fresh_until > now() and j.state = 'queued' and j.kind = 'verify'
              and j.run_after <= now() and j.cost_class = any(h.classes)
            order by h.id desc limit 1) hold on true"
    };
}
pub(crate) use current_hold;

/// Since when a queued job `j` waits for room (SQL over `jobs j` and [`current_hold`]): its own
/// refusal's time, else since the hold kept it back.
macro_rules! room_wait_since {
    () => {
        "case when j.state = 'queued' then coalesce(j.waiting_since,
              case when hold.since is not null then greatest(hold.since, j.run_after) end) end"
    };
}
pub(crate) use room_wait_since;

/// Why a queued job `j` that a hold keeps back waits (SQL, as [`room_wait_since`]); null for one
/// that a refusal put back, whose candidate says why.
macro_rules! room_hold_why {
    () => {
        "case when j.state = 'queued' and j.waiting_since is null and hold.since is not null
              then 'waiting for room in QED''s cluster: ' || hold.why end"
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

/// [`claim`], taking a `verify` job only while fewer than `verify_budget` verify jobs run, across
/// all workers: the room the cluster's quotas leave for runs. `None` sets no budget. Other kinds
/// are claimed either way.
pub async fn claim_within(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &[String],
    lease_secs: i64,
    verify_budget: Option<i64>,
) -> anyhow::Result<Option<Job>> {
    let mut tx = pool.begin().await?;
    if verify_budget.is_some() {
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(CLAIM_LOCK)
            .execute(&mut *tx)
            .await?;
    }
    // The count is read after the lock, so it sees every claim committed under it.
    let row = sqlx::query(
        "update jobs set state = 'running', locked_by = $1, locked_at = now(),
                lease_expires_at = now() + make_interval(secs => $3), attempts = attempts + 1,
                waiting_since = null, updated_at = now()
         where id = (
             select id from jobs
             where state = 'queued' and run_after <= now() and kind = any($2) and cost_class = any($4)
               and (kind <> 'verify' or $5::bigint is null
                    or (select count(*) from jobs where state = 'running' and kind = 'verify') < $5)
             order by priority, cost_class, run_after
             for update skip locked
             limit 1)
         returning id, kind, payload, attempts, max_attempts",
    )
    .bind(worker)
    .bind(kinds)
    .bind(lease_secs as f64)
    .bind(classes)
    .bind(verify_budget)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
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
    /// The wait had lasted its limit: the job is `failed`, and its candidate a `fault` that says
    /// why.
    Ended,
}

/// Put back a job whose run the cluster had no room for; `why` says what it refused, and the
/// refused step waited `refused_secs` for room. Nothing was judged, so the attempt the job was
/// claimed for does not count. The run is abandoned and the candidate queued again. The job waits
/// 30 s, then twice as long after each refusal, at most 5 minutes.
///
/// A wait counts only the time refusals took: each refused step's own wait, each backoff, and the
/// time a hold kept the job back while it was ready in the queue before this claim (an `outside`
/// hold, see [`note_room`]). Never the time it spent queued behind other jobs. It lasts until a
/// run of the job ends any other way or the job is put back. Once it reaches `limit_secs`, the job
/// ends `failed` and its candidate `fault`, with the reason. Returns `None` when the lease was
/// lost.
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
        "QED waited {} for room in its cluster to run this: {why}",
        span(limit_secs)
    );
    let row: Option<(String, i64)> = sqlx::query_as(concat!(
        "with next as (
            update jobs j set
                state = case when w.ended then 'failed' else 'queued' end,
                attempts = greatest(j.attempts - 1, 0),
                waiting_since = coalesce(j.waiting_since, now()),
                room_waits = j.room_waits + 1,
                room_waited_secs = w.waited + case when w.ended then 0 else w.backoff end,
                run_after = now() + make_interval(secs => w.backoff),
                finished_at = case when w.ended then now() end,
                last_error = case when w.ended then $6 else $5 end,
                locked_by = null, lease_expires_at = null, updated_at = now()
            from (
                select id, waited, waited >= $4 as ended,
                       least(300, 30 * power(2, least(room_waits, 4)))::bigint as backoff
                from jobs, lateral (select room_waited_secs + $3 + ",
        held_between!("run_after", "locked_at", "cost_class"),
        " as waited) held
                where id = $1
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
            where c.id::text = n.payload->>'candidate' and c.state in ('queued', 'running')
              and c.input_generation::text = coalesce(n.payload->>'input_generation', '0')
            returning c.id
         )
         select state, ceil(extract(epoch from run_after - now()))::bigint from next",
    ))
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

/// What the room loop saw: the quotas leave room for no run, so no ready verify job of `classes`
/// is claimed, because of `why`.
#[derive(Debug, Clone, Copy)]
pub struct Hold<'a> {
    pub classes: &'a [String],
    pub why: &'a str,
}

/// Record a reading of the room, as only the room loop does: `Some` when the quotas leave room for
/// no run, `None` when they have room or cannot be read. A reading of zero extends the current hold
/// for `fresh_secs`, or starts one; a hold also starts anew when a QED verify job starts or stops
/// running. Any other reading ends the current hold. Returns whether a hold now counts toward the
/// waits of the jobs it keeps back: none of QED's verify jobs runs (`outside`).
pub async fn note_room(
    pool: &PgPool,
    hold: Option<Hold<'_>>,
    fresh_secs: f64,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('qed:room-holds', 0))")
        .execute(&mut *tx)
        .await?;
    let Some(hold) = hold else {
        sqlx::query(
            "update room_holds set fresh_until = now()
             where id = (select max(id) from room_holds) and fresh_until > now()",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(false);
    };
    let outside: bool = sqlx::query_scalar(
        "select not exists (select 1 from jobs where state = 'running' and kind = 'verify')",
    )
    .fetch_one(&mut *tx)
    .await?;
    let extended = sqlx::query(
        "update room_holds set seen_at = now(), fresh_until = now() + make_interval(secs => $3),
                classes = $1, why = $2
         where id = (select max(id) from room_holds) and fresh_until > now() and outside = $4",
    )
    .bind(hold.classes)
    .bind(hold.why)
    .bind(fresh_secs)
    .bind(outside)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if extended == 0 {
        sqlx::query(
            "update room_holds set fresh_until = now()
             where id = (select max(id) from room_holds) and fresh_until > now()",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "insert into room_holds (since, seen_at, fresh_until, outside, classes, why)
             values (now(), now(), now() + make_interval(secs => $3), $4, $1, $2)",
        )
        .bind(hold.classes)
        .bind(hold.why)
        .bind(fresh_secs)
        .bind(outside)
        .execute(&mut *tx)
        .await?;
    }
    // A hold older than any wait it could still count toward.
    sqlx::query("delete from room_holds where seen_at < now() - interval '30 days'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(outside)
}

/// End the ready verify jobs of `classes` whose wait for room reached `limit_secs`, counting the
/// time `outside` holds kept them back since they were last ready in the queue. They end `failed`
/// and their candidates `fault`, as [`wait_for_room`] ends a refused job, with `why`; attempts are
/// left as they are. Returns how many ended.
pub async fn end_held_waits(
    pool: &PgPool,
    classes: &[String],
    why: &str,
    limit_secs: i64,
) -> anyhow::Result<u64> {
    let why: String = why.chars().take(3800).collect();
    let ended = format!(
        "QED waited {} for room in its cluster to run this: {why}",
        span(limit_secs)
    );
    let n: i64 = sqlx::query_scalar(concat!(
        "with held as (
            select j.id from jobs j
            where j.state = 'queued' and j.kind = 'verify' and j.run_after <= now()
              and j.cost_class = any($1)
              and j.room_waited_secs + ",
        held_between!("j.run_after", "now()", "j.cost_class"),
        " >= $2
            for update of j skip locked
         ), ended as (
            update jobs j set state = 'failed', finished_at = now(), last_error = $3,
                   updated_at = now()
            from held h where j.id = h.id
            returning j.id, j.payload
         ), candidate as (
            update candidates c set state = 'fault', reason = $3, updated_at = now()
            from ended e
            where c.id::text = e.payload->>'candidate' and c.state in ('queued', 'running')
              and c.input_generation::text = coalesce(e.payload->>'input_generation', '0')
            returning c.id
         )
         select count(*) from ended"
    ))
    .bind(classes)
    .bind(limit_secs)
    .bind(&ended)
    .fetch_one(pool)
    .await?;
    Ok(n as u64)
}

/// What a waiting job shows: since when, and why.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Shown {
    pub since: DateTime<Utc>,
    pub why: Option<String>,
}

/// What job `id` shows of a wait for room, if it waits: the time and, for a job a hold keeps back,
/// the hold's reason. A refused job's reason is its candidate's.
pub async fn room_wait_shown(pool: &PgPool, id: Uuid) -> anyhow::Result<Option<Shown>> {
    let row: Option<(Option<DateTime<Utc>>, Option<String>)> = sqlx::query_as(concat!(
        "select ",
        room_wait_since!(),
        ", ",
        room_hold_why!(),
        " from jobs j ",
        current_hold!(),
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

/// Put back every job `worker` holds, without counting the attempts they were claimed for: the
/// worker is stopping, and its runs did not end. Their runs are abandoned and their candidates
/// queued again with `why`. Returns how many jobs went back.
pub async fn release_held(pool: &PgPool, worker: &str, why: &str) -> anyhow::Result<u64> {
    let n: i64 = sqlx::query_scalar(
        "with released as (
            update jobs set state = 'queued', attempts = greatest(attempts - 1, 0), run_after = now(),
                   locked_by = null, lease_expires_at = null, last_error = $2, updated_at = now()
            where locked_by = $1 and state = 'running'
            returning id, payload
         ), left_behind as (
            update runs set state = 'abandoned', finished_at = now(), updated_at = now()
            where state = 'running' and job_id in (select id from released)
            returning id
         ), candidates_left as (
            update candidates c set state = 'queued', reason = $2, updated_at = now()
            from released r
            where c.id::text = r.payload->>'candidate' and c.state in ('queued', 'running')
              and c.input_generation::text = coalesce(r.payload->>'input_generation', '0')
            returning c.id
         )
         select count(*) from released",
    )
    .bind(worker)
    .bind(why)
    .fetch_one(pool)
    .await?;
    Ok(n as u64)
}

/// Queued jobs of some cost classes that wait for room in the cluster: refused, or kept back by a
/// current hold.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct RoomWaits {
    pub waiting: i64,
    /// The longest of their waits as the limit counts it, held time in progress included; 0 when
    /// none waits.
    pub longest_seconds: i64,
}

pub async fn room_waits(pool: &PgPool, classes: &[String]) -> Result<RoomWaits, sqlx::Error> {
    sqlx::query_as(concat!(
        "select count(*) as waiting, coalesce(max(waited), 0)::bigint as longest_seconds
         from jobs j ",
        current_hold!(),
        ", lateral (select j.room_waited_secs + case when j.run_after <= now() then ",
        held_between!("j.run_after", "now()", "j.cost_class"),
        " else 0 end as waited) w
         where j.state = 'queued' and j.cost_class = any($1)
           and (j.waiting_since is not null or hold.since is not null)"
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
    /// again after a backoff with its attempts as they were, and only a wait past the limit ends it.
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

        // A wait that reaches the limit ends the job, and the candidate says why.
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
            reason.starts_with("QED waited 6 hours for room in its cluster to run this: "),
            "{reason}"
        );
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
        release_held(&pool, "w", "the worker stopped")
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

    /// Add a hold that began `since` ago and was last seen `seen` ago, current while `fresh` is
    /// ahead (all Postgres intervals).
    async fn hold(pool: &PgPool, since: &str, seen: &str, fresh: &str, outside: bool) {
        sqlx::query(
            "insert into room_holds (since, seen_at, fresh_until, outside, classes, why)
             values (now() - $1::interval, now() - $2::interval, now() + $3::interval, $4,
                     array['M'], 'full')",
        )
        .bind(since)
        .bind(seen)
        .bind(fresh)
        .bind(outside)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn set(pool: &PgPool, id: Uuid, columns: &str) {
        sqlx::query(&format!("update jobs set {columns} where id = $1"))
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }

    /// The owner's review: a room of zero held back every verify job with no limit. Held time
    /// counts toward a job's wait only while no QED run held the room, only while the job was
    /// ready in the queue, and only for the hold's classes; the limit then ends it as a refusal
    /// would, with no attempt used, and the gauge counts the hold in progress.
    #[tokio::test]
    async fn held_time_counts_outside_qed_runs_while_the_job_is_ready() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let jobs = verify_jobs(&pool, &["a", "b", "c", "e"]).await;
        let [(ca, a), (_, b), (_, c), (_, e)] = jobs[..] else {
            unreachable!()
        };
        let mut other = NewJob::new("verify", json!({}));
        other.cost_class = "S";
        let d = enqueue(&pool, other).await.unwrap();
        // Outside 2h to 1h ago, QED's own run 1h to 30m ago, outside again for the last 20m.
        hold(&pool, "2 hours", "1 hour", "-1 hour", true).await;
        hold(&pool, "1 hour", "30 minutes", "-30 minutes", false).await;
        hold(&pool, "20 minutes", "0 seconds", "25 seconds", true).await;
        // a: ready 3h, held outside 80m. b: ready 10m. c: in a backoff. d: another class.
        // e: ready 55m, held outside 20m, behind QED's run 25m, refused for 50m before.
        set(&pool, a, "run_after = now() - interval '3 hours'").await;
        set(&pool, b, "run_after = now() - interval '10 minutes'").await;
        set(
            &pool,
            c,
            "run_after = now() + interval '1 minute', room_waited_secs = 9999",
        )
        .await;
        set(&pool, d, "run_after = now() - interval '3 hours'").await;
        set(
            &pool,
            e,
            "run_after = now() - interval '55 minutes', room_waited_secs = 3000",
        )
        .await;

        let waits = room_waits(&pool, &["M".to_string()]).await.unwrap();
        assert_eq!(
            waits.waiting, 3,
            "a, b and e wait in the hold; c is not ready"
        );
        assert!((4800..4805).contains(&waits.longest_seconds), "{waits:?}");

        let limit = 4700;
        let classes = ["M".to_string(), "S".to_string()];
        let ended = end_held_waits(&pool, &classes, "full", limit)
            .await
            .unwrap();
        assert_eq!(ended, 1, "only a: d's class was not held");
        let (state, attempts, _, error) = job_row(&pool, a).await;
        assert_eq!((state.as_str(), attempts), ("failed", 0));
        let reason = "QED waited 78 minutes for room in its cluster to run this: full";
        assert_eq!(error.as_deref(), Some(reason));
        assert_eq!(
            candidate_row(&pool, ca).await,
            ("fault".into(), reason.into())
        );
        for id in [b, c, d, e] {
            assert_eq!(job_row(&pool, id).await.0, "queued");
        }
    }

    /// A job a hold kept back, then claimed and refused, keeps the held time of that queued period:
    /// the wait goes on where it was, and no claim writes anything of it.
    #[tokio::test]
    async fn a_refusal_keeps_the_held_time_before_its_claim() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let [(_, id)] = verify_jobs(&pool, &["a"]).await[..] else {
            unreachable!()
        };
        set(&pool, id, "run_after = now() - interval '2 hours'").await;
        hold(&pool, "90 minutes", "30 minutes", "-30 minutes", true).await;
        hold(&pool, "20 minutes", "10 minutes", "-10 minutes", false).await;
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        let waited = wait_for_room(&pool, id, "w", QUOTA, 5, 6 * 3600)
            .await
            .unwrap();
        assert_eq!(waited, Some(RoomWait::Queued { after_secs: 30 }));
        let secs: i64 = sqlx::query_scalar("select room_waited_secs from jobs where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            secs,
            5 + 3600 + 30,
            "the step, the outside hold, the backoff"
        );
    }

    /// Only the room loop writes holds: a reading of zero extends the current one or starts one, a
    /// QED run or a gap in the readings starts a new one, and a reading with room ends it. What a
    /// held job shows comes from the current hold, so it goes when the room comes back.
    #[tokio::test]
    async fn the_room_loop_keeps_one_current_hold_and_ends_it_when_the_room_returns() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let jobs = verify_jobs(&pool, &["queued", "runs"]).await;
        let classes = vec!["M".to_string()];
        let full = Hold {
            classes: &classes,
            why: "full",
        };
        let rows = |pool: PgPool| async move {
            sqlx::query_as::<_, (DateTime<Utc>, DateTime<Utc>, bool, bool)>(
                "select since, seen_at, outside, fresh_until > now() from room_holds order by id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        assert!(
            note_room(&pool, Some(full), 25.0).await.unwrap(),
            "no QED run"
        );
        assert!(note_room(&pool, Some(full), 25.0).await.unwrap());
        let first = rows(pool.clone()).await;
        assert_eq!(first.len(), 1, "extended");
        assert!(first[0].1 > first[0].0);
        let shown = room_wait_shown(&pool, jobs[0].1).await.unwrap().unwrap();
        assert_eq!(
            shown.why.as_deref(),
            Some("waiting for room in QED's cluster: full")
        );

        // No reading for a while: the gap counts for no job.
        sqlx::query("update room_holds set fresh_until = now() - interval '1 second'")
            .execute(&pool)
            .await
            .unwrap();
        note_room(&pool, Some(full), 25.0).await.unwrap();
        let after_gap = rows(pool.clone()).await;
        assert_eq!(after_gap.len(), 2);
        assert_eq!(
            after_gap[0].1, first[0].1,
            "the lapsed hold was not extended"
        );

        // A QED run starts: a new hold, which counts for no job.
        let (kinds, classes) = (vec!["verify".to_string()], vec!["M".to_string()]);
        claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert!(!note_room(&pool, Some(full), 25.0).await.unwrap());
        let with_run = rows(pool.clone()).await;
        assert_eq!(with_run.len(), 3);
        assert_eq!(
            with_run.iter().map(|r| (r.2, r.3)).collect::<Vec<_>>(),
            [(true, false), (true, false), (false, true)]
        );
        // The queued job shows the wait behind QED's run; the running one shows none.
        assert!(room_wait_shown(&pool, jobs[1].1).await.unwrap().is_some());
        assert_eq!(room_wait_shown(&pool, jobs[0].1).await.unwrap(), None);

        // The room comes back: the hold ends, and so does what the jobs show.
        assert!(!note_room(&pool, None, 25.0).await.unwrap());
        assert!(rows(pool.clone()).await.iter().all(|r| !r.3));
        for (_, j) in &jobs {
            assert_eq!(room_wait_shown(&pool, *j).await.unwrap(), None);
        }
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
        assert_eq!(release_held(&pool, "w1", why).await.unwrap(), 2);
        for (worker, c, job, run) in runs {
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
