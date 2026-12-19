//! Runs while they happen: steps and their logs, written as they run.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::run::{StepKind, StepRecord};

/// The executor runs that are running, by id as text: verification runs, the roots of a library
/// replay (ADR 0048), whose step Jobs and volumes are labelled with their run id too, and the
/// running pair groups, whose volume is named after the group (ADR 0046). A suspended run and a
/// root put back by a stop until `adopt_until` count too: the next worker may adopt their Jobs
/// (ADR 0053). The worker's reaper keeps their Jobs and volumes, and its reading of the room
/// counts them.
pub const RUNNING_SQL: &str = "select id::text from runs where state = 'running'
     union all select id::text from runs where state = 'suspended'
     union all select run_id::text from library_replays where state = 'running'
     union all select run_id::text from library_replays
         where adopt_until is not null and state = 'waiting' and adopt_until > now()
     union all select distinct run_group::text from jobs
         where state = 'running' and run_group is not null";

/// A worker's claim of a job ([`super::jobs::Job::locked_at`]), under which it takes up or makes
/// the job's run.
#[derive(Debug, Clone, Copy)]
pub struct Claim<'a> {
    pub job: Uuid,
    pub worker: &'a str,
    pub locked_at: Option<DateTime<Utc>>,
    /// How long a renewal of the job's lease lasts.
    pub lease_secs: i64,
}

impl Claim<'_> {
    /// Lock the job in `tx` and renew its lease, while it is still this claim's and its lease has
    /// not run out ([`super::jobs::hold_lease`]). False when nothing may be made under the claim.
    async fn hold(&self, tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> anyhow::Result<bool> {
        super::jobs::hold_lease(tx, self.job, self.worker, self.locked_at, self.lease_secs).await
    }
}

/// What [`take_up`] did with a suspended run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeUp {
    /// Resumed: taken up this many times in all, this time included.
    Resumed(i32),
    /// Abandoned: suspended too long ago, or in another environment.
    Abandoned,
    /// Nothing changed: the claim no longer holds the job, or its lease ran out. That is a lost
    /// lease: the lease expiry puts the job back.
    Lost,
}

/// Take up the suspended run `run` that the job of `claim` names (ADR 0053), under that claim:
/// resume it under its own id when it was suspended less than `window_secs` ago and its
/// environment is `environment`, and abandon it otherwise. The job names it no more either way. A
/// resumed run starts its live record again, since its steps are recorded again from the first.
/// A run is made `running` only while the claim holds the job and its lease runs, so the lease
/// expiry finds it if that lease runs out later.
pub async fn take_up(
    pool: &PgPool,
    claim: Claim<'_>,
    run: Uuid,
    environment: &str,
    window_secs: i64,
) -> anyhow::Result<TakeUp> {
    let mut tx = pool.begin().await?;
    if !claim.hold(&mut tx).await? {
        return Ok(TakeUp::Lost);
    }
    let job = claim.job;
    sqlx::query("update jobs set resume_run = null where id = $1 and resume_run = $2")
        .bind(job)
        .bind(run)
        .execute(&mut *tx)
        .await?;
    // Wait for every write of the run's live record still open: each holds the run's row
    // ([`hold_run`]), and the deletes below then see and clear what it committed.
    sqlx::query("select 1 from runs where id = $1 for update")
        .bind(run)
        .execute(&mut *tx)
        .await?;
    let resumed: Option<i32> = sqlx::query_scalar(
        "update runs set state = 'running', suspended_at = null, resumes = resumes + 1,
                updated_at = now()
         where id = $1 and job_id = $2 and state = 'suspended' and environment_id = $3
           and suspended_at > now() - make_interval(secs => $4)
         returning resumes",
    )
    .bind(run)
    .bind(job)
    .bind(environment)
    .bind(window_secs as f64)
    .fetch_optional(&mut *tx)
    .await?;
    if resumed.is_some() {
        sqlx::query("delete from run_log_chunks where run_id = $1")
            .bind(run)
            .execute(&mut *tx)
            .await?;
        sqlx::query("delete from run_steps where run_id = $1")
            .bind(run)
            .execute(&mut *tx)
            .await?;
    } else {
        abandon_suspended_in(&mut tx, run).await?;
    }
    tx.commit().await?;
    Ok(resumed.map_or(TakeUp::Abandoned, TakeUp::Resumed))
}

/// Abandon the suspended run `run` that the job `job` names, which will not be taken up, and have
/// the job name it no more (ADR 0053). Its Jobs and volume are then the reaper's. Abandoning needs
/// no claim: it makes nothing run.
pub async fn abandon_suspended(pool: &PgPool, job: Uuid, run: Uuid) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("update jobs set resume_run = null where id = $1 and resume_run = $2")
        .bind(job)
        .bind(run)
        .execute(&mut *tx)
        .await?;
    abandon_suspended_in(&mut tx, run).await?;
    tx.commit().await?;
    Ok(())
}

async fn abandon_suspended_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run: Uuid,
) -> anyhow::Result<()> {
    sqlx::query(
        "update runs set state = 'abandoned', suspended_at = null, finished_at = now(),
                updated_at = now()
         where id = $1 and state = 'suspended'",
    )
    .bind(run)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Abandon the suspended runs nobody can take up any more (ADR 0053): suspended at least
/// `window_secs` ago, or whose job no longer names them. Their Jobs and volumes are then the
/// reaper's. Returns how many.
pub async fn expire_suspended(pool: &PgPool, window_secs: i64) -> anyhow::Result<u64> {
    let r = sqlx::query(
        "update runs r set state = 'abandoned', suspended_at = null, finished_at = now(),
                updated_at = now()
         where r.state = 'suspended'
           and (r.suspended_at is null
                or r.suspended_at <= now() - make_interval(secs => $1)
                or not exists (select 1 from jobs j where j.id = r.job_id and j.resume_run = r.id))",
    )
    .bind(window_secs as f64)
    .execute(pool)
    .await?;
    Ok(r.rows_affected())
}

/// The journal entry of an attempt of a step of `run` whose Job had the identity `identity_sha256`
/// (ADR 0053, decision 5).
pub async fn journal_entry(
    pool: &PgPool,
    run: Uuid,
    identity_sha256: &str,
) -> anyhow::Result<Option<serde_json::Value>> {
    Ok(sqlx::query_scalar(
        "select entry from run_step_journal where run_id = $1 and identity_sha256 = $2",
    )
    .bind(run)
    .bind(identity_sha256)
    .fetch_optional(pool)
    .await?)
}

/// Record an attempt in the journal. An attempt with the same identity keeps its first entry: the
/// same Job on the same inputs, which either may stand for.
pub async fn journal(
    pool: &PgPool,
    run: Uuid,
    identity_sha256: &str,
    entry: &serde_json::Value,
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into run_step_journal (run_id, identity_sha256, entry) values ($1, $2, $3)
         on conflict (run_id, identity_sha256) do nothing",
    )
    .bind(run)
    .bind(identity_sha256)
    .bind(entry)
    .execute(pool)
    .await?;
    Ok(())
}

/// Delete the journal entries of runs that no longer run ([`RUNNING_SQL`]). Returns how many.
pub async fn forget_journals(pool: &PgPool) -> anyhow::Result<u64> {
    let r = sqlx::query(&format!(
        "delete from run_step_journal j
         where not exists (select 1 from ({RUNNING_SQL}) as running(id)
                           where running.id = j.run_id::text)"
    ))
    .execute(pool)
    .await?;
    Ok(r.rows_affected())
}

pub async fn create_run(
    pool: &PgPool,
    id: Uuid,
    candidate_id: Option<Uuid>,
    job_id: Option<Uuid>,
    kind: &str,
    runner: &str,
    environment_id: &str,
) -> anyhow::Result<()> {
    insert_run(pool, id, candidate_id, job_id, kind, runner, environment_id).await
}

/// Make the run `id` of the job of `claim`, under that claim: only while the claim holds the job
/// and its lease runs, so the lease expiry finds the run if that lease runs out later (ADR 0053).
/// False when the claim no longer holds the job or its lease ran out, and no run was made: that is
/// a lost lease.
pub async fn create_claimed_run(
    pool: &PgPool,
    claim: Claim<'_>,
    id: Uuid,
    candidate_id: Option<Uuid>,
    kind: &str,
    runner: &str,
    environment_id: &str,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    if !claim.hold(&mut tx).await? {
        return Ok(false);
    }
    insert_run(
        &mut *tx,
        id,
        candidate_id,
        Some(claim.job),
        kind,
        runner,
        environment_id,
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

async fn insert_run<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    candidate_id: Option<Uuid>,
    job_id: Option<Uuid>,
    kind: &str,
    runner: &str,
    environment_id: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into runs (id, candidate_id, job_id, kind, runner, environment_id, visibility)
         values ($1, $2, $3, $4, $5, $6, coalesce((select visibility from candidates where id = $2), 'public'))",
    )
    .bind(id)
    .bind(candidate_id)
    .bind(job_id)
    .bind(kind)
    .bind(runner)
    .bind(environment_id)
    .execute(exec)
    .await?;
    Ok(())
}

fn kind_str(k: StepKind) -> &'static str {
    match k {
        StepKind::Fetch => "fetch",
        StepKind::Build => "build",
        StepKind::Export => "export",
        StepKind::Analyze => "analyze",
        StepKind::Kernel => "kernel",
        StepKind::Compare => "compare",
        StepKind::Seal => "seal",
    }
}

/// Whether a write of a run's live record may still commit: its worker's lease fence (ADR 0053,
/// decision 10). A write asks it right before its commit, while it holds the run's row
/// ([`hold_run`]).
pub type Holds = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// [`Holds`] for a writer without a fence.
fn always() -> Holds {
    std::sync::Arc::new(|| true)
}

/// Hold run `run`'s row until the transaction ends. Taking the run up locks the row for update
/// before it clears the live record ([`take_up`]), so it waits for the write and clears what it
/// committed; a write that takes the row after the run was taken up finds its fence ended, since
/// the run is taken up only once the lease ran out, and rolls back ([`commit_while`]).
async fn hold_run(conn: &mut PgConnection, run: Uuid) -> anyhow::Result<()> {
    sqlx::query("select 1 from runs where id = $1 for key share")
        .bind(run)
        .execute(conn)
        .await?;
    Ok(())
}

/// Commit `tx` while `holds` does; roll it back otherwise. Whether it committed.
async fn commit_while(tx: Transaction<'_, Postgres>, holds: &Holds) -> anyhow::Result<bool> {
    if holds() {
        tx.commit().await?;
        Ok(true)
    } else {
        tx.rollback().await?;
        Ok(false)
    }
}

pub async fn step_started(
    pool: &PgPool,
    run: Uuid,
    idx: u32,
    name: &str,
    kind: StepKind,
    command: &[String],
) -> anyhow::Result<()> {
    step_started_while(pool, run, idx, name, kind, command, &always()).await?;
    Ok(())
}

/// [`step_started`] while `holds` does: false, with nothing written, once it no longer does.
pub async fn step_started_while(
    pool: &PgPool,
    run: Uuid,
    idx: u32,
    name: &str,
    kind: StepKind,
    command: &[String],
    holds: &Holds,
) -> anyhow::Result<bool> {
    let (pool, name, command, holds) = (
        pool.clone(),
        name.to_string(),
        command.to_vec(),
        holds.clone(),
    );
    // A task of its own, as `append_log`'s: its transaction ends whatever becomes of its caller.
    tokio::spawn(async move {
        let mut tx = pool.begin().await?;
        hold_run(&mut tx, run).await?;
        sqlx::query(
            "insert into run_steps (run_id, idx, name, kind, state, command, started_at) values ($1, $2, $3, $4, 'running', $5, now())
             on conflict (run_id, idx) do update set state = 'running', command = excluded.command, started_at = now()",
        )
        .bind(run)
        .bind(idx as i32)
        .bind(&name)
        .bind(kind_str(kind))
        .bind(&command)
        .execute(&mut *tx)
        .await?;
        sqlx::query("update runs set updated_at = now() where id = $1")
            .bind(run)
            .execute(&mut *tx)
            .await?;
        commit_while(tx, &holds).await
    })
    .await?
}

// Keep the live prefix in PostgreSQL only until the final capped blob is available. The
// chunk limit also bounds row and query overhead when the process emits many small writes.
const LIVE_LOG_BYTE_CAP: i64 = crate::blob::LOG_HEAD_CAP as i64;
pub(crate) const LIVE_LOG_CHUNK_CAP: i32 = 1024;

/// Return whether the chunk was recorded. When the prefix fills, the caller can stop sending it
/// to PostgreSQL. The verifier still drains the whole stream for the final log and its hash.
pub async fn append_log(
    pool: &PgPool,
    run: Uuid,
    idx: u32,
    seq: i32,
    data: &[u8],
) -> anyhow::Result<bool> {
    append_log_while(pool, run, idx, seq, data, &always()).await
}

/// [`append_log`] while `holds` does: false, with nothing written, once it no longer does.
pub async fn append_log_while(
    pool: &PgPool,
    run: Uuid,
    idx: u32,
    seq: i32,
    data: &[u8],
    holds: &Holds,
) -> anyhow::Result<bool> {
    // The live writer is dropped when its step ends, and its caller times it out. A future dropped
    // while sqlx 0.8 waits for `BEGIN` hands its connection back to the pool inside the
    // transaction, where other callers' statements would then run and hold their locks. As a task
    // of its own, the write commits or rolls back whatever becomes of its caller.
    let (pool, data, holds) = (pool.clone(), data.to_vec(), holds.clone());
    tokio::spawn(async move { append_log_now(&pool, run, idx, seq, &data, &holds).await }).await?
}

async fn append_log_now(
    pool: &PgPool,
    run: Uuid,
    idx: u32,
    seq: i32,
    data: &[u8],
    holds: &Holds,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    hold_run(&mut tx, run).await?;
    // Serialize the budget and duplicate check for this step. A retried sequence is
    // resolved against committed chunks after the row lock is acquired.
    let budget: Option<(i64, bool)> = sqlx::query_as(
        "select coalesce(log_stored_bytes, 0), coalesce(log_truncated, false)
         from run_steps where run_id = $1 and idx = $2 and state = 'running' for update",
    )
    .bind(run)
    .bind(idx as i32)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((stored, truncated)) = budget else {
        return Ok(false);
    };
    let exists: bool = sqlx::query_scalar(
        "select exists(select 1 from run_log_chunks where run_id = $1 and step_idx = $2 and seq = $3)",
    )
    .bind(run)
    .bind(idx as i32)
    .bind(seq)
    .fetch_one(&mut *tx)
    .await?;
    if exists || truncated {
        tx.commit().await?;
        return Ok(exists);
    }

    let total = stored.saturating_add(data.len() as i64);
    let fits = total <= LIVE_LOG_BYTE_CAP && (1..=LIVE_LOG_CHUNK_CAP).contains(&seq);
    if fits {
        sqlx::query(
            "insert into run_log_chunks (run_id, step_idx, seq, data) values ($1, $2, $3, $4)",
        )
        .bind(run)
        .bind(idx as i32)
        .bind(seq)
        .bind(data)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("update run_steps set log_stored_bytes = $3, log_truncated = $4 where run_id = $1 and idx = $2")
        .bind(run)
        .bind(idx as i32)
        .bind(if fits { total } else { stored })
        .bind(!fits)
        .execute(&mut *tx)
        .await?;
    Ok(commit_while(tx, holds).await? && fits)
}

pub async fn mark_live_log_truncated(pool: &PgPool, run: Uuid, idx: u32) -> anyhow::Result<()> {
    mark_live_log_truncated_while(pool, run, idx, &always()).await?;
    Ok(())
}

/// [`mark_live_log_truncated`] while `holds` does: false, with nothing written, once it no longer
/// does.
pub async fn mark_live_log_truncated_while(
    pool: &PgPool,
    run: Uuid,
    idx: u32,
    holds: &Holds,
) -> anyhow::Result<bool> {
    let (pool, holds) = (pool.clone(), holds.clone());
    // A task of its own, as `append_log`'s: its caller times it out.
    tokio::spawn(async move {
        let mut tx = pool.begin().await?;
        hold_run(&mut tx, run).await?;
        sqlx::query("update run_steps set log_truncated = true where run_id = $1 and idx = $2 and state = 'running'")
            .bind(run)
            .bind(idx as i32)
            .execute(&mut *tx)
            .await?;
        commit_while(tx, &holds).await
    })
    .await?
}

/// Record a finished step. Once its log is in the blob store, its live chunks go.
pub async fn step_finished(pool: &PgPool, run: Uuid, s: &StepRecord) -> anyhow::Result<()> {
    step_finished_while(pool, run, s, &always()).await?;
    Ok(())
}

/// [`step_finished`] while `holds` does, in one transaction: false, with nothing written, once it
/// no longer does.
pub async fn step_finished_while(
    pool: &PgPool,
    run: Uuid,
    s: &StepRecord,
    holds: &Holds,
) -> anyhow::Result<bool> {
    let (pool, s, holds) = (pool.clone(), s.clone(), holds.clone());
    // A task of its own, as `append_log`'s: its transaction ends whatever becomes of its caller.
    tokio::spawn(async move {
        let mut tx = pool.begin().await?;
        hold_run(&mut tx, run).await?;
        step_finished_in(&mut tx, run, &s).await?;
        commit_while(tx, &holds).await
    })
    .await?
}

/// Make run `run`'s live record agree with its recorded `steps`, in the transaction that records
/// the run: a recorded step whose row is missing or not done is written as recorded, and a row
/// still `running` that the record does not have goes, with its live log. A worker whose lease
/// fence lapsed while its claim still held skipped its live writes meanwhile (ADR 0053, decision
/// 10), and the site shows `run_steps` before the attestation.
pub(crate) async fn settle_steps(
    conn: &mut PgConnection,
    run: Uuid,
    steps: &[StepRecord],
) -> anyhow::Result<()> {
    let done: Vec<i32> =
        sqlx::query_scalar("select idx from run_steps where run_id = $1 and state = 'done'")
            .bind(run)
            .fetch_all(&mut *conn)
            .await?;
    for s in steps.iter().filter(|s| !done.contains(&(s.idx as i32))) {
        step_finished_in(&mut *conn, run, s).await?;
    }
    let recorded: Vec<i32> = steps.iter().map(|s| s.idx as i32).collect();
    sqlx::query(
        "with gone as (delete from run_steps
                       where run_id = $1 and state = 'running' and not (idx = any($2))
                       returning idx)
         delete from run_log_chunks where run_id = $1 and step_idx in (select idx from gone)",
    )
    .bind(run)
    .bind(&recorded)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The writes of [`step_finished`], in the caller's transaction.
async fn step_finished_in(
    conn: &mut PgConnection,
    run: Uuid,
    s: &StepRecord,
) -> anyhow::Result<()> {
    let log = s.log.as_ref();
    let incomplete = s.outputs.get("log_incomplete").and_then(|v| v.as_bool()) == Some(true);
    let truncated = incomplete
        .then_some(true)
        .or_else(|| log.map(|l| l.truncated));
    let stream_sha256 = log
        .filter(|_| !incomplete)
        .map(|l| l.stream_sha256.as_str())
        .filter(|s| !s.is_empty());
    sqlx::query(
        "insert into run_steps (run_id, idx, name, kind, state, command, image, sandbox, started_at, finished_at, wall_ms, cpu_ms,
                                peak_memory_bytes, exit_code, signal, verdict, counts, reason, log_sha256, log_bytes,
                                log_stored_bytes, log_truncated, log_stream_sha256, outputs)
         values ($1, $2, $3, $4, 'done', $5, $6, $7, $8::timestamptz, $9::timestamptz, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23)
         on conflict (run_id, idx) do update set state = 'done', command = excluded.command, image = excluded.image,
             sandbox = excluded.sandbox, started_at = excluded.started_at, finished_at = excluded.finished_at,
             wall_ms = excluded.wall_ms, cpu_ms = excluded.cpu_ms, peak_memory_bytes = excluded.peak_memory_bytes,
             exit_code = excluded.exit_code, signal = excluded.signal, verdict = excluded.verdict, counts = excluded.counts,
             reason = excluded.reason, log_sha256 = excluded.log_sha256, log_bytes = excluded.log_bytes,
             log_stored_bytes = coalesce(excluded.log_stored_bytes, run_steps.log_stored_bytes),
             log_truncated = coalesce(excluded.log_truncated, run_steps.log_truncated),
             log_stream_sha256 = excluded.log_stream_sha256, outputs = excluded.outputs",
    )
    .bind(run)
    .bind(s.idx as i32)
    .bind(&s.name)
    .bind(kind_str(s.kind))
    .bind(&s.command)
    .bind(&s.image)
    .bind(&s.sandbox)
    .bind(&s.started_at)
    .bind(&s.finished_at)
    .bind(s.wall_ms as i64)
    .bind(s.cpu_ms as i64)
    .bind(s.peak_memory_bytes as i64)
    .bind(s.exit_code)
    .bind(s.signal)
    .bind(s.verdict.as_str())
    .bind(s.counts)
    .bind(&s.reason)
    .bind(log.map(|l| l.sha256.clone()))
    .bind(log.map(|l| l.bytes as i64))
    .bind(log.map(|l| l.stored_bytes as i64))
    .bind(truncated)
    .bind(stream_sha256)
    .bind(serde_json::to_value(&s.outputs)?)
    .execute(&mut *conn)
    .await?;
    if let Some(l) = log {
        sqlx::query(
            "insert into blobs (sha256, bytes, kind) values ($1, $2, 'log') on conflict do nothing",
        )
        .bind(&l.sha256)
        .bind(l.stored_bytes as i64)
        .execute(&mut *conn)
        .await?;
        sqlx::query("delete from run_log_chunks where run_id = $1 and step_idx = $2")
            .bind(run)
            .bind(s.idx as i32)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

pub async fn abandon(pool: &PgPool, run: Uuid) -> anyhow::Result<()> {
    sqlx::query("update runs set state = 'abandoned', finished_at = now(), updated_at = now() where id = $1 and state = 'running'")
        .bind(run)
        .execute(pool)
        .await?;
    Ok(())
}

/// Abandon the running run `run` of `job` while the job is still running under the claim of
/// `locked_at` (`jobs::Job::locked_at`; `None` abandons it as [`abandon`] does). A run taken up
/// (ADR 0053) may be another claim's by now: one whose lease ran out leaves it as it is, to the
/// claim that has it or to the lease reaper.
pub async fn abandon_claimed(
    pool: &PgPool,
    run: Uuid,
    job: Uuid,
    locked_at: Option<chrono::DateTime<chrono::Utc>>,
) -> anyhow::Result<()> {
    sqlx::query(
        "update runs set state = 'abandoned', finished_at = now(), updated_at = now()
         where id = $1 and state = 'running'
           and ($3::timestamptz is null
                or exists (select 1 from jobs j where j.id = $2 and j.state = 'running'
                             and j.locked_at = $3))",
    )
    .bind(run)
    .bind(job)
    .bind(locked_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// Live log text of a step, from `after` (exclusive), for the site.
pub async fn live_log(
    pool: &PgPool,
    run: Uuid,
    idx: u32,
    after: i32,
) -> anyhow::Result<Vec<(i32, Vec<u8>)>> {
    let rows = sqlx::query("select seq, data from run_log_chunks where run_id = $1 and step_idx = $2 and seq > $3 order by seq")
        .bind(run)
        .bind(idx as i32)
        .bind(after)
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("seq")?, r.try_get("data")?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A write of the live record whose writer's fence no longer holds when it would commit
    /// leaves nothing: the fence is asked after the write's statements, right before its commit,
    /// and a finished step's statements go together (ADR 0053, decision 10).
    #[tokio::test]
    async fn a_live_write_commits_only_while_its_fence_holds() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return Ok(());
        };
        sqlx::query("insert into environments (id, toolchain) values ('fence-test', 'test')")
            .execute(&pool)
            .await?;
        let run = Uuid::new_v4();
        create_run(&pool, run, None, None, "project", "qed", "fence-test").await?;
        let (held, gone): (Holds, Holds) = (always(), std::sync::Arc::new(|| false));
        let record = |pool: PgPool| async move {
            let steps: Vec<(i32, String, bool)> = sqlx::query_as(
                "select idx, state, coalesce(log_truncated, false) from run_steps
                 where run_id = $1 order by idx",
            )
            .bind(run)
            .fetch_all(&pool)
            .await
            .unwrap();
            let chunks: Vec<Vec<u8>> = sqlx::query_scalar(
                "select data from run_log_chunks where run_id = $1 order by seq",
            )
            .bind(run)
            .fetch_all(&pool)
            .await
            .unwrap();
            (steps, chunks)
        };
        assert!(
            !step_started_while(&pool, run, 0, "build:test", StepKind::Build, &[], &gone).await?
        );
        assert_eq!(record(pool.clone()).await, (vec![], vec![]));
        assert!(
            step_started_while(&pool, run, 0, "build:test", StepKind::Build, &[], &held).await?
        );
        assert!(!append_log_while(&pool, run, 0, 1, b"gone", &gone).await?);
        assert!(append_log_while(&pool, run, 0, 1, b"kept", &held).await?);
        assert!(!mark_live_log_truncated_while(&pool, run, 0, &gone).await?);
        let started = (
            vec![(0, "running".to_string(), false)],
            vec![b"kept".to_vec()],
        );
        assert_eq!(record(pool.clone()).await, started);
        // A finished step with its log in the blob store: its row, the blob and the deletion of its
        // live log commit together or not at all.
        let mut step = crate::attestation::tests::sample().steps.remove(0);
        let sha256 = crate::sha256_hex(b"log");
        step.log = Some(crate::run::LogRef {
            sha256: sha256.clone(),
            bytes: 3,
            stored_bytes: 3,
            truncated: false,
            stream_sha256: sha256.clone(),
        });
        let blob = |pool: PgPool, sha256: String| async move {
            sqlx::query_scalar::<_, i64>("select count(*) from blobs where sha256 = $1")
                .bind(sha256)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        assert!(!step_finished_while(&pool, run, &step, &gone).await?);
        assert_eq!(record(pool.clone()).await, started);
        assert_eq!(blob(pool.clone(), sha256.clone()).await, 0);
        assert!(step_finished_while(&pool, run, &step, &held).await?);
        assert_eq!(
            record(pool.clone()).await,
            (vec![(0, "done".to_string(), false)], vec![])
        );
        assert_eq!(blob(pool.clone(), sha256).await, 1);
        Ok(())
    }

    #[tokio::test]
    async fn live_log_has_atomic_byte_and_chunk_limits() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return Ok(());
        };
        let run = Uuid::new_v4();
        sqlx::query("insert into environments (id, toolchain) values ('log-test', 'test')")
            .execute(&pool)
            .await?;
        create_run(&pool, run, None, None, "project", "qed", "log-test").await?;
        step_started(&pool, run, 0, "build:test", StepKind::Build, &[]).await?;

        let prefix = vec![b'x'; LIVE_LOG_BYTE_CAP as usize - 1];
        assert!(append_log(&pool, run, 0, 1, &prefix).await?);
        assert!(append_log(&pool, run, 0, 1, &prefix).await?);
        let (second, third) = tokio::join!(
            append_log(&pool, run, 0, 2, b"y"),
            append_log(&pool, run, 0, 3, b"z"),
        );
        assert_ne!(second?, third?);
        assert!(!append_log(&pool, run, 0, 4, b"more").await?);
        let (bytes, truncated): (i64, bool) = sqlx::query_as(
            "select log_stored_bytes, log_truncated from run_steps where run_id = $1 and idx = 0",
        )
        .bind(run)
        .fetch_one(&pool)
        .await?;
        assert_eq!(bytes, LIVE_LOG_BYTE_CAP);
        assert!(truncated);
        let chunks = live_log(&pool, run, 0, 0).await?;
        assert_eq!(chunks.len(), 2);
        assert_eq!(
            chunks
                .iter()
                .map(|(_, data)| data.len() as i64)
                .sum::<i64>(),
            LIVE_LOG_BYTE_CAP
        );

        step_started(&pool, run, 1, "build:test", StepKind::Build, &[]).await?;
        assert!(append_log(&pool, run, 1, LIVE_LOG_CHUNK_CAP, b"last").await?);
        assert!(!append_log(&pool, run, 1, LIVE_LOG_CHUNK_CAP + 1, b"extra").await?);
        assert_eq!(
            live_log(&pool, run, 1, 0).await?,
            [(LIVE_LOG_CHUNK_CAP, b"last".to_vec())]
        );
        Ok(())
    }

    /// A live log write its caller drops at any point leaves no pooled connection inside a
    /// transaction, where the pool's next statements would run.
    #[tokio::test]
    async fn a_dropped_live_log_write_leaves_no_transaction_open() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return Ok(());
        };
        let run = Uuid::new_v4();
        sqlx::query("insert into environments (id, toolchain) values ('log-test', 'test')")
            .execute(&pool)
            .await?;
        create_run(&pool, run, None, None, "project", "qed", "log-test").await?;
        step_started(&pool, run, 0, "build:test", StepKind::Build, &[]).await?;
        // The writes go through a pool of their own, named so that its sessions can be found.
        let name = format!("qed-log-test-{}", Uuid::new_v4().simple());
        let schema: String = sqlx::query_scalar("select current_schema()")
            .fetch_one(&pool)
            .await?;
        let options = std::env::var("DATABASE_URL")?
            .parse::<sqlx::postgres::PgConnectOptions>()?
            .application_name(&name)
            .options([("search_path", schema.as_str())]);
        let writers = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await?;
        // Drop writes at every point from before `BEGIN` to after `COMMIT`. A write that runs on
        // ends within a moment; a transaction left open stays open.
        for i in 0..200u64 {
            let write = append_log(&writers, run, 0, i as i32 + 1, b"x");
            let _ = tokio::time::timeout(std::time::Duration::from_micros(i * 10), write).await;
            let mut waited = 0;
            loop {
                let open: i64 = sqlx::query_scalar(
                    "select count(*) from pg_stat_activity
                     where application_name = $1 and state like 'idle in transaction%'",
                )
                .bind(&name)
                .fetch_one(&pool)
                .await?;
                if open == 0 {
                    break;
                }
                assert!(
                    waited < 2_000,
                    "a write dropped after {} us left its transaction open",
                    i * 10
                );
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                waited += 10;
            }
        }
        writers.close().await;
        Ok(())
    }
}
