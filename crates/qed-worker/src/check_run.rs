//! Checks of submitted exports: the run kind `export` (ADR 0056, Work 6; docs/verification.md,
//! "Checks of submitted exports").
//!
//! A check job names one row of `export_checks`, which the intake made with
//! `qed_core::db::export_checks::create`. The worker that claims it:
//!
//! 1. checks the gates again (`QED_EXPORT_CHECKS` and the defect records), since a check may have
//!    waited;
//! 2. reads the export as stored and checks it against the request's SHA-256 and length;
//! 3. has QED's reader write the canonical export and the trusted analysis ([`seams::Reader`]); a
//!    refusal ends the check without a run;
//! 4. answers a repeated private request from #325's table ([`seams::Reuse`]);
//! 5. opens the run, and runs no kernel when every new declaration is a known entry
//!    ([`seams::Registry`]);
//! 6. runs the counted kernels in a warm slot ([`seams::Kernels`] on the lane) or, when no slot
//!    can take it, with slots off, or after a fault in the lane, as one-shot step pods
//!    ([`steps::StepKernels`]), by decision 4's rules (`export_check::rules`): 30 s of CPU per
//!    counted kernel, or the step limit for a request with the opt-in, reserved from the account's
//!    budget at each start;
//! 7. journals the counted result ([`seams::CountedJournal`]; until the journal exists the answer
//!    waits for the seal), runs the advisory steps with 30 s of CPU each, trimmed while the
//!    backlog passes an hour ([`seams::Advisory`]), and seals and records the run, which ends
//!    the check and starts the account's next queued one in the same transaction.
//!
//! Every write is fenced by the job's claim, and the job's lease is renewed while the check runs.
//! Nothing here starts unless `QED_EXPORT_CHECKS` names an environment.

pub mod seams;
pub mod steps;
#[cfg(test)]
pub(crate) mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use prometheus::{
    Histogram, HistogramOpts, HistogramVec, IntCounter, IntCounterVec, IntGauge, Opts,
};
use qed_core::attestation::{
    self, Attestation, CanonicalExport, EnvironmentRecord, Evidence, ExportAttempt,
    ExportCheckRecord, ExportKernel, ExportLibrary, ExportRef, ExportSubject, ReusedEntry, RunInfo,
    Subject,
};
use qed_core::blob::BlobStore;
use qed_core::db::export_checks::{self as db, Begin, Check, End, Outcome, Reserve};
use qed_core::db::jobs;
use qed_core::db::runs::Claim;
use qed_core::export_check::rules::{self, Attempt, Counted, KernelEnd, Next};
use qed_core::export_check::{
    Code, JOB_KIND, Path as CheckPath, Refusal, Request, Serving, defects, reuse,
};
use qed_core::run::{RunResult, StepKind, StepRecord, StepVerdict};
use qed_verify::pipeline::Observer;
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::{Notify, watch};
use uuid::Uuid;

use seams::{
    Advisory, CountedJournal, KernelJob, KernelRun, Kernels, Read, ReadError, Reader, Registry,
    Reuse,
};

/// The cost class of a check job: checks are small, and the claim names it alone.
const CLASS: &str = "S";
/// How often the loop looks for check jobs without a notification.
const POLL: Duration = Duration::from_secs(2);
/// How often the queue's deadlines, promotions and lost checks are looked at.
const HOUSEKEEPING: Duration = Duration::from_millis(500);
/// The channel of `jobs_notify_export_check` (migration 0452).
pub const JOB_CHANNEL: &str = "qed_export_check_job";
/// Checks one worker runs at once unless `QED_EXPORT_CHECK_RUNS` says otherwise.
const DEFAULT_RUNS: usize = 4;
const MOST_RUNS: usize = 64;

/// How many checks a worker runs at once (`QED_EXPORT_CHECK_RUNS`, 4 by default).
pub fn runs_at_once(var: &impl Fn(&str) -> Option<String>) -> anyhow::Result<usize> {
    match var("QED_EXPORT_CHECK_RUNS") {
        None => Ok(DEFAULT_RUNS),
        Some(v) => v
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=MOST_RUNS).contains(n))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "QED_EXPORT_CHECK_RUNS is {v:?}: give a whole number from 1 to {MOST_RUNS}"
                )
            }),
    }
}

/// What runs checks of submitted exports.
pub struct Checker {
    pub pool: PgPool,
    pub worker: String,
    pub lease_secs: i64,
    pub work_root: PathBuf,
    pub serving: Serving,
    pub blobs: Arc<dyn BlobStore>,
    pub kube: Option<Arc<crate::kube::KubeExecutor>>,
    /// Each environment the worker mounts, as an attestation names it.
    pub environments: BTreeMap<String, EnvironmentRecord>,
    pub defects: &'static [defects::DefectRecord],
    pub reader: Arc<dyn Reader>,
    pub slots: Arc<dyn Kernels>,
    pub steps: Arc<dyn Kernels>,
    pub registry: Arc<dyn Registry>,
    pub reuse: Arc<dyn Reuse>,
    pub advisory: Arc<dyn Advisory>,
    pub journal: Arc<dyn CountedJournal>,
    /// Whether a trimmed advisory mode passed ADR 0052 decision 3's gate. None has yet.
    pub trimmed_qualified: bool,
}

impl Checker {
    /// The checker of `app`'s worker, serving what `serving` names, with what production has of
    /// each seam today ([`seams`]).
    pub fn of_app(app: &crate::app::App, serving: Serving) -> Checker {
        let mut environments = BTreeMap::new();
        let mut kernels = BTreeMap::new();
        for (id, (env, reference, _)) in &app.environments.by_id {
            environments.insert(id.clone(), environment_record(env, &reference.lean_githash));
            kernels.insert(id.clone(), steps::counted(&env.kernels));
        }
        Checker {
            pool: app.pool.clone(),
            worker: app.config.worker_id.clone(),
            lease_secs: app.config.lease_secs,
            work_root: app.config.work_root.clone(),
            serving,
            blobs: app.blobs.clone(),
            kube: app.kube.clone(),
            environments,
            defects: defects::RECORDS,
            reader: Arc::new(seams::NoReader),
            slots: Arc::new(seams::NoSlots),
            steps: Arc::new(steps::StepKernels {
                executor: app.executor.clone(),
                kernels,
                input: Arc::new(steps::NoExportInput),
            }),
            registry: Arc::new(seams::NoRegistry),
            reuse: Arc::new(seams::NoReuse),
            advisory: Arc::new(seams::NoAdvisory),
            journal: Arc::new(seams::WaitForSeal),
            trimmed_qualified: false,
        }
    }

    fn claim<'a>(&'a self, job: &jobs::Job) -> Claim<'a> {
        Claim {
            job: job.id,
            worker: &self.worker,
            locked_at: job.locked_at,
            lease_secs: self.lease_secs,
        }
    }

    /// Run the check job `job`, claimed by this worker. An error leaves the job to `jobs::fail`;
    /// after its last attempt the housekeeping ends its check as a fault.
    pub async fn run(&self, job: &jobs::Job) -> anyhow::Result<()> {
        let id = job
            .payload
            .get("check")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<Uuid>().ok())
            .ok_or_else(|| anyhow::anyhow!("check job {} names no check", job.id))?;
        let claim = self.claim(job);
        let lease = Lease::hold(self, job);
        let started = Instant::now();
        let check = match db::begin(&self.pool, claim, id).await? {
            Begin::Lost => return Ok(()),
            Begin::Gone => {
                jobs::complete_claimed(&self.pool, job.id, &self.worker, job.locked_at).await?;
                return Ok(());
            }
            Begin::Run(check) => *check,
        };
        let scratch =
            crate::verify::WorkDir::create(self.work_root.join(format!("qed-check-{}", check.id)))?;
        let ended = self.check(claim, &check, &lease, scratch.path()).await?;
        if let Some((path, outcome)) = ended {
            metrics_ended(path, outcome, started.elapsed());
            tracing::info!(check = %check.id, path = path.as_str(), outcome = outcome.as_str(),
                ms = started.elapsed().as_millis() as u64, "export check ended");
        }
        Ok(())
    }

    /// End check `check` as `end` says. `None` when the claim lost its job.
    async fn end(
        &self,
        claim: Claim<'_>,
        check: &Check,
        path: CheckPath,
        end: End,
    ) -> anyhow::Result<Option<(CheckPath, Outcome)>> {
        let outcome = end.outcome;
        let ended = db::end(&self.pool, claim, check.id, &end).await?;
        Ok(ended.then_some((path, outcome)))
    }

    async fn check(
        &self,
        claim: Claim<'_>,
        check: &Check,
        lease: &Lease,
        scratch: &Path,
    ) -> anyhow::Result<Option<(CheckPath, Outcome)>> {
        let req = &check.request;
        let first = req.first_path();
        // The gates again: the setting or a defect record may have changed while it waited.
        let Some(environment) = self.environments.get(&req.environment) else {
            return self
                .end(
                    claim,
                    check,
                    first,
                    End::refused(&Refusal::off(&req.environment)),
                )
                .await;
        };
        if !self.serving.serves(&req.environment) {
            return self
                .end(
                    claim,
                    check,
                    first,
                    End::refused(&Refusal::off(&req.environment)),
                )
                .await;
        }
        let identities: Vec<&str> = std::iter::once(req.environment.as_str())
            .chain(environment.images.values().map(String::as_str))
            .collect();
        if let Some(record) = defects::gate(self.defects, &identities) {
            let refusal = defects::refusal(record, &req.environment);
            return self.end(claim, check, first, End::refused(&refusal)).await;
        }
        // The export as stored.
        let export = scratch.join("submitted.export");
        if let Err(why) = self.fetch(req, &export).await {
            return self.end(claim, check, first, fault(Code::Fault, why)).await;
        }
        // QED's reader.
        let mut read = match self.reader.read(req, &export, scratch).await {
            Ok(read) => read,
            Err(ReadError::Refused {
                code,
                message,
                next_step,
            }) => {
                let end = End {
                    outcome: Outcome::Refused,
                    code: Some(Code::Refused),
                    reader_code: Some(code),
                    reason: Some(message),
                    next_step: Some(next_step),
                    detail: None,
                    run_id: None,
                    verification_id: None,
                };
                return self.end(claim, check, first, end).await;
            }
            Err(ReadError::Fault(why)) => {
                return self.end(claim, check, first, fault(Code::Fault, why)).await;
            }
        };
        // A repeated private request.
        let spec = reuse::spec_sha256(req, &read.canonical_sha256, read.target_sha256.as_deref())?;
        if reuse::may_take(req)
            && let Some(hit) = self
                .reuse
                .lookup(check.owner, &spec, &read.name_table_sha256)
                .await?
        {
            let end = End {
                outcome: Outcome::Reused,
                code: None,
                reader_code: None,
                reason: None,
                next_step: None,
                detail: Some(json!({"result": hit.result})),
                run_id: None,
                verification_id: Some(hit.verification_id),
            };
            return self.end(claim, check, first, end).await;
        }
        // The run.
        let subject = Subject::Export(export_subject(req, &read));
        let Some(run) = db::open_run(&self.pool, claim, check, &subject.digest()?).await? else {
            return Ok(None);
        };
        let started_at = steps::now();
        let dir = crate::verify::WorkDir::create(self.work_root.join(format!("qed-run-{run}")))?;
        let canonical = dir.path().join("canonical.export");
        std::fs::rename(&read.canonical, &canonical)
            .or_else(|_| std::fs::copy(&read.canonical, &canonical).map(|_| ()))?;
        read.canonical = canonical;
        let _registered = match &self.kube {
            Some(k) => Some(k.fence(dir.path(), lease.fence())?),
            None => None,
        };
        let observer = crate::verify::DbObserver::new(self.pool.clone(), run, lease.fence());
        read.step.idx = 0;
        observer
            .step_started(0, &read.step.name, StepKind::Analyze, &[])
            .await;
        observer.step_finished(&read.step).await;

        let mut attempts: Vec<ExportAttempt> = Vec::new();
        let mut kernels: Vec<KernelRun> = Vec::new();
        let mut reused: Vec<ReusedEntry> = Vec::new();
        let mut code = None;
        let mut path = first;
        if read.step.verdict == StepVerdict::Rejected {
            // The submission does not state what the request asks: no kernel needs to run.
        } else if let Some(entries) = self.known(req, &read).await? {
            reused = entries;
        } else {
            let mut attempt = rules::first(req, self.slots.ready(req).await);
            loop {
                path = attempt.path;
                let Some(ran) = self
                    .attempt(
                        claim,
                        check,
                        run,
                        &attempt,
                        &read,
                        dir.path(),
                        &observer,
                        lease,
                    )
                    .await?
                else {
                    return Ok(None);
                };
                let (done, ends, record) = match ran {
                    Ran::Done(done, ends, record) => (done, ends, record),
                    Ran::Short(refusal) => {
                        let mut end = End::refused(&refusal);
                        end.run_id = Some(run);
                        return self.end(claim, check, path, end).await;
                    }
                };
                attempts.push(record);
                match rules::after(req.kernel_time, &attempt, &ends) {
                    Next::Decided(Counted::Accepted | Counted::Rejected) => {
                        kernels = done;
                        break;
                    }
                    Next::Retry(next) => {
                        if let Some(why) = next.why {
                            FALLBACKS.with_label_values(&[why.as_str()]).inc();
                        }
                        self.slots.finish(dir.path()).await;
                        attempt = next;
                    }
                    Next::Fault { code: c, reason } => {
                        code = Some((c, reason));
                        kernels = done;
                        break;
                    }
                }
            }
            self.slots.finish(dir.path()).await;
            self.steps.finish(dir.path()).await;
        }
        if lease.lost() {
            // Another worker may hold the job; it writes the check, and this one nothing.
            return Ok(None);
        }
        // The counted result, before the advisory steps and the seal.
        let answer = self.journal.journal(check.id, run, &kernels).await?;
        if !db::mark_counted(&self.pool, claim, check.id).await? {
            return Ok(None);
        }
        let backlog = db::counted_backlog(&self.pool).await?;
        BACKLOG.set(backlog.map_or(0, |b| b.as_secs() as i64));
        let mode = rules::advisory_mode(backlog, self.trimmed_qualified);
        ADVISORY_TRIMMED.set(i64::from(mode == rules::AdvisoryMode::Trimmed));
        let mut steps = vec![read.step.clone()];
        steps.extend(kernels.iter().map(|k| k.step.clone()));
        steps.extend(reused_steps(&reused));
        if read.step.verdict != StepVerdict::Rejected
            && !steps.iter().any(|s| s.counts && s.kind == StepKind::Kernel)
        {
            // No counted kernel ran: never a pass (decision 5).
            let why = code
                .as_ref()
                .map(|(_, r)| r.clone())
                .unwrap_or_else(|| "no counted kernel ran".into());
            steps.push(no_kernel(steps.len() as u32, &why));
        }
        let advisory = self
            .advisory
            .run(
                req,
                &read,
                mode,
                rules::Limit::Check,
                steps.len() as u32,
                &observer,
            )
            .await;
        steps.extend(advisory.into_iter().map(|mut s| {
            s.counts = false;
            s
        }));
        for (i, s) in steps.iter_mut().enumerate() {
            s.idx = i as u32;
        }
        let result = RunResult::of_steps(&steps);
        let reason = match result {
            RunResult::Pass => String::new(),
            _ => steps
                .iter()
                .find(|s| s.counts && s.verdict != StepVerdict::Ok && !s.reason.is_empty())
                .map(|s| format!("{}: {}", s.name, s.reason))
                .or_else(|| code.as_ref().map(|(_, r)| r.clone()))
                .unwrap_or_else(|| "a counted step did not accept".into()),
        };
        let att = Attestation {
            schema: attestation::SCHEMA.into(),
            subject,
            environment: environment.clone(),
            research_dependency: None,
            library_replay: None,
            claim: attestation::Claim {
                result,
                reason: reason.clone(),
                polarity: read.claim.polarity.clone(),
                theorem: read.claim.theorem.clone(),
                target: read.claim.target.clone(),
                axioms: read.claim.axioms.clone(),
                conditional: read.claim.conditional,
                kernels: steps
                    .iter()
                    .filter(|s| s.kind == StepKind::Kernel)
                    .map(|s| (s.name.clone(), s.verdict))
                    .collect(),
                comparisons: Vec::new(),
            },
            evidence: Evidence {
                exports: vec![
                    ExportRef {
                        role: "submitted".into(),
                        sha256: req.export.sha256.clone(),
                        bytes: req.export.bytes,
                        format_version: "qed.delta-export/v1".into(),
                        declarations: read.declarations.len() as u64,
                        stored: true,
                    },
                    ExportRef {
                        role: "canonical".into(),
                        sha256: read.canonical_sha256.clone(),
                        bytes: read.canonical_bytes,
                        format_version: read.form.clone(),
                        declarations: read.declarations.len() as u64,
                        stored: false,
                    },
                ],
                declarations: read.digest.clone(),
                reference_constants: 0,
                reference_sha256: String::new(),
            },
            steps,
            run: RunInfo {
                runner: "qed".into(),
                operated_by: "qed".into(),
                run_id: run.to_string(),
                started_at,
                finished_at: steps::now(),
                host: self.worker.clone(),
                limits: BTreeMap::from([
                    ("kernel_cpu_s".into(), rules::Limit::Check.cpu_secs()),
                    ("advisory_cpu_s".into(), rules::advisory_limit().as_secs()),
                    ("step_cpu_s".into(), qed_core::export_check::STEP_LIMIT_SECS),
                ]),
            },
            export_check: Some(ExportCheckRecord {
                check: check.id.to_string(),
                via: serde_json::to_value(req.via)?
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                kernel_time: serde_json::to_value(req.kernel_time)?
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                attempts,
                advisory: mode.as_str().into(),
                counted_result: answer.as_str().into(),
                reused,
            }),
            attestation_sha256: String::new(),
        }
        .seal()?;
        let outcome = match result {
            RunResult::Pass => Outcome::Pass,
            RunResult::Fail => Outcome::Fail,
            RunResult::Fault => Outcome::Fault,
        };
        let (code, next_step) = match (&code, result) {
            (Some((Code::KernelTimeLimit, _)), RunResult::Fault) => {
                (Some(Code::KernelTimeLimit), Some(time_limit_next_step(req)))
            }
            (_, RunResult::Fault) => (
                Some(Code::Fault),
                Some("Send it again. A check that faults is no verdict.".to_string()),
            ),
            _ => (None, None),
        };
        let end = End {
            outcome,
            code,
            reader_code: None,
            reason: (!reason.is_empty()).then_some(reason),
            next_step,
            detail: Some(json!({"attestation_sha256": att.attestation_sha256})),
            run_id: Some(run),
            verification_id: None,
        };
        let Some(verification) = db::record(&self.pool, claim, check.id, run, &att, &end).await?
        else {
            return Ok(None);
        };
        // After the seal: entries and the table. Neither changes the verdict.
        if result == RunResult::Pass
            && let Err(error) = self
                .registry
                .record(req, &read, verification, &kernels)
                .await
        {
            tracing::warn!(check = %check.id, error = %format!("{error:#}"),
                "the run's registry entries could not be recorded; its verdict stands");
        }
        if reuse::may_answer(req)
            && let Err(error) = self
                .reuse
                .record(check.owner, &spec, &read.name_table_sha256, verification)
                .await
        {
            tracing::warn!(check = %check.id, error = %format!("{error:#}"),
                "the run could not be recorded for repeated requests");
        }
        Ok(Some((path, outcome)))
    }

    /// The entries every new declaration already is, when a known-declarations run may answer.
    async fn known(&self, req: &Request, read: &Read) -> anyhow::Result<Option<Vec<ReusedEntry>>> {
        if req.fresh {
            return Ok(None);
        }
        Ok(self
            .registry
            .known(req, read)
            .await?
            .filter(|entries| !entries.is_empty() && entries.iter().all(|e| !e.kernels.is_empty())))
    }

    /// One attempt of the counted kernels: reserve when its limit reserves, run, settle.
    #[allow(clippy::too_many_arguments)]
    async fn attempt(
        &self,
        claim: Claim<'_>,
        check: &Check,
        run: Uuid,
        attempt: &Attempt,
        read: &Read,
        dir: &Path,
        observer: &dyn Observer,
        lease: &Lease,
    ) -> anyhow::Result<Option<Ran>> {
        let reserved = if attempt.limit.reserves() {
            match db::reserve(&self.pool, claim, check.id).await? {
                Reserve::Reserved => true,
                Reserve::Short {
                    left_secs,
                    renews_at,
                } => {
                    BUDGET_SHORT.inc();
                    return Ok(Some(Ran::Short(Refusal::kernel_budget(
                        left_secs, renews_at,
                    ))));
                }
                Reserve::Lost => return Ok(None),
            }
        } else {
            false
        };
        if !db::start_attempt(
            &self.pool,
            claim,
            check.id,
            attempt.number,
            attempt.path,
            Some(run),
        )
        .await?
        {
            return Ok(None);
        }
        let kernels = match attempt.path {
            CheckPath::Lane => &self.slots,
            CheckPath::Batch => &self.steps,
        };
        let limit = attempt.kernel_limit();
        let mut done = kernels
            .run(KernelJob {
                request: &check.request,
                read,
                limit: attempt.limit,
                work: dir,
                first_idx: 1 + 100 * u32::from(attempt.number - 1),
                observer,
                fence: Some(lease.fence()),
            })
            .await;
        let ends: Vec<KernelEnd> = done
            .iter_mut()
            .map(|k| {
                let end = rules::classify(k.ended, limit);
                k.step.counts = true;
                k.step.verdict = match end {
                    KernelEnd::Accepted => StepVerdict::Ok,
                    KernelEnd::Rejected => StepVerdict::Rejected,
                    KernelEnd::TimeLimit | KernelEnd::Fault => StepVerdict::Fault,
                };
                if end == KernelEnd::TimeLimit {
                    k.step.reason = format!("reached its limit of {} s of CPU", limit.as_secs());
                } else if end == KernelEnd::Rejected && k.step.reason.is_empty() {
                    k.step.reason = format!(
                        "the kernel rejected the export (exit {})",
                        k.ended.exit_code.unwrap_or_default()
                    );
                }
                if let Some(f) = k.finalize {
                    FINALIZE_SECONDS.observe(f.as_secs_f64());
                }
                end
            })
            .collect();
        if reserved {
            let cpu: Vec<u64> = done.iter().map(|k| k.ended.cpu_ms).collect();
            if db::settle(&self.pool, claim, check.id, &cpu)
                .await?
                .is_none()
            {
                return Ok(None);
            }
        }
        let record = ExportAttempt {
            number: attempt.number,
            path: attempt.path.as_str().into(),
            why: attempt.why.map_or("request", |w| w.as_str()).into(),
            cpu_limit_s: attempt.limit.cpu_secs(),
            kernels: done
                .iter()
                .zip(&ends)
                .map(|(k, e)| ExportKernel {
                    name: k.step.name.clone(),
                    end: end_str(*e).into(),
                    cpu_ms: k.ended.cpu_ms,
                    wall_ms: k.step.wall_ms,
                    slot: k.slot.clone(),
                })
                .collect(),
        };
        Ok(Some(Ran::Done(done, ends, record)))
    }

    /// Read the export as the intake stored it into `to`, checked against the request.
    async fn fetch(&self, req: &Request, to: &Path) -> Result<(), String> {
        let bytes = self.blobs.get(&req.export.sha256).await.map_err(|e| {
            format!(
                "the stored export {} could not be read: {e:#}",
                req.export.sha256
            )
        })?;
        if bytes.len() as u64 != req.export.bytes
            || qed_core::sha256_hex(&bytes) != req.export.sha256
        {
            return Err(format!(
                "the stored export is not the {} bytes with SHA-256 {} the request names",
                req.export.bytes, req.export.sha256
            ));
        }
        std::fs::write(to, bytes).map_err(|e| format!("could not write the export: {e}"))
    }
}

/// What an attempt did.
enum Ran {
    Done(Vec<KernelRun>, Vec<KernelEnd>, ExportAttempt),
    /// The budget could not hold the reservation: the check ends with `kernel_budget`.
    Short(Refusal),
}

fn end_str(e: KernelEnd) -> &'static str {
    match e {
        KernelEnd::Accepted => "accepted",
        KernelEnd::Rejected => "rejected",
        KernelEnd::TimeLimit => "time_limit",
        KernelEnd::Fault => "fault",
    }
}

fn fault(code: Code, reason: String) -> End {
    End {
        outcome: Outcome::Fault,
        code: Some(code),
        reader_code: None,
        reason: Some(reason),
        next_step: Some("Send it again. A check that faults is no verdict.".into()),
        detail: None,
        run_id: None,
        verification_id: None,
    }
}

fn time_limit_next_step(req: &Request) -> String {
    match req.kernel_time {
        qed_core::export_check::KernelTime::Check => "Send it again with kernel_time \"batch\" and a kernel budget: the batch path gives each counted kernel up to 1,800 s of CPU.".into(),
        qed_core::export_check::KernelTime::Batch => "The counted kernels need more than the step limit of 1,800 s of CPU for this export. Split the module into smaller ones.".into(),
    }
}

/// The step that stands for counted kernels that did not run: a fault, so the run is never a
/// pass without one.
fn no_kernel(idx: u32, why: &str) -> StepRecord {
    let at = steps::now();
    StepRecord {
        idx,
        name: "kernel:none".into(),
        kind: StepKind::Kernel,
        command: Vec::new(),
        image: String::new(),
        sandbox: String::new(),
        started_at: at.clone(),
        finished_at: at,
        wall_ms: 0,
        cpu_ms: 0,
        peak_memory_bytes: 0,
        exit_code: None,
        signal: None,
        verdict: StepVerdict::Fault,
        counts: true,
        reason: why.to_string(),
        log: None,
        outputs: BTreeMap::new(),
    }
}

/// A known-declarations run's counted steps: one per kernel whose results it reuses, each naming
/// the entries and runs it accepted (decision 6, "Known declarations").
fn reused_steps(entries: &[ReusedEntry]) -> Vec<StepRecord> {
    let mut by_kernel: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for e in entries {
        for k in &e.kernels {
            by_kernel
                .entry(k.kernel.as_str())
                .or_default()
                .insert(e.verification.as_str());
        }
    }
    by_kernel
        .into_iter()
        .map(|(kernel, runs)| {
            let mut s = no_kernel(0, "");
            s.name = format!("kernel:{kernel}");
            s.verdict = StepVerdict::Ok;
            s.exit_code = Some(0);
            s.outputs = BTreeMap::from([
                ("reused".into(), true.into()),
                (
                    "verifications".into(),
                    runs.into_iter().collect::<Vec<_>>().into(),
                ),
            ]);
            s
        })
        .collect()
}

fn export_subject(req: &Request, read: &Read) -> ExportSubject {
    ExportSubject {
        module: req.module.clone(),
        submitted: req.export.clone(),
        canonical: CanonicalExport {
            sha256: read.canonical_sha256.clone(),
            bytes: read.canonical_bytes,
            form: read.form.clone(),
        },
        source: req.source.clone(),
        library_modules: read.library_modules.clone(),
        imports: req.imports.clone(),
        library: ExportLibrary {
            image: read.image.clone(),
            name_table_sha256: read.name_table_sha256.clone(),
            basis: attestation::LIBRARY_GIVEN.into(),
        },
        asks: req.subject.clone(),
        target_sha256: read.target_sha256.clone(),
        namespace: req.namespace.clone(),
        visibility: req.visibility,
    }
}

/// An environment as an attestation of this kind names it.
pub fn environment_record(
    env: &qed_verify::env::Environment,
    lean_githash: &str,
) -> EnvironmentRecord {
    let hash = |p: &Path| qed_verify::pipeline::file_sha256(p).unwrap_or_else(|_| "missing".into());
    let tools = env
        .kernels
        .iter()
        .filter_map(|k| {
            k.argv.first().map(|b| attestation::Tool {
                name: k.name.clone(),
                version: k.version.clone(),
                sha256: hash(Path::new(b)),
                from: k.from.clone(),
            })
        })
        .collect();
    EnvironmentRecord {
        id: env.id.clone(),
        toolchain: env.toolchain.clone(),
        lean_githash: lean_githash.to_string(),
        packages: env.packages.clone(),
        images: env.images.clone(),
        tools,
        verifier: format!("qed-verify {}", qed_verify::pipeline::VERSION),
        verifier_sha256: std::env::current_exe()
            .ok()
            .map(|p| hash(&p))
            .unwrap_or_default(),
        kernel_profile: env.kernel_profile.clone(),
    }
}

/// The lease of one check job, renewed every third of the lease until dropped. A renewal that
/// finds the job lost revokes the fence, so the executor changes nothing more of the run.
pub(crate) struct Lease {
    fence: crate::kube::Fence,
    lost: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Lease {
    fn hold(checker: &Checker, job: &jobs::Job) -> Lease {
        let lease = checker.lease_secs;
        let fence = crate::kube::Fence::since(lease, job.claimed.unwrap_or_else(Instant::now));
        let lost = Arc::new(AtomicBool::new(false));
        let task = {
            let (pool, worker, id, locked_at) = (
                checker.pool.clone(),
                checker.worker.clone(),
                job.id,
                job.locked_at,
            );
            let (fence, lost) = (fence.clone(), lost.clone());
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs((lease / 3).max(1) as u64)).await;
                    let sent = Instant::now();
                    match jobs::heartbeat(&pool, id, &worker, locked_at, lease).await {
                        Ok(true) => fence.renewed(sent),
                        Ok(false) => {
                            fence.revoke();
                            lost.store(true, Ordering::SeqCst);
                            return;
                        }
                        Err(error) => {
                            tracing::warn!(job = %id, %error, "check lease renewal failed; retrying")
                        }
                    }
                }
            })
        };
        Lease { fence, lost, task }
    }

    fn fence(&self) -> crate::kube::Fence {
        self.fence.clone()
    }

    /// Whether a renewal found the job lost: another worker may hold it.
    fn lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Claim check jobs until `stop`, running at most `at_once` at a time; after `cancel`, abort the
/// running ones (their jobs go back with the worker's other holds). Woken by `wake` for each new
/// check job, and looks every 2 s besides.
pub async fn check_loop(
    checker: Arc<Checker>,
    at_once: usize,
    mut stop: watch::Receiver<bool>,
    mut cancel: watch::Receiver<bool>,
    wake: Arc<Notify>,
) {
    let places = Arc::new(tokio::sync::Semaphore::new(at_once));
    let mut running = tokio::task::JoinSet::new();
    let kinds = [JOB_KIND.to_string()];
    let classes = [CLASS.to_string()];
    loop {
        if *stop.borrow() {
            break;
        }
        let place = tokio::select! {
            p = places.clone().acquire_owned() => p.expect("the semaphore is never closed"),
            _ = stop.changed() => break,
        };
        let job = match jobs::claim(
            &checker.pool,
            &checker.worker,
            &kinds,
            &classes,
            checker.lease_secs,
        )
        .await
        {
            Ok(job) => job,
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "claiming a check job failed");
                None
            }
        };
        match job {
            Some(job) => {
                let checker = checker.clone();
                running.spawn(async move {
                    let _place = place;
                    if let Err(error) = checker.run(&job).await {
                        let message = format!("{error:#}");
                        tracing::warn!(job = %job.id, error = %message, "export check failed");
                        if let Err(e) = jobs::fail(
                            &checker.pool,
                            job.id,
                            &checker.worker,
                            job.locked_at,
                            &message,
                        )
                        .await
                        {
                            tracing::warn!(job = %job.id, error = %e, "recording the failure failed");
                        }
                    }
                });
            }
            None => {
                drop(place);
                tokio::select! {
                    _ = wake.notified() => {}
                    _ = tokio::time::sleep(POLL) => {}
                    _ = stop.changed() => break,
                }
            }
        }
        while running.try_join_next().is_some() {}
    }
    tokio::select! {
        _ = async { while running.join_next().await.is_some() {} } => {}
        _ = cancel.wait_for(|c| *c) => running.abort_all(),
    }
}

/// The queue's housekeeping until `stop`: queued checks past their deadline end, queued checks
/// that fit start, checks whose job was lost end, and the metrics of the queue are set.
pub async fn housekeeping(pool: PgPool, mut stop: watch::Receiver<bool>) {
    loop {
        if *stop.borrow() {
            return;
        }
        match db::expire_queued(&pool).await {
            Ok(n) => QUEUE_EXPIRED.inc_by(n),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "expiring queued checks failed")
            }
        }
        if let Err(error) = db::promote_all(&pool).await {
            tracing::warn!(error = %format!("{error:#}"), "starting queued checks failed");
        }
        match db::end_lost(&pool).await {
            Ok(0) => {}
            Ok(n) => tracing::warn!(checks = n, "ended checks whose job was lost"),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "ending lost checks failed")
            }
        }
        if let Ok(queued) = sqlx::query_scalar::<_, i64>(
            "select count(*) from export_checks where state = 'queued'",
        )
        .fetch_one(&pool)
        .await
        {
            QUEUED.set(queued);
        }
        tokio::select! {
            _ = stop.changed() => {}
            _ = tokio::time::sleep(HOUSEKEEPING) => {}
        }
    }
}

/// Start checking submitted exports for `app` when `serving` names an environment: the check
/// loop, its listener and the queue's housekeeping, into `loops`. Nothing starts otherwise.
pub fn start(
    app: &Arc<crate::app::App>,
    serving: Serving,
    at_once: usize,
    stop: watch::Receiver<bool>,
    cancel: watch::Receiver<bool>,
    loops: &mut tokio::task::JoinSet<()>,
) {
    if serving.is_off() {
        return;
    }
    describe_metrics();
    tracing::info!(environments = ?serving.environments().collect::<Vec<_>>(), at_once,
        "checking submitted exports");
    let checker = Arc::new(Checker::of_app(app, serving));
    let wake = Arc::new(Notify::new());
    loops.spawn(check_loop(
        checker.clone(),
        at_once,
        stop.clone(),
        cancel,
        wake.clone(),
    ));
    loops.spawn(crate::lane::listen_on(
        app.pool.clone(),
        JOB_CHANNEL,
        vec![wake],
        stop.clone(),
        crate::lane::HEALTH,
        &LISTENING,
    ));
    loops.spawn(housekeeping(app.pool.clone(), stop));
}

fn register<M: prometheus::core::Collector + Clone + 'static>(m: M) -> M {
    let _ = crate::metrics::REGISTRY.register(Box::new(m.clone()));
    m
}

static CHECK_SECONDS: LazyLock<HistogramVec> = LazyLock::new(|| {
    register(
        HistogramVec::new(
            HistogramOpts::new(
                "qed_export_check_seconds",
                "Time of a check of a submitted export, from its claim to its end, by the path that decided it and its outcome",
            )
            .buckets(vec![
                0.1, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 15.0, 30.0, 60.0, 120.0, 300.0, 1800.0,
            ]),
            &["path", "outcome"],
        )
        .expect("valid metric"),
    )
});
static FINALIZE_SECONDS: LazyLock<Histogram> = LazyLock::new(|| {
    register(
        Histogram::with_opts(
            HistogramOpts::new(
                "qed_export_check_finalize_seconds",
                "Time a generic slot took to finalize a submission's closure after its lease (finalizeImport)",
            )
            .buckets(vec![0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 15.0, 30.0]),
        )
        .expect("valid metric"),
    )
});
static CHECKS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_export_checks_total",
                "Checks of submitted exports that ended, by path and outcome",
            ),
            &["path", "outcome"],
        )
        .expect("valid metric"),
    )
});
static FALLBACKS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_export_check_fallbacks_total",
                "Attempts a check made again on the batch path, by why",
            ),
            &["why"],
        )
        .expect("valid metric"),
    )
});
static QUEUE_EXPIRED: LazyLock<IntCounter> = LazyLock::new(|| {
    register(
        IntCounter::new(
            "qed_export_check_queue_expired_total",
            "Queued checks that ended with in_flight_cap at their deadline",
        )
        .expect("valid metric"),
    )
});
static BUDGET_SHORT: LazyLock<IntCounter> = LazyLock::new(|| {
    register(
        IntCounter::new(
            "qed_export_check_budget_short_total",
            "Attempts with the step limit that the account's kernel budget could not hold",
        )
        .expect("valid metric"),
    )
});
static QUEUED: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_export_checks_queued",
            "Checks waiting under their account's cap",
        )
        .expect("valid metric"),
    )
});
static BACKLOG: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_export_check_counted_backlog_seconds",
            "Age of the oldest check with a counted result and no seal",
        )
        .expect("valid metric"),
    )
});
static ADVISORY_TRIMMED: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_export_check_advisory_trimmed",
            "1 while the advisory kernels run trimmed (backlog past an hour), 0 otherwise",
        )
        .expect("valid metric"),
    )
});
static LISTENING: LazyLock<IntGauge> = LazyLock::new(|| {
    register(
        IntGauge::new(
            "qed_export_check_listening",
            "1 while the worker listens for new check jobs, 0 while it only polls",
        )
        .expect("valid metric"),
    )
});

/// Register the metrics of checks, so that they show before the first one.
pub fn describe_metrics() {
    LazyLock::force(&CHECK_SECONDS);
    LazyLock::force(&FINALIZE_SECONDS);
    LazyLock::force(&CHECKS);
    LazyLock::force(&FALLBACKS);
    LazyLock::force(&QUEUE_EXPIRED);
    LazyLock::force(&BUDGET_SHORT);
    LazyLock::force(&QUEUED);
    LazyLock::force(&BACKLOG);
    LazyLock::force(&ADVISORY_TRIMMED);
    LISTENING.set(0);
}

fn metrics_ended(path: CheckPath, outcome: Outcome, took: Duration) {
    CHECK_SECONDS
        .with_label_values(&[path.as_str(), outcome.as_str()])
        .observe(took.as_secs_f64());
    CHECKS
        .with_label_values(&[path.as_str(), outcome.as_str()])
        .inc();
}
