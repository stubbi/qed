//! Running one verify job: candidate → run → steps → sealed attestation → recorded verdict.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use qed_core::db::registry::CandidateInput;
use qed_core::db::{jobs, record, registry, runs};
use qed_core::run::{StepKind, StepRecord};
use qed_verify::pipeline::{self, Context, Observer, RunOutput};
use qed_verify::spec::Spec;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::app::App;

/// Writes a run's progress to `run_steps` and `run_log_chunks` as it happens.
pub struct DbObserver {
    pool: PgPool,
    run: Uuid,
    seq: tokio::sync::Mutex<std::collections::HashMap<u32, Option<i32>>>,
}

#[async_trait]
impl Observer for DbObserver {
    async fn step_started(&self, idx: u32, name: &str, kind: StepKind, command: &[String]) {
        if let Err(e) = runs::step_started(&self.pool, self.run, idx, name, kind, command).await {
            tracing::warn!(run = %self.run, step = name, error = %e, "could not record a step start");
        }
    }

    async fn step_log(&self, idx: u32, chunk: &[u8]) {
        let seq = {
            let mut steps = self.seq.lock().await;
            let Some(seq) = steps.entry(idx).or_insert(Some(0)).as_mut() else {
                return;
            };
            *seq += 1;
            *seq
        };
        let store = runs::append_log(&self.pool, self.run, idx, seq, chunk);
        match tokio::time::timeout(Duration::from_secs(2), store).await {
            Ok(Ok(true)) => return,
            Ok(Ok(false)) => {}
            Ok(Err(error)) => {
                tracing::warn!(run = %self.run, step = idx, %error, "could not record live log text");
            }
            Err(_) => {
                tracing::warn!(run = %self.run, step = idx, "live log write timed out");
            }
        }
        // Keep hashing and capturing the final log even when live storage fills or faults.
        self.seq.lock().await.insert(idx, None);
    }

    async fn step_log_truncated(&self, idx: u32) {
        let mark = runs::mark_live_log_truncated(&self.pool, self.run, idx);
        let _ = tokio::time::timeout(Duration::from_secs(2), mark).await;
    }

    async fn step_finished(&self, step: &StepRecord) {
        crate::metrics::step_finished(step);
        if let Err(e) = runs::step_finished(&self.pool, self.run, step).await {
            tracing::warn!(run = %self.run, step = %step.name, error = %e, "could not record a step");
        }
    }

    async fn step_amended(&self, step: &StepRecord) {
        if let Err(e) = runs::step_finished(&self.pool, self.run, step).await {
            tracing::warn!(run = %self.run, step = %step.name, error = %e, "could not record a step");
        }
    }
}

/// Convert listed declarations for the database.
pub fn declaration_rows(out: &RunOutput) -> Vec<record::DeclarationRow> {
    out.declarations
        .iter()
        .map(|d| record::DeclarationRow {
            name: d.hashes.name.clone(),
            kind: d.hashes.kind.clone(),
            module: if d.module.is_empty() {
                None
            } else {
                Some(d.module.clone())
            },
            line: if d.line == 0 {
                None
            } else {
                i32::try_from(d.line).ok()
            },
            type_text: d.type_text.clone(),
            type_sha256: d.hashes.type_sha256.clone(),
            statement_sha256: d.hashes.statement_sha256.clone(),
            value_sha256: d.value_sha256.clone(),
            axioms: d.hashes.axioms.clone(),
            docstring: d.doc.clone(),
            uses: d.uses.clone(),
            sorry_in_statement: d.sorry_in_statement,
            sorry_in_proof: d.sorry_in_proof,
        })
        .collect()
}

/// Run a verify job. Errors are infrastructure failures: the job is retried with backoff. Every run
/// that finished is recorded. A pass or fail completes the job; a fault is recorded too, and the job
/// is tried again after a backoff until its attempts run out. A run the cluster had no room for is
/// not recorded: its job waits for room without using an attempt.
pub async fn run(app: &App, job: &jobs::Job) -> anyhow::Result<()> {
    let candidate_id: Uuid = job.payload["candidate"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("a verify job names its candidate"))?
        .parse()?;
    let registry::Candidate {
        external_id,
        project_id,
        payload,
        state,
        input_generation,
    } = registry::candidate(&app.pool, candidate_id).await?;
    let generation = match job.payload.get("input_generation") {
        Some(value) => value
            .as_i64()
            .ok_or_else(|| anyhow::anyhow!("invalid candidate input generation"))?,
        None => 0,
    };
    let input = CandidateInput {
        id: candidate_id,
        generation,
    };
    if input_generation != generation || state == "skipped" || state == "parked" {
        jobs::complete(&app.pool, job.id, &app.config.worker_id).await?;
        return Ok(());
    }
    let spec: Spec = serde_json::from_value(payload["spec"].clone())?;
    if matches!(&spec, Spec::Source(_)) {
        let visibility: String =
            sqlx::query_scalar("select visibility from candidates where id = $1")
                .bind(candidate_id)
                .fetch_one(&app.pool)
                .await?;
        anyhow::ensure!(
            visibility == "private",
            "native source runs use private candidates"
        );
    }
    let prov: Option<Value> =
        sqlx::query_scalar("select claim from provenance where candidate_id = $1 limit 1")
            .bind(candidate_id)
            .fetch_optional(&app.pool)
            .await?;
    let toolchain = match &spec {
        Spec::Source(s) => Some(s.revision.toolchain()),
        _ => prov
            .as_ref()
            .and_then(|p| p["toolchain"].as_str())
            .or_else(|| payload["toolchain"].as_str()),
    };
    // A sweep names the environment to check in; otherwise the candidate's own choice.
    let chosen = match job.payload["environment"].as_str() {
        Some(id) => app.environments.by_id.get(id),
        None => app.environments.choose(
            &payload,
            toolchain,
            app.config.default_environment.as_deref(),
        ),
    };
    let Some((env, reference, reference_sha256)) = chosen else {
        let have: Vec<&str> = app
            .environments
            .by_id
            .values()
            .map(|(e, _, _)| e.toolchain.as_str())
            .collect();
        let why = match toolchain {
            Some(t) => format!(
                "QED has no environment for {}; it checks {}",
                t.trim(),
                have.join(", ")
            ),
            None => format!(
                "QED could not tell which Lean toolchain this needs; it checks {}",
                have.join(", ")
            ),
        };
        registry::skip_candidate_input(&app.pool, input, &why).await?;
        jobs::complete(&app.pool, job.id, &app.config.worker_id).await?;
        return Ok(());
    };
    registry::upsert_environment(
        &app.pool,
        &registry::EnvironmentRow {
            id: &env.id,
            toolchain: &env.toolchain,
            packages: &serde_json::to_value(&env.packages)?,
            image_digest: env.images.get("verify").map(|s| s.as_str()),
            kernels: &serde_json::to_value(&env.kernels)?,
            kernel_profile: &env.kernel_profile,
            reference_sha256,
        },
    )
    .await?;
    if registry::begin_run(&app.pool, input, &env.id)
        .await?
        .is_none()
    {
        jobs::complete(&app.pool, job.id, &app.config.worker_id).await?;
        return Ok(());
    }
    let run_id = Uuid::new_v4();
    let kind = match spec {
        Spec::Pair(_) => "pair",
        Spec::Project(_) | Spec::Source(_) => "project",
    };
    runs::create_run(
        &app.pool,
        run_id,
        Some(candidate_id),
        Some(job.id),
        kind,
        "qed",
        &env.id,
    )
    .await?;
    // From here every error leaves the run abandoned; the job's failure records the candidate's
    // state (`jobs::fail`).
    let r = run_created(
        app,
        job,
        input,
        project_id,
        &external_id,
        &spec,
        env,
        reference,
        reference_sha256,
        run_id,
    )
    .await;
    if r.is_err() {
        runs::abandon(&app.pool, run_id).await?;
    }
    r
}

#[allow(clippy::too_many_arguments)]
async fn run_created(
    app: &App,
    job: &jobs::Job,
    input: CandidateInput,
    project_id: Option<Uuid>,
    external_id: &str,
    spec: &Spec,
    env: &qed_verify::env::Environment,
    reference: &qed_verify::env::Reference,
    reference_sha256: &str,
    run_id: Uuid,
) -> anyhow::Result<()> {
    let work = app.config.work_root.join(format!("qed-run-{run_id}"));
    std::fs::create_dir_all(&work)?;
    std::fs::set_permissions(&work, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    // Renew the lease while the run goes on; if it is lost, nothing is written.
    let lost = Arc::new(AtomicBool::new(false));
    let hb = {
        let pool = app.pool.clone();
        let worker = app.config.worker_id.clone();
        let lease = app.config.lease_secs;
        let lost = lost.clone();
        let id = job.id;
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs((lease / 3).max(1) as u64)).await;
                match jobs::heartbeat(&pool, id, &worker, lease).await {
                    Ok(true) => {}
                    Ok(false) => {
                        lost.store(true, Ordering::SeqCst);
                        break;
                    }
                    Err(e) => tracing::warn!(error = %e, "lease renewal failed; retrying"),
                }
            }
        })
    };
    let observer = DbObserver {
        pool: app.pool.clone(),
        run: run_id,
        seq: Default::default(),
    };
    let executor = crate::room::Watched::new(app.executor.as_ref());
    let ctx = Context {
        env,
        reference,
        reference_sha256: reference_sha256.to_string(),
        executor: &executor,
        blobs: app.blobs.as_ref(),
        observer: &observer,
        work: work.clone(),
        run_id: run_id.to_string(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: app.config.keep_exports_up_to,
        limits: Default::default(),
    };
    let started = std::time::Instant::now();
    let out = match spec {
        Spec::Pair(p) => pipeline::run_pair(&ctx, p).await,
        Spec::Project(p) => pipeline::run_project(&ctx, p).await,
        Spec::Source(s) => pipeline::run_source(&ctx, s).await,
    };
    hb.abort();
    app.executor.finish(&work).await;
    let _ = std::fs::remove_dir_all(&work);
    if let Some(why) = executor.refused() {
        return wait_for_room(app, job, run_id, &why, executor.placed()).await;
    }
    let out = out?;
    if lost.load(Ordering::SeqCst) {
        anyhow::bail!("the job's lease was lost during the run; another worker has it");
    }
    let att = &out.attestation;
    let bytes = att.canonical_bytes()?;
    app.blobs.put(bytes).await?;
    let mut tx = app.pool.begin().await?;
    anyhow::ensure!(
        jobs::lock_running(&mut tx, job.id, &app.config.worker_id).await?,
        "the job's lease was lost before the result was recorded"
    );
    let rows = declaration_rows(&out);
    let recorded = record::record(
        &mut tx,
        run_id,
        Some(input),
        project_id,
        att,
        &rows,
        &out.ancestry,
    )
    .await?;
    let finished = if att.claim.result == qed_core::run::RunResult::Fault {
        jobs::retry_fault(&mut *tx, job.id, &app.config.worker_id, &att.claim.reason).await?
    } else {
        jobs::complete(&mut *tx, job.id, &app.config.worker_id).await?
    };
    if !finished {
        tx.rollback().await?;
        runs::abandon(&app.pool, run_id).await?;
        anyhow::bail!(
            "the job's lease was lost before the result was recorded; nothing was written"
        );
    }
    tx.commit().await?;
    crate::metrics::run_finished(att.claim.result.as_str(), started.elapsed().as_secs_f64());
    tracing::info!(candidate = %external_id, run = %run_id, result = att.claim.result.as_str(), seq = recorded.log_entry.seq,
        attestation = %att.attestation_sha256, "recorded");
    Ok(())
}

/// Put the job back: the cluster had no room for its run, so nothing was judged. The run is
/// abandoned and no attempt is used; past `QED_ROOM_WAIT_SECS` of waiting the job ends, and its
/// candidate is a fault that says why (`jobs::wait_for_room`).
async fn wait_for_room(
    app: &App,
    job: &jobs::Job,
    run: Uuid,
    why: &str,
    placed: bool,
) -> anyhow::Result<()> {
    let worker = &app.config.worker_id;
    let waited = jobs::wait_for_room(
        &app.pool,
        job.id,
        worker,
        why,
        placed,
        app.config.room_wait_secs,
    )
    .await?;
    match waited {
        Some(jobs::RoomWait::Queued { after_secs }) => {
            crate::metrics::room_wait("queued");
            tracing::info!(job = %job.id, %run, after_secs, why, "no room in the cluster; the job waits");
        }
        Some(jobs::RoomWait::Ended) => {
            crate::metrics::room_wait("ended");
            tracing::warn!(job = %job.id, %run, why, "the job waited too long for room in the cluster");
        }
        None => anyhow::bail!(
            "the job's lease was lost while its run waited for room; another worker has it"
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::NoRoom;
    use qed_verify::local::{Command, Outcome};
    use serde_json::json;

    /// Refuses every step for lack of room, as the cluster did on 7 Dec 2026.
    struct Full;

    #[async_trait]
    impl qed_verify::pipeline::Executor for Full {
        async fn run(
            &self,
            _cmd: Command,
            _log: tokio::sync::mpsc::Sender<Vec<u8>>,
        ) -> anyhow::Result<Outcome> {
            Err(
                NoRoom("the cluster refused the run's volume: exceeded quota: qed-verify".into())
                    .into(),
            )
        }
        fn sandbox(&self) -> String {
            "full".into()
        }
        fn image(&self) -> String {
            "image".into()
        }
        fn host(&self) -> String {
            "host".into()
        }
    }

    async fn pool() -> Option<PgPool> {
        let url = std::env::var("DATABASE_URL").ok()?;
        let admin = qed_core::db::connect(&url, 2, 60_000).await.unwrap();
        qed_core::db::create_trgm(&admin).await.unwrap();
        let schema = format!("t_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("create schema {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        let sep = if url.contains('?') { '&' } else { '?' };
        let url = format!("{url}{sep}options=-csearch_path%3D{schema},public");
        let pool = qed_core::db::connect(&url, 4, 60_000).await.unwrap();
        qed_core::db::migrate(&pool).await.unwrap();
        Some(pool)
    }

    /// An environment whose toolchain is never run.
    fn environment(root: &std::path::Path) -> crate::config::Environments {
        let env = root.join("environments");
        let toolchain = root.join("toolchain");
        std::fs::create_dir_all(&env).unwrap();
        std::fs::create_dir_all(toolchain.join("bin")).unwrap();
        std::fs::create_dir_all(toolchain.join("lib/lean")).unwrap();
        std::fs::write(toolchain.join("bin/lean"), "").unwrap();
        let reference = env.join("reference.json");
        std::fs::write(
            &reference,
            r#"{"toolchain":"test","lean_githash":"","export_sha256":"","constants":{}}"#,
        )
        .unwrap();
        std::fs::write(
            env.join("env-room-test.json"),
            json!({"id": "room-test", "toolchain": "test", "toolchain_dir": toolchain,
                "exporter": toolchain.join("bin/lean"), "reference": reference,
                "kernel_profile": "test", "kernels": []})
            .to_string(),
        )
        .unwrap();
        crate::config::Environments::load(&env, false).unwrap()
    }

    /// A run the cluster has no room for records no verdict and no fault: its job goes back to
    /// the queue with its attempts as they were, and the item says it waits for room.
    #[tokio::test]
    async fn a_run_without_room_waits_and_records_nothing() {
        let Some(pool) = pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let config = crate::config::Config::from_env_values(|name| match name {
            "DATABASE_URL" => Some("postgresql://localhost/unused".to_string()),
            "QED_WORKER_ID" => Some("w".into()),
            "QED_WORK_ROOT" => Some(work.display().to_string()),
            _ => None,
        })
        .unwrap();
        let app = App {
            pool: pool.clone(),
            config,
            environments: environment(root.path()),
            executor: Arc::new(Full),
            kube: None,
            blobs: Arc::new(qed_core::blob::LocalBlobStore::new(
                root.path().join("blobs"),
            )),
            signer: None,
            rekor: None,
        };
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(&pool)
            .await
            .unwrap();
        let candidate: Uuid = sqlx::query_scalar(
            "insert into candidates (source_id, external_id, kind, payload, state)
             values ('s', 'pair', 'pair', $1, 'queued') returning id",
        )
        .bind(json!({"environment": "room-test", "spec": {
            "kind": "pair", "source": "s", "external_id": "pair",
            "challenge": [{"module": "Challenge", "path": "Challenge.lean", "text": ""}],
            "solution": {"module": "QedSubmission", "path": "Solution.lean", "text": ""},
            "target": "target", "target_module": "Challenge"}}))
        .fetch_one(&pool)
        .await
        .unwrap();
        let id = jobs::enqueue(
            &pool,
            jobs::NewJob::new("verify", json!({"candidate": candidate})),
        )
        .await
        .unwrap();
        let job = jobs::claim(&pool, "w", &["verify".to_string()], &["M".to_string()], 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((job.id, job.attempts), (id, 1));

        run(&app, &job).await.unwrap();

        let (state, attempts, waiting): (String, i32, bool) = sqlx::query_as(
            "select state, attempts, waiting_since is not null from jobs where id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((state.as_str(), attempts, waiting), ("queued", 0, true));
        let (cand, reason): (String, String) =
            sqlx::query_as("select state, reason from candidates where id = $1")
                .bind(candidate)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(cand, "queued");
        assert_eq!(
            reason,
            "waiting for room in QED's cluster: the cluster refused the run's volume: \
             exceeded quota: qed-verify"
        );
        let runs: Vec<String> = sqlx::query_scalar("select state from runs where job_id = $1")
            .bind(id)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(runs, ["abandoned"]);
        let recorded: i64 = sqlx::query_scalar("select count(*) from verifications")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            recorded, 0,
            "no fault is recorded for a run that never had room"
        );
    }
}
