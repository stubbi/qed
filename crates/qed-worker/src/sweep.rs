//! Re-verification sweeps: when an environment changes (a new Lean or Mathlib release, a new kernel
//! profile), a random sample every day, and every day the candidates whose listed theorems have no
//! statement constants ([`constants_candidates`]), candidates are verified again. A sweep enqueues
//! verify jobs; their runs are new verifications beside the old ones, and nothing earlier is
//! changed. Housekeeping schedules them ([`schedule`]).

use qed_core::db::jobs::{self, NewJob};
use serde_json::json;
use sqlx::Row;

use crate::app::App;

/// Enqueue verify jobs for `candidates` (ids), in `environment` when it is given. The idempotency
/// key holds the sweep and the candidate's payload digest, so a sweep that runs twice queues each
/// candidate once, and a candidate whose payload changed is queued again. Returns how many jobs
/// are new; only their candidates become `queued`.
pub async fn enqueue_verify(
    pool: &sqlx::PgPool,
    candidates: &[uuid::Uuid],
    sweep: &str,
    priority: i32,
    environment: Option<&str>,
) -> anyhow::Result<usize> {
    let mut n = 0;
    for c in candidates {
        let row = sqlx::query("select cost_class, payload from candidates where id = $1")
            .bind(c)
            .fetch_one(pool)
            .await?;
        let class: String = row.try_get("cost_class")?;
        let payload: serde_json::Value = row.try_get("payload")?;
        let digest = qed_core::sha256_hex(payload.to_string().as_bytes());
        let mut body = json!({"candidate": c.to_string()});
        if let Some(e) = environment {
            body["environment"] = json!(e);
        }
        let mut j = NewJob::new("verify", body);
        j.idempotency_key = Some(format!("verify:{c}:{sweep}:{}", &digest[..12]));
        j.priority = priority;
        j.cost_class = match class.as_str() {
            "S" => "S",
            "L" => "L",
            "XL" => "XL",
            _ => "M",
        };
        let (_, new) = jobs::enqueue_new(pool, j).await?;
        if !new {
            continue;
        }
        sqlx::query("update candidates set state = 'queued', updated_at = now() where id = $1 and state in ('new', 'verified', 'failed', 'fault', 'skipped')")
            .bind(c)
            .execute(pool)
            .await?;
        n += 1;
    }
    Ok(n)
}

/// A sweep job: `{"reason": "environment", "environment": "<id>"}` re-verifies, in that
/// environment, every candidate whose latest QED verification used another environment of the same
/// toolchain; `{"reason": "sample", "size": N}` re-verifies N random verified candidates in their
/// own environment; `{"reason": "statement_constants", "size": N}` re-verifies up to N candidates
/// that [`constants_candidates`] picks, in their own environment.
pub async fn run(app: &App, job: &jobs::Job) -> anyhow::Result<()> {
    let reason = job.payload["reason"].as_str().unwrap_or("sample");
    let env = job.payload["environment"].as_str();
    let ids: Vec<uuid::Uuid> = match (reason, env) {
        ("environment", Some(env)) => {
            let Some((e, _, _)) = app.environments.by_id.get(env) else {
                anyhow::bail!("the sweep names environment {env}, which this worker does not have");
            };
            sqlx::query(
                "select c.id from candidates c
                 join lateral (select v.environment_id from verifications v
                               where v.candidate_id = c.id and v.runner = 'qed'
                               order by v.finished_at desc limit 1) last on true
                 join environments e on e.id = last.environment_id
                 where c.state in ('verified', 'failed') and last.environment_id <> $1 and e.toolchain = $2",
            )
            .bind(env)
            .bind(&e.toolchain)
            .fetch_all(&app.pool)
            .await?
            .iter()
            .map(|r| r.try_get("id"))
            .collect::<Result<_, _>>()?
        }
        ("statement_constants", _) => {
            let toolchains: Vec<String> = app
                .environments
                .by_id
                .values()
                .map(|(e, _, _)| e.toolchain.clone())
                .collect();
            constants_candidates(
                &app.pool,
                job.payload["size"].as_i64().unwrap_or(0),
                &toolchains,
            )
            .await?
        }
        _ => {
            let size = job.payload["size"].as_i64().unwrap_or(20);
            // Candidates a listed theorem rests on: what the site shows is what gets re-checked.
            sqlx::query(
                "select c.id from candidates c
                 where c.state = 'verified'
                   and exists (select 1 from theorems t
                               join verifications v on v.id = t.latest_verification_id
                               where v.candidate_id = c.id and t.status in ('verified', 'conditional'))
                 order by random() limit $1",
            )
            .bind(size)
            .fetch_all(&app.pool)
            .await?
            .iter()
            .map(|r| r.try_get("id"))
            .collect::<Result<_, _>>()?
        }
    };
    let tag = format!("sweep-{}", job.id);
    let target = if reason == "environment" { env } else { None };
    let n = enqueue_verify(&app.pool, &ids, &tag, 200, target).await?;
    tracing::info!(reason, enqueued = n, "sweep");
    jobs::complete(&app.pool, job.id, &app.config.worker_id).await?;
    Ok(())
}

/// Up to `size` candidates, in random order, behind listed theorems whose statement constants are
/// not recorded and that no declaration with the same statement hash could fill (`backfill`): a
/// new run records them. Read through `web_theorems_constants_missing`.
///
/// - Only candidates whose run used a toolchain in `toolchains`, the ones this worker's
///   environments serve: a candidate of a retired toolchain would be skipped, and a skipped
///   candidate leaves every later sweep.
/// - A candidate with a newer QED run that passed or failed is left out: it was re-run already,
///   and a re-run that did not list the theorem again must not hold the budget day after day.
/// - A candidate whose newer runs faulted is picked again, three times at most: a fault records no
///   constants, and a fault that repeats is for an operator.
pub async fn constants_candidates(
    pool: &sqlx::PgPool,
    size: i64,
    toolchains: &[String],
) -> anyhow::Result<Vec<uuid::Uuid>> {
    Ok(sqlx::query_scalar(
        "select c.id from candidates c
         where c.state in ('verified', 'fault')
           and c.id in (
             select v.candidate_id from theorems t
             join verifications v on v.id = t.latest_verification_id
             join environments e on e.id = v.environment_id
             where t.statement_constants is null and t.status in ('verified', 'conditional')
               and t.visibility = 'public' and v.candidate_id is not null
               and exists (select 1 from projects p where p.id = t.project_id and p.visibility = 'public')
               and e.toolchain = any($2)
               and (select count(*) filter (where v2.result in ('pass', 'fail')) = 0 and count(*) < 3
                    from verifications v2
                    where v2.candidate_id = v.candidate_id and v2.runner = 'qed' and v2.id <> v.id
                      and v2.finished_at >= v.finished_at))
         order by random() limit $1",
    )
    .bind(size)
    .bind(toolchains)
    .fetch_all(pool)
    .await?)
}

/// Queue the sweeps that are due: one per environment this worker has, the first time it sees
/// it, and every `QED_SWEEP_SAMPLE_SECS` (a day by default) a sample and the candidates whose
/// listed theorems have no statement constants (`QED_SWEEP_CONSTANTS_SIZE`). Idempotency keys make each
/// one happen once however many workers call this.
pub async fn schedule(app: &App) -> anyhow::Result<usize> {
    let mut n = 0;
    for id in app.environments.by_id.keys() {
        let mut j = NewJob::new("sweep", json!({"reason": "environment", "environment": id}));
        j.idempotency_key = Some(format!("sweep:environment:{id}"));
        j.cost_class = "S";
        j.priority = 300;
        n += usize::from(jobs::enqueue_new(&app.pool, j).await?.1);
    }
    let every = app.config.sweep_sample_secs.max(60);
    let slot = chrono::Utc::now().timestamp() / every as i64;
    let mut j = NewJob::new(
        "sweep",
        json!({"reason": "sample", "size": app.config.sweep_sample_size}),
    );
    j.idempotency_key = Some(format!("sweep:sample:{every}:{slot}"));
    j.cost_class = "S";
    j.priority = 300;
    n += usize::from(jobs::enqueue_new(&app.pool, j).await?.1);
    // Theorems recorded before QED kept statement constants, re-run within a daily budget so that
    // `mentions:` can find them (docs/operations.md).
    if app.config.sweep_constants_size > 0 {
        let mut j = NewJob::new(
            "sweep",
            json!({"reason": "statement_constants", "size": app.config.sweep_constants_size}),
        );
        j.idempotency_key = Some(format!("sweep:statement_constants:{every}:{slot}"));
        j.cost_class = "S";
        j.priority = 350;
        n += usize::from(jobs::enqueue_new(&app.pool, j).await?.1);
    }
    Ok(n)
}
