//! Runs while they happen: steps and their logs, written as they run.

use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::run::{StepKind, StepRecord};

pub async fn create_run(
    pool: &PgPool,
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
    .execute(pool)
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

pub async fn step_started(
    pool: &PgPool,
    run: Uuid,
    idx: u32,
    name: &str,
    kind: StepKind,
    command: &[String],
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into run_steps (run_id, idx, name, kind, state, command, started_at) values ($1, $2, $3, $4, 'running', $5, now())
         on conflict (run_id, idx) do update set state = 'running', command = excluded.command, started_at = now()",
    )
    .bind(run)
    .bind(idx as i32)
    .bind(name)
    .bind(kind_str(kind))
    .bind(command)
    .execute(pool)
    .await?;
    sqlx::query("update runs set updated_at = now() where id = $1")
        .bind(run)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn append_log(
    pool: &PgPool,
    run: Uuid,
    idx: u32,
    seq: i32,
    data: &[u8],
) -> anyhow::Result<()> {
    sqlx::query("insert into run_log_chunks (run_id, step_idx, seq, data) values ($1, $2, $3, $4) on conflict do nothing")
        .bind(run)
        .bind(idx as i32)
        .bind(seq)
        .bind(data)
        .execute(pool)
        .await?;
    Ok(())
}

/// Record a finished step. Once its log is in the blob store, its live chunks go.
pub async fn step_finished(pool: &PgPool, run: Uuid, s: &StepRecord) -> anyhow::Result<()> {
    let log = s.log.as_ref();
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
             log_stored_bytes = excluded.log_stored_bytes, log_truncated = excluded.log_truncated,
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
    .bind(log.map(|l| l.truncated))
    .bind(log.map(|l| l.stream_sha256.clone()))
    .bind(serde_json::to_value(&s.outputs)?)
    .execute(pool)
    .await?;
    if let Some(l) = log {
        sqlx::query(
            "insert into blobs (sha256, bytes, kind) values ($1, $2, 'log') on conflict do nothing",
        )
        .bind(&l.sha256)
        .bind(l.stored_bytes as i64)
        .execute(pool)
        .await?;
        sqlx::query("delete from run_log_chunks where run_id = $1 and step_idx = $2")
            .bind(run)
            .bind(s.idx as i32)
            .execute(pool)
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
