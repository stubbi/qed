//! The rows of a library image's replay, one per root, and the sets of passing roots that cover
//! an image (`migrations/0415_library_replays.sql`, ADR 0048).
//!
//! The worker claims a root with a lease, renews it while the root's steps run, and ends the row
//! in `pass`, `fail` or `fault` with the root's record. A claim is fenced by the row's `run_id`:
//! a worker whose lease ran out writes nothing. A wait for room puts the row back without using an
//! attempt, and so do the first [`MAX_INTERRUPTIONS`] runs of a root cut off for a reason outside
//! it. A pass or a fail is final; a fault is tried again after a backoff until [`MAX_ATTEMPTS`]
//! attempts ran, and once more each time the worker [`reopen`]s it for more memory. A root of
//! several targets that ran out of memory or time is split into halves ([`split`],
//! `migrations/0435_library_replay_resilience.sql`), and the worker writes what it plans for the
//! image ([`write_plan`]) for the status.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::library_replay::{LibraryReplayRef, LibraryReplaySet, RootOutcome, SET_SCHEMA, cover};

/// Attempts that reach a verdict or a fault before a root's fault stays, unless the worker
/// [`reopen`]s the root for more memory: a root may be claimed while `attempts < MAX_ATTEMPTS +
/// reopened`.
pub const MAX_ATTEMPTS: i32 = 3;

/// Runs of a root that use no attempt though they ended without a record. Its worker stopped:
/// told to, it puts the root back ([`put_back_stopped`]); killed, the next worker takes the root
/// over when the lease runs out, or puts it back if it replays other kernels ([`end_abandoned`]).
/// Or the cluster had no room for a step's retry with more memory than a step asks for. None of
/// these says anything about the root, so the root runs again on the same attempt. Once a root's
/// interruptions are used, a takeover or a refused retry uses an attempt, so a root that itself
/// stops the worker ends as a recorded fault after `MAX_INTERRUPTIONS + MAX_ATTEMPTS` runs (ADR
/// 0048, decision 4). A stop the worker was told of, or saw under other kernels, never uses one.
///
/// Forty is a backstop, sized for the worst hours measured. The model: restarts come at random, at
/// a mean interval `m`, so a run of `d` minutes is cut off with probability `1 - exp(-d / m)`, and
/// a root ends as a fault after 43 cut-off runs in a row. From 07:43 to 10:14 on 14 Dec 2026 seven
/// worker processes started, one every 21.5 minutes (gaps of 12 to 20 minutes), for a reason not
/// yet known. At that rate a 26-minute Formal Conjectures root reaches the cap about once in 4
/// million runs of it, and root 18, about 50 minutes with its 16 GiB retry, 1 time in 83. At one
/// restart every 16 minutes root 18 would reach it 1 time in 7. So the replay rests on fixing the
/// restarts and on short roots (`shared` mode), not on this cap. Each extra interruption a root
/// itself causes costs a worker restart, and each restart abandons the worker's other runs: the
/// other roots it runs, each an interruption of its own, and its verify jobs, whose lost lease
/// uses no attempt for a job's first 20 interruptions (`jobs::MAX_INTERRUPTIONS`, stubbi/qed#310).
pub const MAX_INTERRUPTIONS: i32 = 40;

/// The record of a root no worker finished: its last attempt's worker stopped renewing the lease.
pub const ABANDONED_SCHEMA: &str = "qed.library-replay-abandoned/v1";

/// One root of a replay, as the worker plans it.
#[derive(Debug, Clone)]
pub struct Root<'a> {
    pub image_sha256: &'a str,
    pub kernels_sha256: &'a str,
    pub root: &'a str,
    pub modules_sha256: &'a str,
    pub environment_id: &'a str,
    pub kernel_profile: &'a str,
    pub modules: &'a [String],
    /// `per-module` or `shared`.
    pub mode: &'a str,
}

const CLAIM: &str = "insert into library_replays as r
        (image_sha256, kernels_sha256, root, modules_sha256, environment_id, kernel_profile,
         modules, mode, state, attempts, run_id, worker, lease_expires_at, started_at, updated_at)
     values ($1, $2, $3, $4, $5, $6, $7, $8, 'running', 1, $9, $10,
             now() + make_interval(secs => $11), now(), now())
     on conflict (image_sha256, kernels_sha256, root, modules_sha256) do update set
        state = 'running',
        attempts = r.attempts
            + case when r.state = 'running' and r.interruptions < $13 then 0 else 1 end,
        interruptions = r.interruptions + case when r.state = 'running' then 1 else 0 end,
        run_id = excluded.run_id,
        worker = excluded.worker, lease_expires_at = excluded.lease_expires_at,
        mode = excluded.mode, reason = null,
        previous_record_sha256 = coalesce(r.record_sha256, r.previous_record_sha256),
        record_sha256 = null, record = null, finished_at = null,
        started_at = now(), updated_at = now()
     where r.run_after <= now()
       and ((r.state in ('waiting', 'fault') and r.attempts < $12 + r.reopened)
            or (r.state = 'running' and r.lease_expires_at < now()
                and (r.interruptions < $13 or r.attempts < $12 + r.reopened)))
       and (r.attempts + case when r.state = 'running' and r.interruptions < $13 then 0 else 1 end
                <= $12
            or r.reopened_from_bytes < $14)
     returning r.attempts, r.interruptions";

/// A claimed root: the attempt it runs, and how many of its runs were cut off before this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    pub attempt: i32,
    pub interruptions: i32,
}

/// Claim `root` for `worker` under `run_id`: a new row, or one that waits, faulted with attempts
/// left, or whose worker stopped renewing its lease. A takeover keeps the stopped run's attempt
/// while the root has interruptions left ([`MAX_INTERRUPTIONS`]), and uses one after that.
/// `most_memory` is the most an attempt of this worker may have: an attempt past
/// [`MAX_ATTEMPTS`], given by [`reopen`], is claimed only when that is more than the memory of
/// the attempt after which it was given. Returns `None` when the root is not this worker's to run
/// now.
pub async fn claim(
    pool: &PgPool,
    root: &Root<'_>,
    run_id: Uuid,
    worker: &str,
    lease_secs: i64,
    most_memory: u64,
) -> anyhow::Result<Option<Claim>> {
    let claimed: Option<(i32, i32)> = sqlx::query_as(CLAIM)
        .bind(root.image_sha256)
        .bind(root.kernels_sha256)
        .bind(root.root)
        .bind(root.modules_sha256)
        .bind(root.environment_id)
        .bind(root.kernel_profile)
        .bind(root.modules)
        .bind(root.mode)
        .bind(run_id)
        .bind(worker)
        .bind(lease_secs as f64)
        .bind(MAX_ATTEMPTS)
        .bind(MAX_INTERRUPTIONS)
        .bind(i64::try_from(most_memory).unwrap_or(i64::MAX))
        .fetch_optional(pool)
        .await?;
    Ok(claimed.map(|(attempt, interruptions)| Claim {
        attempt,
        interruptions,
    }))
}

/// Renew the lease of a running root. False when it is no longer this worker's.
pub async fn heartbeat(
    pool: &PgPool,
    run_id: Uuid,
    worker: &str,
    lease_secs: i64,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "update library_replays set lease_expires_at = now() + make_interval(secs => $3),
                updated_at = now()
         where run_id = $1 and worker = $2 and state = 'running'",
    )
    .bind(run_id)
    .bind(worker)
    .bind(lease_secs as f64)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// End a running root with its record: `pass`, `fail` or `fault`. A fault waits 30 s, doubling
/// with each attempt up to an hour, before it may be claimed again. The root's waits for room
/// start again from the shortest. False when the lease was lost, and nothing is written.
pub async fn finish(
    pool: &PgPool,
    run_id: Uuid,
    worker: &str,
    state: &str,
    reason: &str,
    record_sha256: &str,
    record: &Value,
) -> anyhow::Result<bool> {
    anyhow::ensure!(
        matches!(state, "pass" | "fail" | "fault"),
        "a replay ends in pass, fail or fault, not {state}"
    );
    let reason: String = reason.chars().take(4000).collect();
    let r = sqlx::query(
        "update library_replays set state = $3, reason = nullif($4, ''), record_sha256 = $5,
                record = $6, finished_at = now(), updated_at = now(), worker = null,
                lease_expires_at = null, room_waits = 0,
                run_after = case when $3 = 'fault'
                    then now() + make_interval(secs => least(3600, 30 * power(2, greatest(attempts, 1) - 1)))
                    else run_after end
         where run_id = $1 and worker = $2 and state = 'running'",
    )
    .bind(run_id)
    .bind(worker)
    .bind(state)
    .bind(&reason)
    .bind(record_sha256)
    .bind(record)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// The longest a root waits for room before it is claimed again: each wait since its last record
/// doubles the one before, from the `after_secs` its caller gives.
pub const MAX_ROOM_WAIT_SECS: i64 = 15 * 60;

/// How long the next wait for room of a root that waited `room_waits` times since its last record
/// lasts: `after_secs` doubled for each, at most [`MAX_ROOM_WAIT_SECS`].
const ROOM_WAIT: &str = "least(greatest($4::float8, 0) * power(2, least(room_waits, 16)),
                              greatest($4::float8, $5::float8))";

/// Put a running root back without using its attempt: the cluster had no room for it. It may be
/// claimed again after `after_secs`, doubled for each wait for room since its last record, up to
/// [`MAX_ROOM_WAIT_SECS`], so that a root the cluster has no room for asks less and less often.
/// The root keeps the replay's room while it waits (ADR 0048, decision 9).
pub async fn put_back(
    pool: &PgPool,
    run_id: Uuid,
    worker: &str,
    why: &str,
    after_secs: i64,
) -> anyhow::Result<bool> {
    let why: String = why.chars().take(4000).collect();
    let r = sqlx::query(&format!(
        "update library_replays set state = 'waiting', attempts = greatest(attempts - 1, 0),
                reason = $3, worker = null, lease_expires_at = null,
                run_after = now() + make_interval(secs => {ROOM_WAIT}),
                room_waits = room_waits + 1, updated_at = now()
         where run_id = $1 and worker = $2 and state = 'running'"
    ))
    .bind(run_id)
    .bind(worker)
    .bind(&why)
    .bind(after_secs.max(0) as f64)
    .bind(MAX_ROOM_WAIT_SECS as f64)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Put a running root back after the cluster had no room for a step's retry with more memory than
/// a step asks for. That says nothing about the root, so it uses no attempt while the root has
/// interruptions left ([`MAX_INTERRUPTIONS`]), and counts as one. It waits as [`put_back`] does.
/// False when the root has none left, or is no longer this worker's: the run then ends with its
/// record.
pub async fn put_back_interrupted(
    pool: &PgPool,
    run_id: Uuid,
    worker: &str,
    why: &str,
    after_secs: i64,
) -> anyhow::Result<bool> {
    let why: String = why.chars().take(4000).collect();
    let r = sqlx::query(&format!(
        "update library_replays set state = 'waiting', attempts = greatest(attempts - 1, 0),
                interruptions = interruptions + 1,
                reason = $3, worker = null, lease_expires_at = null,
                run_after = now() + make_interval(secs => {ROOM_WAIT}),
                room_waits = room_waits + 1, updated_at = now()
         where run_id = $1 and worker = $2 and state = 'running' and interruptions < $6"
    ))
    .bind(run_id)
    .bind(worker)
    .bind(&why)
    .bind(after_secs.max(0) as f64)
    .bind(MAX_ROOM_WAIT_SECS as f64)
    .bind(MAX_INTERRUPTIONS)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Put back a running root whose worker was told to stop (a deploy, SIGTERM) before the root
/// ended. The run is cut off without a record, so it counts as an interruption and uses no
/// attempt, with or without interruptions left: the stop is not the root's, and the run cannot be
/// recorded. It may be claimed again at once. False when the root is no longer this worker's.
pub async fn put_back_stopped(
    pool: &PgPool,
    run_id: Uuid,
    worker: &str,
    why: &str,
) -> anyhow::Result<bool> {
    let why: String = why.chars().take(4000).collect();
    let r = sqlx::query(
        "update library_replays set state = 'waiting', attempts = greatest(attempts - 1, 0),
                interruptions = interruptions + 1,
                reason = $3, worker = null, lease_expires_at = null,
                run_after = now(), updated_at = now()
         where run_id = $1 and worker = $2 and state = 'running'",
    )
    .bind(run_id)
    .bind(worker)
    .bind(&why)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Settle every root of the image whose worker stopped renewing its lease, where nothing else
/// would. Under `kernels_sha256`, a root with neither an interruption nor an attempt left ends as
/// a fault, with the reason as its record. Under any other kernels, which this worker never
/// replays, every such root goes back as interrupted, `waiting` without using an attempt: the stop
/// says nothing about the root, and a return to those kernels runs it on the same attempt. Either
/// way the row leaves `running`, so the reaper frees its run's Jobs and volume. Returns how many.
pub async fn end_abandoned(
    pool: &PgPool,
    image_sha256: &str,
    kernels_sha256: &str,
) -> anyhow::Result<u64> {
    let put_back = sqlx::query(
        "update library_replays set state = 'waiting', attempts = greatest(attempts - 1, 0),
                interruptions = interruptions + 1,
                reason = 'the worker stopped renewing its lease, and the image is now replayed \
                          under other kernels',
                worker = null, lease_expires_at = null, run_after = now(), updated_at = now()
         where image_sha256 = $1 and kernels_sha256 <> $2 and state = 'running'
           and lease_expires_at < now()",
    )
    .bind(image_sha256)
    .bind(kernels_sha256)
    .execute(pool)
    .await?;
    let rows: Vec<(Uuid, String, String, i32, i32)> = sqlx::query_as(
        "select run_id, root, modules_sha256, interruptions, reopened from library_replays
         where image_sha256 = $1 and kernels_sha256 = $2 and state = 'running'
           and lease_expires_at < now() and attempts >= $3 + reopened and interruptions >= $4",
    )
    .bind(image_sha256)
    .bind(kernels_sha256)
    .bind(MAX_ATTEMPTS)
    .bind(MAX_INTERRUPTIONS)
    .fetch_all(pool)
    .await?;
    let mut ended = put_back.rows_affected();
    for (run_id, root, modules_sha256, interruptions, reopened) in rows {
        let reason = format!(
            "the root's run was cut off without a record {} times, the last time when its worker \
             stopped renewing the lease on the last of {} attempts",
            interruptions + 1,
            MAX_ATTEMPTS + reopened
        );
        let record = serde_json::json!({
            "schema": ABANDONED_SCHEMA, "root": root,
            "modules_sha256": modules_sha256, "result": "fault", "reason": reason,
        });
        let sha = crate::canonical::sha256_of(&record)?;
        let r = sqlx::query(
            "update library_replays set state = 'fault', reason = $2, record_sha256 = $3,
                    record = $4, finished_at = now(), updated_at = now(), worker = null,
                    lease_expires_at = null
             where run_id = $1 and state = 'running' and lease_expires_at < now()",
        )
        .bind(run_id)
        .bind(&reason)
        .bind(&sha)
        .bind(&record)
        .execute(pool)
        .await?;
        ended += r.rows_affected();
    }
    Ok(ended)
}

/// Every root row of one image's replay by one kernel profile, with whether it may be claimed now.
#[derive(Debug, Clone)]
pub struct RootRow {
    pub outcome: RootOutcome,
    pub attempts: i32,
    /// Attempts the root got beyond [`MAX_ATTEMPTS`], one for each [`reopen`].
    pub reopened: i32,
    /// The memory of the attempt after which [`reopen`] last gave the root one more.
    pub reopened_from_bytes: Option<i64>,
    /// Runs of the root cut off without a record ([`MAX_INTERRUPTIONS`]).
    pub interruptions: i32,
    pub claimable: bool,
    /// Running under a lease that has not run out.
    pub live: bool,
    /// Waits for room since its last record ([`put_back`]).
    pub room_waits: i32,
    /// The record of a fault, which says whether the root may be split; `None` in any other
    /// state.
    pub fault_record: Option<Value>,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// The rows of the replay. `claimable` says whether [`claim`] would take the root now for a
/// worker whose attempts may have up to `most_memory`.
pub async fn roots(
    pool: &PgPool,
    image_sha256: &str,
    kernels_sha256: &str,
    most_memory: u64,
) -> anyhow::Result<Vec<RootRow>> {
    let rows = sqlx::query(
        "select root, modules_sha256, modules, state, record_sha256, attempts, reopened,
                reopened_from_bytes, interruptions,
                run_after <= now()
                  and ((state in ('waiting', 'fault') and attempts < $3 + reopened)
                       or (state = 'running' and lease_expires_at < now()
                           and (interruptions < $4 or attempts < $3 + reopened)))
                  and (attempts + case when state = 'running' and interruptions < $4 then 0
                                       else 1 end <= $3
                       or coalesce(reopened_from_bytes < $5, false)) as claimable,
                state = 'running' and lease_expires_at >= now() as live,
                room_waits, case when state = 'fault' then record end as fault_record,
                created_at, finished_at
         from library_replays where image_sha256 = $1 and kernels_sha256 = $2
         order by root, modules_sha256",
    )
    .bind(image_sha256)
    .bind(kernels_sha256)
    .bind(MAX_ATTEMPTS)
    .bind(MAX_INTERRUPTIONS)
    .bind(i64::try_from(most_memory).unwrap_or(i64::MAX))
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(RootRow {
                outcome: RootOutcome {
                    root: r.try_get("root")?,
                    modules_sha256: r.try_get("modules_sha256")?,
                    modules: r.try_get("modules")?,
                    state: r.try_get("state")?,
                    record_sha256: r.try_get("record_sha256")?,
                },
                attempts: r.try_get("attempts")?,
                reopened: r.try_get("reopened")?,
                reopened_from_bytes: r.try_get("reopened_from_bytes")?,
                interruptions: r.try_get("interruptions")?,
                claimable: r.try_get("claimable")?,
                live: r.try_get("live")?,
                room_waits: r.try_get("room_waits")?,
                fault_record: r.try_get("fault_record")?,
                created_at: r.try_get("created_at")?,
                finished_at: r.try_get("finished_at")?,
            })
        })
        .collect()
}

/// Record that the faulted root `(root, modules_sha256)` of the replay is split into its halves
/// (ADR 0048, decision 8). Its row must exist. Writing it again changes nothing. Returns whether
/// this call recorded it.
pub async fn split(
    pool: &PgPool,
    image_sha256: &str,
    kernels_sha256: &str,
    root: &str,
    modules_sha256: &str,
    reason: &str,
) -> anyhow::Result<bool> {
    let reason: String = reason.chars().take(4000).collect();
    let r = sqlx::query(
        "insert into library_replay_splits
            (image_sha256, kernels_sha256, root, modules_sha256, reason)
         select image_sha256, kernels_sha256, root, modules_sha256, $5 from library_replays
         where image_sha256 = $1 and kernels_sha256 = $2 and root = $3 and modules_sha256 = $4
           and state = 'fault'
         on conflict do nothing",
    )
    .bind(image_sha256)
    .bind(kernels_sha256)
    .bind(root)
    .bind(modules_sha256)
    .bind(&reason)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Give the faulted root `(root, modules_sha256)`, which has no attempt left, one more, due now
/// (ADR 0048, decision 11): the worker does so when the root faulted for want of memory with
/// `memory_bytes`, the memory its last attempt had, and an attempt may now have more. The row
/// stays a fault until the root is claimed, and keeps its record; only a worker whose attempts
/// may have more than `memory_bytes` claims it ([`claim`]). A second call for the same fault
/// changes nothing: the root has an attempt left. Returns whether this call gave it.
pub async fn reopen(
    pool: &PgPool,
    image_sha256: &str,
    kernels_sha256: &str,
    root: &str,
    modules_sha256: &str,
    memory_bytes: u64,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "update library_replays set reopened = reopened + 1, reopened_from_bytes = $6,
                run_after = now(), updated_at = now()
         where image_sha256 = $1 and kernels_sha256 = $2 and root = $3 and modules_sha256 = $4
           and state = 'fault' and attempts >= $5 + reopened
           and (record->>'memory_bytes')::bigint = $6",
    )
    .bind(image_sha256)
    .bind(kernels_sha256)
    .bind(root)
    .bind(modules_sha256)
    .bind(MAX_ATTEMPTS)
    .bind(i64::try_from(memory_bytes)?)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// The roots of the replay that were split, each as its name and the SHA-256 of its modules.
pub async fn splits(
    pool: &PgPool,
    image_sha256: &str,
    kernels_sha256: &str,
) -> anyhow::Result<std::collections::BTreeSet<(String, String)>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "select root, modules_sha256 from library_replay_splits
         where image_sha256 = $1 and kernels_sha256 = $2",
    )
    .bind(image_sha256)
    .bind(kernels_sha256)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

/// What the worker plans for an image under one key, and where the replay stands.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan<'a> {
    pub image_sha256: &'a str,
    pub kernels_sha256: &'a str,
    pub environment_id: &'a str,
    pub mode: &'a str,
    pub modules_per_root: i32,
    pub runs: i32,
    pub memory_bytes: Vec<i64>,
    pub modules: i32,
    pub roots: i32,
    pub split: i32,
    pub left_roots: i32,
    /// `[{"root", "modules_sha256", "why"}]` for each root that faulted for good.
    pub stuck: Value,
    /// `pending`, `stalled`, `stuck`, `failed` or `sealed`.
    pub state: &'a str,
    pub started_at: Option<DateTime<Utc>>,
    pub progress_at: Option<DateTime<Utc>>,
}

/// When the plan under a key was last written, under which settings, and the clock it showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanClock {
    pub mode: String,
    pub modules_per_root: i32,
    pub updated_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub progress_at: Option<DateTime<Utc>>,
}

/// The plan's clock under the key, `None` when no worker wrote a plan.
pub async fn plan_clock(
    pool: &PgPool,
    image_sha256: &str,
    kernels_sha256: &str,
) -> anyhow::Result<Option<PlanClock>> {
    let row = sqlx::query(
        "select mode, modules_per_root, updated_at, started_at, progress_at
         from library_replay_plans where image_sha256 = $1 and kernels_sha256 = $2",
    )
    .bind(image_sha256)
    .bind(kernels_sha256)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| PlanClock {
        mode: r.get("mode"),
        modules_per_root: r.get("modules_per_root"),
        updated_at: r.get("updated_at"),
        started_at: r.get("started_at"),
        progress_at: r.get("progress_at"),
    }))
}

/// Write the worker's plan for the image under its key, replacing the one before.
pub async fn write_plan(pool: &PgPool, p: &Plan<'_>) -> anyhow::Result<()> {
    sqlx::query(
        "insert into library_replay_plans
            (image_sha256, kernels_sha256, environment_id, mode, modules_per_root, runs,
             memory_bytes, modules, roots, split, left_roots, stuck, state, started_at,
             progress_at, updated_at)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, now())
         on conflict (image_sha256, kernels_sha256) do update set
            environment_id = excluded.environment_id, mode = excluded.mode,
            modules_per_root = excluded.modules_per_root, runs = excluded.runs,
            memory_bytes = excluded.memory_bytes, modules = excluded.modules,
            roots = excluded.roots, split = excluded.split, left_roots = excluded.left_roots,
            stuck = excluded.stuck, state = excluded.state, started_at = excluded.started_at,
            progress_at = excluded.progress_at, updated_at = now()",
    )
    .bind(p.image_sha256)
    .bind(p.kernels_sha256)
    .bind(p.environment_id)
    .bind(p.mode)
    .bind(p.modules_per_root)
    .bind(p.runs)
    .bind(&p.memory_bytes)
    .bind(p.modules)
    .bind(p.roots)
    .bind(p.split)
    .bind(p.left_roots)
    .bind(&p.stuck)
    .bind(p.state)
    .bind(p.started_at)
    .bind(p.progress_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// A replay set [`seal`] returned, and whether that call stored it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub set: LibraryReplaySet,
    /// This call inserted the set; false when it was stored before, with the same SHA-256.
    pub first: bool,
}

/// Seal the set of passing roots that covers every one of `modules`, when there is one and no root
/// failed ([`cover`]). `template` gives everything but the records. The set is stored once under
/// its SHA-256, in a transaction; sealing the same roots again returns the same set, with
/// `first` false. Returns `None` when the roots do not cover the image yet.
pub async fn seal(
    pool: &PgPool,
    template: &LibraryReplaySet,
    image_sha256: &str,
    modules: &[String],
) -> anyhow::Result<Option<Sealed>> {
    anyhow::ensure!(
        template.schema == SET_SCHEMA
            && crate::library_replay::image_sha256(&template.image) == Some(image_sha256)
            && template.modules == modules.len() as u64
            && template.modules_sha256 == crate::library_replay::modules_sha256(modules),
        "the replay set does not describe the image it covers"
    );
    let rows = roots(pool, image_sha256, &template.kernels_sha256, u64::MAX).await?;
    let outcomes: Vec<RootOutcome> = rows.into_iter().map(|r| r.outcome).collect();
    let Some(records) = cover(&outcomes, modules) else {
        return Ok(None);
    };
    let set = LibraryReplaySet {
        records,
        ..template.clone()
    };
    let sha = set.sha256()?;
    let mut tx = pool.begin().await?;
    let inserted: Option<String> = sqlx::query_scalar(
        "insert into library_replay_sets
            (sha256, image_sha256, kernels_sha256, modules_sha256, environment_id, set)
         values ($1, $2, $3, $4, $5, $6) on conflict (sha256) do nothing
         returning sha256",
    )
    .bind(&sha)
    .bind(image_sha256)
    .bind(&set.kernels_sha256)
    .bind(&set.modules_sha256)
    .bind(&set.environment)
    .bind(serde_json::to_value(&set)?)
    .fetch_optional(&mut *tx)
    .await?;
    let first = inserted.is_some();
    // Publications that wait for a replay of this environment's library are decided again, once,
    // when its set is first sealed (ADR 0045, section 2).
    if first {
        super::batch_publications::requeue_waiting(&mut tx, &set.environment).await?;
    }
    tx.commit().await?;
    Ok(Some(Sealed { set, first }))
}

/// The first set sealed for this image, kernel profile and module list, while no root of the
/// replay failed.
pub async fn current_set(
    pool: &PgPool,
    image_sha256: &str,
    kernels_sha256: &str,
    modules_sha256: &str,
) -> anyhow::Result<Option<LibraryReplaySet>> {
    let set: Option<Value> = sqlx::query_scalar(
        "select s.set from library_replay_sets s
         where s.image_sha256 = $1 and s.kernels_sha256 = $2 and s.modules_sha256 = $3
           and not exists (select 1 from library_replays r where r.image_sha256 = $1
                           and r.kernels_sha256 = $2 and r.state = 'fail')
         order by s.created_at, s.sha256 limit 1",
    )
    .bind(image_sha256)
    .bind(kernels_sha256)
    .bind(modules_sha256)
    .fetch_optional(pool)
    .await?;
    let Some(set) = set else { return Ok(None) };
    let set: LibraryReplaySet = serde_json::from_value(set)?;
    Ok(Some(set))
}

/// Whether the database holds the replay set `r` names, for the image and kernels it names, and no
/// root of that replay failed. Checked when a run that names it is recorded, so that a run lists
/// only on a replay QED recorded.
pub async fn set_holds<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    r: &LibraryReplayRef,
) -> anyhow::Result<bool> {
    let Some(image) = crate::library_replay::image_sha256(&r.image) else {
        return Ok(false);
    };
    if !r.valid() {
        return Ok(false);
    }
    let set: Option<Value> = sqlx::query_scalar(
        "select s.set from library_replay_sets s
         where s.sha256 = $1 and s.image_sha256 = $2 and s.kernels_sha256 = $3
           and s.modules_sha256 = $4
           and not exists (select 1 from library_replays f where f.image_sha256 = $2
                           and f.kernels_sha256 = $3 and f.state = 'fail')",
    )
    .bind(&r.set_sha256)
    .bind(image)
    .bind(&r.kernels_sha256)
    .bind(&r.modules_sha256)
    .fetch_optional(exec)
    .await?;
    let Some(set) = set else { return Ok(false) };
    let set: LibraryReplaySet = serde_json::from_value(set)?;
    Ok(set.reference()? == *r)
}

/// The longest a held verify job waits before it is claimed again, if no worker lets it go first.
pub const HOLD_SECS: i64 = 6 * 3600;

/// What a held job and its candidate say, around the environment's ID.
const HOLD_WHY: &str = "waiting for QED's replay of the library of environment ";
const HOLD_WHY_END: &str = ": a run in it is listed only once that replay is sealed";

const HOLD_JOB: &str = "with held as (
        update jobs set state = 'queued', attempts = greatest(attempts - 1, 0),
               run_after = now() + make_interval(secs => $4), last_error = $5,
               locked_by = null, lease_expires_at = null, updated_at = now()
        where id = $1 and locked_by = $2 and state = 'running'
        returning id, payload, run_after
     ), noted as (
        insert into library_replay_holds (job_id, environment_id, until)
        select id, $3, run_after from held
        on conflict (job_id) do update set environment_id = excluded.environment_id,
            until = excluded.until, held_at = now()
        returning job_id
     ), candidate as (
        update candidates c set reason = $5, updated_at = now()
        from held h
        where c.id = case
                  when pg_input_is_valid(h.payload->>'candidate', 'uuid')
                  then (h.payload->>'candidate')::uuid end
          and c.state = 'queued'
          and c.input_generation::text = coalesce(h.payload->>'input_generation', '0')
        returning c.id
     )
     select count(*) from held";

/// Put back a verify job of `environment_id` that `worker` claimed while the library replay of
/// that environment is pending, before any run of it began. A run in the image now would name no
/// replay and list nothing (ADR 0048). Nothing was judged, so the attempt it was claimed for does
/// not count. The job and its queued candidate say why. It is due again when [`release_holds`]
/// lets it go, or after [`HOLD_SECS`]. False when the job is no longer this worker's.
pub async fn hold_job(
    pool: &PgPool,
    job_id: Uuid,
    worker: &str,
    environment_id: &str,
) -> anyhow::Result<bool> {
    let why = format!("{HOLD_WHY}{environment_id}{HOLD_WHY_END}");
    let held: i64 = sqlx::query_scalar(HOLD_JOB)
        .bind(job_id)
        .bind(worker)
        .bind(environment_id)
        .bind(HOLD_SECS as f64)
        .bind(&why)
        .fetch_one(pool)
        .await?;
    Ok(held == 1)
}

/// Let held verify jobs go: every job held for an environment other than `pending`, whose replay
/// is still pending, is due at once, and its queued candidate no longer says it waits for the
/// replay. A job claimed or put back since its hold is left as it is. Returns how many jobs are due.
pub async fn release_holds(pool: &PgPool, pending: Option<&str>) -> anyhow::Result<u64> {
    let due: i64 = sqlx::query_scalar(
        "with released as (
            delete from library_replay_holds where environment_id is distinct from $1
            returning job_id, environment_id, until
         ), due as (
            update jobs j set run_after = now(), last_error = null, updated_at = now()
            from released r
            where j.id = r.job_id and j.state = 'queued' and j.run_after = r.until
            returning j.payload, r.environment_id
         ), candidate as (
            update candidates c set reason = null, updated_at = now()
            from due d
            where c.id = case
                      when pg_input_is_valid(d.payload->>'candidate', 'uuid')
                      then (d.payload->>'candidate')::uuid end
              and c.state = 'queued' and c.reason = $2 || d.environment_id || $3
            returning c.id
         )
         select count(*) from due",
    )
    .bind(pending)
    .bind(HOLD_WHY)
    .bind(HOLD_WHY_END)
    .fetch_one(pool)
    .await?;
    Ok(due as u64)
}

#[cfg(test)]
pub(crate) mod tests;
