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
//!    can take it, with slots off, or after a fault in the lane, as one-shot kernel pods with no
//!    volume claim ([`steps::OneShotPods`]), by decision 4's rules (`export_check::rules`): 30 s of
//!    CPU per counted kernel, or the step limit for a request with the opt-in, reserved from the
//!    account's budget at each start. A pass needs exactly the environment's counted kernels, each
//!    accepting once. A cluster with no room for a kernel puts the check's job back to wait for
//!    room, as every job waits, and the check stays started;
//! 7. journals the counted result ([`seams::CountedJournal`]; until the journal exists the answer
//!    waits for the seal), runs the advisory steps with 30 s of CPU each, trimmed while the
//!    backlog passes an hour ([`seams::Advisory`]), and seals and records the run, which ends
//!    the check and starts the account's next queued one in the same transaction.
//!
//! Every write is fenced by the job's claim, and the job's lease is renewed while the check runs.
//! Nothing here starts unless `QED_EXPORT_CHECKS` names an environment.

mod builds;
pub mod closure_input;
mod entries;
mod imports;
mod input;
mod reader;
mod resident;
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
    Histogram, HistogramOpts, HistogramVec, IntCounter, IntCounterVec, IntGauge, IntGaugeVec, Opts,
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
    Advisory, Attempted, CountedJournal, Given, KernelJob, KernelRun, Kernels, Read, ReadError,
    Reader, Registry, Reuse,
};

/// The role of the library image in an environment's images (`environments.image_digest`).
pub const LIBRARY_ROLE: &str = "environment";

/// The axioms a check of this kind may rest on (decision 4).
pub const ALLOWED_AXIOMS: [&str; 3] = ["propext", "Classical.choice", "Quot.sound"];

/// The cost class of a check job without the opt-in (`db::job_class`).
const CLASS: &str = "S";
/// The cost class of a check job with the opt-in, which takes at most a quarter of the places.
const OPT_IN_CLASS: &str = "L";
/// How often the gauges of open checks are read.
const GAUGES: Duration = Duration::from_secs(5);
/// How often the loop looks for check jobs without a notification.
const POLL: Duration = Duration::from_secs(2);
/// How often the queue's deadlines, promotions and lost checks are looked at.
const HOUSEKEEPING: Duration = Duration::from_millis(500);
/// The channel of `jobs_notify_export_check` (migration 0453).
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
    /// Each environment the worker mounts, as an attestation names it.
    pub environments: BTreeMap<String, EnvironmentRecord>,
    /// Only registered profiles have an entry. A pass needs these counted kernels by name and
    /// binary SHA-256, each once (decision 5).
    pub counted: BTreeMap<String, Vec<(String, String)>>,
    /// ADR 0058's table of the library images taken as given.
    pub given: Arc<dyn Given>,
    /// How long a check's job may wait for room in all, as every job's (`QED_ROOM_WAIT_SECS`).
    pub room_wait_secs: i64,
    /// The verify runs of the room held for checks on the lane (`QED_INTERACTIVE_RESERVED`): batch
    /// items never take them (`lane::split`).
    pub reserved: u32,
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
    pub fn of_app(app: &crate::app::App, serving: Serving) -> anyhow::Result<Checker> {
        let mut environments = BTreeMap::new();
        let mut kernels = BTreeMap::new();
        let mut counted = BTreeMap::new();
        let mut images = BTreeMap::new();
        let mut input = input::Mounted::default();
        let profiles = Path::new(input::PROFILES);
        for (id, (env, reference, _)) in &app.environments.by_id {
            let record = environment_record(env, &reference.lean_githash, profiles);
            if serving.serves(id) {
                let kube = app.kube.as_ref().ok_or_else(|| {
                    anyhow::anyhow!("export checks for {id} require a Kubernetes executor")
                })?;
                let binaries = input
                    .register(env, &record, &kube.settings.image, profiles)
                    .map_err(|error| {
                        error.context(format!("register the mounted export profile for {id}"))
                    })?;
                if id == entries::FC {
                    for (name, binary) in &binaries {
                        let command = env
                            .kernels
                            .iter()
                            .find(|k| k.counts && k.name == *name)
                            .and_then(|k| k.export_input.as_ref())
                            .ok_or_else(|| {
                                anyhow::anyhow!("missing counted export command for {name}")
                            })?;
                        builds::profile(name, binary, command, &record.lean_githash)?;
                    }
                }
                counted.insert(id.clone(), binaries);
            }
            let these = steps::counted(&env.kernels);
            if let Some(image) = record.images.get(LIBRARY_ROLE) {
                images.insert(id.clone(), image.clone());
            }
            environments.insert(id.clone(), record);
            kernels.insert(id.clone(), these);
        }
        let reader = reader::Mounted::new(
            app.analyzer.clone(),
            &environments,
            &serving,
            app.pool.clone(),
            &counted,
        )?;
        let pods = Arc::new(steps::OneShotPods {
            cluster: app
                .kube
                .as_ref()
                .map(|k| k.kernel_pods.clone())
                .unwrap_or_else(|| Arc::new(steps::NoPods)),
            settings: app
                .kube
                .as_ref()
                .map(|k| steps::PodSettings::of(&k.settings))
                .unwrap_or_default(),
            kernels,
            images,
            input: Arc::new(input),
        });
        let slots = resident::configured(
            app,
            &serving,
            pods.clone(),
            reader.table_sha256(resident::FC),
        )?;
        Ok(Checker {
            pool: app.pool.clone(),
            worker: app.config.worker_id.clone(),
            lease_secs: app.config.lease_secs,
            work_root: app.config.work_root.clone(),
            serving,
            blobs: app.blobs.clone(),
            environments,
            counted,
            given: Arc::new(reader::Approved),
            room_wait_secs: app.config.room_wait_secs,
            reserved: app.config.interactive.reserved,
            defects: defects::RECORDS,
            reader: Arc::new(reader),
            slots,
            steps: pods,
            registry: Arc::new(seams::NoRegistry),
            reuse: Arc::new(seams::NoReuse),
            advisory: Arc::new(seams::NoAdvisory),
            journal: Arc::new(seams::WaitForSeal),
            trimmed_qualified: false,
        })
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
        if ended && outcome == Outcome::Refused {
            let code = end
                .reader_code
                .clone()
                .or_else(|| end.code.map(|c| c.as_str().to_string()))
                .unwrap_or_default();
            REFUSALS.with_label_values(&["check", &code]).inc();
        }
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
        if check.owner != req.owner {
            return self
                .end(
                    claim,
                    check,
                    first,
                    fault(Code::Fault, "stored owner differs from request".into()),
                )
                .await;
        }
        if req
            .source
            .as_ref()
            .is_some_and(|s| s.bytes > req.source_limit() as u64)
        {
            return self
                .end(
                    claim,
                    check,
                    first,
                    End::refused(&Refusal::off(&req.environment)),
                )
                .await;
        }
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
        if !self.serving.admits(req) {
            return self
                .end(
                    claim,
                    check,
                    first,
                    End::refused(&Refusal::off(&req.environment)),
                )
                .await;
        }
        let blocking = builds::blocking_defect(
            self.defects,
            &req.environment,
            environment,
            self.counted
                .get(&req.environment)
                .map_or(&[], Vec::as_slice),
        );
        let blocking = match blocking {
            Ok(record) => record,
            Err(error) => {
                return self
                    .end(
                        claim,
                        check,
                        first,
                        fault(
                            Code::Fault,
                            format!("cannot check mounted profile: {error:#}"),
                        ),
                    )
                    .await;
            }
        };
        if let Some(record) = blocking {
            let refusal = defects::refusal(record, &req.environment);
            return self.end(claim, check, first, End::refused(&refusal)).await;
        }
        // The library image is the mounted environment's, and ADR 0058 must take it as given.
        let image = environment
            .images
            .get(LIBRARY_ROLE)
            .cloned()
            .unwrap_or_default();
        if !self.given.given(&req.environment, &image) {
            let refusal = Refusal::library_not_given(&req.environment, &image);
            return self.end(claim, check, first, End::refused(&refusal)).await;
        }
        // An older or incomplete verifier image must not supply a reuse key or an attestation.
        if !qed_core::library_replay::is_sha256(&environment.verifier_sha256) {
            let why = "missing or invalid verifier checksum in the mounted image".into();
            return self.end(claim, check, first, fault(Code::Fault, why)).await;
        }
        // Reader rejections, reuse and warm slots can all finish without making a one-shot pod.
        // Require the same qualified profile before any of these paths.
        let Some(expected) = self.counted.get(&req.environment).cloned() else {
            let why = "no qualified export profile on this worker".into();
            return self.end(claim, check, first, fault(Code::Fault, why)).await;
        };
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
        // The analysis is a counted step, whatever the reader says of it.
        read.step.counts = true;
        read.step.kind = StepKind::Analyze;
        if !imports::matches(req, &read) {
            return self
                .end(
                    claim,
                    check,
                    first,
                    fault(
                        Code::Fault,
                        "registry resolution differs from request".into(),
                    ),
                )
                .await;
        }
        if read.image != image {
            let why = format!(
                "the reader resolved names against {}, not the environment's image {image}",
                read.image
            );
            return self.end(claim, check, first, fault(Code::Fault, why)).await;
        }
        let beyond: Vec<String> = read
            .claim
            .axioms
            .iter()
            .filter(|a| !ALLOWED_AXIOMS.contains(&a.as_str()))
            .cloned()
            .collect();
        let challenge = matches!(
            req.subject,
            qed_core::export_check::Subject::Challenge { .. }
        );
        let invalid = if challenge {
            !entries::statements_match(req, &read)
        } else {
            read.claim.conditional || !beyond.is_empty() || read.entries.iter().any(|e| e.statement)
        };
        if invalid {
            let refusal = Refusal::axiom_not_allowed(&beyond);
            return self.end(claim, check, first, End::refused(&refusal)).await;
        }
        // An account check registers nothing, and its own limits hold below. An entry repeats the
        // terms it shares with others, so a small export can have large entries.
        if !read.entries.is_empty() && !self.serving.account_checks() {
            use qed_core::registry_entries::{Limits, Sizes};
            if let Err(limit) = Limits::INITIAL.check(Sizes::of_entries(&read.entries))
                && let Some(end) = entries::refusal(&limit.into())
            {
                return self.end(claim, check, first, end).await;
            }
        }
        if !read.entries.is_empty()
            && let Some(end) = entries::preflight(&self.pool, req, &read).await?
        {
            return self.end(claim, check, first, end).await;
        }
        // A repeated private request.
        let basis = reuse::Basis {
            library_modules: &read.library_modules,
            image: &image,
            verifier: &environment.verifier,
            verifier_sha256: &environment.verifier_sha256,
            kernels: &expected,
        };
        let spec = reuse::spec_sha256(
            req,
            &read.canonical_sha256,
            read.target_sha256.as_deref(),
            &basis,
        )?;
        if !self.serving.account_checks()
            && !challenge
            && req.imports.is_empty()
            && reuse::may_take(req)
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
        // Account verification never creates a one-shot pod. Demand both resident
        // pools before opening a run, so a busy pool cannot leave a partial run.
        let accounts = self.serving.accounts();
        let account_checks = accounts.is_some();
        if let Some(accounts) = accounts {
            if !accounts.takes_imports(&read.library_modules)
                || read.resolved.is_some()
                || read.canonical_bytes > accounts.canonical_bytes()
                || !(1..=accounts.declarations()).contains(&(read.declarations.len() as u64))
            {
                return self
                    .end(
                        claim,
                        check,
                        first,
                        End::refused(&Refusal {
                            code: Code::Refused,
                            message: "Unsupported standalone module.".into(),
                            next_step: format!(
                                "Submit standalone modules that {}, with {}.",
                                accounts.imports_text(),
                                accounts.sizes_text()
                            ),
                            renews_at: None,
                            defect: None,
                        }),
                    )
                    .await;
            }
            if read.step.verdict != StepVerdict::Rejected {
                // The first look counts as the check's demand for a pair, the others do not: 120
                // looks counted each would have the refill make slots for 120 checks.
                let ready = tokio::time::timeout(Duration::from_secs(12), async {
                    let mut ready = self.slots.ready_for(req, &read, check.id).await;
                    while !ready {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        ready = self.slots.still_ready_for(req, &read, check.id).await;
                    }
                })
                .await;
                if ready.is_err() {
                    return self
                        .end(
                            claim,
                            check,
                            first,
                            fault(
                                Code::NoRoom,
                                "The verification service has no ready checker pair. Retry in a minute."
                                    .into(),
                            ),
                        )
                        .await;
                }
            }
        }
        // The run.
        let subject = Subject::Export(export_subject(req, &read, &image));
        let Some(run) = db::open_run(&self.pool, claim, check, &subject.digest()?).await? else {
            return Ok(None);
        };
        let started_at = steps::now();
        // Not `qed-run-…`: no executor ever takes it for a run's volume.
        let dir =
            crate::verify::WorkDir::create(self.work_root.join(format!("qed-kernels-{run}")))?;
        let canonical = dir.path().join("canonical.export");
        std::fs::rename(&read.canonical, &canonical)
            .or_else(|_| std::fs::copy(&read.canonical, &canonical).map(|_| ()))?;
        read.canonical = canonical;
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
        } else if let Some(entries) = self.known(req, &read, &expected).await? {
            reused = entries;
        } else {
            // An account check waited for its pair above, and asked for it there.
            let ready = account_checks
                || (req.first_path() == CheckPath::Lane
                    && self.slots.ready_for(req, &read, run).await);
            let mut attempt = rules::first(req, ready);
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
                        &expected,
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
                    Next::Retry(_) if account_checks => {
                        code = Some((Code::Fault,"The verification service could not finish in warm slots, for lack of memory or for a fault of its own.".into()));
                        kernels = done;
                        break;
                    }
                    Next::Retry(next) => {
                        // Only the final attempt supplies counted steps to the seal.
                        for k in &done {
                            for placement in crate::slots::leases_of(std::slice::from_ref(&k.step))?
                            {
                                qed_core::db::slot_leases::void(&self.pool, &placement.lease)
                                    .await?;
                            }
                        }
                        if let Some(why) = next.why {
                            FALLBACKS.with_label_values(&[why.as_str()]).inc();
                        }
                        self.slots.finish(dir.path()).await;
                        attempt = next;
                    }
                    Next::Fault {
                        code: c,
                        mut reason,
                    } => {
                        if account_checks && c == Code::KernelTimeLimit {
                            // The general reason names a kernel_time that this service refuses.
                            reason = format!(
                                "a counted kernel reached {} s of CPU",
                                qed_core::export_check::KERNEL_CPU_SECS
                            );
                        }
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
        let Some(took) = db::mark_counted(&self.pool, claim, check.id).await? else {
            return Ok(None);
        };
        COUNTED_SECONDS
            .with_label_values(&[path.as_str()])
            .observe(took.as_secs_f64());
        let backlog = db::counted_backlog(&self.pool).await?;
        BACKLOG.set(backlog.map_or(0, |b| b.as_secs() as i64));
        let mode = rules::advisory_mode(backlog, self.trimmed_qualified);
        ADVISORY_TRIMMED.set(i64::from(mode == rules::AdvisoryMode::Trimmed));
        entries::bind(req, &read, &mut kernels, &expected)?;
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
        // A pass needs exactly the environment's counted kernels, each accepting once (decision 5).
        if RunResult::of_steps(&steps) == RunResult::Pass {
            let names: Vec<&str> = expected.iter().map(|(n, _)| n.as_str()).collect();
            let accepted: Vec<&str> = steps
                .iter()
                .filter(|s| s.counts && s.kind == StepKind::Kernel && s.verdict == StepVerdict::Ok)
                .filter_map(|s| s.name.strip_prefix("kernel:"))
                .collect();
            if !rules::pass_holds(&names, &accepted) {
                let why = format!(
                    "the kernels that accepted ({}) are not the environment's counted kernels ({})",
                    accepted.join(", "),
                    names.join(", ")
                );
                steps.push(no_kernel(steps.len() as u32, &why));
            }
        }
        let advised = self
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
        steps.extend(advised.steps.into_iter().map(|mut s| {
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
                advisory: advised.mode,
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
                let next = if account_checks {
                    ACCOUNT_LIMIT_NEXT_STEP.into()
                } else {
                    time_limit_next_step(req)
                };
                (Some(Code::KernelTimeLimit), Some(next))
            }
            (_, RunResult::Fault) if account_checks => (
                Some(Code::Fault),
                Some(format!(
                    "This is no verdict. Send it again in a minute. If it happens again: {ACCOUNT_LIMIT_NEXT_STEP}"
                )),
            ),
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
        let registration = (!account_checks
            && result == RunResult::Pass
            && !read.entries.is_empty())
        .then(|| db::Registration {
            serving: &self.serving,
            imports: entries::imports(&read),
            entries: std::mem::take(&mut read.entries),
        });
        let verification = match db::record_with_entries(
            &self.pool,
            claim,
            check.id,
            run,
            &att,
            &end,
            registration,
        )
        .await
        {
            Ok(Some(vid)) => vid,
            Ok(None) => return Ok(None),
            Err(error) => {
                if let Some(end) = error.downcast_ref().and_then(entries::refusal) {
                    return self.end(claim, check, path, end).await;
                }
                return Err(error);
            }
        };
        // After the seal: entries and the table. Neither changes the verdict.
        if !self.serving.account_checks()
            && !challenge
            && req.imports.is_empty()
            && result == RunResult::Pass
            && let Err(error) = self
                .registry
                .record(req, &read, verification, &kernels)
                .await
        {
            tracing::warn!(check = %check.id, error = %format!("{error:#}"),
                "the run's registry entries could not be recorded; its verdict stands");
        }
        if !self.serving.account_checks()
            && !challenge
            && req.imports.is_empty()
            && reuse::may_answer(req)
            && reuse::may_record(result)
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
    /// Only when the entries cover every declaration of the submission by its `entry_sha256`, each
    /// with exactly the environment's counted kernels, by name and binary, `expected`: kernels are
    /// never merged across entries.
    async fn known(
        &self,
        req: &Request,
        read: &Read,
        expected: &[(String, String)],
    ) -> anyhow::Result<Option<Vec<ReusedEntry>>> {
        if req.fresh {
            return Ok(None);
        }
        let declared: Vec<&str> = read
            .declarations
            .iter()
            .map(|d| d.entry_sha256.as_str())
            .collect();
        let expected: Vec<(&str, &str)> = expected
            .iter()
            .map(|(n, b)| (n.as_str(), b.as_str()))
            .collect();
        Ok(self
            .registry
            .known(req, read)
            .await?
            .filter(|entries| reuse::known_covers(&declared, entries, &expected)))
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
        expected: &[(String, String)],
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
        let first_idx = 1 + 100 * u32::from(attempt.number - 1);
        let Attempted { runs, no_room } = kernels
            .run(KernelJob {
                claim: Some(qed_core::db::slot_leases::Claim {
                    job: claim.job,
                    worker: claim.worker.to_owned(),
                    locked_at: claim.locked_at,
                    run,
                }),
                request: &check.request,
                read,
                limit: attempt.limit,
                work: dir,
                run,
                first_idx,
                observer,
                fence: Some(lease.fence()),
            })
            .await;
        let used: Vec<u64> = runs.iter().map(|k| k.ended.used_ms(limit)).collect();
        if let Some(refusal) = no_room {
            // The cluster is full: the job waits for room as every job does, and the check stays
            // started. Never `in_flight_cap`, never a fault (docs/verification.md).
            ROOM_WAITS.inc();
            let used = if reserved { used } else { Vec::new() };
            let wait = db::wait_for_room(
                &self.pool,
                claim,
                check.id,
                &used,
                &refusal.why,
                i64::try_from(refusal.waited.as_secs()).unwrap_or(i64::MAX),
                self.room_wait_secs,
            )
            .await?;
            tracing::info!(check = %check.id, why = %refusal.why, ?wait,
                "the check waits for room in the cluster");
            return Ok(None);
        }
        let mut done = matched_runs(runs, expected, first_idx + 50);
        let ends: Vec<KernelEnd> = done
            .iter_mut()
            .map(|k| {
                let end = classify_step(k, limit);
                if let Some(f) = k.finalize {
                    FINALIZE_SECONDS.observe(f.as_secs_f64());
                }
                end
            })
            .collect();
        if reserved {
            // Charged on the larger of CPU and wall time; a kernel ended at its deadline, its limit.
            let used: Vec<u64> = done.iter().map(|k| k.ended.used_ms(limit)).collect();
            if db::settle(&self.pool, claim, check.id, &used)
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
                    wall_ms: k.ended.wall_ms,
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

fn classify_step(k: &mut KernelRun, limit: Duration) -> KernelEnd {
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
    end
}

fn end_str(e: KernelEnd) -> &'static str {
    match e {
        KernelEnd::Accepted => "accepted",
        KernelEnd::Rejected => "rejected",
        KernelEnd::TimeLimit => "time_limit",
        KernelEnd::Fault => "fault",
    }
}

/// `runs` as the environment's counted kernels, `expected`: a report that is not one of them, or
/// repeats one, counts as a fault; each one no report stands for is a fault step, numbered from
/// `missing_idx` (decision 5: never a pass without each).
fn matched_runs(
    mut runs: Vec<KernelRun>,
    expected: &[(String, String)],
    missing_idx: u32,
) -> Vec<KernelRun> {
    let names: Vec<&str> = expected.iter().map(|(n, _)| n.as_str()).collect();
    let reported: Vec<String> = runs
        .iter()
        .map(|k| {
            k.step
                .name
                .strip_prefix("kernel:")
                .unwrap_or(&k.step.name)
                .to_string()
        })
        .collect();
    let reported: Vec<&str> = reported.iter().map(String::as_str).collect();
    let m = rules::matched(&names, &reported);
    for (k, counts) in runs.iter_mut().zip(&m.counts) {
        if !counts {
            k.ended.fault = true;
            k.step.reason = format!(
                "{} is not a counted kernel of the environment, or ran twice",
                k.step.name
            );
        }
    }
    for (i, name) in m.missing.iter().enumerate() {
        let mut step = no_kernel(missing_idx + i as u32, "the attempt did not run it");
        step.name = format!("kernel:{name}");
        runs.push(KernelRun {
            step,
            ended: rules::Ended {
                fault: true,
                ..rules::Ended::default()
            },
            slot: None,
            finalize: None,
        });
    }
    runs
}

/// Each of `kernels` with the SHA-256 of its binary as `record` names it.
fn counted_binaries(
    kernels: &[qed_verify::env::KernelSpec],
    record: &EnvironmentRecord,
) -> Vec<(String, String)> {
    kernels
        .iter()
        .map(|k| {
            let sha = record
                .tools
                .iter()
                .find(|t| t.name == k.name)
                .map_or_else(|| "missing".to_string(), |t| t.sha256.clone());
            (k.name.clone(), sha)
        })
        .collect()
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

/// What helps a direct account check that its warm slots could not finish.
const ACCOUNT_LIMIT_NEXT_STEP: &str =
    "Split the module into smaller ones, or submit the source instead of the export.";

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

/// The subject of a check whose library image is `image`, the mounted environment's.
fn export_subject(req: &Request, read: &Read, image: &str) -> ExportSubject {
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
            image: image.to_string(),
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
fn environment_record(
    env: &qed_verify::env::Environment,
    lean_githash: &str,
    profiles: &Path,
) -> EnvironmentRecord {
    let hash = |p: &Path| qed_verify::pipeline::file_sha256(p).unwrap_or_else(|_| "missing".into());
    let tools = env
        .kernels
        .iter()
        .filter_map(|k| {
            // Export checks run a different executable from ordinary module replay.
            let argv = if k.counts {
                &k.export_input.as_ref()?.argv
            } else {
                &k.argv
            };
            argv.first().map(|b| attestation::Tool {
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
        verifier_sha256: input::verifier_sha256(profiles).unwrap_or_default(),
        kernel_profile: env.kernel_profile.clone(),
        library: qed_core::library_basis::LibraryRecord::of(
            &env.id,
            env.images.get(LIBRARY_ROLE).map(String::as_str),
        ),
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

/// The places of a worker's checks: `at_once` in all, at most [`opt_in_places`] of them for
/// checks with the opt-in, so that those never take every place from checks without it.
pub struct Places {
    all: Arc<tokio::sync::Semaphore>,
    opt_in: Arc<tokio::sync::Semaphore>,
}

/// The places checks with the opt-in may take of `at_once`: a quarter, at least one.
pub fn opt_in_places(at_once: usize) -> usize {
    (at_once / 4).max(1)
}

impl Places {
    pub fn new(at_once: usize) -> Places {
        Places {
            all: Arc::new(tokio::sync::Semaphore::new(at_once)),
            opt_in: Arc::new(tokio::sync::Semaphore::new(opt_in_places(at_once))),
        }
    }

    /// A place, and an opt-in place with it when one is free: the classes the claim may take.
    async fn take(
        &self,
    ) -> (
        tokio::sync::OwnedSemaphorePermit,
        Option<tokio::sync::OwnedSemaphorePermit>,
    ) {
        let place = self
            .all
            .clone()
            .acquire_owned()
            .await
            .expect("the semaphore is never closed");
        (place, self.opt_in.clone().try_acquire_owned().ok())
    }
}

/// The classes a claim with an opt-in place (`opt_in`) or without one may take.
pub fn classes(opt_in: bool) -> Vec<String> {
    if opt_in {
        vec![CLASS.to_string(), OPT_IN_CLASS.to_string()]
    } else {
        vec![CLASS.to_string()]
    }
}

/// Claim check jobs until `stop`, running at most `at_once` at a time, within the room the
/// worker's other loops lease from (`rooms`): a running check counts as a verify run, checks on
/// the lane may take the room held for them, and batch items may not (`jobs::claim_counted`).
/// After `cancel`, abort the running ones (their jobs go back with the worker's other holds).
/// Woken by `wake` for each new check job and each new reading of the room, and looks every 2 s
/// besides.
pub async fn check_loop(
    checker: Arc<Checker>,
    paused: Arc<dyn Fn() -> bool + Send + Sync>,
    at_once: usize,
    mut rooms: watch::Receiver<crate::room::Lease>,
    mut stop: watch::Receiver<bool>,
    mut cancel: watch::Receiver<bool>,
    wake: Arc<Notify>,
) {
    let places = Places::new(at_once);
    let mut running = tokio::task::JoinSet::new();
    let kinds = [JOB_KIND.to_string()];
    loop {
        if *stop.borrow() {
            break;
        }
        let (place, opt_in) = tokio::select! {
            p = places.take() => p,
            _ = stop.changed() => break,
        };
        let (budget, for_checks) =
            crate::app::claim_budget(*rooms.borrow(), checker.reserved, paused());
        let job = match jobs::claim_counted(
            &checker.pool,
            &checker.worker,
            &kinds,
            &classes(opt_in.is_some()),
            checker.lease_secs,
            budget,
            for_checks,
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
                // An opt-in place is held only by a check with the opt-in.
                let opt_in = opt_in.filter(|_| job.payload["class"] == OPT_IN_CLASS);
                running.spawn(async move {
                    let _places = (place, opt_in);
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
                drop((place, opt_in));
                tokio::select! {
                    _ = wake.notified() => {}
                    _ = room_read(&mut rooms) => {}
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

/// A new reading of the room. A worker without a cluster reads none, and its sender is gone: never.
async fn room_read(rooms: &mut watch::Receiver<crate::room::Lease>) {
    if rooms.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// The queue's housekeeping until `stop`: queued checks past their deadline end, queued checks
/// that fit start, checks whose job was lost end, and the metrics of the queue are set.
pub async fn housekeeping(pool: PgPool, mut stop: watch::Receiver<bool>) {
    let mut gauges_read: Option<Instant> = None;
    loop {
        if *stop.borrow() {
            return;
        }
        match db::expire_queued(&pool).await {
            Ok(expired) => {
                QUEUE_EXPIRED.inc_by(expired.ended);
                QUEUE_MOVED.inc_by(expired.moved);
                REFUSALS
                    .with_label_values(&["check", Code::InFlightCap.as_str()])
                    .inc_by(expired.ended);
            }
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
        if gauges_read.is_none_or(|at| at.elapsed() >= GAUGES) {
            gauges_read = Some(Instant::now());
            match db::open_counts(&pool).await {
                Ok(counts) => set_open_gauges(&counts),
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"), "counting open checks failed")
                }
            }
        }
        tokio::select! {
            _ = stop.changed() => {}
            _ = tokio::time::sleep(HOUSEKEEPING) => {}
        }
    }
}

/// Start checking submitted exports for `app` when a checker was prepared: the check
/// loop, its listener and the queue's housekeeping, into `loops`. Nothing starts otherwise.
pub fn start(
    app: &Arc<crate::app::App>,
    checker: Option<Checker>,
    at_once: usize,
    rooms: watch::Receiver<crate::room::Lease>,
    stop: watch::Receiver<bool>,
    cancel: watch::Receiver<bool>,
    loops: &mut tokio::task::JoinSet<()>,
) {
    let Some(checker) = checker else {
        return;
    };
    describe_metrics();
    tracing::info!(environments = ?checker.serving.environments().collect::<Vec<_>>(), at_once,
        "checking submitted exports");
    let checker = Arc::new(checker);
    let wake = Arc::new(Notify::new());
    let pause_app = Arc::clone(app);
    loops.spawn(check_loop(
        checker.clone(),
        Arc::new(move || pause_app.verifier_paused()),
        at_once,
        rooms,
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
static QUEUE_MOVED: LazyLock<IntCounter> = LazyLock::new(|| {
    register(
        IntCounter::new(
            "qed_export_check_queue_moved_total",
            "Queued checks past their deadline whose wait was the cluster's, so their deadline moved on",
        )
        .expect("valid metric"),
    )
});
static RUNNING: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new(
                "qed_export_checks_running",
                "Checks of submitted exports whose job runs, by path",
            ),
            &["path"],
        )
        .expect("valid metric"),
    )
});
static WAITING: LazyLock<IntGaugeVec> = LazyLock::new(|| {
    register(
        IntGaugeVec::new(
            Opts::new(
                "qed_export_checks_waiting",
                "Open checks of submitted exports that wait, by what for (room: a place in the cluster; cap: their account's cap of checks in flight) and path",
            ),
            &["wait", "path"],
        )
        .expect("valid metric"),
    )
});
static COUNTED_SECONDS: LazyLock<HistogramVec> = LazyLock::new(|| {
    register(
        HistogramVec::new(
            HistogramOpts::new(
                "qed_export_check_counted_seconds",
                "Time of a check from its request to its counted result, by the database's clock, every wait included, by the path that decided it",
            )
            .buckets(vec![
                0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 15.0, 30.0, 60.0, 120.0, 300.0, 900.0,
                3600.0,
            ]),
            &["path"],
        )
        .expect("valid metric"),
    )
});
static ROOM_WAITS: LazyLock<IntCounter> = LazyLock::new(|| {
    register(
        IntCounter::new(
            "qed_export_check_room_waits_total",
            "Attempts whose kernels the cluster had no room for, so the check's job went back to wait for room",
        )
        .expect("valid metric"),
    )
});
static REFUSALS: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register(
        IntCounterVec::new(
            Opts::new(
                "qed_export_check_refusals_total",
                "Checks refused, by where (check: by the worker) and code; the site counts those refused at intake",
            ),
            &["at", "code"],
        )
        .expect("valid metric"),
    )
});

/// Set the gauges of open checks from `counts` (`db::open_counts`): each wait and path not in it
/// is 0.
fn set_open_gauges(counts: &[(String, String, i64)]) {
    for path in ["lane", "batch"] {
        RUNNING.with_label_values(&[path]).set(0);
        for wait in ["room", "cap"] {
            WAITING.with_label_values(&[wait, path]).set(0);
        }
    }
    for (wait, path, n) in counts {
        if wait == "running" {
            RUNNING.with_label_values(&[path]).set(*n);
        } else {
            WAITING.with_label_values(&[wait, path]).set(*n);
        }
    }
}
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
    LazyLock::force(&QUEUE_MOVED);
    LazyLock::force(&COUNTED_SECONDS);
    LazyLock::force(&ROOM_WAITS);
    LazyLock::force(&REFUSALS);
    set_open_gauges(&[]);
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
