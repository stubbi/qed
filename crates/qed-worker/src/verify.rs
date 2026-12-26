//! Running one verify job: candidate → run → steps → sealed attestation → recorded verdict.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use qed_core::db::registry::CandidateInput;
use qed_core::db::{jobs, package_capture_retry, record, registry, runs};
use qed_core::run::{RunResult, StepKind, StepRecord, StepVerdict};
use qed_verify::pipeline::{self, Context, Observer, RunOutput};
use qed_verify::reuse;
use qed_verify::spec::Spec;
use serde_json::Value;
use sqlx::{Acquire, PgConnection, PgPool, Postgres, Transaction, pool::PoolConnection};
use tokio::time::Instant;
use uuid::Uuid;

use crate::app::App;
use crate::modules::DbModules;

mod diagnostics;

/// Writes a run's progress to `run_steps` and `run_log_chunks` as it happens, while the run's lease
/// may not have run out.
pub struct DbObserver {
    pool: PgPool,
    run: Uuid,
    seq: tokio::sync::Mutex<std::collections::HashMap<u32, Option<i32>>>,
    /// Whether the fence of the run's job's lease holds (ADR 0053, decision 10). Once it no
    /// longer does, another worker may have taken the run up and cleared its live record, which
    /// it writes again from its own steps; this worker then writes nothing more of it. Each write
    /// asks it before it starts and again right before its commit (`runs::Holds`).
    fence: runs::Holds,
}

impl DbObserver {
    /// The live record of run `run`, written while `fence` holds.
    pub fn new(pool: PgPool, run: Uuid, fence: crate::kube::Fence) -> DbObserver {
        DbObserver {
            pool,
            run,
            seq: Default::default(),
            fence: Arc::new(move || fence.holds()),
        }
    }

    /// Whether the live record may still be written.
    fn holds(&self) -> bool {
        if (self.fence)() {
            return true;
        }
        tracing::debug!(run = %self.run, "the run's lease may have run out; its live record is left as it is");
        false
    }
}

#[async_trait]
impl Observer for DbObserver {
    async fn step_started(&self, idx: u32, name: &str, kind: StepKind, command: &[String]) {
        if !self.holds() {
            return;
        }
        let started =
            runs::step_started_while(&self.pool, self.run, idx, name, kind, command, &self.fence);
        if let Err(e) = started.await {
            tracing::warn!(run = %self.run, step = name, error = %e, "could not record a step start");
        }
    }

    async fn step_log(&self, idx: u32, chunk: &[u8]) {
        if !self.holds() {
            return;
        }
        let seq = {
            let mut steps = self.seq.lock().await;
            let Some(seq) = steps.entry(idx).or_insert(Some(0)).as_mut() else {
                return;
            };
            *seq += 1;
            *seq
        };
        let store = runs::append_log_while(&self.pool, self.run, idx, seq, chunk, &self.fence);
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
        if !self.holds() {
            return;
        }
        let mark = runs::mark_live_log_truncated_while(&self.pool, self.run, idx, &self.fence);
        let _ = tokio::time::timeout(Duration::from_secs(2), mark).await;
    }

    async fn step_finished(&self, step: &StepRecord) {
        crate::metrics::step_finished(step);
        if !self.holds() {
            return;
        }
        if let Err(e) = runs::step_finished_while(&self.pool, self.run, step, &self.fence).await {
            tracing::warn!(run = %self.run, step = %step.name, error = %e, "could not record a step");
        }
    }

    async fn step_amended(&self, step: &StepRecord) {
        if !self.holds() {
            return;
        }
        if let Err(e) = runs::step_finished_while(&self.pool, self.run, step, &self.fence).await {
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
            closure_sha256: d.closure_sha256.clone(),
        })
        .collect()
}

/// Run a verify job. Errors are infrastructure failures: the job is retried with backoff. Every run
/// that finished is recorded. A pass or fail completes the job; a fault is recorded too, and the job
/// is tried again after a backoff until its attempts run out. A refusal, a fault QED's input policy
/// decided from the inputs alone, completes the job (`qed_core::refusal`). A run the cluster had no
/// room for is not recorded: its job waits for room without using an attempt.
pub async fn run(app: &App, job: &jobs::Job) -> anyhow::Result<()> {
    // Both futures are large; boxing keeps them off the caller's stack.
    if let Some(key) = crate::pair_group::lead(app, job).await {
        return Box::pin(crate::pair_group::run(app, job, key)).await;
    }
    Box::pin(run_alone(app, job)).await
}

/// A verify job as a run of its own.
pub(crate) async fn run_alone(app: &App, job: &jobs::Job) -> anyhow::Result<()> {
    // The lease is renewed from the claim on, and the run fenced by it before it is taken up:
    // adopting a stopped worker's Jobs may wait for some to go (ADR 0053, decision 10).
    let lease = Leases::renew(app, &[job]);
    let Some(p) = prepare(app, job, Some(&lease)).await? else {
        return Ok(());
    };
    // From here every error leaves the run abandoned; the job's failure records the candidate's
    // state (`jobs::fail`).
    let r = Box::pin(run_created(app, job, &p, &lease)).await;
    if r.is_err() {
        p.abandon(app, job).await?;
    }
    r
}

/// A job's candidate and its environment, before a run is made for it.
pub(crate) struct Inspected<'a> {
    pub input: CandidateInput,
    pub project_id: Option<Uuid>,
    pub external_id: String,
    pub spec: Spec,
    pub env: &'a qed_verify::env::Environment,
    pub reference: &'a qed_verify::env::Reference,
    pub reference_sha256: &'a str,
}

/// A job's candidate, its environment and the run just made for it.
pub(crate) struct Prepared<'a> {
    pub input: CandidateInput,
    pub project_id: Option<Uuid>,
    pub external_id: String,
    pub spec: Spec,
    pub env: &'a qed_verify::env::Environment,
    pub reference: &'a qed_verify::env::Reference,
    pub reference_sha256: &'a str,
    pub run_id: Uuid,
    /// The registration of the fence of a run taken up, made before it was taken up and kept
    /// until the run's directory is removed (ADR 0053, decision 10).
    pub registered: Option<crate::kube::Registered>,
}

impl Prepared<'_> {
    /// Abandon the run, when it is still the job's under its claim. Once this claim's lease ran
    /// out, the run was suspended or abandoned with it, and may since be another claim's, taken up
    /// (ADR 0053): it is left as it is.
    pub(crate) async fn abandon(&self, app: &App, job: &jobs::Job) -> anyhow::Result<()> {
        runs::abandon_claimed(&app.pool, self.run_id, job.id, job.locked_at).await
    }
}

/// Read a verify job's candidate, choose its environment and make its run. `None` when the job
/// ended without a run (its inputs changed, no environment serves it, or it is no longer
/// wanted); the job is then complete or skipped, as before.
pub(crate) async fn prepare<'a>(
    app: &'a App,
    job: &jobs::Job,
    lease: Option<&Leases>,
) -> anyhow::Result<Option<Prepared<'a>>> {
    match inspect(app, job).await? {
        Some(inspected) => create(app, job, inspected, lease).await,
        None => {
            // The suspended run this job named will not be taken up (ADR 0053).
            if let Some(suspended) = job.resume_run {
                runs::abandon_suspended(&app.pool, job.id, suspended).await?;
                crate::metrics::runs_taken_up("abandoned", 1);
            }
            Ok(None)
        }
    }
}

/// Read a verify job's candidate and choose its environment, without making a run. `None` when
/// the job ended (its inputs changed, no environment serves it, or it is no longer wanted); the
/// job is then complete or skipped. No job waits for a library replay (ADR 0058).
pub(crate) async fn inspect<'a>(
    app: &'a App,
    job: &jobs::Job,
) -> anyhow::Result<Option<Inspected<'a>>> {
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
        jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
        return Ok(None);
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
        if job.payload.get("registry_capture_retry").is_some() {
            jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
            return Ok(None);
        }
        let have: Vec<&str> = app
            .environments
            .by_id
            .values()
            .map(|(e, _, _)| e.toolchain.as_str())
            .collect();
        let why = unserved_reason(toolchain, &have);
        registry::skip_candidate_input(&app.pool, input, &why).await?;
        jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
        return Ok(None);
    };
    if let Some(retry) = job.payload.get("registry_capture_retry") {
        let allowed = crate::registry_retry::authorized(app, job, retry, input, &spec, env).await?;
        if !allowed {
            tracing::info!(job=%job.id, "registry recapture no longer authorized");
            jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
            return Ok(None);
        }
    }
    Ok(Some(Inspected {
        input,
        project_id,
        external_id,
        spec,
        env,
        reference,
        reference_sha256,
    }))
}

/// Make the run of an inspected job. `None` when its inputs are no longer current; the job is
/// then complete. A job that names a suspended run takes it up only under `lease`, the job's
/// renewed lease, which fences the run from then on (ADR 0053).
pub(crate) async fn create<'a>(
    app: &'a App,
    job: &jobs::Job,
    inspected: Inspected<'a>,
    lease: Option<&Leases>,
) -> anyhow::Result<Option<Prepared<'a>>> {
    let Inspected {
        input,
        project_id,
        external_id,
        spec,
        env,
        reference,
        reference_sha256,
    } = inspected;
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
        if let Some(suspended) = job.resume_run {
            runs::abandon_suspended(&app.pool, job.id, suspended).await?;
            crate::metrics::runs_taken_up("abandoned", 1);
        }
        jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
        return Ok(None);
    }
    // A run is taken up or made only under the job's claim, while its lease runs: one made
    // `running` after the lease ran out would be found by no lease expiry (ADR 0053, decision 10).
    let claim = runs::Claim {
        job: job.id,
        worker: &app.config.worker_id,
        locked_at: job.locked_at,
        lease_secs: app.config.lease_secs,
    };
    // A job whose worker stopped takes up the run it left, when it may, with the step Jobs that
    // worker left (ADR 0053). When they cannot be read the run is abandoned, and the reaper
    // removes them; the job then runs under a run of its own.
    let resumed = match job.resume_run {
        Some(suspended) => {
            // The run is taken up only under the job's lease, which fences it from then on, by
            // this task alone. It is abandoned without one, or while another task of this worker
            // still has it: one whose claim of the job ran out (ADR 0053, decision 10).
            let dir = app.config.work_root.join(format!("qed-run-{suspended}"));
            let registered = match (lease, &app.kube) {
                (Some(lease), Some(k)) => match k.fence(&dir, lease.fence(0)) {
                    Ok(registered) => Some(registered),
                    Err(error) => {
                        tracing::warn!(run = %suspended, error = %format!("{error:#}"),
                            "the run cannot be taken up; it is abandoned");
                        None
                    }
                },
                _ => None,
            };
            let taken = match &registered {
                Some(_) => {
                    runs::take_up(&app.pool, claim, suspended, &env.id, app.adopt_secs()).await?
                }
                None => {
                    runs::abandon_suspended(&app.pool, job.id, suspended).await?;
                    runs::TakeUp::Abandoned
                }
            };
            match (taken, registered) {
                (runs::TakeUp::Resumed(n), Some(registered)) => {
                    let resumes = u32::try_from(n).unwrap_or(u32::MAX);
                    match adopt_jobs(app, &registered, suspended, resumes).await {
                        Ok(()) => Some((suspended, registered)),
                        Err(error) => {
                            tracing::warn!(run = %suspended, error = %format!("{error:#}"),
                                "the step Jobs of the run taken up cannot be adopted; it is abandoned");
                            runs::abandon_claimed(&app.pool, suspended, job.id, job.locked_at)
                                .await?;
                            None
                        }
                    }
                }
                (runs::TakeUp::Lost, _) => return Ok(lost(job)),
                _ => None,
            }
        }
        None => None,
    };
    if job.resume_run.is_some() {
        crate::metrics::runs_taken_up(
            if resumed.is_some() {
                "resumed"
            } else {
                "abandoned"
            },
            1,
        );
    }
    let (run_id, registered) = match resumed {
        Some((run_id, registered)) => (run_id, Some(registered)),
        None => {
            let run_id = Uuid::new_v4();
            let kind = match spec {
                Spec::Pair(_) => "pair",
                Spec::Project(_) | Spec::Source(_) => "project",
            };
            if !runs::create_claimed_run(
                &app.pool,
                claim,
                run_id,
                Some(input.id),
                kind,
                "qed",
                &env.id,
            )
            .await?
            {
                return Ok(lost(job));
            }
            (run_id, None)
        }
    };
    Ok(Some(Prepared {
        input,
        project_id,
        external_id,
        spec,
        env,
        reference,
        reference_sha256,
        run_id,
        registered,
    }))
}

/// The job's claim lost it, or its lease ran out, before its run was taken up or made: no run is
/// made, and nothing is recorded. The lease expiry puts the job back, as for any lost lease.
fn lost<'a>(job: &jobs::Job) -> Option<Prepared<'a>> {
    tracing::warn!(job = %job.id,
        "the job's lease ran out before its run was made; it is left to the lease expiry");
    None
}

/// Adopt the step Jobs that the worker that ran `run` left in the cluster, for its
/// `resumes`th taking up.
async fn adopt_jobs(
    app: &App,
    registered: &crate::kube::Registered,
    run: Uuid,
    resumes: u32,
) -> anyhow::Result<()> {
    let Some(k) = &app.kube else {
        anyhow::bail!("only the Kubernetes executor adopts step Jobs");
    };
    let adopted = k.adopt(registered, resumes).await?;
    tracing::info!(%run, resumes, kept = adopted.kept, removed = adopted.removed,
        "run taken up with the step Jobs its worker left");
    Ok(())
}

// A room wait overwrites jobs.last_error and refunds the attempt. The
// previous finished run stays tied to this job across those waits.
async fn previous_pair_fault(
    pool: &sqlx::PgPool,
    candidate: Uuid,
    job: Uuid,
    environment: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select v.reason from runs r join verifications v on v.id = r.verification_id
         where r.candidate_id = $1 and r.job_id = $2 and r.environment_id = $3
           and r.kind = 'pair' and r.state = 'finished' and r.result = 'fault'
           and v.result = 'fault' and v.reason is not null
         order by r.started_at desc, r.id desc limit 1",
    )
    .bind(candidate)
    .bind(job)
    .bind(environment)
    .fetch_optional(pool)
    .await
}

pub(crate) async fn run_created(
    app: &App,
    job: &jobs::Job,
    p: &Prepared<'_>,
    lease: &Leases,
) -> anyhow::Result<()> {
    let (input, spec, env, reference, reference_sha256, run_id) = (
        p.input,
        &p.spec,
        p.env,
        p.reference,
        p.reference_sha256,
        p.run_id,
    );
    // The lease is renewed until the run's record is written; if it is lost, nothing is written.
    // Once it may have run out, the executor changes nothing of the run (ADR 0053). The run's
    // fence is this task's from before its directory is made until after it is removed, so no
    // other task of this worker makes, uses or removes it meanwhile (decision 10): a run taken up
    // has it from before it was taken up.
    let dir = app.config.work_root.join(format!("qed-run-{run_id}"));
    let _registered = match (&p.registered, &app.kube) {
        (None, Some(k)) => Some(k.fence(&dir, lease.fence(0))?),
        _ => None,
    };
    // The claim its slot leases are made under, while the run's task lives (ADR 0055).
    let _slot_claim = app.kube.as_ref().map(|k| {
        k.slot_claim(
            &dir,
            qed_core::db::slot_leases::Claim {
                job: job.id,
                worker: app.config.worker_id.clone(),
                locked_at: job.locked_at,
                run: run_id,
            },
        )
    });
    let work_dir = WorkDir::create(dir)?;
    let work = work_dir.path().to_path_buf();
    let observer = DbObserver::new(app.pool.clone(), run_id, lease.fence(0));
    // A registry that cannot be read leaves the run to build every module.
    let module_registry = match DbModules::for_candidate(&app.pool, input.id).await {
        Ok(r) => Some(r),
        Err(error) => {
            tracing::warn!(run = %run_id, %error, "the module registry is not available to this run");
            None
        }
    };
    // A run of inputs QED already gave a verdict (a sweep's sample, an environment sweep, another
    // attempt) re-checks QED's own build of them, so it builds every module from source and
    // reuses none, not even its own earlier run's (ADR 0023). When that cannot be read, the run
    // builds.
    let rechecks = registry::has_verdict(&app.pool, input)
        .await
        .inspect_err(|error| tracing::warn!(run = %run_id, %error, "could not tell whether the run re-checks a verdict; building every module"))
        .unwrap_or(true);
    // Private capture and trial selection is independent of caller input beyond the exact
    // operator allowlist. Admission failure precedes any proof stage and leaves ordinary policy.
    let base_capture = crate::dependency_base_capture::select(
        &app.config,
        &app.pool,
        env,
        spec,
        input,
        job.id,
        run_id,
    )
    .await;
    let selected_trial = crate::dependency_base_capture::select_trial(
        &app.config,
        &app.pool,
        env,
        spec,
        input,
        job.id,
        run_id,
    )
    .await;
    let admitted_trial = match selected_trial {
        Some(selected) => {
            match crate::dependency_trial::admit(app, selected, env, reference_sha256, spec, run_id)
                .await
            {
                Ok(admitted) => Some(admitted),
                Err(_) => {
                    tracing::warn!(run = %run_id, "private dependency admission was not established; using ordinary verification");
                    None
                }
            }
        }
        None => None,
    };
    let private_policy = base_capture.is_some() || admitted_trial.is_some();
    let fast_terminal = !private_policy && app.config.allows_fast_terminal_poll_canary(env, spec);
    let seed = if !private_policy && app.config.allows_early_reader_seed_canary(env, spec) {
        match spec {
            Spec::Pair(pair) => crate::kube::early_reader_seed::Seed::for_pair(&work, env, pair),
            _ => None,
        }
    } else {
        None
    };
    let spread = !private_policy && app.config.first_placement_spread.allows(env, spec);
    let selected = app
        .kube
        .as_ref()
        .filter(|_| fast_terminal || seed.is_some() || spread)
        .map(|kube| kube.run_policy(fast_terminal, seed, spread));
    let inner: &dyn pipeline::Executor = match &selected {
        Some(selected) => selected,
        None => app.executor.as_ref(),
    };
    // A small source run's steps request what its environment measured (`crate::step_memory`).
    let mut sized = crate::step_memory::Sized::new(
        inner,
        &env.id,
        app.config.interactive.step_memory.for_run(&env.id, spec),
    );
    // Only the queue's own previous outcome can select the larger tier.
    if job.attempts > 1
        && job.resume_run.is_none()
        && !private_policy
        && matches!(spec, Spec::Pair(_))
        && env.id == "v4.33.1-fc-9097e2f9"
        && let Some(kube) = &app.kube
        && kube.settings.step_memory == "10Gi"
        && kube.settings.run_memory == "20Gi"
    {
        let reason = previous_pair_fault(&app.pool, input.id, job.id, &env.id).await?;
        sized.after_build_fault(reason.as_deref().unwrap_or_default());
    }
    let executor = crate::room::Watched::new(&sized);
    let guarded = private_policy.then(|| crate::dependency_trial::GuardedExecutor {
        inner: &executor,
        bundle: admitted_trial.as_ref().map(|trial| &trial.materialized),
    });
    let effective_executor: &dyn pipeline::Executor = match &guarded {
        Some(guarded) => guarded,
        None => &executor,
    };
    let effective_env = admitted_trial
        .as_ref()
        .map(|trial| &trial.environment)
        .unwrap_or(env);
    let ctx = Context {
        env: effective_env,
        reference,
        reference_sha256: reference_sha256.to_string(),
        executor: effective_executor,
        blobs: app.blobs.as_ref(),
        observer: &observer,
        work: work.clone(),
        run_id: run_id.to_string(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: app.config.keep_exports_up_to,
        limits: Default::default(),
        allow_shared_module_replay: !private_policy
            && app.config.shared_module_replay.allows(env, spec),
        replay_memory_canary: !private_policy
            && app.kube.is_some()
            && app.config.allows_replay_memory_canary(env, spec),
        stage_codec_canary: !private_policy
            && app.kube.is_some()
            && app.config.allows_stage_codec_canary(env, spec),
        comparator_derive_canary: !private_policy
            && app.kube.is_some()
            && app.config.allows_comparator_derive_canary(env, spec),
        warm_placement_canary: !private_policy
            && app.kube.is_some()
            && app.config.allows_warm_placement_canary(env, spec),
        pair_readers_prestage_canary: !private_policy
            && app.kube.is_some()
            && app.config.allows_pair_readers_prestage_canary(env, spec),
        analyzer: &app.analyzer,
        modules: module_registry
            .as_ref()
            .filter(|_| !rechecks && !private_policy)
            .map(|r| r as &dyn qed_verify::reuse::ModuleRegistry),
    };
    let started = std::time::Instant::now();
    let registry_source = match (app.registry_packages.as_ref(), spec) {
        (Some(runtime), Spec::Project(project)) => {
            match runtime.select(&app.pool, input, project, env).await {
                Ok(Some(rule)) => Some((runtime, rule)),
                Ok(None) => None,
                Err(error) => {
                    tracing::warn!(run=%run_id, %error, "registry source selection unavailable; using ordinary verification");
                    None
                }
            }
        }
        _ => None,
    };
    let out = match spec {
        Spec::Pair(p) => {
            if let Some(admitted) = &admitted_trial {
                Box::pin(pipeline::run_pair_verified_dependencies(
                    &ctx,
                    p,
                    &admitted.policy(),
                ))
                .await
            } else if base_capture.is_some() {
                Box::pin(pipeline::run_pair_capture_dependency_base(&ctx, p)).await
            } else if app.config.fc_post_seal && job.resume_run.is_none() {
                Box::pin(pipeline::run_pair_for_seal(&ctx, p)).await
            } else {
                Box::pin(pipeline::run_pair(&ctx, p)).await
            }
        }
        Spec::Project(p) => match registry_source {
            Some((runtime, _)) => {
                Box::pin(pipeline::run_registry_project(
                    &ctx,
                    p,
                    runtime.profile(),
                    runtime,
                ))
                .await
            }
            None => Box::pin(pipeline::run_project(&ctx, p)).await,
        },
        // A course draft's job asks for what the course's rules follow (ADR 0014).
        Spec::Source(s) => {
            let course = job.payload["course"].as_bool() == Some(true);
            Box::pin(pipeline::run_source(&ctx, s, course)).await
        }
    };
    app.executor.finish(&work).await;
    if let Some(refusal) = executor.refused() {
        return wait_for_room(app, job, run_id, &refusal).await;
    }
    let out = out?;
    if lease.lost(0) {
        anyhow::bail!("the job's lease was lost during the run; another worker has it");
    }
    let att = &out.attestation;
    let record_intent = match &admitted_trial {
        Some(trial) => {
            trial.check_record(&out)?;
            record::RecordIntent::PrivateDependencyTrial {
                owner_id: trial.owner(),
                job_id: job.id,
                expected: out.dependency_record.as_ref(),
            }
        }
        None => match base_capture {
            Some(owner_id) => record::RecordIntent::PrivateBaseCapture {
                owner_id,
                job_id: job.id,
            },
            None => record::RecordIntent::Ordinary,
        },
    };
    let before_commit = std::time::Instant::now();
    let (recorded, marker) =
        record_run(app, job, p, &out, record_intent, registry_source, started).await?;
    // The job is done, or queued again after a fault and maybe claimed anew: renew it no more.
    lease.done(0);
    crate::modules::count_outcomes(att, module_registry.as_ref(), rechecks || private_policy);
    // The immutable registry capture is a separate post-verdict operation. No
    // storage or admission error changes a project's ordinary recorded result.
    if let (Some((runtime, rule)), Some(capture)) = (registry_source, &out.registry_package) {
        let stored = runtime
            .store_verified_capture(
                &app.pool,
                input,
                recorded.verification_id,
                run_id,
                att,
                rule,
                capture,
                &work,
            )
            .await;
        if let Err(error) = &stored {
            tracing::warn!(run=%run_id, %error, "public registry package capture could not be stored");
        }
        if let Some(marker) = marker {
            crate::registry_retry::finish_marker(
                app,
                marker,
                recorded.verification_id,
                stored.is_ok(),
            )
            .await;
        }
    }
    // Only now, with the verdict recorded and the job done, the compiled modules a later run may
    // reuse: storing them can neither delay the verdict nor cost the job its lease.
    let n = if base_capture.is_some() && att.claim.result != qed_core::run::RunResult::Pass {
        0
    } else {
        record_reusable(app, &work, recorded.verification_id, att).await
    };
    if n > 0 {
        let visibility = match module_registry.as_ref().and_then(DbModules::viewer) {
            Some(_) => "private",
            None => "public",
        };
        crate::metrics::modules_recorded(visibility, n);
    }
    if let Spec::Pair(spec) = spec
        && diagnostics::selected(att)
    {
        diagnostics::after_commit(
            app,
            &ctx,
            spec,
            &out,
            recorded.verification_id,
            before_commit,
        )
        .await;
    }
    Ok(())
}

/// Record a finished run in one transaction: its attestation, its verdict and its log entry, and
/// the end of its job, done or queued again after a fault, and done with its refusal recorded
/// after a refusal. A selected registry source also leaves
/// its capture marker in the same transaction. Nothing is written when the job's lease was lost.
pub(crate) async fn record_run(
    app: &App,
    job: &jobs::Job,
    p: &Prepared<'_>,
    out: &RunOutput,
    record_intent: record::RecordIntent<'_>,
    registry_source: Option<(
        &crate::registry_packages::RegistryRuntime,
        &qed_core::package::RegistrySourceRule,
    )>,
    started: std::time::Instant,
) -> anyhow::Result<(record::Recorded, Option<Uuid>)> {
    let (input, project_id, external_id, env, run_id) = (
        p.input,
        p.project_id,
        p.external_id.as_str(),
        p.env,
        p.run_id,
    );
    let att = &out.attestation;
    record_intent.check_attestation(att)?;
    let ordinary = matches!(record_intent, record::RecordIntent::Ordinary);
    let bytes = att.canonical_bytes()?;
    app.blobs.put(bytes).await?;
    let mut tx = app.pool.begin().await?;
    anyhow::ensure!(
        jobs::lock_running(&mut tx, job.id, &app.config.worker_id, job.locked_at).await?,
        "the job's lease was lost before the result was recorded"
    );
    // Every slot lease the record names is this claim's and ended, or nothing is recorded (ADR
    // 0055; `slot_leases::record`).
    let leases = crate::slots::leases_of(&att.steps)?;
    qed_core::db::slot_leases::record(
        &mut tx,
        &qed_core::db::slot_leases::Claim {
            job: job.id,
            worker: app.config.worker_id.clone(),
            locked_at: job.locked_at,
            run: run_id,
        },
        &leases,
    )
    .await?;
    let rows = declaration_rows(out);
    let recorded = record::record_with_intent(
        &mut tx,
        run_id,
        Some(input),
        project_id,
        att,
        &rows,
        &out.ancestry,
        record_intent,
    )
    .await?;
    // A course draft's run always gets a graph row: the site takes a passing run without one for
    // a run from before graphs and queues it again. A run that made no graph (its analysis did not
    // finish) gets an empty one marked cut, which the course's rules read as a fault.
    let course = job.payload["course"].as_bool() == Some(true);
    match (&out.module_graph, course) {
        (Some(g), _) => {
            record::insert_module_graph(&mut tx, recorded.verification_id, g).await?;
        }
        (None, true) => {
            let none = qed_core::learn_rules::ModuleGraph {
                refs: Default::default(),
                cut: true,
            };
            record::insert_module_graph(&mut tx, recorded.verification_id, &none).await?;
        }
        (None, false) => {}
    }
    // The verdict may answer later identical inputs (ADR 0055 decision 7), and supersedes the
    // candidate's earlier ones. A private trial or capture changes nothing there.
    if ordinary {
        let key = crate::input_cache::run_key(app, &p.spec, env, p.reference_sha256, course, att)
            .unwrap_or_else(|error| {
                tracing::warn!(run = %run_id, %error, "no key for the identical-input cache");
                None
            });
        crate::input_cache::record(
            &mut tx,
            input.id,
            recorded.verification_id,
            att,
            key.as_deref(),
        )
        .await?;
    }
    // A durable marker commits with the ordinary proof. A savepoint isolates
    // any capture bookkeeping error from the proof verdict itself.
    let marker = match registry_source {
        Some((runtime, rule)) if att.claim.result == RunResult::Pass && !att.claim.conditional => {
            let materializing = out.registry_package.is_some();
            let expected = if materializing {
                StepVerdict::Ok
            } else {
                StepVerdict::Fault
            };
            let capture = att.steps.iter().find(|s| {
                s.name == "capture:registry-package" && !s.counts && s.verdict == expected
            });
            match capture {
                Some(capture) => {
                    crate::registry_retry::record_marker(
                        &mut tx,
                        runtime,
                        package_capture_retry::CaptureAttempt {
                            input,
                            verification_id: recorded.verification_id,
                            job_id: job.id,
                            environment: &env.id,
                            rule,
                            materializing,
                            refused: qed_core::refusal::of_step(capture).is_some(),
                        },
                    )
                    .await
                }
                None => None,
            }
        }
        _ => None,
    };
    // A refusal ends the job at once; any other fault is tried again while attempts remain. The
    // refusal is recorded under the verifier this worker runs, for the fault sweep, only when the
    // job let the candidate choose its environment as the sweep does. A job that names one, such
    // as an environment sweep's, may have been refused where the candidate would not run.
    let verifier = crate::refusal::verifier(app);
    let chose = job.payload["environment"].as_str().is_none();
    let finished = qed_core::db::refusals::finish_job(
        &mut tx,
        job.id,
        &app.config.worker_id,
        input,
        recorded.verification_id,
        att,
        chose.then_some(verifier.as_str()),
    )
    .await?;
    if !finished {
        tx.rollback().await?;
        p.abandon(app, job).await?;
        anyhow::bail!(
            "the job's lease was lost before the result was recorded; nothing was written"
        );
    }
    if diagnostics::selected(att) {
        diagnostics::reserve(&mut tx, recorded.verification_id, job.id).await?;
    }
    tx.commit().await?;
    crate::metrics::run_finished(att.claim.result.as_str(), started.elapsed().as_secs_f64());
    tracing::info!(candidate = %external_id, run = %run_id, result = att.claim.result.as_str(), seq = recorded.log_entry.seq,
        attestation = %att.attestation_sha256, "recorded");
    Ok((recorded, marker))
}

/// A run's work directory, removed when the run is over, on every path out of it.
pub(crate) struct WorkDir(PathBuf);

impl WorkDir {
    /// A run's directory, empty: a run taken up from a stopped worker in the same pod finds the
    /// one it left (ADR 0053), and starts from its first step.
    pub(crate) fn create(path: PathBuf) -> anyhow::Result<WorkDir> {
        match std::fs::remove_dir_all(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        std::fs::create_dir_all(&path)?;
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        Ok(WorkDir(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The leases of jobs a worker runs, renewed every third of `QED_LEASE_SECS` until each job's own
/// record is written or the job is back in the queue. A job whose lease is lost records nothing.
/// Dropping it stops the renewal, on every way out of a run, a panic included: a job whose run
/// ended without a record is then left to the lease expiry (`jobs::release_expired`), never held
/// `running` by a renewal that outlives its run.
/// A job whose lease is renewed, under the claim of its mark (`jobs::Job::locked_at`).
type Renewed = (Uuid, Option<chrono::DateTime<chrono::Utc>>);

pub(crate) struct Leases {
    renewing: Arc<Mutex<Vec<Option<Renewed>>>>,
    lost: Vec<Arc<AtomicBool>>,
    fences: Vec<crate::kube::Fence>,
    task: tokio::task::JoinHandle<()>,
}

impl Leases {
    /// Renew the leases of the jobs `held` under their claims, from now on; job `k` is `held[k]`.
    /// Each job's fence runs from when its claim was asked for.
    pub(crate) fn renew(app: &App, held: &[&jobs::Job]) -> Leases {
        let renewing = Arc::new(Mutex::new(
            held.iter()
                .map(|j| Some((j.id, j.locked_at)))
                .collect::<Vec<_>>(),
        ));
        let lost: Vec<Arc<AtomicBool>> = held.iter().map(|_| Arc::default()).collect();
        let pool = app.pool.clone();
        let worker = app.config.worker_id.clone();
        let lease = app.config.lease_secs;
        let fences: Vec<crate::kube::Fence> = held
            .iter()
            .map(|j| {
                crate::kube::Fence::since(lease, j.claimed.unwrap_or_else(std::time::Instant::now))
            })
            .collect();
        let task = {
            let renewing = renewing.clone();
            let lost = lost.clone();
            let fences = fences.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs((lease / 3).max(1) as u64)).await;
                    let ids: Vec<Option<Renewed>> =
                        renewing.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    for (k, id) in ids.into_iter().enumerate() {
                        let Some((id, locked_at)) = id else { continue };
                        if lost[k].load(Ordering::SeqCst) {
                            continue;
                        }
                        let sent = std::time::Instant::now();
                        match jobs::heartbeat(&pool, id, &worker, locked_at, lease).await {
                            Ok(true) => fences[k].renewed(sent),
                            Ok(false) => {
                                fences[k].revoke();
                                lost[k].store(true, Ordering::SeqCst)
                            }
                            Err(e) => {
                                tracing::warn!(job = %id, error = %e, "lease renewal failed; retrying")
                            }
                        }
                    }
                }
            })
        };
        Leases {
            renewing,
            lost,
            fences,
            task,
        }
    }

    /// While job `k`'s lease may not have run out (ADR 0053, decision 10).
    pub(crate) fn fence(&self, k: usize) -> crate::kube::Fence {
        self.fences[k].clone()
    }

    /// Whether job `k`'s lease was lost: another worker may hold the job.
    pub(crate) fn lost(&self, k: usize) -> bool {
        self.lost[k].load(Ordering::SeqCst)
    }

    /// Job `k`'s record is written, or the job went back: its lease is no longer renewed.
    pub(crate) fn done(&self, k: usize) {
        if let Some(slot) = self
            .renewing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(k)
        {
            *slot = None;
        }
    }
}

impl Drop for Leases {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Store each module a run built and record it, one module at a time, each in a transaction of
/// its own, after the verification they come from is recorded. Storing takes at most
/// `QED_MODULE_CACHE_SECS` in all; what is recorded by then stays, and the rest is left out. Uploads
/// and the whole database attempt use the remaining budget. PostgreSQL also bounds the insert
/// and commit with transaction-local statement timeouts. Only confirmed commits are counted;
/// an interrupted or failed attempt closes its connection without returning it to the pool.
pub(crate) async fn record_reusable(
    app: &App,
    work: &Path,
    verification: Uuid,
    att: &qed_core::attestation::Attestation,
) -> u64 {
    let budget = Duration::from_secs(app.config.module_cache_secs);
    let deadline = Instant::now() + budget;
    let status = qed_core::module::status(att);
    let mut added = 0;
    for built in reuse::recordable_files(work, att) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            tracing::warn!(%verification, recorded = added, "storing the run's compiled modules took longer than {} s; the rest are left out", budget.as_secs());
            break;
        }
        let module = built.module.inputs.module.clone();
        let timeout = left.min(reuse::STORE_TIMEOUT);
        let Some(stored) = reuse::store(app.blobs.as_ref(), built, timeout).await else {
            continue;
        };
        match record_one(app, verification, status, &stored, deadline).await {
            Ok(n) => added += n,
            Err(error) => {
                tracing::warn!(%verification, module, %error, "a compiled module could not be recorded");
            }
        }
    }
    added
}

/// Record one stored module in a transaction of its own. A key whose records hold other bytes
/// is reported: QED's builds are meant to be reproducible, and a re-check that builds a recorded
/// module again is how that is seen.
async fn record_one(
    app: &App,
    verification: Uuid,
    status: &str,
    stored: &reuse::Stored,
    deadline: Instant,
) -> anyhow::Result<u64> {
    let modules = crate::modules::new_modules(std::slice::from_ref(stored));
    let n = cache_transaction(&app.pool, deadline, async |conn| {
        let mut tx = conn.begin().await?;
        let result: anyhow::Result<u64> = async {
            cache_statement_timeout(&mut tx, deadline).await?;
            let n = qed_core::db::modules::record(&mut tx, verification, status, &modules).await?;
            cache_statement_timeout(&mut tx, deadline).await?;
            Ok(n)
        }
        .await;
        match result {
            Ok(n) => {
                tx.commit().await?;
                Ok(n)
            }
            Err(e) => {
                tx.rollback().await?;
                Err(e)
            }
        }
    })
    .await?;
    let m = &stored.module;
    // Rebuild diagnostics are optional. A committed row counts even when the diagnostic read
    // fails or its time is up. This read is outside a transaction.
    let others = match tokio::time::timeout_at(
        deadline,
        qed_core::db::modules::other_builds(&app.pool, &m.key, &m.compiled_sha256),
    )
    .await
    {
        Ok(Ok(others)) => others,
        Ok(Err(error)) => {
            tracing::warn!(%verification, key = %m.key, %error, "could not compare module rebuilds");
            return Ok(n);
        }
        Err(_) => {
            tracing::warn!(%verification, key = %m.key, "module rebuild comparison exceeded the cache budget");
            return Ok(n);
        }
    };
    if !others.is_empty() {
        tracing::warn!(%verification, key = %m.key, module = %m.inputs.module, built = %m.compiled_sha256,
            recorded = ?others, "a module built again to other bytes than its record");
        crate::metrics::module_rebuilt("different");
    } else if n == 0 {
        crate::metrics::module_rebuilt("same");
    }
    Ok(n)
}

/// The borrowed connection must never return to the pool if the transaction's outcome is
/// uncertain. This also covers cancellation of the caller, not just the cache deadline.
struct CacheConnection {
    conn: PoolConnection<Postgres>,
    confirmed: bool,
}

impl Drop for CacheConnection {
    fn drop(&mut self) {
        if !self.confirmed {
            self.conn.close_on_drop();
        }
    }
}

/// Bound acquisition and the entire transaction, including BEGIN and cleanup. Server statement
/// timeouts alone do not bound transport waits. On interruption the guard tells SQLx to close
/// the connection instead of lending it to another caller.
async fn cache_transaction<T>(
    pool: &PgPool,
    deadline: Instant,
    run: impl AsyncFnOnce(&mut PgConnection) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let conn = tokio::time::timeout_at(deadline, pool.acquire()).await??;
    anyhow::ensure!(Instant::now() < deadline, "module cache budget elapsed");
    let mut conn = CacheConnection {
        conn,
        confirmed: false,
    };
    let result = tokio::time::timeout_at(deadline, run(&mut conn.conn)).await??;
    conn.confirmed = true;
    Ok(result)
}

/// Limit the next statement by the budget left. The timeout is local to this transaction and
/// PostgreSQL resets it on commit or rollback, before the connection returns to the pool.
async fn cache_statement_timeout(
    tx: &mut Transaction<'_, Postgres>,
    deadline: Instant,
) -> anyhow::Result<()> {
    let left = deadline.saturating_duration_since(Instant::now());
    anyhow::ensure!(!left.is_zero(), "module cache budget elapsed");
    // PostgreSQL measures statement_timeout in milliseconds. Zero would turn it off.
    let ms = left.as_millis().clamp(1, i32::MAX as u128);
    sqlx::query("select set_config('statement_timeout', $1, true)")
        .bind(format!("{ms}ms"))
        .execute(&mut **tx)
        .await?;
    anyhow::ensure!(Instant::now() < deadline, "module cache budget elapsed");
    Ok(())
}

/// Put the job back: the cluster had no room for its run, so nothing was judged. The run is
/// abandoned and no attempt is used. The job ends if the next backoff would exhaust
/// `QED_ROOM_WAIT_SECS`, and its candidate is a fault that says why (`jobs::wait_for_room`).
pub(crate) async fn wait_for_room(
    app: &App,
    job: &jobs::Job,
    run: Uuid,
    refusal: &crate::room::NoRoom,
) -> anyhow::Result<()> {
    let why = refusal.why.as_str();
    let refused_secs = i64::try_from(refusal.waited.as_secs()).unwrap_or(i64::MAX);
    let worker = &app.config.worker_id;
    let limit = app.config.room_wait_secs;
    let waited = jobs::wait_for_room_claimed(
        &app.pool,
        job.id,
        worker,
        job.locked_at,
        why,
        refused_secs,
        limit,
    )
    .await?;
    match waited {
        Some(jobs::RoomWait::Queued { after_secs }) => {
            crate::metrics::room_wait("queued");
            tracing::info!(job = %job.id, %run, after_secs, why, "no room in the cluster; the job waits");
        }
        Some(jobs::RoomWait::Ended) => {
            crate::metrics::room_wait("ended");
            tracing::warn!(job = %job.id, %run, why, "the next backoff would exhaust the job's wait for room");
        }
        None => anyhow::bail!(
            "the job's lease was lost while its run waited for room; another worker has it"
        ),
    }
    Ok(())
}

/// Why a candidate was skipped for want of an environment. The worker has no public origin, so
/// the link is the path on the site where the reason is shown.
fn unserved_reason(toolchain: Option<&str>, have: &[&str]) -> String {
    let have = have.join(", ");
    match toolchain {
        Some(t) => format!(
            "QED has no environment for {}; it checks {have}. See /toolchains for the releases QED checks.",
            t.trim()
        ),
        None => format!(
            "QED could not tell which Lean toolchain this needs; it checks {have}. See /toolchains for the releases QED checks."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::NoRoom;
    use qed_verify::local::{Command, Outcome};

    /// A finished step `idx` of run's live record, with `reason` to tell its writes apart.
    fn finished_step(idx: u32, reason: &str) -> StepRecord {
        serde_json::from_value(serde_json::json!({
            "idx": idx, "name": format!("build:{idx}"), "kind": "build", "command": [],
            "image": "i", "sandbox": "none", "started_at": "2026-12-19T00:00:00Z",
            "finished_at": "2026-12-19T00:00:01Z", "wall_ms": 0, "cpu_ms": 0,
            "peak_memory_bytes": 0, "exit_code": 0, "signal": null, "verdict": "ok",
            "reason": reason, "log": null, "outputs": {}
        }))
        .unwrap()
    }

    /// Every write the observer makes for step `idx`.
    async fn observe_step(observer: &DbObserver, idx: u32) {
        observer
            .step_started(idx, &format!("build:{idx}"), StepKind::Build, &[])
            .await;
        observer.step_log(idx, b"line\n").await;
        observer.step_log_truncated(idx).await;
        observer.step_finished(&finished_step(idx, "first")).await;
    }

    /// Run `run`'s live record: each step's index, state, reason, whether its live log was cut
    /// short, and how many live log chunks it has.
    async fn live_record(pool: &PgPool, run: Uuid) -> Vec<(i32, String, String, bool, i64)> {
        sqlx::query_as(
            "select s.idx, s.state, coalesce(s.reason, ''), coalesce(s.log_truncated, false),
                    (select count(*) from run_log_chunks c
                     where c.run_id = s.run_id and c.step_idx = s.idx)
             from run_steps s where s.run_id = $1 order by s.idx",
        )
        .bind(run)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    /// A run's live record is written while its lease's fence holds, and not at all once the fence
    /// is revoked or may have run out on the worker's clock: by then another worker may have taken
    /// the run up and cleared the record, which it writes again from its own steps (ADR 0053,
    /// decision 10).
    #[tokio::test]
    async fn the_live_record_is_written_only_while_the_lease_holds() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        sqlx::query("insert into environments (id, toolchain) values ('live-test', 'test')")
            .execute(&pool)
            .await
            .unwrap();
        let run = Uuid::new_v4();
        runs::create_run(&pool, run, None, None, "project", "qed", "live-test")
            .await
            .unwrap();
        let fence = crate::kube::Fence::new(60);
        let observer = DbObserver::new(pool.clone(), run, fence.clone());
        observe_step(&observer, 0).await;
        observer
            .step_started(1, "build:1", StepKind::Build, &[])
            .await;
        let written = live_record(&pool, run).await;
        assert_eq!(
            written,
            vec![
                // Step 0's live log was marked cut while it ran, and its end keeps the mark.
                (0, "done".to_string(), "first".to_string(), true, 1),
                (1, "running".to_string(), String::new(), false, 0),
            ]
        );
        // The worker's lease is lost, or it put the job back, while step 1 runs: its log, the
        // cut of its log and its end are not written, nor anything after.
        fence.revoke();
        observer.step_log(1, b"line\n").await;
        observer.step_log_truncated(1).await;
        observer.step_finished(&finished_step(1, "first")).await;
        observer.step_amended(&finished_step(0, "amended")).await;
        observe_step(&observer, 2).await;
        assert_eq!(live_record(&pool, run).await, written);
        // A lease that may have run out by the worker's own clock, without a revocation.
        let late = Uuid::new_v4();
        runs::create_run(&pool, late, None, None, "project", "qed", "live-test")
            .await
            .unwrap();
        let asked = std::time::Instant::now() - Duration::from_secs(60);
        let observer = DbObserver::new(pool.clone(), late, crate::kube::Fence::since(60, asked));
        observe_step(&observer, 0).await;
        assert_eq!(live_record(&pool, late).await, vec![]);
    }

    #[test]
    fn the_skip_reason_names_the_releases_and_links_the_toolchains_page() {
        let have = ["leanprover/lean4:v4.36.0", "leanprover/lean4:v4.37.0"];
        assert_eq!(
            unserved_reason(Some(" leanprover/lean4:v4.99.0 "), &have),
            "QED has no environment for leanprover/lean4:v4.99.0; it checks leanprover/lean4:v4.36.0, leanprover/lean4:v4.37.0. See /toolchains for the releases QED checks."
        );
        assert!(
            unserved_reason(None, &have).ends_with("See /toolchains for the releases QED checks.")
        );
    }

    /// A deadline can expire while waiting inside a transaction independently of PostgreSQL's
    /// statement timer. The connection from such an attempt must not return to the pool.
    #[tokio::test]
    async fn a_timed_out_cache_transaction_closes_its_connection() -> anyhow::Result<()> {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("DATABASE_URL not set; skipped");
            return Ok(());
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await?;
        let first: i32 = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&pool)
            .await?;
        let mut entered = false;
        let result = cache_transaction(
            &pool,
            Instant::now() + Duration::from_millis(500),
            async |conn| {
                let tx = conn.begin().await?;
                entered = true;
                tokio::time::sleep(Duration::from_secs(2)).await;
                tx.rollback().await?;
                Ok(())
            },
        )
        .await;
        assert!(entered, "the transaction began before the deadline");
        assert!(result.is_err(), "the stalled transaction must time out");
        let next: i32 = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&pool)
            .await?;
        assert_ne!(next, first, "the timed-out backend is not reused");
        pool.close().await;
        Ok(())
    }

    /// Refuses every step for lack of room, as the cluster did on 7 Dec 2026.
    struct Full;

    #[async_trait]
    impl qed_verify::pipeline::Executor for Full {
        async fn run(
            &self,
            _cmd: Command,
            _log: tokio::sync::mpsc::Sender<Vec<u8>>,
        ) -> anyhow::Result<Outcome> {
            Err(NoRoom::new(
                "the cluster refused the run's volume: exceeded quota: qed-verify",
                Duration::ZERO,
            )
            .into())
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

    /// Panics in its first step, as a bug in the worker might.
    struct Panics;

    #[async_trait]
    impl qed_verify::pipeline::Executor for Panics {
        async fn run(
            &self,
            _cmd: Command,
            _log: tokio::sync::mpsc::Sender<Vec<u8>>,
        ) -> anyhow::Result<Outcome> {
            panic!("a step's executor panicked")
        }
        fn sandbox(&self) -> String {
            "panics".into()
        }
        fn image(&self) -> String {
            "image".into()
        }
        fn host(&self) -> String {
            "host".into()
        }
    }

    /// A run that panics stops renewing its job's lease, so the job does not stay `running` while
    /// the worker lives: the lease runs out, and the job goes back to the queue as an
    /// interruption, its run abandoned and its candidate queued.
    #[tokio::test]
    async fn a_run_that_panics_lets_its_lease_run_out() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let mut app = crate::testing::app(&pool, root.path(), Arc::new(Panics), None, "M=1");
        // Renewed every second, a lease of 3 s would never run out.
        app.config.lease_secs = 3;
        let app = Arc::new(app);
        let (candidate, id) = crate::testing::pair(&pool, "pair").await;
        let job = jobs::claim(&pool, "w", &["verify".to_string()], &["M".to_string()], 3)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.id, id);
        let ran = {
            let app = app.clone();
            tokio::spawn(async move { run(&app, &job).await })
        };
        assert!(ran.await.unwrap_err().is_panic());
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(jobs::release_expired(&pool, false).await.unwrap(), 1);
        let (state, attempts, interruptions): (String, i32, i32) =
            sqlx::query_as("select state, attempts, interruptions from jobs where id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((state.as_str(), attempts, interruptions), ("queued", 0, 1));
        let runs: Vec<String> = sqlx::query_scalar("select state from runs where job_id = $1")
            .bind(id)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(runs, ["abandoned"]);
        let cand: String = sqlx::query_scalar("select state from candidates where id = $1")
            .bind(candidate)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(cand, "queued");
    }

    #[tokio::test]
    async fn a_room_wait_does_not_forget_a_previous_solution_build_fault() {
        let Some(pool) = crate::testing::pool().await else {
            return;
        };
        let (candidate, job) = crate::testing::pair(&pool, "oom").await;
        let env = "v4.33.1-fc-9097e2f9";
        let reason = "build:solution: out of memory: the step used all of the 10240 MiB it may use";
        sqlx::query("insert into environments (id, toolchain) values ($1, 'test')")
            .bind(env)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "with v as (insert into verifications (verifier_version, started_at, finished_at, result, reason, attestation, attestation_sha256)
             values ('test', now(), now(), 'fault', $4, '{}', repeat('e', 64)) returning id)
             insert into runs (id,candidate_id,job_id,kind,environment_id,state,result,verification_id,finished_at)
             select gen_random_uuid(),$1,$2,'pair',$3,'finished','fault',id,now() from v")
            .bind(candidate).bind(job).bind(env).bind(reason).execute(&pool).await.unwrap();
        sqlx::query("update jobs set attempts=1,last_error='waiting for room' where id=$1")
            .bind(job)
            .execute(&pool)
            .await
            .unwrap();
        let claimed = jobs::claim(&pool, "w", &["verify".to_string()], &["M".to_string()], 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.attempts, 2);
        assert_eq!(
            previous_pair_fault(&pool, candidate, claimed.id, env)
                .await
                .unwrap()
                .as_deref(),
            Some(reason)
        );
        assert_eq!(
            previous_pair_fault(&pool, candidate, Uuid::new_v4(), env)
                .await
                .unwrap(),
            None
        );
    }

    /// A run the cluster has no room for records no verdict and no fault: its job goes back to
    /// the queue with its attempts as they were, and the item says it waits for room.
    #[tokio::test]
    async fn a_run_without_room_waits_and_records_nothing() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let app = crate::testing::app(&pool, root.path(), Arc::new(Full), None, "M=1");
        let (candidate, id) = crate::testing::pair(&pool, "pair").await;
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
        let modules: i64 = sqlx::query_scalar("select count(*) from module_records")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(modules, 0, "no modules are recorded for a room refusal");
        assert!(
            std::fs::read_dir(&app.config.work_root)
                .unwrap()
                .next()
                .is_none()
        );
    }
}
