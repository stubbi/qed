//! A verification run: its steps in order, each recorded, and the sealed attestation.
//!
//! The same code runs on a developer's machine (the [`LocalExecutor`], bubblewrap), in the worker
//! (a Kubernetes executor in `qed-worker`), and for a witness. What decides the verdict is in this
//! file and in [`crate::analysis`]: the exit codes of the untrusted steps and QED's own reading of
//! the exports. Nothing a sandboxed process prints is believed; its output is only its log.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use qed_core::attestation::{
    Attestation, Claim, ComparedTheorem, Comparison, DeclarationsDigest, EnvironmentRecord,
    Evidence, ExportRef, InputFile, PairSubject, ProjectSubject, RunInfo, SCHEMA, SourceSubject,
    Subject, Tool,
};
use qed_core::blob::{BlobStore, LogCapture};
use qed_core::module;
use qed_core::run::{RunResult, StepKind, StepRecord, StepVerdict};
use qed_core::witness::{DeclarationHashes, declarations_sha256};
use qed_source::{Revision, SOURCE_FILE};
use serde_json::{Value, json};

use crate::analysis::{self, Described, Finding, Listed, PairVerdict};
use crate::comparator::{self, ComparatorConfig};
use futures::FutureExt;

use crate::env::{Environment, KernelInput, KernelSpec, Reference};
use crate::export::{Export, Kind, Limits, STANDARD_AXIOMS};
use crate::libraries::{self, Rules};
use crate::local::{self, Command, Outcome, Prestage, Sandbox, Stage};
use crate::reuse;
use crate::spec::{
    PairSpec, PairStyle, ProjectSpec, SUBMISSION, SourceSpec, check_challenge_module, module_path,
};

pub mod analyze;
pub use analyze::{Analyzer, IN_PROCESS};
mod dependency_capture;
pub use dependency_capture::{
    BASE_CAPTURE_STEP, BaseBundle, BasePart, BaseReport, MAX_REPORT_BYTES, MeasuredView,
};
mod dependency_trial;
pub use dependency_trial::{DependencyTrial, DependencyTrialMode, TRIAL_REPORT_STEP};
mod registry_capture;
mod registry_dependencies;
mod registry_project;
pub use registry_capture::{RegistryEvidenceFile, RegistryPackageCapture};
pub use registry_dependencies::{
    RegistryDependencyBudget, RegistryDependencyEvidence, RegistryDependencyResolver,
    RegistryDependencySelection,
};
pub use registry_project::RegistryProducerProfile;
mod library_replay;
mod replay_fallback;
pub use library_replay::{LibraryReplayRecord, run_library_root};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where steps run.
#[async_trait]
pub trait Executor: Send + Sync {
    /// Run `cmd`; every chunk of its output is sent to `log` as it arrives.
    async fn run(
        &self,
        cmd: Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<Outcome>;
    /// Release what the executor holds for the run in `work` (its volume, its staged files). Called
    /// once the run ended, whatever its result.
    async fn finish(&self, _work: &Path) {}
    /// Run one batch of a pair group (ADR 0046): at most one command of each member, each in a
    /// sandbox of its own, one after another. The outcomes follow the commands' order. By default
    /// each command runs as [`Executor::run`] runs it, so a group isolates each command as a run
    /// of its own does.
    async fn run_batch(
        &self,
        batch: Vec<crate::group::BatchCommand>,
    ) -> Vec<anyhow::Result<Outcome>> {
        let mut outcomes = Vec::with_capacity(batch.len());
        for c in batch {
            outcomes.push(self.run(c.cmd, c.log).await);
        }
        outcomes
    }
    /// Whether [`Executor::run_batch`] runs a batch's commands in one sandbox they share (a batch
    /// pod). A fault such a batch caused is then no outcome of the member's own, and the member's
    /// pair runs again alone (ADR 0046). The default `run_batch` shares nothing.
    fn batches_share_a_sandbox(&self) -> bool {
        false
    }
    /// How the commands of a batch are isolated, for the record of each step a batch ran.
    fn batch_sandbox(&self) -> String {
        self.sandbox()
    }
    /// How many steps of one run may run at once. A step starts when the steps it reads from
    /// have finished and one of these places is free (ADR 0024); with one place the steps run one
    /// after another, in the order of the record.
    fn steps_at_once(&self) -> usize {
        1
    }
    /// The smallest deadline this executor can enforce without extending it.
    fn minimum_step_timeout(&self) -> Duration {
        Duration::ZERO
    }
    /// How steps are isolated, for the record.
    fn sandbox(&self) -> String;
    /// The image the steps run in, by digest, or `local:<sha256 of qed-verify>`.
    fn image(&self) -> String;
    fn host(&self) -> String;
}

/// Runs steps on this machine.
pub struct LocalExecutor {
    pub sandbox: Sandbox,
    pub image: String,
    /// Steps of one run at once. One by default: a local sandbox has no memory limit, and two
    /// Mathlib steps at once can exhaust a small machine.
    pub steps_at_once: usize,
}

impl LocalExecutor {
    pub fn new(sandbox: Sandbox) -> LocalExecutor {
        let image = std::env::current_exe()
            .ok()
            .and_then(|p| file_sha256(&p).ok())
            .map(|h| format!("local:{h}"))
            .unwrap_or_else(|| "local:unknown".into());
        LocalExecutor {
            sandbox,
            image,
            steps_at_once: 1,
        }
    }
}

#[async_trait]
impl Executor for LocalExecutor {
    async fn run(
        &self,
        cmd: Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<Outcome> {
        let sandbox = self.sandbox;
        tokio::task::spawn_blocking(move || {
            local::run(sandbox, &cmd, &mut |b| {
                let _ = log.blocking_send(b.to_vec());
            })
        })
        .await?
    }

    fn steps_at_once(&self) -> usize {
        self.steps_at_once
    }

    fn sandbox(&self) -> String {
        self.sandbox.short().to_string()
    }

    fn image(&self) -> String {
        self.image.clone()
    }

    fn host(&self) -> String {
        std::fs::read_to_string("/etc/hostname")
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "local".into())
    }
}

/// Live progress of a run, for the site (the worker writes it to `run_steps` and `run_log_chunks`).
#[async_trait]
pub trait Observer: Send + Sync {
    async fn step_started(&self, _idx: u32, _name: &str, _kind: StepKind, _command: &[String]) {}
    async fn step_log(&self, _idx: u32, _chunk: &[u8]) {}
    async fn step_log_truncated(&self, _idx: u32) {}
    async fn step_finished(&self, _step: &StepRecord) {}
    /// A finished step again, after the trusted side changed its verdict, reason or outputs (a
    /// compiled file found after `fetch:source`, say). The record replaces the earlier one.
    async fn step_amended(&self, _step: &StepRecord) {}
}

pub struct NoObserver;

impl Observer for NoObserver {}

/// Prints step boundaries to standard error, for the command line.
pub struct PrintObserver;

#[async_trait]
impl Observer for PrintObserver {
    async fn step_started(&self, idx: u32, name: &str, _kind: StepKind, _command: &[String]) {
        eprintln!("[{idx:>2}] {name} ...");
    }
    async fn step_finished(&self, s: &StepRecord) {
        let counts = if s.counts { "" } else { " (does not count)" };
        let reason = if s.reason.is_empty() {
            String::new()
        } else {
            format!(": {}", s.reason)
        };
        eprintln!(
            "[{:>2}] {} {}{} in {:.1}s, cpu {:.1}s, peak {} MB{}",
            s.idx,
            s.name,
            s.verdict.as_str(),
            counts,
            s.wall_ms as f64 / 1000.0,
            s.cpu_ms as f64 / 1000.0,
            s.peak_memory_bytes >> 20,
            reason
        );
    }
}

/// Everything a run needs besides its subject.
#[derive(Clone)]
pub struct Context<'a> {
    pub env: &'a Environment,
    pub reference: &'a Reference,
    pub reference_sha256: String,
    pub executor: &'a dyn Executor,
    pub blobs: &'a dyn BlobStore,
    pub observer: &'a dyn Observer,
    /// A fresh directory for this run; removed by the caller.
    pub work: PathBuf,
    pub run_id: String,
    /// `qed`, `qed-second` or a witness key id.
    pub runner: String,
    pub operated_by: String,
    /// Exports up to this size are kept in the blob store.
    pub keep_exports_up_to: u64,
    pub limits: Limits,
    /// The trusted caller's opt-in to shared module replay, in addition to binary capability.
    pub allow_shared_module_replay: bool,
    /// Exact operator-selected Kubernetes pair canary, never a candidate setting.
    pub replay_memory_canary: bool,
    /// Trusted exact-pair gzip staging trial; never set by a submitted spec.
    pub stage_codec_canary: bool,
    /// Trusted, exact advisory Statement pair trial with a compatible pinned verifier.
    pub comparator_derive_canary: bool,
    /// Trusted exact-pair soft first-placement hint; never a candidate setting.
    pub warm_placement_canary: bool,
    /// Exact advisory pair trial: prepare both reader configurations before dispatch.
    pub pair_readers_prestage_canary: bool,
    /// Where a pair looks for challenge modules an earlier run compiled (ADR 0023). `None` builds
    /// every module.
    pub modules: Option<&'a dyn crate::reuse::ModuleRegistry>,
    /// Where a pair's exports are parsed for its analysis and for the files its export kernels
    /// check: in a child process ([`Analyzer::this_binary`]), or here ([`IN_PROCESS`]).
    pub analyzer: &'a Analyzer,
}

/// What a run produced.
pub struct RunOutput {
    pub attestation: Attestation,
    /// Trusted pipeline result, separate from the attestation marker. The worker must still
    /// match the independently selected dependency recording intent.
    pub dependency_record: Option<qed_core::attestation::ResearchDependencyEvidence>,
    /// Exact captured registry artifacts, separately admitted by the worker.
    pub registry_package: Option<RegistryPackageCapture>,
    pub declarations: Vec<Listed>,
    pub pair: Option<PairVerdict>,
    /// For a project: the commit and up to [`MAX_ANCESTRY`] of its ancestors, newest first, as git
    /// listed them in the fetch step. Recording moves a theorem from one commit's run to another's
    /// only when the first commit is among the second's ancestors (COR3-03). Empty when unknown.
    pub ancestry: Vec<String>,
    /// For a course draft: what the constants of its own module refer to
    /// ([`analysis::module_graph`]).
    pub module_graph: Option<qed_core::learn_rules::ModuleGraph>,
}

/// Ancestors of a project's commit the fetch step lists: far more than a library's history.
pub const MAX_ANCESTRY: usize = 200_000;

impl RunOutput {
    pub fn declaration_hashes(&self) -> Vec<DeclarationHashes> {
        self.declarations.iter().map(|d| d.hashes.clone()).collect()
    }
}

fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn file_sha256(path: &Path) -> anyhow::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

static TOOL_HASHES: std::sync::LazyLock<Mutex<BTreeMap<PathBuf, String>>> =
    std::sync::LazyLock::new(|| Mutex::new(BTreeMap::new()));

pub(crate) fn tool_sha256(path: &Path) -> String {
    if let Some(h) = TOOL_HASHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(path)
    {
        return h.clone();
    }
    let h = file_sha256(path).unwrap_or_else(|_| "missing".into());
    TOOL_HASHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_path_buf(), h.clone());
    h
}

/// The steps of one run, as they are recorded.
struct Recorder<'a> {
    ctx: &'a Context<'a>,
    steps: Vec<StepRecord>,
    /// Each step's verdict, reason and outputs as the observer last saw them.
    sent: Vec<(StepVerdict, String, BTreeMap<String, Value>)>,
    /// The first bytes of the last step's log, for the reason line.
    last_head: Vec<u8>,
    /// The run's places for steps that run at once ([`Executor::steps_at_once`]).
    places: tokio::sync::Semaphore,
}

/// The first compiler error, in Lean's `file:line:col: error` form. A submission can print while it
/// is elaborated, so this is a hint for the reader, never a verdict.
fn first_error(log: &[u8], work: &Path) -> String {
    let text = String::from_utf8_lossy(log);
    let w = work.display().to_string();
    for line in text.lines() {
        let l = line.replace(&format!("{w}/"), "");
        let mut parts = l.splitn(4, ':');
        if let (Some(_file), Some(a), Some(b), Some(rest)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
            && a.chars().all(|c| c.is_ascii_digit())
            && b.chars().all(|c| c.is_ascii_digit())
            && rest.trim_start().starts_with("error")
        {
            return l.trim().chars().take(300).collect();
        }
    }
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.replace(&w, "<work>").chars().take(300).collect())
        .unwrap_or_else(|| "no output".into())
}

/// A command step that has run: how it ended, its record, and the first bytes of its log.
struct Ran {
    outcome: Outcome,
    record: StepRecord,
    head: Vec<u8>,
}

/// Whether a finished step decides the run: a step that counts and rejected or faulted. A step
/// whose inputs come from such a step is skipped.
fn decides(s: &StepRecord) -> bool {
    s.counts && matches!(s.verdict, StepVerdict::Rejected | StepVerdict::Fault)
}

impl<'a> Recorder<'a> {
    fn new(ctx: &'a Context<'a>) -> Recorder<'a> {
        let places = ctx
            .executor
            .steps_at_once()
            .clamp(1, tokio::sync::Semaphore::MAX_PERMITS);
        Recorder {
            ctx,
            steps: Vec::new(),
            sent: Vec::new(),
            last_head: Vec::new(),
            places: tokio::sync::Semaphore::new(places),
        }
    }

    fn next_idx(&self) -> u32 {
        self.steps.len() as u32
    }

    /// Append a step that was announced to the observer. Its verdict, reason and outputs are what
    /// the observer saw.
    fn record(&mut self, rec: StepRecord) {
        self.sent
            .push((rec.verdict, rec.reason.clone(), rec.outputs.clone()));
        self.steps.push(rec);
    }

    /// Append steps that ran at once, each at its place: the places continue the record without
    /// a gap.
    fn record_all(&mut self, mut recs: Vec<StepRecord>) -> anyhow::Result<()> {
        recs.sort_by_key(|r| r.idx);
        for r in recs {
            anyhow::ensure!(
                r.idx == self.next_idx(),
                "step {} has place {}, but the record has {} steps",
                r.name,
                r.idx,
                self.steps.len()
            );
            self.record(r);
        }
        Ok(())
    }

    /// Tell the observer that a step finished, with the verdict the trusted side gave it.
    async fn announce(&self, rec: &StepRecord) {
        self.ctx.observer.step_finished(rec).await;
    }

    /// Send again every step the trusted side changed after it finished, so that the live record
    /// says what the attestation says.
    async fn send_amended(&mut self) {
        for (s, sent) in self.steps.iter().zip(self.sent.iter_mut()) {
            let now = (s.verdict, s.reason.clone(), s.outputs.clone());
            if now != *sent {
                self.ctx.observer.step_amended(s).await;
                *sent = now;
            }
        }
    }

    /// Run a sandboxed command as one step, at the end of the record.
    #[allow(clippy::too_many_arguments)]
    async fn exec(
        &mut self,
        name: &str,
        kind: StepKind,
        cmd: Command,
        counts: bool,
        classify: impl FnOnce(&Outcome, &[u8], &Path) -> (StepVerdict, String),
        outputs: BTreeMap<String, Value>,
    ) -> (Outcome, u32) {
        let idx = self.next_idx();
        let ran = self
            .run(idx, name, kind, cmd, counts, classify, outputs)
            .await;
        self.announce(&ran.record).await;
        self.last_head = ran.head;
        self.record(ran.record);
        (ran.outcome, idx)
    }

    /// Run a sandboxed command as the step at place `idx`, once one of the run's places is free.
    /// The caller announces the record when the trusted side is done with it, and records it.
    #[allow(clippy::too_many_arguments)]
    async fn run(
        &self,
        idx: u32,
        name: &str,
        kind: StepKind,
        cmd: Command,
        counts: bool,
        classify: impl FnOnce(&Outcome, &[u8], &Path) -> (StepVerdict, String),
        outputs: BTreeMap<String, Value>,
    ) -> Ran {
        self.run_with_fallback(idx, name, kind, cmd, counts, classify, outputs, None)
            .await
    }

    /// Run a step with an optional bounded retry of the same kernel's entire module list.
    #[allow(clippy::too_many_arguments)]
    async fn run_with_fallback(
        &self,
        idx: u32,
        name: &str,
        kind: StepKind,
        mut cmd: Command,
        counts: bool,
        classify: impl FnOnce(&Outcome, &[u8], &Path) -> (StepVerdict, String),
        mut outputs: BTreeMap<String, Value>,
        fallback_argv: Option<Vec<String>>,
    ) -> Ran {
        cmd.stage = match kind {
            StepKind::Fetch => Stage::Fetch,
            StepKind::Build => Stage::Build,
            _ => Stage::Replay,
        };
        // The semaphore is never closed, so a place always comes.
        let _place = self.places.acquire().await.ok();
        let mut command = cmd.argv.clone();
        if let Some(p) = &cmd.stdout_to {
            command.push(format!("> {}", p.display()));
        }
        let command: Vec<String> = command
            .iter()
            .map(|a| a.replace(&self.ctx.work.display().to_string(), "/work"))
            .collect();
        self.ctx
            .observer
            .step_started(idx, name, kind, &command)
            .await;
        let started = now();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(local::LOG_QUEUE_CHUNKS);
        let (live_tx, mut live_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(local::LOG_QUEUE_CHUNKS);
        let live_truncated = AtomicBool::new(false);
        let truncated = &live_truncated;
        let header = format!("$ {}\n", command.join(" ")).into_bytes();
        let header_len = header.len();
        let observer = self.ctx.observer;
        let fallback = fallback_argv.map(|argv| replay_fallback::Fallback {
            recorded_argv: argv
                .iter()
                .map(|a| a.replace(&self.ctx.work.display().to_string(), "/work"))
                .collect(),
            argv,
        });
        let run = replay_fallback::run(self.ctx.executor, cmd, fallback, tx);
        let drain = async move {
            let mut capture = LogCapture::default();
            capture.push(&header);
            let mut head = Vec::new();
            // The live queue has room for the header before source output begins.
            let mut live = live_tx.try_send(header).ok().map(|()| live_tx);
            while let Some(chunk) = rx.recv().await {
                if head.len() < 256 * 1024 {
                    head.extend_from_slice(&chunk[..chunk.len().min(256 * 1024 - head.len())]);
                }
                capture.push(&chunk);
                if let Some(sender) = &live
                    && sender.try_send(chunk).is_err()
                {
                    // Preserve a contiguous prefix. The authoritative capture continues.
                    truncated.store(true, Ordering::Relaxed);
                    live = None;
                }
            }
            (head, capture)
        };
        let persist = async {
            while let Some(chunk) = live_rx.recv().await {
                observer.step_log(idx, &chunk).await;
            }
            if live_truncated.load(Ordering::Relaxed) {
                observer.step_log_truncated(idx).await;
            }
        };
        let capture_run = async { tokio::join!(run, drain) };
        tokio::pin!(capture_run);
        // Ending a run never waits for the optional live writer. Its final capture is independent.
        let (outcome, (head, capture)) = tokio::select! {
            result = &mut capture_run => result,
            () = persist => capture_run.await,
        };
        let retried = outcome.retried;
        let prior_usage = outcome.prior_usage;
        if let Some(evidence) = outcome.evidence {
            outputs.insert("shared_module_fallback".into(), evidence);
        }
        let (outcome, verdict, reason) = match outcome.outcome {
            Ok(o) => {
                let (v, r) = if let Some(e) = &o.sandbox_error {
                    (
                        StepVerdict::Fault,
                        if o.copy_back_failed {
                            format!("the step ran, but its outputs could not be copied back: {e}")
                        } else {
                            format!("the sandbox could not be set up: {e}")
                        },
                    )
                } else if o.timed_out {
                    (
                        StepVerdict::Fault,
                        format!(
                            "time limit: the step did not finish within {}s",
                            self.ctx.env.step_timeout_secs
                        ),
                    )
                } else if let Some(limit) = o.out_of_memory {
                    (StepVerdict::Fault, out_of_memory(limit))
                } else {
                    let recent;
                    let joined;
                    let diagnostic = if kind == StepKind::Compare {
                        recent = capture.recent(256 * 1024);
                        if capture.total() > recent.len() as u64 {
                            // The cut can fall in the middle of a diagnostic line.
                            recent
                                .iter()
                                .position(|&byte| byte == b'\n')
                                .map_or(&[][..], |newline| &recent[newline + 1..])
                        } else {
                            recent.as_slice()
                        }
                    } else if let Some(head) = &o.retry_log_head {
                        head.as_slice()
                    } else if retried {
                        // The captured prefix may be from the unsuccessful first attempt. The
                        // verdict is the second attempt's; its diagnostics remain in the log.
                        &[]
                    } else if kind == StepKind::Build {
                        // Lake prints a failed job's log last, after a line for every module it
                        // built, so a build is classified from both ends of its log.
                        joined = head_and_tail(
                            &head,
                            &capture.recent(256 * 1024),
                            capture.total(),
                            header_len,
                        );
                        joined.as_slice()
                    } else {
                        head.as_slice()
                    };
                    classify(&o, diagnostic, &self.ctx.work)
                };
                // A step that ran again after an end it may have had for its memory, and that
                // ended with `RUNTIME_ERROR_EXIT`, says what that code is. Its verdict stays.
                let ran_again = retried
                    || o.ran_out_of_memory_at.is_some()
                    || o.ran_again_after_runtime_error_at.is_some();
                let r = if v == StepVerdict::Fault && o.runtime_error_exit && ran_again {
                    format!("{r}; {}", local::RUNTIME_ERROR_WHY)
                } else {
                    r
                };
                (o, v, r)
            }
            Err(e) => (
                replay_fallback::fault_outcome(prior_usage, retried, &e),
                StepVerdict::Fault,
                format!("the step could not be run: {e}"),
            ),
        };
        let mut log = capture.store(self.ctx.blobs).await.ok();
        if outcome.log_incomplete {
            outputs.insert("log_incomplete".into(), json!(true));
            if let Some(log) = &mut log {
                let observed_sha256 = std::mem::take(&mut log.stream_sha256);
                outputs.insert("log_capture_digest".into(), json!(observed_sha256));
            }
        }
        if log.is_none() {
            observer.step_log_truncated(idx).await;
        }
        if let Some(sig) = outcome.signal {
            outputs.insert("signal_name".into(), json!(signal_name(sig)));
        }
        if let Some(limit) = outcome.out_of_memory {
            outputs.insert("out_of_memory_limit_bytes".into(), json!(limit));
        }
        if let Some(limit) = outcome.ran_out_of_memory_at {
            outputs.insert("earlier_attempt_out_of_memory_bytes".into(), json!(limit));
        }
        if let Some(limit) = outcome.ran_again_after_runtime_error_at {
            outputs.insert(
                "earlier_attempt_runtime_error_exit_bytes".into(),
                json!(limit),
            );
        }
        if let Some(timing) = &outcome.kubernetes_timing {
            outputs.insert("kubernetes_timing".into(), json!(timing));
        }
        if let Some(batch) = &outcome.batch {
            outputs.insert("batch".into(), json!(batch));
        }
        // Which path served the step (ADR 0055): a slot, or the executor's own after a slot could
        // not.
        if let Some(slot) = &outcome.slot {
            outputs.insert("slot".into(), json!(slot));
        }
        if let Some(why) = &outcome.slot_fault {
            outputs.insert("slot_fault".into(), json!(why));
        }
        let record = StepRecord {
            idx,
            name: name.into(),
            kind,
            command,
            image: self.ctx.executor.image(),
            sandbox: outcome
                .slot
                .as_ref()
                .map(|s| s.sandbox.clone())
                .or_else(|| outcome.batch.as_ref().map(|b| b.sandbox.clone()))
                .unwrap_or_else(|| self.ctx.executor.sandbox()),
            started_at: started,
            finished_at: now(),
            wall_ms: outcome.wall_ms,
            cpu_ms: outcome.cpu_ms,
            peak_memory_bytes: outcome.peak_memory_bytes,
            exit_code: outcome.exit_code,
            signal: outcome.signal,
            verdict,
            counts,
            reason,
            log,
            outputs,
        };
        Ran {
            outcome,
            record,
            head,
        }
    }

    /// A step QED's own code does in this process (staging inputs, analysis, sealing).
    async fn trusted(
        &mut self,
        name: &str,
        kind: StepKind,
        command: Vec<String>,
        f: impl FnOnce(&mut Vec<u8>) -> (StepVerdict, String, BTreeMap<String, Value>),
    ) -> StepVerdict {
        let rec = self
            .trusted_at(self.next_idx(), name, kind, command, f)
            .await;
        let verdict = rec.verdict;
        self.record(rec);
        verdict
    }

    /// A trusted step at place `idx`, announced.
    async fn trusted_at(
        &self,
        idx: u32,
        name: &str,
        kind: StepKind,
        command: Vec<String>,
        f: impl FnOnce(&mut Vec<u8>) -> (StepVerdict, String, BTreeMap<String, Value>),
    ) -> StepRecord {
        self.trusted_at_counted(idx, name, kind, command, true, f)
            .await
    }

    async fn trusted_at_counted(
        &self,
        idx: u32,
        name: &str,
        kind: StepKind,
        command: Vec<String>,
        counts: bool,
        f: impl FnOnce(&mut Vec<u8>) -> (StepVerdict, String, BTreeMap<String, Value>),
    ) -> StepRecord {
        let started = self.start_trusted(idx, name, kind, &command).await;
        let t = std::time::Instant::now();
        let cpu0 = cpu_ms_self();
        let mut log = trusted_log_header(&command);
        let (verdict, reason, outputs) = f(&mut log);
        let usage = analyze::Usage {
            wall_ms: t.elapsed().as_millis() as u64,
            cpu_ms: cpu_ms_self().saturating_sub(cpu0),
            peak_memory_bytes: peak_rss_self(),
        };
        let found = TrustedFindings {
            verdict,
            reason,
            outputs,
            log,
        };
        self.trusted_record(idx, name, kind, command, counts, started, usage, found)
            .await
    }

    /// Announce a trusted step at place `idx`, and say when it started.
    async fn start_trusted(
        &self,
        idx: u32,
        name: &str,
        kind: StepKind,
        command: &[String],
    ) -> String {
        self.ctx
            .observer
            .step_started(idx, name, kind, command)
            .await;
        now()
    }

    /// The record of a trusted step that started at `started`, announced.
    #[allow(clippy::too_many_arguments)]
    async fn trusted_record(
        &self,
        idx: u32,
        name: &str,
        kind: StepKind,
        command: Vec<String>,
        counts: bool,
        started: String,
        usage: analyze::Usage,
        found: TrustedFindings,
    ) -> StepRecord {
        let TrustedFindings {
            verdict,
            reason,
            outputs,
            mut log,
        } = found;
        if !reason.is_empty() {
            log.extend_from_slice(format!("{}: {reason}\n", verdict.as_str()).as_bytes());
        }
        self.ctx.observer.step_log(idx, &log).await;
        let mut cap = LogCapture::default();
        cap.push(&log);
        let logref = cap.store(self.ctx.blobs).await.ok();
        let rec = StepRecord {
            idx,
            name: name.into(),
            kind,
            command,
            image: self.ctx.executor.image(),
            sandbox: "trusted".into(),
            started_at: started,
            finished_at: now(),
            wall_ms: usage.wall_ms,
            cpu_ms: usage.cpu_ms,
            peak_memory_bytes: usage.peak_memory_bytes,
            exit_code: Some(if verdict == StepVerdict::Ok { 0 } else { 1 }),
            signal: None,
            verdict,
            counts,
            reason,
            log: logref,
            outputs,
        };
        self.announce(&rec).await;
        rec
    }

    async fn skip(&mut self, name: &str, kind: StepKind, counts: bool, why: &str) {
        let rec = self
            .skipped_at(self.next_idx(), name, kind, counts, why)
            .await;
        self.record(rec);
    }

    /// A step at place `idx` that does not run, announced: not applicable, or skipped.
    async fn skipped_at(
        &self,
        idx: u32,
        name: &str,
        kind: StepKind,
        counts: bool,
        why: &str,
    ) -> StepRecord {
        let verdict = if why.starts_with("not applicable") {
            StepVerdict::NotApplicable
        } else {
            StepVerdict::Skipped
        };
        self.unrun_at(idx, name, kind, counts, verdict, why).await
    }

    /// A step at place `idx` that ran no command, with the verdict `verdict`, announced.
    async fn unrun_at(
        &self,
        idx: u32,
        name: &str,
        kind: StepKind,
        counts: bool,
        verdict: StepVerdict,
        why: &str,
    ) -> StepRecord {
        let rec = StepRecord {
            idx,
            name: name.into(),
            kind,
            command: vec![],
            image: self.ctx.executor.image(),
            sandbox: self.ctx.executor.sandbox(),
            started_at: now(),
            finished_at: now(),
            wall_ms: 0,
            cpu_ms: 0,
            peak_memory_bytes: 0,
            exit_code: None,
            signal: None,
            verdict,
            counts,
            reason: why.into(),
            log: None,
            outputs: BTreeMap::new(),
        };
        self.ctx.observer.step_started(idx, name, kind, &[]).await;
        self.announce(&rec).await;
        rec
    }

    fn decided(&self) -> bool {
        self.steps.iter().any(decides)
    }
}

/// Why a step that used all of its memory has no verdict.
fn out_of_memory(limit: u64) -> String {
    match limit {
        0 => "out of memory: the step used all the memory it may use".into(),
        l => format!(
            "out of memory: the step used all of the {} MiB it may use",
            l.div_ceil(1 << 20)
        ),
    }
}

fn signal_name(sig: i32) -> &'static str {
    match sig {
        6 => "SIGABRT",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        15 => "SIGTERM",
        _ => "signal",
    }
}

/// What a trusted step found: its verdict, the reason, its outputs, and its log from the command
/// line on.
struct TrustedFindings {
    verdict: StepVerdict,
    reason: String,
    outputs: BTreeMap<String, Value>,
    log: Vec<u8>,
}

/// The first line of a trusted step's log: its command.
fn trusted_log_header(command: &[String]) -> Vec<u8> {
    format!("$ {}\n", command.join(" ")).into_bytes()
}

fn cpu_ms_self() -> u64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    (ru.ru_utime.tv_sec as u64 * 1000 + ru.ru_utime.tv_usec as u64 / 1000)
        + (ru.ru_stime.tv_sec as u64 * 1000 + ru.ru_stime.tv_usec as u64 / 1000)
}

fn peak_rss_self() -> u64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    ru.ru_maxrss as u64 * 1024
}

fn mkdir(p: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(p)?;
    std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    Ok(())
}

fn classify_kernel(o: &Outcome, head: &[u8], _work: &Path) -> (StepVerdict, String) {
    // A captured retry head starts with the final process's own bytes, not a command header.
    // Keep the ordinary path's existing treatment of the head.
    let first = String::from_utf8_lossy(head)
        .lines()
        .skip(usize::from(o.retry_log_head.is_none()))
        .find(|l| !l.trim().is_empty())
        .map(|l| l.chars().take(200).collect::<String>())
        .unwrap_or_default();
    let detail = if first.is_empty() {
        String::new()
    } else {
        format!(": {first}")
    };
    match (o.exit_code, o.signal) {
        (Some(0), _) => (StepVerdict::Ok, String::new()),
        (Some(1), _) => (
            StepVerdict::Rejected,
            format!("the kernel rejected it (exit 1){detail}"),
        ),
        (Some(c), _) => (
            StepVerdict::Fault,
            format!("the kernel exited with {c}, which is no verdict{detail}"),
        ),
        (None, Some(s)) => (
            StepVerdict::Fault,
            format!("the kernel was ended by {} ({s})", signal_name(s)),
        ),
        _ => (
            StepVerdict::Fault,
            "the kernel did not report an exit code".into(),
        ),
    }
}

/// `lake comparator` exits 1 for a rejection and for its own failures alike; its last `error:` line
/// says which.
fn classify_comparator(o: &Outcome, tail: &[u8], _work: &Path) -> (StepVerdict, String) {
    let text = String::from_utf8_lossy(tail);
    let last_error = text
        .lines()
        .rev()
        .find(|l| l.starts_with("error: "))
        .unwrap_or("")
        .chars()
        .take(300)
        .collect::<String>();
    match o.exit_code {
        Some(0) => (StepVerdict::Ok, String::new()),
        Some(1) if o.log_transport_interrupted => (
            StepVerdict::Fault,
            "the comparator's incomplete log could not distinguish a rejection from a fault".into(),
        ),
        Some(1) if last_error.contains("Error while interacting with") => {
            (StepVerdict::Fault, last_error)
        }
        Some(1) if last_error.starts_with("error: Const not found in challenge") => (
            StepVerdict::Fault,
            format!(
                "QED's export of the statement lacks a constant the comparator needs: {last_error}"
            ),
        ),
        Some(1) if o.log_incomplete && !comparator_rejected(&last_error) => (
            StepVerdict::Fault,
            "the comparator did not report a recognized rejection in its retained log".into(),
        ),
        Some(1) if last_error.is_empty() => (
            StepVerdict::Rejected,
            "comparator rejected the solution".into(),
        ),
        Some(1) => (StepVerdict::Rejected, last_error),
        other => (
            StepVerdict::Fault,
            format!("comparator could not run (exit {other:?}): {last_error}"),
        ),
    }
}

fn comparator_rejected(line: &str) -> bool {
    let Some(detail) = line.strip_prefix("error: ") else {
        return false;
    };
    detail == "Lean default exited with 1"
        || [
            "Challenge and solution constant kind don't match:",
            "Challenge and solution theorem statement do not match:",
            "Const does not match between challenge and target ",
            "Const not found in solution",
            "Constant not found in solution ",
            "Illegal axiom detected:",
            "Solution constant is not a definition:",
            "Solution constant is not a theorem:",
        ]
        .iter()
        .any(|prefix| detail.starts_with(*prefix))
}

fn classify_export(o: &Outcome, head: &[u8], work: &Path) -> (StepVerdict, String) {
    match o.exit_code {
        Some(0) => (StepVerdict::Ok, String::new()),
        _ => (
            StepVerdict::Fault,
            format!("the export did not complete: {}", first_error(head, work)),
        ),
    }
}

impl<'a> Context<'a> {
    fn lean_env(&self, lean_path: &str) -> Vec<(String, String)> {
        vec![
            (
                "PATH".into(),
                format!("{}/bin:/usr/bin:/bin", self.env.toolchain_dir.display()),
            ),
            ("LEAN_PATH".into(), lean_path.to_string()),
            (
                "LEAN_SYSROOT".into(),
                self.env.toolchain_dir.display().to_string(),
            ),
            ("LEAN_ABORT_ON_PANIC".into(), "1".into()),
            ("LANG".into(), "C.UTF-8".into()),
        ]
    }

    fn base_cmd(&self, argv: Vec<String>, cwd: &Path) -> Command {
        Command {
            argv,
            env: vec![],
            cwd: cwd.to_path_buf(),
            ro: self.env.mounts(),
            rw: vec![],
            stdout_to: None,
            network: false,
            timeout: Duration::from_secs(self.env.step_timeout_secs),
            max_file_bytes: 8 << 30,
            stage: Stage::Replay,
            scratch: vec![],
            prestage: None,
            prestage_source_export_dirs: false,
            memory: None,
            retry_memory: None,
            replay_memory_canary: false,
            replay_retry_deadline: None,
            stage_codec_canary: self.stage_codec_canary,
            warm_placement_canary: self.warm_placement_canary,
            strict_dependency_readback: false,
            hide: vec![],
            slot: None,
        }
    }

    fn environment_record(&self, lean_githash: &str) -> EnvironmentRecord {
        let mut tools = vec![
            Tool {
                name: "lean".into(),
                version: self.env.toolchain.clone(),
                sha256: tool_sha256(&self.env.lean()),
                from: self.env.toolchain.clone(),
            },
            Tool {
                name: "qed-export".into(),
                version: VERSION.into(),
                sha256: tool_sha256(&self.env.exporter),
                from: self.env.toolchain.clone(),
            },
        ];
        if let Some(m) = &self.env.module_check {
            tools.push(Tool {
                name: "qed-modcheck".into(),
                version: VERSION.into(),
                sha256: tool_sha256(m),
                from: self.env.toolchain.clone(),
            });
        }
        for k in &self.env.kernels {
            if let Some(b) = k.argv.first() {
                tools.push(Tool {
                    name: k.name.clone(),
                    version: k.version.clone(),
                    sha256: tool_sha256(Path::new(b)),
                    from: k.from.clone(),
                });
            }
        }
        if let Some(c) = &self.env.comparator {
            tools.push(Tool {
                name: "lake comparator".into(),
                version: c.from.clone(),
                sha256: tool_sha256(&c.lake),
                from: c.from.clone(),
            });
        }
        let verifier_sha256 = std::env::current_exe()
            .ok()
            .map(|p| tool_sha256(&p))
            .unwrap_or_default();
        EnvironmentRecord {
            id: self.env.id.clone(),
            toolchain: self.env.toolchain.clone(),
            lean_githash: lean_githash.to_string(),
            packages: self.env.packages.clone(),
            images: self.env.images.clone(),
            tools,
            verifier: format!("qed-verify {VERSION}"),
            verifier_sha256,
            kernel_profile: self.env.kernel_profile.clone(),
            // The library image QED takes as given, when it is one (ADR 0058): the record says
            // so, so that the trust basis of the run's kernels is in what the log seals.
            library: qed_core::library_basis::LibraryRecord::of(
                &self.env.id,
                self.env.images.get("environment").map(String::as_str),
            ),
        }
    }

    fn run_info(&self, started: &str) -> RunInfo {
        let mut limits = BTreeMap::new();
        limits.insert("step_timeout_s".into(), self.env.step_timeout_secs);
        limits.insert("export_max_bytes".into(), self.limits.max_bytes);
        RunInfo {
            runner: self.runner.clone(),
            operated_by: self.operated_by.clone(),
            run_id: self.run_id.clone(),
            started_at: started.to_string(),
            finished_at: now(),
            host: self.executor.host(),
            limits,
        }
    }
}

/// Parse an export a step wrote, as a regular file only.
pub(crate) fn open_export(path: &Path) -> Result<std::fs::File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("the export is missing or is a link: {e}"))?;
    let md = f.metadata().map_err(|e| e.to_string())?;
    if !md.file_type().is_file() {
        return Err("the export is not a regular file".into());
    }
    Ok(f)
}

/// The trusted side reads and parses exports in this process, and stores them, one run at a time.
/// Parsing one Formal Conjectures pair's two exports (70 and 83 MB) peaked at 229 MiB in the
/// release build, and keeping an export reads the whole file. A worker runs several runs at once
/// (`QED_CLASSES`) in a fixed memory limit, and 512Mi was OOMKilled during such pairs. A pair's
/// exports are parsed in a child process when the context's analyzer has one ([`analyze`]), and
/// the children take the analyzer's own turns instead; a project's exports, a library's, and
/// keeping an export still take this one. The steps that run in pods do not wait for it.
static EXPORT_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// Proof that the holder has its turn at [`EXPORT_READS`]. Reading, restricting and keeping an
/// export take one, so a caller has to ask [`export_reads`] for its turn. Only tests in this
/// module and a child process ([`analyze::child_main`]) make one without a permit.
struct ExportReads {
    /// Released when the holder drops its turn.
    _permit: Option<tokio::sync::SemaphorePermit<'static>>,
}

impl ExportReads {
    /// The turn of a child process: it holds only its own memory, which goes back to the operating
    /// system when it exits, so it waits for no other run.
    fn own_process() -> ExportReads {
        ExportReads { _permit: None }
    }
}

/// Wait for this run's turn to read exports. The semaphore is never closed.
async fn export_reads() -> ExportReads {
    ExportReads {
        _permit: EXPORT_READS.acquire().await.ok(),
    }
}

fn read_export(path: &Path, limits: Limits, _turn: &ExportReads) -> Result<Export, String> {
    Export::parse(open_export(path)?, limits).map_err(|e| format!("the export cannot be read: {e}"))
}

fn export_ref(role: &str, e: &Export, stored: bool) -> ExportRef {
    analyze::Parsed::of(e).export_ref(role, stored)
}

async fn keep_export(ctx: &Context<'_>, path: &Path, bytes: u64, _turn: &ExportReads) -> bool {
    bytes <= ctx.keep_exports_up_to && ctx.blobs.put_file(path).await.is_ok()
}

pub const ENV_REPLAY_SCHEMA: &str = "qed.environment-replay/v1";

/// One replay of an environment's own library by every counting kernel. A run in this environment
/// re-checks its own declarations; the library's declarations are checked here, once, and the
/// environment row keeps the result.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EnvReplay {
    pub schema: String,
    pub environment: String,
    pub toolchain: String,
    pub packages: BTreeMap<String, String>,
    pub roots: Vec<String>,
    pub result: RunResult,
    pub started_at: String,
    pub finished_at: String,
    pub steps: Vec<StepRecord>,
}

/// Replay every module under `roots` (module kernels take each root as a prefix) and, when the
/// profile has export kernels, one export of every declaration under them.
pub async fn run_env_replay(ctx: &Context<'_>, roots: &[String]) -> anyhow::Result<EnvReplay> {
    // A library's export is far larger than any analysis child's memory: it is read here.
    let ctx = &Context {
        analyzer: &IN_PROCESS,
        ..ctx.clone()
    };
    let started = now();
    let mut rec = Recorder::new(ctx);
    let w = &ctx.work;
    for d in ["exports", "scratch"] {
        mkdir(&w.join(d))?;
    }
    let lp = ctx.env.lean_path(&[], &[]);
    let needs_export = ctx
        .env
        .kernels
        .iter()
        .any(|k| k.counts && k.input == KernelInput::Export);
    let export = w.join("exports/environment.ndjson");
    if needs_export {
        let mut argv = vec![ctx.env.exporter.display().to_string(), "--all".into()];
        argv.extend(roots.iter().cloned());
        let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
        c.env = ctx.lean_env(&lp);
        c.stdout_to = Some(export.clone());
        c.rw.push(w.join("exports"));
        rec.exec(
            "export:environment",
            StepKind::Export,
            c,
            true,
            classify_export,
            BTreeMap::new(),
        )
        .await;
    }
    // A library may declare its own axioms; which declarations rest on them is not this check's
    // question, so the usual ones are permitted.
    let axioms: Vec<String> = STANDARD_AXIOMS
        .iter()
        .chain(["sorryAx", "Lean.ofReduceBool", "Lean.trustCompiler"].iter())
        .map(|a| a.to_string())
        .collect();
    let replayed = kernels(
        &rec,
        ctx,
        rec.next_idx(),
        Kernels::All,
        rec.decided(),
        needs_export.then_some(export.as_path()),
        roots,
        None,
        &ComparisonExports::default(),
        &lp,
        &w.join("scratch"),
        &axioms,
    )
    .await;
    rec.record_all(replayed)?;
    let steps = rec.steps;
    Ok(EnvReplay {
        schema: ENV_REPLAY_SCHEMA.into(),
        environment: ctx.env.id.clone(),
        toolchain: ctx.env.toolchain.clone(),
        packages: ctx.env.packages.clone(),
        roots: roots.to_vec(),
        result: RunResult::of_steps(&steps),
        started_at: started,
        finished_at: now(),
        steps,
    })
}

/// What an export kernel checks: the export without its unsafe and partial declarations, which
/// no kernel checks ([`Export::unchecked`]), and, for kernels that decline axioms other than the
/// standard three (con-leche exits 2 on a project's own axiom, and on `sorryAx` too, measured on
/// v4.36.0), without the declarations that rest on such axioms.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Checked {
    path: PathBuf,
    sha256: String,
    left_out_unsafe: usize,
    left_out_partial: usize,
    /// Declarations, not lines, left out for their axioms beyond the unsafe and partial ones.
    left_out_axioms: usize,
}

/// The file an export kernel checks, written to `scratch` when anything is left out.
fn restrict(
    export: &Path,
    scratch: &Path,
    limits: Limits,
    standard_axioms_only: bool,
    _turn: &ExportReads,
) -> Result<Checked, String> {
    use std::io::{Seek, SeekFrom};
    let mut f = open_export(export)?;
    let parsed = Export::parse(&mut f, limits).map_err(|e| e.to_string())?;
    let (mut lines, left_out_unsafe, left_out_partial) = parsed.unchecked()?;
    let mut left_out_axioms = 0;
    if standard_axioms_only {
        let (axiom_lines, _) = parsed.resting_outside(&STANDARD_AXIOMS);
        // Declarations, not lines: an inductive block is one line with several.
        left_out_axioms = parsed
            .consts
            .iter()
            .filter(|c| axiom_lines.contains(&c.line) && !lines.contains(&c.line))
            .count();
        lines.extend(axiom_lines);
    }
    let parsed_sha256 = parsed.sha256.clone();
    drop(parsed);
    if lines.is_empty() {
        return Ok(Checked {
            path: export.to_path_buf(),
            sha256: parsed_sha256,
            left_out_unsafe,
            left_out_partial,
            left_out_axioms,
        });
    }
    f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let name = if standard_axioms_only {
        "restricted-standard-axioms.ndjson"
    } else {
        "restricted.ndjson"
    };
    let path = scratch.join(name);
    let out = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let (read, written) = crate::export::copy_without_lines(
        f,
        std::io::BufWriter::with_capacity(1 << 20, out),
        &lines,
        limits,
    )
    .map_err(|e| e.to_string())?;
    if read != parsed_sha256 {
        return Err("the export changed while QED read it".into());
    }
    Ok(Checked {
        path,
        sha256: written,
        left_out_unsafe,
        left_out_partial,
        left_out_axioms,
    })
}

/// The files compared by every configuration that refers to these modules.
#[derive(Default)]
struct ComparisonExports {
    challenges: BTreeMap<String, PathBuf>,
    solutions: BTreeMap<String, PathBuf>,
}

/// One isolated input to an export kernel. Kernels share its filtered files: one for all
/// axioms, one for the standard three.
struct KernelExport<'a> {
    module: Option<(&'static str, &'a str)>,
    path: &'a Path,
    dir: PathBuf,
    /// Written by [`KernelExport::prepare`] before any kernel's arguments are made.
    checked: [Option<Result<Checked, String>>; 2],
}

impl KernelExport<'_> {
    /// Write the filtered files that kernels of `variants` (whether each takes only the standard
    /// axioms) check, where `analyzer` parses the export.
    async fn prepare(
        &mut self,
        analyzer: &Analyzer,
        variants: &BTreeSet<bool>,
        limits: Limits,
        timeout: Duration,
    ) {
        for &standard_axioms_only in variants {
            let checked = match mkdir(&self.dir) {
                Ok(()) => {
                    let request = analyze::RestrictRequest {
                        export: self.path.to_path_buf(),
                        scratch: self.dir.clone(),
                        limits,
                        standard_axioms_only,
                    };
                    analyzer.restrict(&request, timeout).await
                }
                Err(e) => Err(e.to_string()),
            };
            self.checked[usize::from(standard_axioms_only)] = Some(checked);
        }
    }

    fn arguments(
        &mut self,
        k: &KernelSpec,
        limits: Limits,
        axioms: &[String],
        evidence: &mut BTreeMap<String, Value>,
        turn: &ExportReads,
    ) -> Result<(Vec<String>, SlotInputs), String> {
        mkdir(&self.dir).map_err(|e| e.to_string())?;
        evidence.insert(
            "export_sha256".into(),
            json!(file_sha256(self.path).map_err(|e| e.to_string())?),
        );
        let restriction = self.checked[usize::from(k.standard_axioms_only)]
            .as_ref()
            .ok_or_else(|| "the file the kernel checks was not written".to_string())?;
        let c = restriction.as_ref().map_err(Clone::clone)?;
        if c.path != self.path {
            for (key, n) in [
                ("left_out_unsafe", c.left_out_unsafe),
                ("left_out_partial", c.left_out_partial),
                ("left_out", c.left_out_axioms),
            ] {
                if n > 0 {
                    evidence.insert(key.into(), json!(n));
                }
            }
            evidence.insert("checked_export_sha256".into(), json!(c.sha256));
        }
        let checked = c.path.as_path();
        let mut slot = SlotInputs::default();
        let config = self
            .dir
            .join(format!("{}.json", k.name.replace(['/', ' '], "-")));
        if k.argv.iter().any(|arg| arg.contains("{config}")) {
            let extra_axioms;
            let allowed = if self.module.is_some() {
                extra_axioms = read_export(self.path, limits, turn)?
                    .consts
                    .into_iter()
                    .filter(|c| c.kind == Kind::Axiom)
                    .map(|c| c.name)
                    .collect::<Vec<_>>();
                &extra_axioms
            } else {
                axioms
            };
            let cfg = nanoda_config(&checked.display().to_string(), allowed);
            std::fs::write(&config, cfg.to_string()).map_err(|e| e.to_string())?;
            slot.config = Some(
                nanoda_config(&crate::slot::placeholder("export"), allowed)
                    .to_string()
                    .into_bytes(),
            );
        }
        slot.checked = checked.to_path_buf();
        Ok((
            k.argv
                .iter()
                .map(|a| {
                    a.replace("{export}", &checked.display().to_string())
                        .replace("{config}", &config.display().to_string())
                })
                .collect(),
            slot,
        ))
    }
}

/// What a slot needs of one export kernel's input: the file the kernel checks, and its
/// configuration where it takes one, which names the file as the slot's input `export`.
#[derive(Default)]
struct SlotInputs {
    checked: PathBuf,
    config: Option<Vec<u8>>,
}

/// nanoda's configuration for the export at `path`, with `allowed` the axioms it may use.
fn nanoda_config(path: &str, allowed: &[String]) -> Value {
    json!({"use_stdin": false, "export_file_path": path,
        "permitted_axioms": allowed, "unpermitted_axiom_hard_error": false,
        "num_threads": 2, "nat_extension": true, "string_extension": true})
}

/// The slot plan of export kernel `k` on one export (ADR 0055): its command with the slot's
/// inputs in place of the files, the same environment, the checked export and, for a kernel
/// that takes one, its configuration.
fn kernel_slot_plan(
    env: &Environment,
    step: &str,
    k: &KernelSpec,
    cmd_env: &[(String, String)],
    inputs: SlotInputs,
) -> crate::slot::Plan {
    use crate::slot::{PlanInput, PlanSource, placeholder};
    let mut plan_inputs = vec![PlanInput {
        name: "export".into(),
        source: PlanSource::File(inputs.checked),
        template: false,
    }];
    if let Some(config) = inputs.config {
        plan_inputs.push(PlanInput {
            name: "config".into(),
            source: PlanSource::Bytes(config),
            template: true,
        });
    }
    crate::slot::Plan {
        role: crate::slot::RoleKind::Kernel,
        environment: env.id.clone(),
        step: step.into(),
        kernel: k.name.clone(),
        argv: k
            .argv
            .iter()
            .map(|a| {
                a.replace("{export}", &placeholder("export"))
                    .replace("{config}", &placeholder("config"))
            })
            .collect(),
        env: cmd_env.to_vec(),
        inputs: plan_inputs,
    }
}

/// Which of the profile's kernels a call to [`kernels`] runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kernels {
    All,
    /// Those that read the run's compiled modules: module and fresh replay.
    Modules,
    /// Those that read the export.
    Exports,
}

impl Kernels {
    fn takes(self, k: &KernelSpec) -> bool {
        match self {
            Kernels::All => true,
            Kernels::Modules => k.input != KernelInput::Export,
            Kernels::Exports => k.input == KernelInput::Export,
        }
    }
}

struct PreparedKernel {
    idx: u32,
    name: String,
    counts: bool,
    cmd: Command,
    outputs: BTreeMap<String, Value>,
    fallback: Option<Vec<String>>,
}

struct PreparedKernels {
    records: Vec<StepRecord>,
    commands: Vec<PreparedKernel>,
}

/// Kernel steps for the exports and modules of a run, the profile's kernels from place `first`
/// on, in the profile's order. The selected kernels run at once, as far as the executor has
/// places: each is an independent check, so none waits for or skips because of another's verdict.
/// `blocked`: a step they depend on decided the run, and each is skipped. `axioms` are the axioms
/// the kernels take as given: for a pair the three standard ones, for a project every axiom it
/// declares, because which axioms a declaration rests on is the analysis's finding, and a kernel
/// that refuses an axiom cannot check what uses it.
#[allow(clippy::too_many_arguments)]
async fn kernels(
    rec: &Recorder<'_>,
    ctx: &Context<'_>,
    first: u32,
    which: Kernels,
    blocked: bool,
    export: Option<&Path>,
    modules: &[String],
    root: Option<&Path>,
    compared: &ComparisonExports,
    lean_path: &str,
    scratch: &Path,
    axioms: &[String],
) -> Vec<StepRecord> {
    let prepared = prepare_kernels(
        rec, ctx, first, which, blocked, export, modules, root, compared, lean_path, scratch,
        axioms,
    )
    .await;
    dispatch_kernels(rec, prepared).await
}

/// Finish all trusted input preparation before any of these commands can be dispatched.
#[allow(clippy::too_many_arguments)]
async fn prepare_kernels(
    rec: &Recorder<'_>,
    ctx: &Context<'_>,
    first: u32,
    which: Kernels,
    blocked: bool,
    export: Option<&Path>,
    modules: &[String],
    root: Option<&Path>,
    compared: &ComparisonExports,
    lean_path: &str,
    scratch: &Path,
    axioms: &[String],
) -> PreparedKernels {
    let mut inputs: Vec<_> = export
        .into_iter()
        .map(|path| (None, path))
        .chain(
            [
                ("challenge_exports", &compared.challenges),
                ("solution_exports", &compared.solutions),
            ]
            .into_iter()
            .flat_map(|(role, modules)| {
                modules
                    .iter()
                    .map(move |(module, path)| (Some((role, module.as_str())), path.as_path()))
            }),
        )
        .enumerate()
        .map(|(index, (module, path))| KernelExport {
            module,
            path,
            dir: if index == 0 {
                scratch.to_path_buf()
            } else {
                scratch.join(format!("compared-{index}"))
            },
            checked: [None, None],
        })
        .collect();
    let selected = || {
        ctx.env
            .kernels
            .iter()
            .enumerate()
            .filter(move |(_, k)| which.takes(k))
    };
    // The trusted side prepares every export kernel's input before any starts: first the files
    // the kernels check, each written where `ctx.analyzer` parses, in a turn of its own; then
    // the rest in one turn.
    let reads_export =
        !blocked && !inputs.is_empty() && selected().any(|(_, k)| k.input == KernelInput::Export);
    if reads_export {
        let variants: BTreeSet<bool> = selected()
            .filter(|(_, k)| k.input == KernelInput::Export)
            .map(|(_, k)| k.standard_axioms_only)
            .collect();
        let timeout = Duration::from_secs(ctx.env.step_timeout_secs);
        for input in &mut inputs {
            input
                .prepare(ctx.analyzer, &variants, ctx.limits, timeout)
                .await;
        }
    }
    let turn = match reads_export {
        true => Some(export_reads().await),
        false => None,
    };
    let export_memory = {
        let paths: Vec<&Path> = inputs.iter().map(|i| i.path).collect();
        export_reader_memory(&paths)
    };
    let mut records = Vec::new();
    let mut commands = Vec::new();
    for (i, k) in selected() {
        let idx = first + i as u32;
        let name = format!("kernel:{}", k.name);
        if blocked {
            records.push(
                rec.skipped_at(
                    idx,
                    &name,
                    StepKind::Kernel,
                    k.counts,
                    "an earlier step decided the run",
                )
                .await,
            );
            continue;
        }
        let mut outputs = BTreeMap::new();
        outputs.insert(
            "input".into(),
            json!(match k.input {
                KernelInput::Export => "export",
                KernelInput::Module => "module",
                KernelInput::Fresh => "fresh",
            }),
        );
        outputs.insert("from".into(), json!(k.from));
        outputs.insert("version".into(), json!(k.version));
        if let Some(b) = k.argv.first() {
            outputs.insert("binary_sha256".into(), json!(tool_sha256(Path::new(b))));
        }
        if !k.note.is_empty() {
            outputs.insert("note".into(), json!(k.note));
        }
        outputs.insert(
            "family".into(),
            json!(k.family.as_deref().unwrap_or(&k.name)),
        );
        outputs.insert("own".into(), json!(k.own));
        outputs.insert("standard_axioms_only".into(), json!(k.standard_axioms_only));
        // Only a kernel whose environment names its reader records one, so the steps of the
        // other environments read as before.
        if let Some(reader) = &k.reader {
            outputs.insert("reader".into(), json!(reader));
        }
        let mut fallback = None;
        let cmd = match k.input {
            KernelInput::Export => {
                // There is a turn exactly when the run has an export.
                let Some(exports) = &turn else {
                    records.push(
                        rec.skipped_at(
                            idx,
                            &name,
                            StepKind::Kernel,
                            k.counts,
                            "not applicable: this run has no export",
                        )
                        .await,
                    );
                    continue;
                };
                let mut compared_evidence: BTreeMap<&str, Vec<_>> = BTreeMap::new();
                let mut slot_inputs = Vec::new();
                let commands: Result<Vec<_>, String> = inputs
                    .iter_mut()
                    .map(|input| {
                        let mut evidence = BTreeMap::new();
                        let (argv, slot) =
                            input.arguments(k, ctx.limits, axioms, &mut evidence, exports)?;
                        slot_inputs.push(slot);
                        if let Some((role, module)) = input.module {
                            evidence.insert("module".into(), json!(module));
                            compared_evidence.entry(role).or_default().push(evidence);
                        } else {
                            outputs.extend(evidence);
                        }
                        Ok(argv)
                    })
                    .collect();
                let commands = match commands {
                    Ok(commands) => commands,
                    Err(reason) => {
                        records.push(
                            rec.unrun_at(
                                idx,
                                &name,
                                StepKind::Kernel,
                                k.counts,
                                StepVerdict::Fault,
                                &format!("could not prepare the kernel input: {reason}"),
                            )
                            .await,
                        );
                        continue;
                    }
                };
                for (role, evidence) in compared_evidence {
                    outputs.insert(role.into(), json!(evidence));
                }
                let argv = kernel_commands(commands);
                let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
                c.env = ctx.lean_env(lean_path);
                if let Some(d) = &k.toolchain_dir {
                    c.env.retain(|(k, _)| k != "LEAN_SYSROOT" && k != "PATH");
                    c.env.push(("LEAN_SYSROOT".into(), d.display().to_string()));
                    c.env
                        .push(("PATH".into(), format!("{}/bin:/usr/bin:/bin", d.display())));
                }
                let mounts: std::collections::BTreeSet<_> = inputs
                    .iter()
                    .filter_map(|input| input.path.parent().map(Path::to_path_buf))
                    .collect();
                c.ro.extend(mounts);
                c.ro.push(scratch.to_path_buf());
                // Measured for the v4.36 kernels on a 96 MB export (ADR 0024). A kernel that
                // counts asks for the executor's default until it is measured where it counts.
                if !k.counts {
                    c.memory = Some(export_memory);
                }
                // A kernel of the run's one export may run in a slot instead (ADR 0055); one that
                // checks compared exports too runs them in one command, as a Job.
                if slot_inputs.len() == 1
                    && let Some(slot) = slot_inputs.pop()
                {
                    c.slot = Some(kernel_slot_plan(ctx.env, &name, k, &c.env, slot));
                }
                c
            }
            KernelInput::Module => {
                if modules.is_empty() {
                    records.push(
                        rec.skipped_at(
                            idx,
                            &name,
                            StepKind::Kernel,
                            k.counts,
                            "not applicable: no module to replay",
                        )
                        .await,
                    );
                    continue;
                }
                let shared = k.shared_module_imports && ctx.allow_shared_module_replay;
                let argv = match module_commands(k, modules, shared) {
                    Ok(argv) => argv,
                    Err(e) => {
                        records.push(
                            rec.unrun_at(
                                idx,
                                &name,
                                StepKind::Kernel,
                                k.counts,
                                StepVerdict::Fault,
                                &format!("{e:#}"),
                            )
                            .await,
                        );
                        continue;
                    }
                };
                outputs.insert(
                    "module_replay_mode".into(),
                    json!(if shared { "shared" } else { "per-module" }),
                );
                if shared && modules.len() > 1 {
                    fallback = Some(per_module_commands(&k.argv, modules, crate::env::MODULES));
                }
                let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
                c.env = ctx.lean_env(lean_path);
                for p in lean_path.split(':') {
                    c.ro.push(PathBuf::from(p));
                }
                if shared && k.counts && ctx.replay_memory_canary {
                    c.memory = Some(local::REPLAY_MEMORY_CANARY_BYTES);
                    c.replay_memory_canary = true;
                }
                c
            }
            KernelInput::Fresh => {
                let Some(root) = root else {
                    records.push(
                        rec.skipped_at(
                            idx,
                            &name,
                            StepKind::Kernel,
                            k.counts,
                            "not applicable: a fresh kernel replays a run's whole import closure, \
                             the environment's modules included, in the run itself",
                        )
                        .await,
                    );
                    continue;
                };
                let roots: Vec<&str> = std::iter::once(crate::env::ROOT_MODULE)
                    .chain(compared.challenges.keys().map(String::as_str))
                    .collect();
                if !compared.challenges.is_empty() {
                    outputs.insert("roots".into(), json!(roots));
                }
                let argv = kernel_commands(
                    roots
                        .iter()
                        .map(|root| {
                            k.argv
                                .iter()
                                .map(|arg| arg.replace("{root}", root))
                                .collect()
                        })
                        .collect(),
                );
                let lp = format!("{lean_path}:{}", root.display());
                let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
                c.env = ctx.lean_env(&lp);
                for p in lp.split(':') {
                    c.ro.push(PathBuf::from(p));
                }
                c
            }
        };
        commands.push(PreparedKernel {
            idx,
            name,
            counts: k.counts,
            cmd,
            outputs,
            fallback,
        });
    }
    drop(turn);
    PreparedKernels { records, commands }
}

async fn dispatch_kernels(rec: &Recorder<'_>, prepared: PreparedKernels) -> Vec<StepRecord> {
    dispatch_kernels_judged(rec, prepared, classify_kernel).await
}

/// The kernel steps of `prepared`, each judged by `classify` from its exit and its log.
async fn dispatch_kernels_judged(
    rec: &Recorder<'_>,
    prepared: PreparedKernels,
    classify: fn(&Outcome, &[u8], &Path) -> (StepVerdict, String),
) -> Vec<StepRecord> {
    let PreparedKernels {
        mut records,
        commands,
    } = prepared;
    let runs = commands.into_iter().map(
        |PreparedKernel {
             idx,
             name,
             counts,
             cmd,
             outputs,
             fallback,
         }| async move {
            let ran = rec
                .run_with_fallback(
                    idx,
                    &name,
                    StepKind::Kernel,
                    cmd,
                    counts,
                    classify,
                    outputs,
                    fallback,
                )
                .await;
            rec.announce(&ran.record).await;
            ran.record
        },
    );
    records.extend(futures::future::join_all(runs).await);
    records
}

/// The module kernel's command. Shared mode needs both capability (ADR 0026) and trusted
/// rollout opt-in. Without either, replay one module per process, including with capable binaries.
fn module_commands(
    k: &KernelSpec,
    modules: &[String],
    allow_shared: bool,
) -> anyhow::Result<Vec<String>> {
    k.check_placeholders()?;
    if !k.shared_module_imports || !allow_shared {
        let placeholder = if k.shared_module_imports {
            crate::env::MODULES
        } else {
            crate::env::MODULE
        };
        return Ok(per_module_commands(&k.argv, modules, placeholder));
    }
    Ok(k.argv
        .iter()
        .flat_map(|a| {
            if a == crate::env::MODULES {
                modules.to_vec()
            } else {
                vec![a.clone()]
            }
        })
        .collect())
}

/// Run the same trusted command once per module. The capable binary also accepts one name.
fn per_module_commands(argv: &[String], modules: &[String], placeholder: &str) -> Vec<String> {
    kernel_commands(
        modules
            .iter()
            .map(|m| {
                argv.iter()
                    .map(|a| {
                        if a == placeholder {
                            m.clone()
                        } else {
                            a.clone()
                        }
                    })
                    .collect()
            })
            .collect(),
    )
}

/// Each process checks one independent input. Only positional references enter the shell
/// script. The kernel and its arguments come from the trusted profile as separate arguments.
fn kernel_commands(mut commands: Vec<Vec<String>>) -> Vec<String> {
    if commands.len() <= 1 {
        return commands.pop().unwrap_or_default();
    }
    let width = commands[0].len();
    if width == 0 {
        return Vec::new();
    }
    let arguments = (1..=width)
        .map(|i| format!("\"${{{i}}}\""))
        .collect::<Vec<_>>()
        .join(" ");
    let script =
        format!("while [ \"$#\" -gt 0 ]; do {arguments} || exit \"$?\"; shift {width}; done");
    let mut argv = vec![
        "/bin/sh".into(),
        "-c".into(),
        script,
        "kernel-replay".into(),
    ];
    argv.extend(commands.into_iter().flatten());
    argv
}

/// Whether kernel step `s` is the counted fresh kernel `k` replaying the whole closure of
/// [`crate::env::ROOT_MODULE`] (the registry capture, the dependency capture and its trial): its
/// command is `k`'s own argv with `{root}` replaced by the root, argument for argument. A kernel
/// whose argv does not name `--fresh` and `{root}` once each is refused.
pub(super) fn replayed_fresh_root(k: &KernelSpec, s: &StepRecord) -> anyhow::Result<bool> {
    let count = |arg: &str| k.argv.iter().filter(|a| *a == arg).count();
    anyhow::ensure!(
        k.input == KernelInput::Fresh && k.counts && count("--fresh") == 1 && count("{root}") == 1,
        "kernel {} is not a counted fresh kernel that names `--fresh` and `{{root}}` once each",
        k.name
    );
    let expected: Vec<&str> = k
        .argv
        .iter()
        .map(|a| match a.as_str() {
            "{root}" => crate::env::ROOT_MODULE,
            a => a,
        })
        .collect();
    Ok(s.command == expected && s.outputs.get("input").and_then(Value::as_str) == Some("fresh"))
}

/// Whether counted kernels read the run's compiled modules (module or fresh replay).
fn reads_modules(env: &Environment) -> bool {
    env.kernels
        .iter()
        .any(|k| k.counts && matches!(k.input, KernelInput::Module | KernelInput::Fresh))
}

#[derive(Clone, Copy)]
enum ModuleCheck {
    Replay,
    Challenges,
}

/// Whether a run with these modules has a `check:modules` step: its counted kernels read compiled
/// modules.
fn checks_modules(env: &Environment, modules: &[String]) -> bool {
    reads_modules(env) && !modules.is_empty()
}

/// `check:modules`, where counted kernels read the run's compiled modules: `qed-modcheck` refuses a
/// module whose name list and constant list are not one to one (SEC3-01, SEC3-02; ADR 0005), and,
/// where a counted kernel is fresh, writes the root module it replays. Returns that root's
/// directory. An environment whose counted kernels read modules and that names no check faults
/// the run.
async fn check_modules(
    rec: &mut Recorder<'_>,
    ctx: &Context<'_>,
    modules: &[String],
    lean_path: &str,
    mode: ModuleCheck,
) -> anyhow::Result<Option<PathBuf>> {
    let (step, root) = check_modules_at(
        rec,
        ctx,
        rec.next_idx(),
        rec.decided(),
        modules,
        lean_path,
        mode,
        false,
    )
    .await?;
    if let Some(step) = step {
        rec.record(step);
    }
    Ok(root)
}

/// [`check_modules`] at place `idx`, announced and not recorded; no step where the run has none
/// ([`checks_modules`]). `blocked`: a step it depends on decided the run.
#[allow(clippy::too_many_arguments)]
async fn check_modules_at(
    rec: &Recorder<'_>,
    ctx: &Context<'_>,
    idx: u32,
    blocked: bool,
    modules: &[String],
    lean_path: &str,
    mode: ModuleCheck,
    bind_root: bool,
) -> anyhow::Result<(Option<StepRecord>, Option<PathBuf>)> {
    let name = match mode {
        ModuleCheck::Replay => "check:modules",
        ModuleCheck::Challenges => "check:challenge-modules",
    };
    if !checks_modules(ctx.env, modules) {
        return Ok((None, None));
    }
    if blocked {
        let step = rec
            .skipped_at(
                idx,
                name,
                StepKind::Analyze,
                true,
                "an earlier step decided the run",
            )
            .await;
        return Ok((Some(step), None));
    }
    let Some(tool) = &ctx.env.module_check else {
        let step = rec
            .trusted_at(idx, name, StepKind::Analyze, vec![], |_| {
                (
                    StepVerdict::Fault,
                    "the environment names no module check (`module_check`); its counted kernels \
                     read compiled modules, which QED does not let them do unchecked"
                        .into(),
                    BTreeMap::new(),
                )
            })
            .await;
        return Ok((Some(step), None));
    };
    let fresh = matches!(mode, ModuleCheck::Replay)
        && ctx
            .env
            .kernels
            .iter()
            .any(|k| k.counts && k.input == KernelInput::Fresh);
    let dir = ctx.work.join("root");
    mkdir(&dir)?;
    let mut argv = vec![tool.display().to_string()];
    if fresh {
        argv.extend([
            "--root".into(),
            dir.join(format!("{}.olean", crate::env::ROOT_MODULE))
                .display()
                .to_string(),
        ]);
    }
    argv.extend(modules.iter().cloned());
    let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
    c.env = ctx.lean_env(lean_path);
    for p in lean_path.split(':') {
        c.ro.push(PathBuf::from(p));
    }
    // Only a fresh kernel's root is written; otherwise nothing comes back from this step.
    if fresh {
        c.rw.push(dir.clone());
    }
    let mut ran = rec
        .run(
            idx,
            name,
            StepKind::Analyze,
            c,
            true,
            classify_module_check,
            BTreeMap::new(),
        )
        .await;
    if bind_root && fresh && ran.outcome.ok() {
        let path = dir.join(format!("{}.olean", crate::env::ROOT_MODULE));
        match crate::lake_capture::read_frozen_report(&path, &dir, 32 << 20)
            .map(|bytes| (qed_core::sha256_hex(&bytes), bytes.len() as u64))
        {
            Ok((sha, bytes)) => {
                ran.record
                    .outputs
                    .insert("root_olean_sha256".into(), json!(sha));
                ran.record
                    .outputs
                    .insert("root_olean_bytes".into(), json!(bytes));
                ran.record
                    .outputs
                    .insert("root_imports".into(), json!(modules));
            }
            Err(error) => {
                ran.record.verdict = StepVerdict::Fault;
                ran.record.reason =
                    format!("the synthetic replay root could not be bound: {error}");
            }
        }
    }
    rec.announce(&ran.record).await;
    let root = (ran.outcome.ok() && fresh && ran.record.verdict == StepVerdict::Ok).then_some(dir);
    Ok((Some(ran.record), root))
}

/// `qed-modcheck`'s verdict: exit 1 refuses a module, with a line that says why (its names and
/// constants, or its parts, disagree); any other failure is a fault.
fn classify_module_check(o: &Outcome, head: &[u8], work: &Path) -> (StepVerdict, String) {
    match o.exit_code {
        Some(0) => (StepVerdict::Ok, String::new()),
        Some(1) => (
            StepVerdict::Rejected,
            String::from_utf8_lossy(head)
                .lines()
                .find(|l| l.starts_with("a module's "))
                .unwrap_or("a module's names and constants disagree")
                .replace(&work.display().to_string(), "/work")
                .chars()
                .take(300)
                .collect(),
        ),
        _ => (
            StepVerdict::Fault,
            format!(
                "the module check did not complete: {}",
                first_error(head, work)
            ),
        ),
    }
}

fn kernel_verdicts(steps: &[StepRecord]) -> BTreeMap<String, StepVerdict> {
    steps
        .iter()
        .filter(|s| s.kind == StepKind::Kernel || s.kind == StepKind::Compare)
        .map(|s| (s.name.clone(), s.verdict))
        .collect()
}

fn reason_of(steps: &[StepRecord]) -> String {
    let result = RunResult::of_steps(steps);
    if result == RunResult::Pass {
        return String::new();
    }
    let want = if result == RunResult::Fail {
        StepVerdict::Rejected
    } else {
        StepVerdict::Fault
    };
    steps
        .iter()
        .find(|s| s.counts && s.verdict == want)
        .or_else(|| {
            steps.iter().find(|s| {
                s.counts && s.verdict != StepVerdict::Ok && s.verdict != StepVerdict::NotApplicable
            })
        })
        .map(|s| {
            if s.reason.is_empty() {
                format!("{}: {}", s.name, s.verdict.as_str())
            } else {
                format!("{}: {}", s.name, s.reason)
            }
        })
        .unwrap_or_else(|| "no step that counts ran".into())
}

/// Rewrite a solution export so that `from` is declared under the name `to` (and moved to the end),
/// for `lake comparator`, which compares theorems by name.
pub fn rename_for_comparator(
    solution: &Path,
    out: &Path,
    from: &str,
    to: &str,
    universes: &[String],
) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(solution)?;
    std::fs::write(out, rename_for_comparator_text(&text, from, to, universes)?)?;
    Ok(())
}

/// The solution export with the theorem `from` moved to the end and named `to`, and, when
/// `universes` is not empty, its universe parameters named `universes` in order
/// ([`crate::comparator_derivation::rename_universes`]).
pub(crate) fn rename_for_comparator_text(
    text: &str,
    from: &str,
    to: &str,
    universes: &[String],
) -> anyhow::Result<String> {
    use crate::comparator_derivation::{Entries, Names, declared_names, rename_universes};
    let mut names = Names::default();
    let mut declared: BTreeSet<u64> = BTreeSet::new();
    let mut keep = Vec::new();
    let mut decl_line: Option<Value> = None;
    let mut entries = Entries::default();
    for line in text.lines() {
        let v: Value = serde_json::from_str(line)?;
        names.note(&v)?;
        if !universes.is_empty() {
            entries.note(&v, line)?;
        }
        for n in declared_names(&v)? {
            declared.insert(names.name_of(n)?);
        }
        let is_from = v
            .get("thm")
            .and_then(|t| t["name"].as_u64())
            .is_some_and(|i| names.spelled(i) == Some(from));
        if is_from {
            decl_line = Some(v);
        } else {
            keep.push(line.to_string());
        }
    }
    let mut decl = decl_line
        .ok_or_else(|| anyhow::anyhow!("{from} is not a theorem of the solution export"))?;
    // Lean names auxiliary declarations under the target (`main.match_1`), so the export can hold
    // the name `to` itself. The theorem takes that name; only a declaration of it is in the way.
    let mut name = 0u64;
    for part in to.split('.') {
        name = names.child(name, part, &mut keep)?;
    }
    anyhow::ensure!(
        !declared.contains(&names.name_of(name)?),
        "the solution export already declares {to}"
    );
    if !universes.is_empty() {
        rename_universes(&mut decl, universes, &mut names, &entries, &mut keep)?;
    }
    decl["thm"]["name"] = json!(name);
    decl["thm"]["all"] = json!([name]);
    keep.push(decl.to_string());
    Ok(keep.join("\n") + "\n")
}

/// Where each step after a pair's challenge build goes in the record: its place in a run that
/// takes the steps one after another.
#[derive(Clone, Copy)]
struct PairPlaces {
    export_challenge: u32,
    build_solution: u32,
    check_modules: Option<u32>,
    trial_views: Option<u32>,
    export_solution: u32,
    analyze: u32,
    /// The first kernel's; the profile's kernels follow in its order.
    kernels: u32,
    comparator: Option<u32>,
}

impl PairPlaces {
    fn new(first: u32, env: &Environment, modules: &[String], trial: bool) -> PairPlaces {
        let check = checks_modules(env, modules);
        let after_check = first + 2 + u32::from(check);
        let trial_views = trial.then_some(after_check);
        let export_solution = after_check
            + if trial {
                dependency_trial::OBSERVATION_STEPS
            } else {
                0
            };
        let analyze = export_solution + 1;
        let kernels = analyze + 1;
        PairPlaces {
            export_challenge: first,
            build_solution: first + 1,
            check_modules: check.then_some(first + 2),
            trial_views,
            export_solution,
            analyze,
            kernels,
            comparator: env
                .comparator
                .as_ref()
                .map(|_| kernels + env.kernels.len() as u32),
        }
    }
}

/// What QED's own analysis of a pair's two exports found.
struct PairAnalysis {
    record: StepRecord,
    pair: Option<PairVerdict>,
    statement: Option<PairStatement>,
    exports: Vec<ExportRef>,
    reference_constants: u64,
}

/// `analyze` at place `idx`: QED's own reading of the challenge's and the solution's exports
/// ([`analyze::pair`]), where `ctx.analyzer` parses them. Each export that parsed is kept after.
async fn analyze_pair(
    rec: &Recorder<'_>,
    ctx: &Context<'_>,
    idx: u32,
    blocked: bool,
    spec: &PairSpec,
    [ch_export, sol_export]: [&Path; 2],
    [ch_described, sol_described]: [&Path; 2],
) -> PairAnalysis {
    if blocked {
        return PairAnalysis {
            record: rec
                .skipped_at(
                    idx,
                    "analyze",
                    StepKind::Analyze,
                    true,
                    "an earlier step decided the run",
                )
                .await,
            pair: None,
            statement: None,
            exports: Vec::new(),
            reference_constants: 0,
        };
    }
    let request = analyze::PairRequest {
        challenge_export: ch_export.to_path_buf(),
        solution_export: sol_export.to_path_buf(),
        challenge_described: ch_described.to_path_buf(),
        solution_described: sol_described.to_path_buf(),
        limits: ctx.limits,
        reference: std::borrow::Cow::Borrowed(ctx.reference),
        style: spec.style,
        target: spec.target.clone(),
        target_module: spec.target_module.clone(),
        candidates: if spec.candidates.is_empty() {
            vec![spec.target.clone()]
        } else {
            spec.candidates.clone()
        },
        theorem_names: spec.theorem_names.clone(),
    };
    let command: Vec<String> = [
        "qed-verify",
        "analyze",
        "challenge.ndjson",
        "solution.ndjson",
    ]
    .map(String::from)
    .into();
    let started = rec
        .start_trusted(idx, "analyze", StepKind::Analyze, &command)
        .await;
    let timeout = Duration::from_secs(ctx.env.step_timeout_secs);
    let (report, usage) = ctx.analyzer.pair(&request, timeout).await;
    // Keeping an export reads the whole file, so it takes a turn of its own.
    let mut kept = [false; 2];
    {
        let turn = export_reads().await;
        for (keep, (path, parsed)) in kept.iter_mut().zip([
            (ch_export, &report.challenge),
            (sol_export, &report.solution),
        ]) {
            if let Some(p) = parsed {
                *keep = keep_export(ctx, path, p.bytes, &turn).await;
            }
        }
    }
    let exports = match (&report.challenge, &report.solution) {
        (Some(c), Some(s)) => vec![
            c.export_ref("challenge", kept[0]),
            s.export_ref("solution", kept[1]),
        ],
        _ => Vec::new(),
    };
    let mut log = trusted_log_header(&command);
    log.extend_from_slice(report.log.as_bytes());
    let found = TrustedFindings {
        verdict: report.verdict,
        reason: report.reason,
        outputs: report.outputs,
        log,
    };
    let record = rec
        .trusted_record(
            idx,
            "analyze",
            StepKind::Analyze,
            command,
            true,
            started,
            usage,
            found,
        )
        .await;
    PairAnalysis {
        record,
        pair: report.pair,
        statement: report.statement,
        exports,
        reference_constants: report.reference_constants,
    }
}

/// What the analyze step records of a pair's verdict: its hashes and axioms, and, only when the
/// theorem's universe parameters were read as the target's, which as which (ADR 0049). A run
/// without a renaming records what it recorded before.
fn record_pair_verdict(
    v: &PairVerdict,
    target: &str,
    out: &mut BTreeMap<String, Value>,
    log: &mut Vec<u8>,
) {
    log.extend_from_slice(format!("{} is a {} of {target}\n", v.theorem, v.polarity).as_bytes());
    if let Some(r) = &v.universe_renaming {
        log.extend_from_slice(
            format!(
                "universe parameters {:?} read as the target's {:?}\n",
                r.own, r.read_as
            )
            .as_bytes(),
        );
        out.insert("universe_parameters".into(), universe_parameters(r));
    }
    log.extend_from_slice(
        format!(
            "type_sha256 {}\nstatement_sha256 {}\naxioms {:?}\n",
            v.type_sha256, v.statement_sha256, v.axioms
        )
        .as_bytes(),
    );
    out.insert("type_sha256".into(), json!(v.type_sha256));
    out.insert("statement_sha256".into(), json!(v.statement_sha256));
}

fn universe_parameters(r: &analysis::UniverseRenaming) -> Value {
    json!({"own": r.own, "read_as": r.read_as})
}

/// `compare:comparator` as it will be recorded: a command to run, or the reason it does not run.
enum CompareStep {
    Run(Box<Command>, BTreeMap<String, Value>),
    Unrun(String),
    Fault(String),
}

/// The comparator's command, with its inputs written: the solution's export with the candidate
/// renamed to the target, and the comparator's configuration. `lake comparator` runs for a proof
/// whose statement is the target's own.
fn comparator_command(
    ctx: &Context<'_>,
    spec: &PairSpec,
    blocked: bool,
    pair: Option<&PairVerdict>,
    ch_export: &Path,
    sol_export: &Path,
    exports: &[ExportRef],
) -> anyhow::Result<CompareStep> {
    let Some(cmp) = &ctx.env.comparator else {
        return Ok(CompareStep::Unrun("not applicable: no comparator".into()));
    };
    let w = &ctx.work;
    let applicable = pair.map(|p| p.comparator_applicable).unwrap_or(true);
    if blocked {
        return Ok(CompareStep::Unrun("an earlier step decided the run".into()));
    }
    if !applicable {
        return Ok(CompareStep::Unrun("not applicable: comparator compares theorems with the same statement; a disproof or an unfolded hypothesis is checked by QED's analysis and the kernels".into()));
    }
    // `applicable` came from the pair verdict, so it is there.
    let Some(p) = pair else {
        anyhow::bail!("the comparator step has no pair verdict to compare");
    };
    let dir = w.join("comparator");
    mkdir(&dir)?;
    use crate::comparator_derivation::{self, Identity};
    let universes: &[String] = p
        .universe_renaming
        .as_ref()
        .map(|r| r.read_as.as_slice())
        .unwrap_or_default();
    let tmp = dir.join("tmp");
    let local = ctx.comparator_derive_canary && !cmp.counts && spec.style == PairStyle::Statement;
    let mut derivation = None;
    if local {
        let Some(sealed) = exports.iter().find(|e| e.role == "solution") else {
            return Ok(CompareStep::Fault(
                "the solution export identity is absent".into(),
            ));
        };
        let original = Identity {
            sha256: sealed.sha256.clone(),
            bytes: sealed.bytes,
        };
        match comparator_derivation::trial(
            sol_export,
            &original,
            &p.theorem,
            &spec.target,
            universes,
        ) {
            Ok(Some(expected)) => derivation = Some((original, expected)),
            Ok(None) => {}
            Err(e) => return Ok(CompareStep::Fault(format!("comparator preparation: {e}"))),
        }
    }
    let prep = match (spec.style, &derivation) {
        (PairStyle::Statement, Some(_)) => Ok(tmp.join("solution-as-target.ndjson")),
        (PairStyle::Statement, None) => {
            let renamed = w.join("exports/solution-as-target.ndjson");
            rename_for_comparator(sol_export, &renamed, &p.theorem, &spec.target, universes)
                .map(|_| renamed)
        }
        (PairStyle::SameName, _) => Ok(sol_export.to_path_buf()),
    };
    let theorem_names = match spec.style {
        PairStyle::Statement => vec![spec.target.clone()],
        PairStyle::SameName => spec.theorem_names.clone(),
    };
    // A comparator that counts must run: a copy it cannot be given is a fault, never "not
    // applicable", or a submission could switch it off (ADR 0035, ADR 0049).
    let sol = match prep {
        Err(e) if cmp.counts => {
            return Ok(CompareStep::Fault(format!("comparator preparation: {e}")));
        }
        Err(e) => return Ok(CompareStep::Unrun(format!("not applicable: {e}"))),
        Ok(sol) => sol,
    };
    let config = dir.join("comparator.json");
    std::fs::write(
        &config,
        serde_json::to_vec_pretty(&json!({
        "challenge_module": spec.target_module, "solution_module": SUBMISSION,
        "theorem_names": theorem_names, "definition_names": [],
        "permitted_axioms": ["propext", "Quot.sound", "Classical.choice"]}))?,
    )?;
    let argv = vec![
        cmp.lake.display().to_string(),
        "comparator".into(),
        "--challenge-from-export".into(),
        ch_export.display().to_string(),
        "--solution-from-export".into(),
        sol.display().to_string(),
        "--config".into(),
        config.display().to_string(),
        "--inadvisably-no-sandbox".into(),
    ];
    // The comparator writes each kernel's configuration to a temporary file before it runs the
    // kernel. The sandbox's /tmp belongs to root, and nothing reads these files afterwards.
    mkdir(&tmp)?;
    let argv = match &derivation {
        None => argv,
        Some((original, expected)) => {
            let mut wrapper = vec![
                "/usr/local/bin/qed-verify".into(),
                "comparator-derive".into(),
                "--source".into(),
                sol_export.display().to_string(),
                "--source-sha256".into(),
                original.sha256.clone(),
                "--source-bytes".into(),
                original.bytes.to_string(),
                "--renamed".into(),
                sol.display().to_string(),
                "--renamed-sha256".into(),
                expected.sha256.clone(),
                "--renamed-bytes".into(),
                expected.bytes.to_string(),
                "--from".into(),
                p.theorem.clone(),
                "--to".into(),
                spec.target.clone(),
            ];
            for u in universes {
                wrapper.extend(["--universe".into(), u.clone()]);
            }
            wrapper.push("--".into());
            wrapper.extend(argv);
            wrapper
        }
    };
    let mut c = ctx.base_cmd(argv, &dir);
    c.env = vec![
        (
            "PATH".into(),
            format!("{}/bin:/usr/bin:/bin", cmp.toolchain_dir.display()),
        ),
        ("LEAN_ABORT_ON_PANIC".into(), "1".into()),
        ("LANG".into(), "C.UTF-8".into()),
        ("TMPDIR".into(), tmp.display().to_string()),
    ];
    c.ro.extend([w.join("exports"), dir.clone()]);
    c.scratch.push(tmp);
    // The advisory comparator reads these exact exports, including a renamed
    // solution when needed. Counted comparisons keep the executor's full limit.
    // The local derivation uses the same reader estimate; prepare and compare run in turn.
    c.memory = match &derivation {
        Some((_, expected)) => Some(export_reader_memory_bytes(
            std::fs::metadata(ch_export)?
                .len()
                .saturating_add(expected.bytes),
        )),
        None => comparator_memory_hint(cmp.counts, ch_export, &sol),
    };
    let mut outputs = BTreeMap::new();
    outputs.insert("from".into(), json!(cmp.from));
    outputs.insert("note".into(), json!(cmp.note));
    if let Some(r) = &p.universe_renaming {
        outputs.insert("universe_parameters".into(), universe_parameters(r));
    }
    if let Some((original, expected)) = derivation {
        outputs.insert(
            "original_solution_export_sha256".into(),
            json!(original.sha256),
        );
        outputs.insert(
            "original_solution_export_bytes".into(),
            json!(original.bytes),
        );
        outputs.insert("solution_export_sha256".into(), json!(expected.sha256));
        outputs.insert("solution_export_bytes".into(), json!(expected.bytes));
        outputs.insert("solution_derivation".into(), json!("comparator-job/v1"));
    } else {
        outputs.insert(
            "solution_export_sha256".into(),
            json!(file_sha256(&sol).unwrap_or_default()),
        );
    }
    Ok(CompareStep::Run(Box::new(c), outputs))
}

/// Use the measured export-reader estimate only for an advisory comparator.
fn comparator_memory_hint(counts: bool, challenge: &Path, solution: &Path) -> Option<u64> {
    (!counts).then(|| export_reader_memory(&[challenge, solution]))
}

/// The memory a step that reads exports is expected to need: 512 MiB and eight times the
/// exports' size. Measured natively on a 96 MB Formal Conjectures export, the v4.36 kernels peaked
/// at 156 to 369 MiB (ADR 0024); this asks for 1.3 GiB there.
fn export_reader_memory(exports: &[&Path]) -> u64 {
    let bytes = exports
        .iter()
        .map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .fold(0u64, u64::saturating_add);
    export_reader_memory_bytes(bytes)
}

fn export_reader_memory_bytes(bytes: u64) -> u64 {
    (512u64 << 20).saturating_add(bytes.saturating_mul(8))
}

/// Where challenge module `k`'s source is staged: a directory of its own, so that its build can
/// read no other challenge source (ADR 0023).
fn challenge_source_root(w: &Path, k: usize) -> PathBuf {
    w.join(format!("in/challenge/c{k}"))
}

/// Verify a pair.
pub async fn run_pair(ctx: &Context<'_>, spec: &PairSpec) -> anyhow::Result<RunOutput> {
    Box::pin(run_pair_inner(ctx, spec, false, None)).await
}

/// The worker's exact private base-capture selection. Never selected by a submitted spec.
pub async fn run_pair_capture_dependency_base(
    ctx: &Context<'_>,
    spec: &PairSpec,
) -> anyhow::Result<RunOutput> {
    Box::pin(run_pair_inner(ctx, spec, true, None)).await
}

/// Run a selected, already authorized immutable-dependency trial. All existing proof checks
/// remain, with per-module replay restricted by actual measured import coverage.
pub async fn run_pair_verified_dependencies(
    ctx: &Context<'_>,
    spec: &PairSpec,
    trial: &DependencyTrial<'_>,
) -> anyhow::Result<RunOutput> {
    trial.check_context(ctx, spec)?;
    Box::pin(run_pair_inner(ctx, spec, false, Some(trial))).await
}

async fn run_pair_inner(
    ctx: &Context<'_>,
    spec: &PairSpec,
    capture_dependency_base: bool,
    trial: Option<&DependencyTrial<'_>>,
) -> anyhow::Result<RunOutput> {
    let started = now();
    let mut rec = Recorder::new(ctx);
    let w = &ctx.work;
    for d in [
        "in/challenge",
        "in/solution",
        "sealed/challenge",
        "sealed/solution",
        "exports",
        "scratch",
    ] {
        mkdir(&w.join(d))?;
    }
    // 1. Stage the inputs.
    let mut inputs: Vec<InputFile> = Vec::new();
    let mut problems = Vec::new();
    let env_roots = ctx.env.module_roots(&[])?;
    for f in &spec.challenge {
        if let Err(e) = check_challenge_module(&f.module, &env_roots) {
            problems.push(e.to_string());
        }
    }
    if spec.solution.module != SUBMISSION {
        problems.push(format!(
            "the solution is compiled as {SUBMISSION}, not {}",
            spec.solution.module
        ));
    }
    if !spec
        .challenge
        .iter()
        .any(|f| f.module == spec.target_module)
    {
        problems.push(format!(
            "target_module {} is not one of the challenge modules",
            spec.target_module
        ));
    }
    for (k, (role, f)) in spec
        .challenge
        .iter()
        .map(|f| ("challenge", f))
        .chain(std::iter::once(("solution", &spec.solution)))
        .enumerate()
    {
        let sha = qed_core::sha256_hex(f.text.as_bytes());
        inputs.push(InputFile {
            role: role.into(),
            module: f.module.clone(),
            path: f.path.clone(),
            sha256: sha,
            bytes: f.text.len() as u64,
        });
        if let Ok(rel) = module_path(&f.module) {
            let dir = if role == "challenge" {
                challenge_source_root(w, k)
            } else {
                w.join("in/solution")
            };
            let p = dir.join(rel);
            if let Some(parent) = p.parent() {
                mkdir(parent)?;
            }
            std::fs::write(&p, &f.text)?;
        }
    }
    let staged = inputs.clone();
    let probs = problems.clone();
    rec.trusted(
        "fetch:inputs",
        StepKind::Fetch,
        vec!["qed-verify".into(), "stage".into()],
        move |log| {
            for i in &staged {
                log.extend_from_slice(
                    format!("{} {} {} ({} bytes)\n", i.sha256, i.role, i.path, i.bytes).as_bytes(),
                );
            }
            let mut out = BTreeMap::new();
            for i in &staged {
                out.insert(format!("input:{}:sha256", i.module), json!(i.sha256));
            }
            if probs.is_empty() {
                (StepVerdict::Ok, String::new(), out)
            } else {
                (StepVerdict::Fault, probs.join("; "), out)
            }
        },
    )
    .await;

    // 2. Build the challenge, one module at a time, each into a directory of its own, then seal it.
    // A module that an earlier run compiled from the same inputs, and whose kernels accepted it, is
    // reused instead of built (ADR 0023). Each module's key names every module sealed before it.
    let sealed_c = w.join("sealed/challenge");
    let lean_sha256 = tool_sha256(&ctx.env.lean());
    let mut sealed_before: Vec<String> = Vec::new();
    for (k, f) in spec.challenge.iter().enumerate() {
        let name = format!("{}{}", module::BUILD_STEP_PREFIX, f.module);
        if rec.decided() {
            rec.skip(
                &name,
                StepKind::Build,
                true,
                "an earlier step decided the run",
            )
            .await;
            continue;
        }
        let rel = module_path(&f.module)?;
        let out_dir = w.join(format!("build/c{k}"));
        mkdir(&out_dir)?;
        let olean = out_dir.join("out.olean");
        let dst = sealed_c.join(rel.replace(".lean", ".olean"));
        let key_inputs = module::KeyInputs {
            environment: ctx.env.id.clone(),
            environment_image: ctx
                .env
                .images
                .get(module::ENVIRONMENT_IMAGE)
                .cloned()
                .unwrap_or_default(),
            lean_sha256: lean_sha256.clone(),
            module: f.module.clone(),
            source_sha256: qed_core::sha256_hex(f.text.as_bytes()),
            imports: sealed_before.clone(),
        };
        let mut outputs = BTreeMap::new();
        if key_inputs.problem().is_none() {
            let key = key_inputs.key();
            outputs.insert(module::MODULE_KEY.to_string(), json!(key));
            match reuse::place(ctx.modules, ctx.blobs, &key, &olean, &dst).await {
                reuse::Reuse::Placed(found) => {
                    let compiled = found.compiled_sha256.clone();
                    let from = found.attestation.attestation_sha256.clone();
                    let command = vec!["qed-verify".into(), "reuse".into(), key];
                    rec.trusted(&name, StepKind::Build, command, |log| {
                        log.extend_from_slice(
                            format!(
                                "{} compiled to {compiled} ({} bytes) in verification {} \
                                 (attestation {from}), whose counted kernels accepted it.\n\
                                 Later checks use the reused module if they run. See their separate results.\n",
                                f.module, found.compiled_bytes, found.verification_id
                            )
                            .as_bytes(),
                        );
                        outputs.insert("olean_sha256".into(), json!(compiled));
                        outputs.insert(module::REUSED_FROM.into(), json!(from));
                        outputs.insert(
                            module::REUSED_VERIFICATION.into(),
                            json!(found.verification_id),
                        );
                        (StepVerdict::Ok, String::new(), outputs)
                    })
                    .await;
                    sealed_before.push(found.compiled_sha256);
                    continue;
                }
                reuse::Reuse::Refused(why) => {
                    outputs.insert(module::REUSE_REFUSED.into(), json!(why));
                }
                reuse::Reuse::None => {}
            }
        }
        // The build sees its own source and the modules sealed before it, and nothing else of the
        // run: everything it can read is in its key.
        let root = challenge_source_root(w, k);
        let src = root.join(&rel);
        let lp = ctx.env.lean_path(&[], std::slice::from_ref(&sealed_c));
        let mut c = ctx.base_cmd(
            vec![
                ctx.env.lean().display().to_string(),
                "-R".into(),
                root.display().to_string(),
                "-o".into(),
                olean.display().to_string(),
                src.display().to_string(),
            ],
            &out_dir,
        );
        c.env = ctx.lean_env(&lp);
        c.ro.extend([root, sealed_c.clone()]);
        c.rw.push(out_dir.clone());
        let (o, idx) = rec
            .exec(&name, StepKind::Build, c, true, |o, head, work| match o.exit_code {
                Some(0) => (StepVerdict::Ok, String::new()),
                _ => (StepVerdict::Fault, format!("the registered statement module does not compile in this environment: {}", first_error(head, work))),
            }, outputs)
            .await;
        if o.ok() {
            // Only `out.olean` is sealed. A record covers every file Lean wrote, so a module that
            // wrote more is never recorded for reuse.
            let mut unsealed: Vec<String> = std::fs::read_dir(&out_dir)?
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n != "out.olean")
                .collect();
            unsealed.sort();
            match local::seal_file(&olean, &dst, 2 << 30) {
                Ok(sha) => {
                    let outputs = &mut rec.steps[idx as usize].outputs;
                    outputs.insert("olean_sha256".into(), json!(sha));
                    if !unsealed.is_empty() {
                        outputs.insert(module::UNSEALED_PARTS.into(), json!(unsealed));
                    }
                    sealed_before.push(sha);
                }
                Err(e) => {
                    let s = &mut rec.steps[idx as usize];
                    s.verdict = StepVerdict::Fault;
                    s.reason = format!("the compiled statement could not be sealed: {e}");
                }
            }
        }
    }
    // 3-8. From here a step starts once the steps it reads from have finished, beside other steps
    // where the executor has places (ADR 0024). Each keeps the place it has in a run that takes
    // the steps one after another, and is skipped only when a step it depends on decided the run:
    //
    //   challenge ─┬─ export:challenge ──────────────────────┐
    //              └─ build:solution ─┬─ export:solution ────┴─ analyze ─┬─ export kernels
    //                                 │                                  └─ compare:comparator
    //                                 └─ check:modules ─ module and fresh kernels
    let ch_export = w.join("exports/challenge.ndjson");
    let sol_export = w.join("exports/solution.ndjson");
    // Each export also writes its own declarations' positions, docstrings and binders, for the
    // statement QED shows, to a directory of its own: the two exports can run at once.
    let ch_described_dir = w.join("exports/describe-challenge");
    let sol_described_dir = w.join("exports/describe-solution");
    mkdir(&ch_described_dir)?;
    mkdir(&sol_described_dir)?;
    let ch_described = ch_described_dir.join("challenge.jsonl");
    let sol_described = sol_described_dir.join("solution.jsonl");
    let mods: Vec<String> = spec.challenge.iter().map(|f| f.module.clone()).collect();
    let mut prims: Vec<String> = Vec::new();
    for p in COMPARATOR_PRIMITIVES {
        prims.extend(["--also".to_string(), p.to_string()]);
    }
    let out_dir = w.join("build/solution");
    mkdir(&out_dir)?;
    let sol_olean = out_dir.join("out.olean");
    let sealed_s = w.join("sealed/solution");
    let sol_lp = ctx
        .env
        .lean_path(&[], &[sealed_s.clone(), sealed_c.clone()]);
    let mut modules: Vec<String> = spec.challenge.iter().map(|f| f.module.clone()).collect();
    modules.push(SUBMISSION.into());
    let scratch = w.join("scratch");
    let standard: Vec<String> = STANDARD_AXIOMS.iter().map(|a| a.to_string()).collect();
    let no_comparisons = ComparisonExports::default();
    let places = PairPlaces::new(rec.next_idx(), ctx.env, &modules, trial.is_some());
    let earlier = rec.decided();
    let (xc, after_build) = {
        let r = &rec;
        let export_challenge = async {
            let idx = places.export_challenge;
            if earlier {
                return r
                    .skipped_at(
                        idx,
                        "export:challenge",
                        StepKind::Export,
                        true,
                        "an earlier step decided the run",
                    )
                    .await;
            }
            let mut argv = vec![
                ctx.env.exporter.display().to_string(),
                "--describe-out".into(),
                ch_described.display().to_string(),
            ];
            argv.extend(prims.iter().cloned());
            argv.extend(mods.iter().cloned());
            let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
            c.env = ctx.lean_env(&ctx.env.lean_path(&[], std::slice::from_ref(&sealed_c)));
            c.ro.push(sealed_c.clone());
            c.rw.push(ch_described_dir.clone());
            c.prestage = Some(Prestage::PairStart);
            c.stdout_to = Some(ch_export.clone());
            let ran = r
                .run(
                    idx,
                    "export:challenge",
                    StepKind::Export,
                    c,
                    true,
                    classify_export,
                    BTreeMap::new(),
                )
                .await;
            r.announce(&ran.record).await;
            ran.record
        }
        .shared();
        let after_build = async {
            // 4. Build the solution against the sealed challenge.
            let bs = async {
                let idx = places.build_solution;
                if earlier {
                    return r
                        .skipped_at(
                            idx,
                            "build:solution",
                            StepKind::Build,
                            true,
                            "an earlier step decided the run",
                        )
                        .await;
                }
                let src = w.join("in/solution").join(format!("{SUBMISSION}.lean"));
                let mut c = ctx.base_cmd(
                    vec![
                        ctx.env.lean().display().to_string(),
                        "-R".into(),
                        w.join("in/solution").display().to_string(),
                        "-o".into(),
                        sol_olean.display().to_string(),
                        src.display().to_string(),
                    ],
                    &out_dir,
                );
                c.env = ctx.lean_env(&ctx.env.lean_path(&[], std::slice::from_ref(&sealed_c)));
                c.ro.extend([w.join("in/solution"), sealed_c.clone()]);
                c.rw.push(out_dir.clone());
                c.prestage = Some(Prestage::PairStart);
                let mut ran = r
                    .run(
                        idx,
                        "build:solution",
                        StepKind::Build,
                        c,
                        true,
                        classify_solution_build,
                        BTreeMap::new(),
                    )
                    .await;
                // Only a step that ended well has outputs to read. A step the executor faulted keeps
                // its fault and its reason, even after exit 0.
                if ran.outcome.ok() && ran.record.verdict == StepVerdict::Ok {
                    let parts = [".server", ".private"].iter().any(|ext| {
                        out_dir
                            .join(format!("out.olean{ext}"))
                            .symlink_metadata()
                            .is_ok()
                    });
                    let s = &mut ran.record;
                    if parts {
                        s.verdict = StepVerdict::Rejected;
                        s.reason = "the file uses Lean's module system (a `module` header); this verifier checks plain files only".into();
                    } else {
                        match seal_module(
                            &ran.outcome,
                            &sol_olean,
                            &sealed_s.join(format!("{SUBMISSION}.olean")),
                        ) {
                            Ok(sha) => {
                                s.outputs.insert("olean_sha256".into(), json!(sha));
                            }
                            Err((verdict, reason)) => {
                                s.verdict = verdict;
                                s.reason = reason;
                            }
                        }
                    }
                }
                r.announce(&ran.record).await;
                ran.record
            }
            .await;
            let blocked = earlier || decides(&bs);
            // 5. The module check, then the kernels that read the run's compiled modules.
            let module_side = async {
                let (check, root) = match places.check_modules {
                    Some(idx) => {
                        check_modules_at(
                            r,
                            ctx,
                            idx,
                            blocked,
                            &modules,
                            &sol_lp,
                            ModuleCheck::Replay,
                            capture_dependency_base || trial.is_some(),
                        )
                        .await?
                    }
                    None => (None, None),
                };
                let blocked = blocked || check.as_ref().is_some_and(decides);
                let trial_views = if let (Some(trial), Some(first)) = (trial, places.trial_views) {
                    dependency_trial::observe(
                        r,
                        ctx,
                        trial,
                        spec,
                        first,
                        blocked || check.is_none(),
                        &sol_lp,
                        &bs,
                    )
                    .await
                } else {
                    dependency_trial::TrialViews::default()
                };
                let blocked = blocked || (trial.is_some() && !trial_views.covered);
                let kernels = kernels(
                    r,
                    ctx,
                    places.kernels,
                    Kernels::Modules,
                    blocked,
                    None,
                    &modules,
                    root.as_deref(),
                    &no_comparisons,
                    &sol_lp,
                    &scratch,
                    &standard,
                )
                .await;
                anyhow::Ok((check, kernels, trial_views))
            };
            // 6-8. Export the solution, QED's own analysis of the two exports, then the kernels
            // that read the export and the comparator.
            let export_side = async {
                let xs = async {
                    let idx = places.export_solution;
                    if blocked {
                        return r
                            .skipped_at(
                                idx,
                                "export:solution",
                                StepKind::Export,
                                true,
                                "an earlier step decided the run",
                            )
                            .await;
                    }
                    let mut argv = vec![
                        ctx.env.exporter.display().to_string(),
                        "--describe-out".into(),
                        sol_described.display().to_string(),
                    ];
                    argv.extend(prims.iter().cloned());
                    argv.push(SUBMISSION.into());
                    let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
                    c.env = ctx.lean_env(&sol_lp);
                    c.ro.extend([sealed_c.clone(), sealed_s.clone()]);
                    c.rw.push(sol_described_dir.clone());
                    c.stdout_to = Some(sol_export.clone());
                    let ran = r
                        .run(
                            idx,
                            "export:solution",
                            StepKind::Export,
                            c,
                            true,
                            classify_export,
                            BTreeMap::new(),
                        )
                        .await;
                    r.announce(&ran.record).await;
                    ran.record
                }
                .await;
                let xc = export_challenge.clone().await;
                let blocked = blocked || decides(&xs) || decides(&xc);
                let analysis = analyze_pair(
                    r,
                    ctx,
                    places.analyze,
                    blocked,
                    spec,
                    [&ch_export, &sol_export],
                    [&ch_described, &sol_described],
                )
                .await;
                let blocked = blocked || decides(&analysis.record);
                // The comparator's inputs are written before it or a kernel starts: both read
                // the exports' directory.
                let mut compare = match (&ctx.env.comparator, places.comparator) {
                    (Some(cmp), Some(idx)) => Some((
                        cmp,
                        idx,
                        comparator_command(
                            ctx,
                            spec,
                            blocked,
                            analysis.pair.as_ref(),
                            &ch_export,
                            &sol_export,
                            &analysis.exports,
                        )?,
                    )),
                    _ => None,
                };
                // The exact trial is limited to advisory readers. Its shared collector must
                // not start until the comparator and every export reader's inputs are ready.
                // Every other run retains the established concurrent preparation/dispatch.
                let prepared = if ctx.pair_readers_prestage_canary
                    && spec.style == PairStyle::Statement
                    && compare.as_ref().is_some_and(|(cmp, _, step)| {
                        !cmp.counts && matches!(step, CompareStep::Run(..))
                    })
                    && ctx
                        .env
                        .kernels
                        .iter()
                        .all(|k| k.input != KernelInput::Export || !k.counts)
                {
                    let mut prepared = prepare_kernels(
                        r,
                        ctx,
                        places.kernels,
                        Kernels::Exports,
                        blocked,
                        Some(&sol_export),
                        &modules,
                        None,
                        &no_comparisons,
                        &sol_lp,
                        &scratch,
                        &standard,
                    )
                    .await;
                    if prepared.records.is_empty()
                        && !prepared.commands.is_empty()
                        && let Some((_, _, CompareStep::Run(c, _))) = &mut compare
                    {
                        c.prestage = Some(Prestage::PairExportReaders);
                        for kernel in &mut prepared.commands {
                            kernel.cmd.prestage = c.prestage;
                        }
                    }
                    Some(prepared)
                } else {
                    None
                };
                let (kernels, comparator) = tokio::join!(
                    async {
                        if let Some(prepared) = prepared {
                            dispatch_kernels(r, prepared).await
                        } else {
                            kernels(
                                r,
                                ctx,
                                places.kernels,
                                Kernels::Exports,
                                blocked,
                                Some(&sol_export),
                                &modules,
                                None,
                                &no_comparisons,
                                &sol_lp,
                                &scratch,
                                &standard,
                            )
                            .await
                        }
                    },
                    async {
                        let (cmp, idx, step) = compare?;
                        let name = "compare:comparator";
                        Some(match step {
                            CompareStep::Unrun(why) => {
                                r.skipped_at(idx, name, StepKind::Compare, cmp.counts, &why)
                                    .await
                            }
                            CompareStep::Fault(why) => {
                                r.unrun_at(
                                    idx,
                                    name,
                                    StepKind::Compare,
                                    cmp.counts,
                                    StepVerdict::Fault,
                                    &why,
                                )
                                .await
                            }
                            CompareStep::Run(c, outputs) => {
                                let ran = r
                                    .run(
                                        idx,
                                        name,
                                        StepKind::Compare,
                                        *c,
                                        cmp.counts,
                                        classify_comparator,
                                        outputs,
                                    )
                                    .await;
                                r.announce(&ran.record).await;
                                ran.record
                            }
                        })
                    }
                );
                anyhow::Ok((xs, analysis, kernels, comparator))
            };
            let (module_side, export_side) = tokio::join!(module_side, export_side);
            anyhow::Ok((bs, module_side?, export_side?))
        };
        tokio::join!(export_challenge.clone(), after_build)
    };
    let (bs, (check, module_kernels, mut trial_views), (xs, analysis, export_kernels, comparator)) =
        after_build?;
    let mut ran = vec![xc, bs, xs, analysis.record];
    ran.extend(check);
    ran.append(&mut trial_views.records);
    ran.extend(module_kernels);
    ran.extend(export_kernels);
    ran.extend(comparator);
    rec.record_all(ran)?;
    let PairAnalysis {
        pair,
        statement,
        exports,
        reference_constants,
        ..
    } = analysis;
    if capture_dependency_base {
        dependency_capture::capture_base(&mut rec, ctx, spec, &sol_lp, &ch_export).await;
    }
    let dependency_record = if let Some(trial) = trial {
        Some(
            dependency_trial::finish(
                &mut rec,
                ctx,
                trial,
                spec,
                trial_views,
                [&ch_export, &sol_export],
            )
            .await?,
        )
    } else {
        None
    };
    // 9. Seal.
    // The theorem a pair lists is the solution's, as Lean checked it, and its statement is the
    // challenge's: the target's own for a proof, its negation for a disproof (docs/verification.md,
    // "Disproofs").
    let declarations: Vec<Listed> = match &pair {
        Some(p) => {
            let st = statement.unwrap_or_default();
            vec![Listed {
                hashes: DeclarationHashes {
                    name: p.theorem.clone(),
                    kind: "theorem".into(),
                    type_sha256: p.type_sha256.clone(),
                    statement_sha256: p.statement_sha256.clone(),
                    axioms: p.axioms.clone(),
                },
                value_sha256: None,
                module: if st.module.is_empty() {
                    spec.target_module.clone()
                } else {
                    st.module
                },
                line: st.line,
                type_text: st.text,
                doc: st.doc,
                uses: vec![spec.target.clone()],
                // A pair is a proof of a statement it was given: never an open statement.
                sorry_in_statement: false,
                sorry_in_proof: false,
                closure_sha256: None,
            }]
        }
        None => vec![],
    };
    let hashes: Vec<DeclarationHashes> = declarations.iter().map(|d| d.hashes.clone()).collect();
    let dsha = declarations_sha256(&hashes)?;
    let dcount = hashes.len() as u64;
    rec.send_amended().await;
    rec.trusted(
        "seal",
        StepKind::Seal,
        vec!["qed-verify".into(), "seal".into()],
        |log| {
            log.extend_from_slice(
                format!("declarations_sha256 {dsha} ({dcount} listed)\n").as_bytes(),
            );
            (
                StepVerdict::Ok,
                String::new(),
                BTreeMap::from([("declarations_sha256".to_string(), json!(dsha))]),
            )
        },
    )
    .await;
    let steps = rec.steps;
    let result = RunResult::of_steps(&steps);
    let lean_githash = exports_githash(w);
    let attestation = Attestation {
        schema: SCHEMA.into(),
        research_dependency: dependency_record.clone(),
        // QED no longer replays library images (ADR 0058): a run names no replay set.
        library_replay: None,
        subject: Subject::Pair(PairSubject {
            source: spec.source.clone(),
            external_id: spec.external_id.clone(),
            origin: spec.origin.clone(),
            inputs,
            target: spec.target.clone(),
            target_module: spec.target_module.clone(),
            candidates: spec.candidates.clone(),
        }),
        environment: ctx.environment_record(&lean_githash),
        evidence: Evidence {
            exports,
            declarations: DeclarationsDigest {
                count: dcount,
                sha256: declarations_sha256(&hashes)?,
            },
            reference_constants,
            reference_sha256: ctx.reference_sha256.clone(),
        },
        claim: Claim {
            result,
            reason: reason_of(&steps),
            polarity: pair.as_ref().map(|p| p.polarity.clone()),
            theorem: pair.as_ref().map(|p| p.theorem.clone()),
            target: Some(spec.target.clone()),
            axioms: pair.as_ref().map(|p| p.axioms.clone()).unwrap_or_default(),
            conditional: false,
            kernels: kernel_verdicts(&steps),
            comparisons: vec![],
        },
        steps,
        run: ctx.run_info(&started),
        export_check: None,
        attestation_sha256: String::new(),
    }
    .seal()?;
    Ok(RunOutput {
        attestation,
        dependency_record,
        registry_package: None,
        declarations,
        pair,
        ancestry: vec![],
        module_graph: None,
    })
}

/// What a pair's theorem page shows of its statement.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct PairStatement {
    text: String,
    module: String,
    line: u64,
    doc: Option<String>,
}

/// A proof shows the target as the challenge states it, with the challenge's binder names, line and
/// docstring. A disproof shows the solution's theorem, the target's negation, with the solution's
/// module and line and no docstring: the challenge's would describe the claim it refutes. A target
/// that is a `def … : Prop` is shown by its value, which is what a proof of it proves (COR2-03).
fn pair_statement(
    ce: &Export,
    se: &Export,
    ch_desc: &[Described],
    sol_desc: &[Described],
    target: &str,
    target_module: &str,
    v: &PairVerdict,
) -> PairStatement {
    let find = |d: &[Described], name: &str| {
        d.iter()
            .find(|x| x.name().as_deref() == Some(name))
            .cloned()
    };
    let mut run = analysis::run_names(ch_desc);
    run.extend(analysis::run_names(sol_desc));
    let disproof = v.polarity == "disproof";
    let (x, name, desc, module) = if disproof {
        (
            se,
            v.theorem.as_str(),
            find(sol_desc, &v.theorem),
            SUBMISSION,
        )
    } else {
        (ce, target, find(ch_desc, target), target_module)
    };
    let Some(i) = x.index_of(name) else {
        return PairStatement::default();
    };
    let binders = desc.as_ref().and_then(|d| d.own_binders());
    let def_target = ce
        .index_of(target)
        .filter(|&t| matches!(ce.consts[t].kind, Kind::Def | Kind::Opaque));
    let text = match def_target.and_then(|t| crate::pretty::value_text(ce, t, &run)) {
        Some(value) if disproof => format!("¬({value})"),
        Some(value) => value,
        None => crate::pretty::type_text(x, i, binders.as_deref(), &run),
    };
    PairStatement {
        text,
        module: module.to_string(),
        line: desc.as_ref().map(|d| d.line).unwrap_or(0),
        doc: if disproof {
            None
        } else {
            desc.and_then(|d| d.doc)
        },
    }
}

fn exports_githash(w: &Path) -> String {
    for f in [
        "exports/solution.ndjson",
        "exports/project.ndjson",
        "exports/challenge.ndjson",
    ] {
        if let Ok(fh) = std::fs::File::open(w.join(f)) {
            let mut line = String::new();
            let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(fh), &mut line);
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                return v["meta"]["lean"]["githash"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
            }
        }
    }
    String::new()
}

/// The constants `lake comparator` exports and compares besides the theorems: the permitted axioms,
/// the quotient package and the kernel's built-in constants (`primitiveTargets` and
/// `builtinTargets` in `Lake/CLI/Check.lean`). The comparator seeds its comparison with all of
/// them, so one missing from the challenge's export fails every pair. The toolchain test
/// `comparator_primitives_cover_the_toolchains_list` reads that file and checks this list.
pub const COMPARATOR_PRIMITIVES: [&str; 33] = [
    "propext",
    "Classical.choice",
    "Quot.sound",
    "Quot",
    "Quot.mk",
    "Quot.lift",
    "Quot.ind",
    "Nat.add",
    "Nat.sub",
    "Nat.mul",
    "Nat.pow",
    "Nat.gcd",
    "Nat.div",
    "Nat.mod",
    "Nat.beq",
    "Nat.ble",
    "Nat.land",
    "Nat.lor",
    "Nat.xor",
    "Nat.shiftLeft",
    "Nat.shiftRight",
    "String.ofList",
    "Char.ofNat",
    "List",
    "eagerReduce",
    "Nat",
    "String",
    "String.mk",
    "Char",
    "optParam",
    "autoParam",
    "semiOutParam",
    "outParam",
];

enum ProjectInput<'a> {
    Repository(&'a ProjectSpec),
    /// A native source revision; `true` for a course draft, which also records what the
    /// module's constants refer to and their closure hashes.
    Standalone(&'a Revision, bool),
}

/// Verify a project at a commit.
pub async fn run_project(ctx: &Context<'_>, spec: &ProjectSpec) -> anyhow::Result<RunOutput> {
    Box::pin(run_project_input(ctx, ProjectInput::Repository(spec), None)).await
}

/// Verify a standalone file from an immutable QED revision.
pub async fn run_source(
    ctx: &Context<'_>,
    spec: &SourceSpec,
    course: bool,
) -> anyhow::Result<RunOutput> {
    Box::pin(run_project_input(
        ctx,
        ProjectInput::Standalone(&spec.revision, course),
        None,
    ))
    .await
}

/// Verify an exact registry producer through the same export, reference, axiom
/// and kernel steps as an ordinary repository. The successful source and build
/// steps alone are not package admission. The worker must separately bind and
/// sign the actual frozen package outputs and checked import coverage.
pub async fn run_registry_project(
    ctx: &Context<'_>,
    spec: &ProjectSpec,
    profile: RegistryProducerProfile<'_>,
    resolver: &dyn RegistryDependencyResolver,
) -> anyhow::Result<RunOutput> {
    if registry_project::validate_entry(ctx, spec, profile).is_err() {
        return run_project(ctx, spec).await;
    }
    let active = AtomicBool::new(false);
    let image = ctx.executor.image();
    let executor = registry_project::RegistryExecutor {
        inner: ctx.executor,
        image: &image,
        active: &active,
    };
    // Keep ordinary verification policy; no distribution/cache canary or module reuse is
    // selected inside this fresh producer. The same kernel profile decides the run.
    let strict_ctx = Context {
        executor: &executor,
        modules: None,
        allow_shared_module_replay: false,
        replay_memory_canary: false,
        stage_codec_canary: false,
        warm_placement_canary: false,
        comparator_derive_canary: false,
        pair_readers_prestage_canary: false,
        ..ctx.clone()
    };
    Box::pin(run_project_input(
        &strict_ctx,
        ProjectInput::Repository(spec),
        Some(registry_project::RegistryProducerRequest {
            profile,
            active: &active,
            resolver,
        }),
    ))
    .await
}

struct PreparedProject {
    subject: Subject,
    ancestry: Vec<String>,
    project_dir: PathBuf,
    configs: comparator::ProjectConfigs,
}

async fn fetch_repository(
    ctx: &Context<'_>,
    rec: &mut Recorder<'_>,
    wtmp: &Path,
    fetched: &Path,
    spec: &ProjectSpec,
) -> anyhow::Result<PreparedProject> {
    // 1. Fetch the source at its commit. A remote repository is the only step with a network.
    let remote = spec.repo.starts_with("https://");
    let mut c = ctx.base_cmd(
        vec![
            "/bin/sh".into(),
            "-c".into(),
            "set -e; if [ -d \"$1\" ]; then printf '[safe]\\n\\tdirectory = %s\\n\\tdirectory = %s/.git\\n' \"$1\" \"$1\" > gitconfig; \
             export GIT_CONFIG_GLOBAL=\"$PWD/gitconfig\"; fi; \
             git -c core.hooksPath=/dev/null -c protocol.file.allow=always clone --no-checkout --quiet \"$1\" src; \
             cd src; git -c core.hooksPath=/dev/null checkout --quiet --detach \"$2\"; \
             git rev-list --max-count=200000 HEAD > ../ancestry; git rev-parse HEAD"
                .into(),
            "fetch".into(),
            spec.repo.clone(),
            spec.commit.clone(),
        ],
        wtmp,
    );
    c.env = vec![
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
    ];
    c.network = remote;
    // A local repository (chosen by the operator) belongs to another user, so git needs it named
    // as a safe directory; the script writes that into a config file of its own.
    if !remote {
        c.ro.push(PathBuf::from(&spec.repo));
    }
    c.rw.push(wtmp.to_path_buf());
    if remote {
        fetch_network_env(&mut c, wtmp)?;
    }
    let (o, idx) = rec
        .exec(
            "fetch:source",
            StepKind::Fetch,
            c,
            true,
            |o, head, work| match o.exit_code {
                Some(0) => (StepVerdict::Ok, String::new()),
                _ => (
                    StepVerdict::Fault,
                    format!(
                        "the repository could not be fetched at that commit: {}",
                        first_error(head, work)
                    ),
                ),
            },
            BTreeMap::new(),
        )
        .await;
    let mut ancestry = Vec::new();
    let mut toolchain_file = String::new();
    let mut manifest_sha256 = String::new();
    let dir_check = match &spec.path {
        Some(path) if o.ok() => project_directory(fetched, path),
        _ => Ok(fetched.to_path_buf()),
    };
    let project_dir = dir_check.as_deref().unwrap_or(fetched).to_path_buf();
    let mut configs = Vec::new();
    if o.ok() {
        let head = String::from_utf8_lossy(&rec.last_head)
            .lines()
            .rev()
            .find(|l| l.len() == 40)
            .unwrap_or_default()
            .to_string();
        // The commit's ancestors, as git lists them from objects named by their hashes: the
        // repository cannot make a commit descend from another it does not contain.
        ancestry = local::read_capped(&wtmp.join("ancestry"), (MAX_ANCESTRY as u64) * 41)
            .map(|b| {
                String::from_utf8_lossy(&b)
                    .lines()
                    .filter(|l| l.len() == 40 && l.bytes().all(|c| c.is_ascii_hexdigit()))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if dir_check.is_ok() {
            toolchain_file = local::read_capped(&project_dir.join("lean-toolchain"), 4096)
                .map(|b| String::from_utf8_lossy(&b).trim().to_string())
                .unwrap_or_default();
            manifest_sha256 = local::read_capped(&project_dir.join("lake-manifest.json"), 1 << 20)
                .map(|b| qed_core::sha256_hex(&b))
                .unwrap_or_default();
        }
        let s = &mut rec.steps[idx as usize];
        s.outputs.insert("commit".into(), json!(head));
        s.outputs
            .insert("lean_toolchain".into(), json!(toolchain_file));
        s.outputs
            .insert("manifest_sha256".into(), json!(manifest_sha256));
        if let Some(p) = &spec.path {
            s.outputs.insert("path".into(), json!(p));
        }
        if head != spec.commit && !spec.commit.is_empty() && !head.starts_with(&spec.commit) {
            s.verdict = StepVerdict::Fault;
            s.reason = format!("checked out {head}, not {}", spec.commit);
        } else if let Err(why) = &dir_check {
            s.verdict = StepVerdict::Fault;
            s.reason = why.clone();
        } else if toolchain_file.trim() != ctx.env.toolchain {
            s.verdict = StepVerdict::Fault;
            s.reason = format!(
                "the project asks for {toolchain_file}; this environment is {}",
                ctx.env.toolchain
            );
        } else if let Err(refused) = libraries::refuse_compiled(fetched, None) {
            record_refused(s, refused);
        } else {
            match comparator::read_project(&project_dir, &spec.comparators) {
                Ok(read) => {
                    if !read.is_empty() {
                        s.outputs.insert(
                            "comparators".into(),
                            json!(read.iter().map(|(rel,c,sha)| json!({
                            "config": rel, "sha256": sha, "challenge_module": c.challenge_module,
                            "solution_module": c.solution_module, "theorems": c.theorem_names.len()
                        })).collect::<Vec<_>>()),
                        );
                    }
                    configs = read;
                }
                Err(why) => {
                    s.verdict = StepVerdict::Fault;
                    s.reason = why;
                }
            }
        }
    }
    Ok(PreparedProject {
        subject: Subject::Project(ProjectSubject {
            source: spec.source.clone(),
            external_id: spec.external_id.clone(),
            repo: spec.repo.clone(),
            commit: spec.commit.clone(),
            path: spec.path.clone(),
            comparators: spec.comparators.iter().cloned().collect(),
            toolchain_file,
            manifest_sha256,
        }),
        ancestry,
        project_dir,
        configs,
    })
}

const SOURCE_MODULE: &str = "Proof";
const SOURCE_LAKEFILE: &str = r#"name = "qed_standalone"
defaultTargets = ["Proof"]

[[lean_lib]]
name = "Proof"
"#;
const SOURCE_MANIFEST: &str = r#"{"version":"1.1.0","packagesDir":".lake/packages","packages":[],"name":"qed_standalone","lakeDir":".lake"}"#;

fn write_standalone_project(revision: &Revision, fetched: &Path) -> anyhow::Result<()> {
    use std::io::Write;

    std::fs::create_dir(fetched)?;
    mkdir(&fetched.join(".lake"))?;
    std::fs::File::create_new(fetched.join(SOURCE_FILE))?.write_all(revision.lean().as_bytes())?;
    writeln!(
        std::fs::File::create_new(fetched.join("lean-toolchain"))?,
        "{}",
        revision.toolchain()
    )?;
    std::fs::File::create_new(fetched.join("lakefile.toml"))?
        .write_all(SOURCE_LAKEFILE.as_bytes())?;
    std::fs::File::create_new(fetched.join("lake-manifest.json"))?
        .write_all(SOURCE_MANIFEST.as_bytes())?;
    Ok(())
}

async fn prepare_source(
    ctx: &Context<'_>,
    rec: &mut Recorder<'_>,
    revision: &Revision,
    fetched: &Path,
) -> Subject {
    let subject = SourceSubject {
        revision_sha256: revision.id().into(),
        toolchain: revision.toolchain().into(),
        input: InputFile {
            role: "source".into(),
            module: SOURCE_MODULE.into(),
            path: SOURCE_FILE.into(),
            sha256: qed_core::sha256_hex(revision.lean().as_bytes()),
            bytes: revision.lean().len() as u64,
        },
        lakefile_sha256: qed_core::sha256_hex(SOURCE_LAKEFILE.as_bytes()),
        manifest_sha256: qed_core::sha256_hex(SOURCE_MANIFEST.as_bytes()),
    };
    rec.trusted(
        "prepare:source",
        StepKind::Fetch,
        vec![
            "qed-verify".into(),
            "prepare-source".into(),
            revision.id().into(),
        ],
        |_| {
            let outputs = BTreeMap::from([
                ("revision_sha256".into(), json!(subject.revision_sha256)),
                ("source_sha256".into(), json!(subject.input.sha256)),
                ("lean_toolchain".into(), json!(subject.toolchain)),
            ]);
            if revision.toolchain() != ctx.env.toolchain {
                return (
                    StepVerdict::Fault,
                    format!(
                        "the revision pins {}; this environment uses {}",
                        revision.toolchain(),
                        ctx.env.toolchain
                    ),
                    outputs,
                );
            }
            match write_standalone_project(revision, fetched) {
                Ok(()) => (StepVerdict::Ok, String::new(), outputs),
                Err(error) => (
                    StepVerdict::Fault,
                    format!("could not stage Lean source: {error:#}"),
                    outputs,
                ),
            }
        },
    )
    .await;
    Subject::Source(subject)
}

async fn run_project_input(
    ctx: &Context<'_>,
    input: ProjectInput<'_>,
    registry: Option<registry_project::RegistryProducerRequest<'_>>,
) -> anyhow::Result<RunOutput> {
    // A project's export can be far larger than a pair's, and its analysis below parses here
    // too: the files its export kernels check are written in this process, as before.
    let ctx = &Context {
        analyzer: &IN_PROCESS,
        ..ctx.clone()
    };
    let started = now();
    let course = matches!(input, ProjectInput::Standalone(_, true));
    let mut rec = Recorder::new(ctx);
    let w = &ctx.work;
    for d in ["exports", "scratch"] {
        mkdir(&w.join(d))?;
    }
    let wtmp = w.join("fetch-tmp");
    mkdir(&wtmp)?;
    let fetched = wtmp.join("src");
    let PreparedProject {
        subject,
        ancestry,
        mut project_dir,
        configs,
    } = match input {
        ProjectInput::Repository(spec) => {
            fetch_repository(ctx, &mut rec, &wtmp, &fetched, spec).await?
        }
        ProjectInput::Standalone(revision, _) => PreparedProject {
            subject: prepare_source(ctx, &mut rec, revision, &fetched).await,
            ancestry: Vec::new(),
            project_dir: fetched.clone(),
            configs: Vec::new(),
        },
    };
    let ordinary_project_dir = project_dir.clone();
    let mut registry_plan = if let Some(request) = registry.filter(|_| !rec.decided()) {
        let result = if let Subject::Project(subject) = &subject {
            if configs.is_empty() {
                registry_project::prepare(
                    ctx,
                    subject,
                    &fetched,
                    &project_dir,
                    request.profile,
                    request.resolver,
                )
                .await
            } else {
                Err(anyhow::anyhow!(
                    "comparator projects use ordinary verification"
                ))
            }
        } else {
            Err(anyhow::anyhow!(
                "standalone sources use ordinary verification"
            ))
        };
        match result {
            Ok(prepared) => {
                // The original checkout remains unchanged. Only this separately prepared source
                // copy and its generated output mounts are visible to the registry build.
                project_dir = w.join("source");
                request.active.store(true, Ordering::Release);
                Some(prepared)
            }
            Err(error) => {
                let reason = format!("ordinary verification selected: {error:#}")
                    .replace(&w.display().to_string(), "/work");
                let status = rec
                    .trusted_at_counted(
                        rec.next_idx(),
                        "prepare:registry-package",
                        StepKind::Analyze,
                        vec!["qed-verify".into(), "prepare-registry-package".into()],
                        false,
                        |_| (StepVerdict::NotApplicable, reason, BTreeMap::new()),
                    )
                    .await;
                rec.record(status);
                None
            }
        }
    } else {
        None
    };
    // 2. Build with Lake, without a network.
    let mut build_idx = None;
    if let Some(prepared) = &registry_plan {
        let plan = &prepared.plan;
        let mut ran = rec
            .run(
                rec.next_idx(),
                "build:registry-project",
                StepKind::Build,
                plan.command().clone(),
                true,
                |o, head, work| {
                    classify_build("the registry package does not build", false, o, head, work)
                },
                BTreeMap::from([
                    ("registry_build_key".into(), json!(plan.build_key())),
                    (
                        "registry_source_tree_sha256".into(),
                        json!(plan.source_tree_sha256()),
                    ),
                    (
                        "registry_source_lock_sha256".into(),
                        json!(plan.source_lock_sha256()),
                    ),
                    (
                        "registry_closure_sha256".into(),
                        json!(plan.closure_sha256()),
                    ),
                    // Keep the six-field singleton wire contract for existing readers.
                    // The complete typed, lock-ordered lineage is a separate field below.
                    (
                        "registry_dependency".into(),
                        if let [dependency] = prepared.dependencies.as_slice() {
                            json!({
                                "manifest_sha256": dependency.manifest_sha256,
                                "transport_sha256": dependency.transport_sha256,
                                "verification_id": dependency.verification_id,
                                "attestation_sha256": dependency.attestation_sha256,
                                "signed_head_seq": dependency.signed_head_seq,
                                "signed_head_sha256": dependency.signed_head_sha256,
                            })
                        } else {
                            serde_json::Value::Null
                        },
                    ),
                    ("registry_dependencies".into(), json!(prepared.dependencies)),
                    (
                        "registry_override_sha256".into(),
                        json!(plan.override_sha256()),
                    ),
                ]),
            )
            .await;
        if let Err(error) = plan.check_execution(&ctx.executor.image(), &ran.outcome) {
            ran.record.verdict = StepVerdict::Fault;
            ran.record.reason = error.to_string();
        }
        if ran.record.verdict == StepVerdict::Ok && ran.outcome.ok() {
            build_idx = Some(ran.record.idx);
        } else {
            // The optional registry recipe failed. Its private source copy and
            // outputs are never mounted in the ordinary fallback. Only the
            // independent ordinary build may decide the verdict.
            ran.record.counts = false;
            project_dir = ordinary_project_dir.clone();
            registry_plan = None;
            if let Some(request) = registry {
                request.active.store(false, Ordering::Release);
            }
        }
        rec.announce(&ran.record).await;
        rec.last_head = ran.head;
        rec.record(ran.record);
    }
    let registry_selected = registry_plan.is_some();
    let native = matches!(&subject, Subject::Source(_));
    // 1b. Dependencies, at the manifest's revisions: the environment's own build of a package when
    // it has the same revision, otherwise fetched with network access (git hosts only, by
    // NetworkPolicy in production) and built from source by Lake in the next step. No build cache
    // is fetched: the kernels may load only modules QED built (docs/decisions/0005). An
    // environment package is linked read-only. Lake writes trace files next to a package's compiled
    // modules when they are missing, so an environment must be complete (`lake build --no-build`
    // succeeds in it); otherwise the build faults on the read-only file system. Mirroring the build
    // tree as links instead costs a 4 KiB block per link (500 MB for Mathlib, measured).
    let deps = if rec.decided() || registry_selected {
        Vec::new()
    } else {
        match manifest_packages(&project_dir) {
            Ok(deps) => deps,
            Err(why) => {
                rec.trusted(
                    "fetch:dependencies",
                    StepKind::Fetch,
                    vec!["qed-verify".into(), "dependencies".into()],
                    |_| (StepVerdict::Fault, why, BTreeMap::new()),
                )
                .await;
                Vec::new()
            }
        }
    };
    // A package of the environment at another revision would be built under the environment's
    // module roots, which a run may not use; say so before anything is fetched or built.
    let replaced = replaced_packages(&deps, &ctx.env.packages);
    if !replaced.is_empty() {
        let why = format!(
            "the project pins {}; a run cannot replace a package the environment provides. \
             Pin the environment's revision, or submit the project to an environment that has it",
            replaced.join(", ")
        );
        rec.trusted(
            "fetch:dependencies",
            StepKind::Fetch,
            vec!["qed-verify".into(), "dependencies".into()],
            |_| (StepVerdict::Fault, why, BTreeMap::new()),
        )
        .await;
    }
    let gitconfig = wtmp.join("gitconfig");
    let provided: Vec<(String, PathBuf)> = deps
        .iter()
        .filter(|d| d.subdirectory.is_none() && ctx.env.packages.get(&d.name) == Some(&d.rev))
        .filter_map(|d| {
            ctx.env
                .packages_dir
                .as_ref()
                .map(|p| (d.name.clone(), p.join(&d.name)))
        })
        .filter(|(_, p)| p.is_dir())
        .collect();
    if !deps.is_empty() && !rec.decided() {
        // The packages belong to other users; git must accept them. Only the sandbox reads this.
        std::fs::write(&gitconfig, "[safe]\n\tdirectory = *\n")?;
        let mut argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            "set -e; mkdir -p .lake/packages; for l in \"$@\"; do ln -sfn \"${l#*=}\" \".lake/packages/${l%%=*}\"; done; \
             lake env true"
                .into(),
            "fetch-dependencies".into(),
        ];
        argv.extend(provided.iter().map(|(n, p)| format!("{n}={}", p.display())));
        let mut c = ctx.base_cmd(argv, &project_dir);
        c.env = ctx.lean_env(&ctx.env.lean_path(&[], &[]));
        c.env
            .push(("GIT_CONFIG_GLOBAL".into(), gitconfig.display().to_string()));
        c.env.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
        fetch_network_env(&mut c, &wtmp)?;
        c.network = true;
        c.rw.push(project_dir.clone());
        c.ro.push(wtmp.clone());
        if let Some(p) = &ctx.env.packages_dir {
            c.ro.push(p.clone());
        }
        let mut outputs = BTreeMap::new();
        outputs.insert(
            "packages".into(),
            json!(
                deps.iter()
                    .map(|d| json!({"name": d.name, "rev": d.rev, "url": d.url}))
                    .collect::<Vec<_>>()
            ),
        );
        outputs.insert(
            "from_environment".into(),
            json!(provided.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>()),
        );
        let (o, idx) = rec
            .exec(
                "fetch:dependencies",
                StepKind::Fetch,
                c,
                true,
                |o, head, work| match o.exit_code {
                    Some(0) => (StepVerdict::Ok, String::new()),
                    _ => (
                        StepVerdict::Fault,
                        format!(
                            "the dependencies could not be fetched: {}",
                            first_error(head, work)
                        ),
                    ),
                },
                outputs,
            )
            .await;
        // The fetch step ran the packages' lakefiles with write access to the project's directory.
        let subdirs: BTreeMap<_, _> = deps
            .iter()
            .filter_map(|d| d.subdirectory.as_ref().map(|p| (d.name.clone(), p.clone())))
            .collect();
        if o.ok()
            && let Err(refused) =
                libraries::refuse_compiled_dependencies(&project_dir, &provided, &subdirs)
        {
            record_refused(&mut rec.steps[idx as usize], refused);
        }
    }
    // A package the environment provides is read from the environment's own directory, never
    // through the run's tree, which the fetch step could change. Every other package is the
    // run's own, and is checked like the project (`libraries::run_modules`).
    let lib_of = |p: &Path| p.join(".lake/build/lib/lean");
    let env_libs: Vec<PathBuf> = provided.iter().map(|(_, p)| lib_of(p)).collect();
    let run_libs: Vec<PathBuf> = match &registry_plan {
        Some(prepared) => prepared.dependency_libs(&ctx.work),
        None => deps
            .iter()
            .filter(|d| !provided.iter().any(|(n, _)| n == &d.name))
            .map(|d| lib_of(&d.checkout_project(&project_dir)))
            .collect(),
    };
    if build_idx.is_none() && rec.decided() {
        rec.skip(
            "build:project",
            StepKind::Build,
            true,
            "an earlier step decided the run",
        )
        .await;
    } else if build_idx.is_none() {
        let mut c = ctx.base_cmd(
            vec![
                ctx.env.toolchain_dir.join("bin/lake").display().to_string(),
                "build".into(),
            ],
            &project_dir,
        );
        c.env = ctx.lean_env(&ctx.env.lean_path(&[], &[]));
        if !deps.is_empty() {
            c.env
                .push(("GIT_CONFIG_GLOBAL".into(), gitconfig.display().to_string()));
            c.ro.push(wtmp.clone());
            if let Some(p) = &ctx.env.packages_dir {
                c.ro.push(p.clone());
            }
        }
        if native {
            c.ro.push(project_dir.clone());
            c.rw.push(project_dir.join(".lake"));
            // The exporter will create this same directory later. Preparing it early allows
            // the Kubernetes executor to include its directory metadata in the build's copy.
            // If preparation fails, the ordinary export step still creates its own directory.
            c.prestage_source_export_dirs = std::fs::create_dir(w.join("exports/describe")).is_ok();
        } else {
            c.rw.push(project_dir.clone());
        }
        let compared = c.clone();
        let (_, idx) = rec
            .exec(
                "build:project",
                StepKind::Build,
                c,
                true,
                |o, head, work| classify_build("the project does not build", native, o, head, work),
                BTreeMap::new(),
            )
            .await;
        build_idx = Some(idx);
        // The modules the configurations compare, which are often not among the lakefile's
        // default targets. `+Module` is Lake's syntax for one module.
        if !configs.is_empty() {
            let mut targets: Vec<String> = configs
                .iter()
                .flat_map(|(_, c, _)| [c.challenge_module.clone(), c.solution_module.clone()])
                .collect();
            targets.sort();
            targets.dedup();
            if rec.decided() {
                rec.skip(
                    "build:compared",
                    StepKind::Build,
                    true,
                    "an earlier step decided the run",
                )
                .await;
            } else {
                let mut c = compared;
                c.argv.truncate(2);
                c.argv.extend(targets.iter().map(|m| format!("+{m}")));
                rec.exec(
                    "build:compared",
                    StepKind::Build,
                    c,
                    true,
                    |o, head, work| {
                        classify_build(
                            "the modules the comparator configurations name do not build",
                            false,
                            o,
                            head,
                            work,
                        )
                    },
                    BTreeMap::from([("modules".to_string(), json!(targets))]),
                )
                .await;
            }
        }
    }
    // 3. Export every module the build produced, and describe them for display.
    let build_lib = project_dir.join(".lake/build/lib/lean");
    let env_libs: Vec<PathBuf> = env_libs.into_iter().filter(|p| p.is_dir()).collect();
    let env_roots = ctx.env.module_roots(&env_libs)?;
    let rules = Rules {
        module_kernels: reads_modules(ctx.env),
        single_part: ctx
            .env
            .kernels
            .iter()
            .any(|k| k.counts && k.input == KernelInput::Module),
        env_roots: &env_roots,
    };
    let mut modules = Vec::new();
    let mut challenges = Vec::new();
    let mut built: std::collections::BTreeSet<String> = Default::default();
    let mut packages = Vec::new();
    let mut replay = Vec::new();
    let mut libs = vec![build_lib.clone()];
    if !rec.decided() {
        let library_root = if registry_plan.is_some() {
            &ctx.work
        } else {
            &project_dir
        };
        match libraries::run_modules(library_root, &build_lib, &run_libs, &rules) {
            Ok(m) => {
                built = m.own.iter().cloned().collect();
                // A challenge module declares the same names as its solution, so the two cannot
                // be imported together: it is exported on its own for its comparison, and its
                // statements (closed by `sorry`) are never listed.
                (challenges, modules) = m
                    .own
                    .into_iter()
                    .partition(|o| configs.iter().any(|(_, c, _)| &c.challenge_module == o));
                packages = m.packages;
                replay = m.replay;
                libs.extend(m.libs);
            }
            Err(why) => {
                if let Some(i) = build_idx {
                    let s = &mut rec.steps[i as usize];
                    s.verdict = StepVerdict::Fault;
                    s.reason = why;
                }
            }
        }
    }
    let export = w.join("exports/project.ndjson");
    let lp = ctx.env.lean_path(&env_libs, &libs);
    // 2b. The module check, before anything reads a module the build wrote.
    if !challenges.is_empty() {
        // Validate challenge modules separately. A fresh replay root cannot import the
        // unchecked challenge statements alongside the solutions that declare those names.
        challenges.sort();
        check_modules(&mut rec, ctx, &challenges, &lp, ModuleCheck::Challenges).await?;
    }
    let solution_modules: Vec<_> = replay
        .iter()
        .filter(|module| challenges.binary_search(module).is_err())
        .cloned()
        .collect();
    let root = if registry_plan.is_some() {
        let (step, root) = check_modules_at(
            &rec,
            ctx,
            rec.next_idx(),
            rec.decided(),
            &solution_modules,
            &lp,
            ModuleCheck::Replay,
            true,
        )
        .await?;
        if let Some(step) = step {
            rec.record(step);
        }
        root
    } else {
        check_modules(&mut rec, ctx, &solution_modules, &lp, ModuleCheck::Replay).await?
    };
    // The export step also names the project's own declarations, with their positions,
    // docstrings and binders (`--describe-out`); it runs no code the modules registered. The
    // fetched packages' modules are exported and described too: their constants are the run's,
    // and the statement text never hides one of their instances (`pretty::Printer::run_meaning`).
    let described_dir = w.join("exports/describe");
    let describe = described_dir.join("project.jsonl");
    if rec.decided() {
        rec.skip(
            "export:project",
            StepKind::Export,
            true,
            "an earlier step decided the run",
        )
        .await;
    } else if modules.is_empty() {
        rec.trusted("export:project", StepKind::Export, vec![], |_| {
            (
                StepVerdict::Fault,
                "the build produced no module".into(),
                BTreeMap::new(),
            )
        })
        .await;
    } else {
        mkdir(&described_dir)?;
        let mut argv = vec![
            ctx.env.exporter.display().to_string(),
            "--describe-out".into(),
            describe.display().to_string(),
        ];
        argv.extend(modules.iter().cloned());
        argv.extend(packages.iter().cloned());
        let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
        c.env = ctx.lean_env(&lp);
        c.ro.push(project_dir.clone());
        if registry_plan.is_some() {
            c.ro.extend(run_libs.iter().cloned());
        }
        c.rw.push(described_dir.clone());
        c.stdout_to = Some(export.clone());
        rec.exec(
            "export:project",
            StepKind::Export,
            c,
            true,
            classify_export,
            BTreeMap::new(),
        )
        .await;
    }
    // 4. Analysis.
    let mut listed: Vec<Listed> = Vec::new();
    let mut module_graph = None;
    let mut declared_axioms: Vec<String> = Vec::new();
    let mut exports = Vec::new();
    let mut reference_constants = 0;
    if rec.decided() {
        rec.skip(
            "analyze",
            StepKind::Analyze,
            true,
            "an earlier step decided the run",
        )
        .await;
    } else {
        let turn = export_reads().await;
        let pe = read_export(&export, ctx.limits, &turn);
        let keep = match &pe {
            Ok(e) => keep_export(ctx, &export, e.bytes, &turn).await,
            Err(_) => false,
        };
        let described = analysis::read_described(&describe);
        let reference = ctx.reference;
        let mut l2 = Vec::new();
        let mut g2 = None;
        let mut ex = Vec::new();
        let mut rc = 0;
        let mut ax = Vec::new();
        rec.trusted("analyze", StepKind::Analyze, vec!["qed-verify".into(), "analyze".into(), "project.ndjson".into()], |log| {
            let mut out = BTreeMap::new();
            let pe = match pe {
                Ok(e) => e,
                Err(e) => return (StepVerdict::Fault, e, out),
            };
            ex.push(export_ref("project", &pe, keep));
            out.insert("project_export_sha256".into(), json!(pe.sha256));
            match analysis::check_core(&pe, reference) {
                Ok(n) => rc = n,
                Err(Finding::Rejected(m)) | Err(Finding::Fault(m)) => return (StepVerdict::Rejected, m, out),
            }
            ax = pe.consts.iter().filter(|c| c.kind == Kind::Axiom).map(|c| c.name.clone()).collect();
            let listed = described.and_then(|d| {
                let l = analysis::list(&pe, &d, &modules, &packages, course)?;
                if course {
                    g2 = Some(analysis::module_graph(&pe, &d, &modules));
                }
                Ok(l)
            });
            l2 = match listed {
                Ok(l) => l,
                Err(e) => return (StepVerdict::Fault, e, out),
            };
            let summary = analysis::summary(&l2);
            log.extend_from_slice(
                format!("project export {} ({} bytes, {} declarations)\n{rc} constants identical to the toolchain's own\nlisted {}: {:?}\n", pe.sha256, pe.bytes, pe.consts.len(), l2.len(), summary).as_bytes(),
            );
            for (k, v) in summary {
                out.insert(format!("count:{k}"), json!(v));
            }
            (StepVerdict::Ok, String::new(), out)
        })
        .await;
        listed = l2;
        module_graph = g2;
        exports = ex;
        reference_constants = rc;
        declared_axioms = ax;
    }
    // Export the disjoint comparator environments before replay. A challenge may occur in
    // several configurations; each kernel needs to check its compiled module only once.
    let comparisons_to_run: Vec<_> = configs
        .iter()
        .enumerate()
        .map(|(index, (rel, cfg, sha))| CompareInputs {
            index,
            rel,
            cfg,
            config_sha256: sha,
            built: &built,
            lean_path: &lp,
            project_dir: &project_dir,
        })
        .collect();
    let mut compared = ComparisonExports::default();
    for x in &comparisons_to_run {
        export_comparison(&mut rec, ctx, x, &mut compared).await?;
    }
    let replayed = kernels(
        &rec,
        ctx,
        rec.next_idx(),
        Kernels::All,
        rec.decided(),
        Some(&export),
        &replay,
        root.as_deref(),
        &compared,
        &lp,
        &w.join("scratch"),
        &declared_axioms,
    )
    .await;
    rec.record_all(replayed)?;
    let requested: std::collections::BTreeSet<_> = configs
        .iter()
        .flat_map(|(_, cfg, _)| cfg.theorem_names.iter().map(String::as_str))
        .collect();
    let project_statements: BTreeMap<_, _> = listed
        .iter()
        .filter(|d| requested.contains(d.hashes.name.as_str()))
        .map(|d| {
            (
                d.hashes.name.as_str(),
                (d.module.as_str(), d.hashes.statement_sha256.as_str()),
            )
        })
        .collect();
    let mut comparisons = Vec::new();
    for x in comparisons_to_run {
        let (cmp, refs) = compare_config(&mut rec, ctx, x, &project_statements).await?;
        exports.extend(refs);
        comparisons.push(cmp);
    }
    // An independent package artifact eligibility finding does not change the
    // ordinary proof verdict. Only a passing captured package can be admitted.
    let registry_package = if let (Some(prepared), Some(root)) = (
        registry_plan.as_ref().filter(|p| {
            p.dependencies.len() <= crate::import_observation::MAX_PACKAGE_DEPENDENCIES
        }),
        root.as_deref(),
    ) {
        if rec.decided() {
            None
        } else {
            let result = async {
                if !prepared.dependencies.is_empty() {
                    let request = registry.ok_or_else(|| {
                        anyhow::anyhow!("registry dependency capture lost its resolver")
                    })?;
                    prepared
                        .confirm_capture(request.resolver, request.profile)
                        .await?;
                }
                let selected = prepared.selected_packages.iter().collect::<Vec<_>>();
                registry_capture::capture(
                    &mut rec,
                    ctx,
                    prepared.spec(ctx, &selected),
                    &prepared.plan,
                    &project_dir,
                    &modules,
                    &solution_modules,
                    &prepared.dependencies,
                    root,
                    &export,
                )
                .await
            }
            .await;
            let status = rec
                .trusted_at_counted(
                    rec.next_idx(),
                    registry_capture::CAPTURE_STEP,
                    StepKind::Analyze,
                    vec!["qed-verify".into(), "capture-registry-package".into()],
                    false,
                    |_| match &result {
                        Ok(capture) => (
                            StepVerdict::Ok,
                            String::new(),
                            BTreeMap::from([
                                (
                                    "package_manifest_sha256".into(),
                                    json!(capture.assembled.manifest_sha256),
                                ),
                                ("coverage_sha256".into(), json!(capture.coverage.sha256)),
                                ("coverage_bytes".into(), json!(capture.coverage.bytes)),
                                (
                                    "lake_transport_sha256".into(),
                                    json!(capture.transport_sha256),
                                ),
                            ]),
                        ),
                        // A refusal by the capture policy names it; the ledger does not
                        // schedule the same capture again under it (`qed_core::refusal`).
                        Err(error) => (
                            StepVerdict::Fault,
                            format!("registry package is not eligible: {error:#}"),
                            registry_capture::fault_outputs(error),
                        ),
                    },
                )
                .await;
            rec.record(status);
            result.ok()
        }
    } else {
        None
    };
    // 7. Seal.
    let hashes: Vec<DeclarationHashes> = listed.iter().map(|d| d.hashes.clone()).collect();
    let dsha = declarations_sha256(&hashes)?;
    let dcount = hashes.len() as u64;
    rec.send_amended().await;
    rec.trusted(
        "seal",
        StepKind::Seal,
        vec!["qed-verify".into(), "seal".into()],
        |log| {
            log.extend_from_slice(
                format!("declarations_sha256 {dsha} ({dcount} listed)\n").as_bytes(),
            );
            (
                StepVerdict::Ok,
                String::new(),
                BTreeMap::from([("declarations_sha256".to_string(), json!(dsha))]),
            )
        },
    )
    .await;
    let steps = rec.steps;
    let result = RunResult::of_steps(&steps);
    let mut axioms: Vec<String> = hashes
        .iter()
        .flat_map(|d| d.axioms.iter().cloned())
        .collect();
    axioms.sort();
    axioms.dedup();
    let conditional = axioms
        .iter()
        .any(|a| !crate::export::STANDARD_AXIOMS.contains(&a.as_str()));
    let lean_githash = exports_githash(w);
    let attestation = Attestation {
        schema: SCHEMA.into(),
        research_dependency: None,
        // QED no longer replays library images (ADR 0058): a run names no replay set.
        library_replay: None,
        subject,
        environment: ctx.environment_record(&lean_githash),
        evidence: Evidence {
            exports,
            declarations: DeclarationsDigest {
                count: dcount,
                sha256: dsha,
            },
            reference_constants,
            reference_sha256: ctx.reference_sha256.clone(),
        },
        claim: Claim {
            result,
            reason: reason_of(&steps),
            polarity: None,
            theorem: None,
            target: None,
            axioms,
            conditional,
            kernels: kernel_verdicts(&steps),
            comparisons,
        },
        steps,
        run: ctx.run_info(&started),
        export_check: None,
        attestation_sha256: String::new(),
    }
    .seal()?;
    Ok(RunOutput {
        attestation,
        dependency_record: None,
        registry_package,
        declarations: listed,
        pair: None,
        ancestry,
        module_graph,
    })
}

/// Whether a step's process ended abnormally: by a signal, or with an exit status of 128 or more.
/// Bubblewrap and container runtimes, gVisor's included, report a process killed by signal N as
/// exit status 128 + N (137 for SIGKILL, 139 for SIGSEGV) with no signal; only an unsandboxed run
/// reports the signal itself. Lean also ends with 134 when it aborts (a stack overflow, or a panic
/// under `LEAN_ABORT_ON_PANIC`). Such a status cannot be told apart from a kill, so it is no verdict
/// on the file. A file can end its own build that way too; that only turns its own failure into a
/// fault.
fn killed(o: &Outcome) -> bool {
    o.signal.is_some() || o.exit_code.is_some_and(|c| !(0..128).contains(&c))
}

/// How an abnormal step ended, for its reason. An exit status is reported as it is, with the signal
/// a runtime would encode in it: QED cannot tell a real signal from a file that chose the status.
fn ended(o: &Outcome) -> String {
    match (o.signal, o.exit_code) {
        (Some(s), _) => format!("signal {s}"),
        (None, Some(c)) if c > 128 && c < 160 => {
            format!("exit status {c} (128 + signal {})", c - 128)
        }
        (None, Some(c)) => format!("exit status {c}"),
        (None, None) => "no exit status".into(),
    }
}

/// The first 256 KiB of a step's output and, when the output is longer, the last 256 KiB of its log
/// from the first complete line, so a diagnostic printed at either end is read. The capture starts
/// with the `$ command` header of `header` bytes, which `head` does not hold and which is never
/// read as a diagnostic.
fn head_and_tail(head: &[u8], recent: &[u8], total: u64, header: usize) -> Vec<u8> {
    if total.saturating_sub(header as u64) <= head.len() as u64 {
        return head.to_vec();
    }
    let tail = if total > recent.len() as u64 {
        // The cut can fall in the middle of a line.
        recent
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(&[][..], |newline| &recent[newline + 1..])
    } else {
        &recent[header.min(recent.len())..]
    };
    let mut out = Vec::with_capacity(head.len() + 1 + tail.len());
    out.extend_from_slice(head);
    out.push(b'\n');
    out.extend_from_slice(tail);
    out
}

/// The first status of 128 or more that Lake logged for a `lean` it ran ("Lean exited with code
/// 139"). Lake reports a child killed by signal N as 128 + N.
fn lean_child_ended_abnormally(log: &[u8]) -> Option<u32> {
    const MARK: &str = "Lean exited with code ";
    String::from_utf8_lossy(log).lines().find_map(|line| {
        let rest = &line[line.find(MARK)? + MARK.len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u32>().ok().filter(|c| *c >= 128)
    })
}

/// Seal the module that a solution build ended with exit 0 left at `src`, or say what its absence
/// means for the step.
///
/// What is there but cannot be used (a link, a FIFO, a directory, a file with more than one name,
/// one over the limit) is the file's rejection: its own code runs in the build and can make each of
/// these. Nothing there is a fault. An executor that lost the step's outputs leaves nothing, and so
/// does a file that ends its own compiler early with exit 0 (`#eval IO.Process.exit 0`,
/// `n21_exits_0_early`). Neither is a verdict on the proof, and a fault is retried and never becomes
/// a pass, so the file gains nothing from it. A copy QED itself cannot make is a fault too.
fn seal_module(outcome: &Outcome, src: &Path, dst: &Path) -> Result<String, (StepVerdict, String)> {
    let unusable = |why: String| {
        (
            StepVerdict::Rejected,
            format!("the compiled module cannot be used: {why}"),
        )
    };
    match local::seal_file(src, dst, 2 << 30) {
        Ok(sha) => Ok(sha),
        // The Kubernetes executor lists a FIFO, socket or device the step left and never makes it.
        Err(local::SealError::Missing(path)) if outcome.special_files.iter().any(|p| p == src) => {
            Err(unusable(format!("{path} is not a regular file")))
        }
        Err(local::SealError::Missing(_)) => Err((
            StepVerdict::Fault,
            "the compiler reported success, but its module was not found; this is no verdict on \
             the proof"
                .into(),
        )),
        Err(local::SealError::Unusable(why)) => Err(unusable(why)),
        Err(e @ local::SealError::Copy(_)) => Err((
            StepVerdict::Fault,
            format!("the compiled module could not be sealed: {e}"),
        )),
    }
}

/// The solution build's verdict. Lean rejecting the file is the proof's failure. A compiler that
/// ended by a signal or with a status of 128 or more gave no verdict on the proof: that is a fault
/// of the run, retried like any fault.
fn classify_solution_build(o: &Outcome, head: &[u8], work: &Path) -> (StepVerdict, String) {
    match (o.exit_code, o.signal) {
        (Some(0), _) => (StepVerdict::Ok, String::new()),
        _ if killed(o) => (
            StepVerdict::Fault,
            format!(
                "the compiler ended with {}, which is no verdict on the proof",
                ended(o)
            ),
        ),
        (Some(_), None) => (
            StepVerdict::Rejected,
            format!("the proof does not compile: {}", first_error(head, work)),
        ),
        _ => (
            StepVerdict::Fault,
            "the compiler ended without an exit status".into(),
        ),
    }
}

/// A fetch step whose tree the input scan did not admit faults. A tree the scan refused by the input
/// policy is a refusal (`qed_core::refusal`): the step names the policy, so neither the job's
/// retries nor a sweep runs the same inputs again under it. A scan that could not decide is an
/// ordinary fault.
fn record_refused(step: &mut StepRecord, refused: libraries::Refused) {
    match refused.policy() {
        Some(policy) => qed_core::refusal::refuse(step, policy, refused.reason().to_owned()),
        None => {
            step.verdict = StepVerdict::Fault;
            step.reason = refused.reason().to_owned();
            step.outputs.remove(qed_core::refusal::OUTPUT);
        }
    }
}

/// A `lake build`'s verdict: a build that fails is the project's rejection; one that wrote into the
/// environment's read-only packages, or that ended or saw a `lean` end with a signal or a status of
/// 128 or more, is a fault.
fn classify_build(
    what: &str,
    native: bool,
    o: &Outcome,
    head: &[u8],
    work: &Path,
) -> (StepVerdict, String) {
    let child = lean_child_ended_abnormally(head);
    match (o.exit_code, o.signal) {
        (Some(0), _) => (StepVerdict::Ok, String::new()),
        _ if killed(o) => (
            StepVerdict::Fault,
            format!("the build ended with {}, which is no verdict on the project", ended(o)),
        ),
        // Lake ends with 1 when a `lean` it ran ended abnormally, and logs that `lean`'s status.
        // A project can print this text too; that only turns its own failure into a fault.
        (Some(_), None) if child.is_some() => (
            StepVerdict::Fault,
            format!(
                "a Lean process of the build ended with exit status {}, which is no verdict on the project",
                child.unwrap_or_default()
            ),
        ),
        // Writing into the environment's read-only packages is QED's fault, never the project's.
        // A project can print this text too; that only turns its failure into a fault, which is
        // no verdict.
        (Some(_), None) if !native && String::from_utf8_lossy(head).contains("read-only file system") => (
            StepVerdict::Fault,
            "the build tried to write into the environment's packages; the environment is not complete".into(),
        ),
        (Some(_), None) => (
            StepVerdict::Rejected,
            format!("{what}: {}", first_error(head, work)),
        ),
        _ => (
            StepVerdict::Fault,
            "the build ended without an exit status".into(),
        ),
    }
}

/// One comparator configuration of a project run, and what it needs from the run.
struct CompareInputs<'a> {
    index: usize,
    rel: &'a str,
    cfg: &'a ComparatorConfig,
    config_sha256: &'a str,
    /// Every module of the project's build, challenge modules included.
    built: &'a std::collections::BTreeSet<String>,
    lean_path: &'a str,
    project_dir: &'a Path,
}

impl CompareInputs<'_> {
    fn module_key(&self, role: &str) -> String {
        let module = if role == "challenge" {
            &self.cfg.challenge_module
        } else {
            &self.cfg.solution_module
        };
        qed_core::sha256_hex(module.as_bytes())
    }

    fn export(&self, work: &Path, role: &str) -> PathBuf {
        work.join(format!("exports/compared-{}.ndjson", self.module_key(role)))
    }

    fn describe_dir(&self, work: &Path, role: &str) -> PathBuf {
        work.join(format!(
            "exports/describe/compared-{}",
            self.module_key(role)
        ))
    }
}

async fn export_comparison(
    rec: &mut Recorder<'_>,
    ctx: &Context<'_>,
    x: &CompareInputs<'_>,
    compared: &mut ComparisonExports,
) -> anyhow::Result<()> {
    let w = &ctx.work;
    let rel = x.rel;
    let mut prims: Vec<String> = Vec::new();
    for p in COMPARATOR_PRIMITIVES {
        prims.extend(["--also".to_string(), p.to_string()]);
    }
    for (role, module, cache) in [
        (
            "challenge",
            &x.cfg.challenge_module,
            &mut compared.challenges,
        ),
        ("solution", &x.cfg.solution_module, &mut compared.solutions),
    ] {
        if cache.insert(module.clone(), x.export(w, role)).is_some() {
            continue;
        }
        let name = format!("export:{role}:{rel}");
        if rec.decided() {
            rec.skip(
                &name,
                StepKind::Export,
                true,
                "an earlier step decided the run",
            )
            .await;
            continue;
        }
        if !x.built.contains(module) {
            let why = format!(
                "{rel} names the {role} module {module}, and the build produced no module of that name"
            );
            rec.trusted(&name, StepKind::Export, vec![], |_| {
                (StepVerdict::Fault, why, BTreeMap::new())
            })
            .await;
            continue;
        }
        let dir = x.describe_dir(w, role);
        mkdir(&dir)?;
        let mut argv = vec![
            ctx.env.exporter.display().to_string(),
            "--describe-out".into(),
            dir.join("names.jsonl").display().to_string(),
        ];
        argv.extend(prims.iter().cloned());
        argv.push(module.clone());
        let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
        c.env = ctx.lean_env(x.lean_path);
        c.ro.push(x.project_dir.to_path_buf());
        c.rw.push(dir);
        c.stdout_to = Some(x.export(w, role));
        rec.exec(
            &name,
            StepKind::Export,
            c,
            true,
            classify_export,
            BTreeMap::from([("config".to_string(), json!(rel))]),
        )
        .await;
    }
    Ok(())
}

/// Bind each named theorem to its module and compare the exports the kernels checked.
async fn compare_config(
    rec: &mut Recorder<'_>,
    ctx: &Context<'_>,
    x: CompareInputs<'_>,
    project_statements: &BTreeMap<&str, (&str, &str)>,
) -> anyhow::Result<(Comparison, Vec<ExportRef>)> {
    let w = &ctx.work;
    let rel = x.rel;
    let skipped = |why: &str| -> Vec<ComparedTheorem> {
        x.cfg
            .theorem_names
            .iter()
            .map(|n| ComparedTheorem {
                name: n.clone(),
                verdict: StepVerdict::Skipped,
                reason: why.to_string(),
                statement_sha256: None,
            })
            .collect()
    };
    let mut cmp = Comparison {
        config: rel.to_string(),
        config_sha256: x.config_sha256.to_string(),
        challenge_module: x.cfg.challenge_module.clone(),
        solution_module: x.cfg.solution_module.clone(),
        verdict: StepVerdict::Skipped,
        theorems: Vec::new(),
    };
    let mut refs = Vec::new();
    let check = format!("analyze:{rel}");
    if rec.decided() {
        let why = "an earlier step decided the run";
        rec.skip(&check, StepKind::Analyze, true, why).await;
        cmp.theorems = skipped(why);
        return Ok((cmp, refs));
    }
    let exports = export_reads().await;
    let ce = read_export(&x.export(w, "challenge"), ctx.limits, &exports);
    let se = read_export(&x.export(w, "solution"), ctx.limits, &exports);
    for (role, e) in [("challenge", &ce), ("solution", &se)] {
        if let Ok(e) = e {
            let keep = keep_export(ctx, &x.export(w, role), e.bytes, &exports).await;
            refs.push(export_ref(&format!("{role}:{rel}"), e, keep));
        }
    }
    let owners = |role: &str, module: &str| -> Result<std::collections::BTreeSet<String>, String> {
        Ok(
            analysis::read_described(&x.describe_dir(w, role).join("names.jsonl"))?
                .into_iter()
                .filter(|d| d.module == module)
                .filter_map(|d| d.name())
                .collect(),
        )
    };
    let owned = owners("challenge", &x.cfg.challenge_module)
        .and_then(|c| owners("solution", &x.cfg.solution_module).map(|s| (c, s)));
    let mut theorems = Vec::new();
    let verdict = rec
        .trusted(
            &check,
            StepKind::Analyze,
            vec!["qed-verify".into(), "compare".into(), rel.to_string()],
            |log| {
                let mut out = BTreeMap::new();
                let (ce, se) = match (ce, se) {
                    (Ok(c), Ok(s)) => (c, s),
                    (Err(e), _) => return (StepVerdict::Fault, format!("challenge: {e}"), out),
                    (_, Err(e)) => return (StepVerdict::Fault, format!("solution: {e}"), out),
                };
                let (challenge_names, solution_names) = match owned {
                    Ok(names) => names,
                    Err(reason) => return (StepVerdict::Fault, reason, out),
                };
                let mut first_rejected = None;
                let mut first_fault = None;
                for (name, r) in analysis::compare_names(
                    &ce,
                    &se,
                    &x.cfg.theorem_names,
                    ctx.reference,
                    &challenge_names,
                    &solution_names,
                ) {
                    let r = r.and_then(|v| {
                        let listed = project_statements.get(name.as_str()).copied();
                        if listed == Some((x.cfg.solution_module.as_str(), v.statement_sha256.as_str())) {
                            Ok(v)
                        } else {
                            Err(Finding::Fault(format!("the project export does not list the same statement for {name} in {}", x.cfg.solution_module)))
                        }
                    });
                    let (verdict, reason, statement) = match r {
                        Ok(v) => (StepVerdict::Ok, String::new(), Some(v.statement_sha256)),
                        Err(Finding::Rejected(m)) => (StepVerdict::Rejected, m, None),
                        Err(Finding::Fault(m)) => (StepVerdict::Fault, m, None),
                    };
                    log.extend_from_slice(
                        format!(
                            "{name}: {}{}\n",
                            verdict.as_str(),
                            if reason.is_empty() {
                                String::new()
                            } else {
                                format!(" ({reason})")
                            }
                        )
                        .as_bytes(),
                    );
                    match verdict {
                        StepVerdict::Rejected if first_rejected.is_none() => {
                            first_rejected = Some(format!("{name}: {reason}"))
                        }
                        StepVerdict::Fault if first_fault.is_none() => {
                            first_fault = Some(format!("{name}: {reason}"))
                        }
                        _ => {}
                    }
                    theorems.push(ComparedTheorem {
                        name,
                        verdict,
                        reason,
                        statement_sha256: statement,
                    });
                }
                let matched = theorems
                    .iter()
                    .filter(|t| t.verdict == StepVerdict::Ok)
                    .count();
                out.insert("config".into(), json!(rel));
                out.insert("theorems".into(), json!(theorems.len()));
                out.insert("matched".into(), json!(matched));
                match (first_rejected, first_fault) {
                    (Some(r), _) => (
                        StepVerdict::Rejected,
                        format!(
                            "{rel}: the solution does not prove what the challenge states: {r}"
                        ),
                        out,
                    ),
                    (None, Some(f)) => (
                        StepVerdict::Fault,
                        format!("{rel}: the comparison reached no verdict: {f}"),
                        out,
                    ),
                    (None, None) => (StepVerdict::Ok, String::new(), out),
                }
            },
        )
        .await;
    if theorems.is_empty()
        && let Some(step) = rec.steps.last()
    {
        theorems = skipped(&step.reason);
        for theorem in &mut theorems {
            theorem.verdict = verdict;
        }
    }
    cmp.verdict = verdict;
    cmp.theorems = theorems;
    drop(exports);
    // `lake comparator` on the same two exports, as the pair pipeline runs it.
    if let Some(lc) = &ctx.env.comparator {
        let name = format!("compare:comparator:{rel}");
        if rec.decided() {
            rec.skip(
                &name,
                StepKind::Compare,
                lc.counts,
                "an earlier step decided the run",
            )
            .await;
        } else {
            let dir = w.join(format!("comparator/{}", x.index));
            mkdir(&dir)?;
            let config = dir.join("comparator.json");
            std::fs::write(
                &config,
                serde_json::to_vec_pretty(&json!({
                    "challenge_module": x.cfg.challenge_module, "solution_module": x.cfg.solution_module,
                    "theorem_names": x.cfg.theorem_names, "definition_names": x.cfg.definition_names,
                    "permitted_axioms": STANDARD_AXIOMS}))?,
            )?;
            let ch_export = x.export(w, "challenge");
            let sol_export = x.export(w, "solution");
            let argv = vec![
                lc.lake.display().to_string(),
                "comparator".into(),
                "--challenge-from-export".into(),
                ch_export.display().to_string(),
                "--solution-from-export".into(),
                sol_export.display().to_string(),
                "--config".into(),
                config.display().to_string(),
                "--inadvisably-no-sandbox".into(),
            ];
            let tmp = dir.join("tmp");
            mkdir(&tmp)?;
            let mut c = ctx.base_cmd(argv, &dir);
            c.env = vec![
                (
                    "PATH".into(),
                    format!("{}/bin:/usr/bin:/bin", lc.toolchain_dir.display()),
                ),
                ("LEAN_ABORT_ON_PANIC".into(), "1".into()),
                ("LANG".into(), "C.UTF-8".into()),
                ("TMPDIR".into(), tmp.display().to_string()),
            ];
            c.ro.extend([w.join("exports"), dir.clone()]);
            // Nothing reads the comparator's temporary files afterwards.
            c.scratch.push(tmp);
            c.memory = comparator_memory_hint(lc.counts, &ch_export, &sol_export);
            let mut outputs = BTreeMap::new();
            outputs.insert("from".into(), json!(lc.from));
            outputs.insert("note".into(), json!(lc.note));
            outputs.insert("config".into(), json!(rel));
            rec.exec(
                &name,
                StepKind::Compare,
                c,
                lc.counts,
                classify_comparator,
                outputs,
            )
            .await;
        }
    }
    Ok((cmp, refs))
}

/// The project's directory `path` inside `checkout`, when it is a directory of the checkout: every
/// part a real directory, none a link. The checkout is untrusted, so a part that is a link (to
/// `/etc`, to `..`) is refused rather than followed. An error is the fault's reason.
fn project_directory(checkout: &Path, path: &str) -> Result<PathBuf, String> {
    let path = crate::spec::project_path(path).map_err(|e| e.to_string())?;
    let mut dir = checkout.to_path_buf();
    for part in path.split('/') {
        dir.push(part);
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    "{path} is not a directory of the repository: {} is a link, and QED does not follow links in a checkout",
                    dir.strip_prefix(checkout).unwrap_or(&dir).display()
                ));
            }
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "{path} is not a directory of the repository: {} is a file",
                    dir.strip_prefix(checkout).unwrap_or(&dir).display()
                ));
            }
            Err(_) => {
                return Err(format!(
                    "the repository has no directory {path} at this commit"
                ));
            }
        }
    }
    Ok(dir)
}

/// A package the project's manifest pins.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Package {
    name: String,
    rev: String,
    url: String,
    subdirectory: Option<String>,
}
impl Package {
    fn checkout_project(&self, project: &Path) -> PathBuf {
        let root = project.join(".lake/packages").join(&self.name);
        self.subdirectory
            .as_ref()
            .map(|path| root.join(path))
            .unwrap_or(root)
    }
}

/// The packages the manifest pins at another revision than the environment has.
fn replaced_packages(deps: &[Package], env: &BTreeMap<String, String>) -> Vec<String> {
    deps.iter()
        .filter_map(|d| {
            let have = env.get(&d.name)?;
            if *have != d.rev {
                Some(format!(
                    "{} at {} (the environment has {have})",
                    d.name, d.rev
                ))
            } else {
                d.subdirectory.as_ref().map(|path| {
                    format!(
                        "{} at {} in {path} (the environment provides its root)",
                        d.name, d.rev
                    )
                })
            }
        })
        .collect()
}

/// The packages `lake-manifest.json` pins, read with a size cap. The manifest is untrusted: what is
/// read here only decides which of the environment's packages to mount; Lake does the fetching in
/// the sandbox. Names are restricted so that they stay single path segments.
fn manifest_packages(project: &Path) -> Result<Vec<Package>, String> {
    let Ok(bytes) = local::read_capped(&project.join("lake-manifest.json"), 1 << 20) else {
        return Ok(Vec::new());
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(Vec::new());
    };
    let Some(packages) = v["packages"].as_array() else {
        return Ok(Vec::new());
    };
    let mut output = Vec::new();
    for p in packages {
        let Some(name) = p["name"].as_str() else {
            continue;
        };
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            continue;
        }
        let subdirectory = match p.get("subDir") {
            None | Some(Value::Null) => None,
            Some(Value::String(path)) => Some(
                crate::spec::project_path(path)
                    .map_err(|e| format!("invalid dependency directory for {name}: {e}"))?,
            ),
            _ => return Err(format!("invalid dependency directory for {name}")),
        };
        output.push(Package {
            name: name.to_string(),
            rev: p["rev"].as_str().unwrap_or_default().to_string(),
            url: p["url"].as_str().unwrap_or_default().to_string(),
            subdirectory,
        });
    }
    Ok(output)
}

/// For local runs behind an HTTP proxy: `QED_FETCH_PROXY` is passed to fetch steps, and the CA
/// bundle at `QED_FETCH_CA` is copied next to them. In production fetch pods reach the allowed hosts
/// directly, and neither is set.
pub(crate) fn fetch_network_env(c: &mut Command, dir: &Path) -> anyhow::Result<()> {
    if let Ok(proxy) = std::env::var("QED_FETCH_PROXY") {
        for k in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
            c.env.push((k.into(), proxy.clone()));
        }
    }
    if let Ok(ca) = std::env::var("QED_FETCH_CA") {
        let dest = dir.join("ca.crt");
        std::fs::copy(&ca, &dest)?;
        for k in ["GIT_SSL_CAINFO", "SSL_CERT_FILE", "CURL_CA_BUNDLE"] {
            c.env.push((k.into(), dest.display().to_string()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod group_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_kernel_must_accept_each_root() {
        let template = [
            "/bin/sh".to_string(),
            "-c".into(),
            "test \"$1\" != Challenge".into(),
            "kernel".into(),
            "{root}".into(),
        ];
        for (roots, expected) in [(vec!["QedRoot"], 0), (vec!["QedRoot", "Challenge"], 1)] {
            let argv = kernel_commands(
                roots
                    .iter()
                    .map(|root| {
                        template
                            .iter()
                            .map(|arg| arg.replace("{root}", root))
                            .collect()
                    })
                    .collect(),
            );
            let status = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(expected));
        }
    }

    /// One run at a time reads exports on the trusted side; a second waits for the first.
    #[tokio::test]
    async fn exports_are_read_one_run_at_a_time() {
        let first = export_reads().await;
        assert!(first._permit.is_some(), "the semaphore is never closed");
        let second =
            tokio::time::timeout(std::time::Duration::from_millis(50), export_reads()).await;
        assert!(
            second.is_err(),
            "a second run read exports while the first held them"
        );
        drop(first);
        assert!(export_reads().await._permit.is_some());
    }

    /// Every module goes to one process, in the run's order, and the step takes that process's exit
    /// code: it fails when any module does not pass.
    #[test]
    fn a_module_kernel_replays_every_module_in_one_process() {
        let kernel = |argv: &[&str], shared_module_imports| KernelSpec {
            name: "test-module-kernel".into(),
            input: KernelInput::Module,
            argv: argv.iter().map(|a| a.to_string()).collect(),
            shared_module_imports,
            from: "test".into(),
            version: "0".into(),
            counts: true,
            note: String::new(),
            toolchain_dir: None,
            standard_axioms_only: false,
            family: None,
            own: false,
            reader: None,
            export_input: None,
        };
        let k = kernel(
            &[
                "/bin/sh",
                "-c",
                "test \"$1\" = --flag && shift && test \"$*\" = \"$EXPECT\" && \
             for m do test \"$m\" != Bad || exit 1; done",
                "kernel",
                "--flag",
                "{modules}",
            ],
            true,
        );
        let modules = |m: &[&str]| m.iter().map(|m| m.to_string()).collect::<Vec<_>>();
        assert_eq!(
            module_commands(&k, &modules(&["One", "QedSubmission"]), true).unwrap(),
            [&k.argv[..5], &modules(&["One", "QedSubmission"])].concat()
        );
        for (run, expected) in [
            (vec!["One"], 0),
            (vec!["One", "Two", "QedSubmission"], 0),
            (vec!["One", "Bad", "QedSubmission"], 1),
        ] {
            let argv = module_commands(&k, &modules(&run), true).unwrap();
            let status = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .env("EXPECT", run.join(" "))
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(expected), "{run:?}");
        }
        // A legacy binary receives one argument per invocation and the shell loop stops on a
        // failing module. Both descriptor forms work without depending on image rollout order.
        let legacy = kernel(
            &[
                "/bin/sh",
                "-c",
                "test \"$#\" = 1 && printf '%s\\n' \"$1\" && test \"$1\" != Bad",
                "kernel",
                "{module}",
            ],
            false,
        );
        for (run, expected, output) in [
            (vec!["One"], 0, "One\n"),
            (
                vec!["One", "Two", "QedSubmission"],
                0,
                "One\nTwo\nQedSubmission\n",
            ),
            (vec!["One", "Bad", "QedSubmission"], 1, "One\nBad\n"),
        ] {
            let argv = module_commands(&legacy, &modules(&run), true).unwrap();
            let result = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(expected), "{run:?}");
            assert_eq!(result.stdout, output.as_bytes(), "{run:?}");
        }
        // The capable binary accepts one module at a time while the rollout gate is off.
        let capable = kernel(
            &[
                "/bin/sh",
                "-c",
                "test \"$#\" = 1 && printf '%s\\n' \"$1\" && test \"$1\" != Bad",
                "kernel",
                "{modules}",
            ],
            true,
        );
        for (run, expected, output) in [
            (vec!["One"], 0, "One\n"),
            (
                vec!["One", "Two", "QedSubmission"],
                0,
                "One\nTwo\nQedSubmission\n",
            ),
            (vec!["One", "Bad", "QedSubmission"], 1, "One\nBad\n"),
        ] {
            let argv = module_commands(&capable, &modules(&run), false).unwrap();
            let result = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(expected), "{run:?}");
            assert_eq!(result.stdout, output.as_bytes(), "{run:?}");
        }
        // A command cannot use a placeholder inconsistent with its declared capability.
        for argv in [
            &["/bin/kernel", "{module}"][..],
            &["/bin/kernel", "{modules}", "{module}"],
            &["/bin/kernel"],
            &["/bin/kernel", "{modules}", "{modules}"],
        ] {
            let e = module_commands(&kernel(argv, true), &modules(&["One"]), true).unwrap_err();
            assert!(e.to_string().contains("{modules}"), "{argv:?}: {e}");
        }
    }

    #[test]
    fn a_project_directory_is_a_real_directory_of_the_checkout() {
        let t = tempfile::tempdir().unwrap();
        let co = t.path().join("src");
        std::fs::create_dir_all(co.join("projects/eth")).unwrap();
        std::fs::write(co.join("README"), "x").unwrap();
        std::fs::create_dir_all(t.path().join("outside")).unwrap();
        std::os::unix::fs::symlink(t.path().join("outside"), co.join("away")).unwrap();
        std::os::unix::fs::symlink("projects", co.join("up")).unwrap();
        std::os::unix::fs::symlink("/etc", co.join("projects/etc")).unwrap();
        assert_eq!(
            project_directory(&co, "projects/eth").unwrap(),
            co.join("projects/eth")
        );
        for (bad, why) in [
            ("away", "is a link"),
            ("up/eth", "is a link"),
            ("projects/etc", "is a link"),
            ("README", "is a file"),
            ("missing", "has no directory"),
            ("../outside", "dot"),
            ("/etc", "absolute"),
        ] {
            let e = project_directory(&co, bad).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
    }

    #[test]
    fn a_killed_compiler_is_a_fault_and_never_a_rejection() {
        let w = Path::new("/w/run");
        let outcome = |exit_code: Option<i32>, signal: Option<i32>| Outcome {
            exit_code,
            signal,
            ..Outcome::default()
        };
        // Production, 13 Dec 2026: two pair builds under gVisor ended with exit status 139 and
        // 128 and no log, and both were recorded as rejected proofs.
        for status in [128, 134, 137, 139, 255, -1] {
            let (v, why) = classify_solution_build(&outcome(Some(status), None), b"", w);
            assert_eq!(v, StepVerdict::Fault, "exit {status}: {why}");
            assert!(
                why.contains("no verdict on the proof") && why.contains(&status.to_string()),
                "{why}"
            );
            let (v, _) = classify_build("x", false, &outcome(Some(status), None), b"", w);
            assert_eq!(v, StepVerdict::Fault, "lake exit {status}");
        }
        let (v, why) = classify_solution_build(&outcome(None, Some(11)), b"", w);
        assert_eq!((v, why.contains("signal 11")), (StepVerdict::Fault, true));
        let (v, why) = classify_build("x", false, &outcome(None, Some(11)), b"", w);
        assert_eq!((v, why.contains("signal 11")), (StepVerdict::Fault, true));
        // Lake exits 1 when a `lean` it ran was killed, and logs that process's status.
        let lake =
            b"\xe2\x9c\x96 [12/40] Building P.A\nerror: P/A.lean: Lean exited with code 139\n";
        let (v, why) = classify_build("x", false, &outcome(Some(1), None), lake, w);
        assert_eq!(v, StepVerdict::Fault, "{why}");
        assert!(why.contains("exit status 139"), "{why}");
        for (code, verdict) in [
            (1, StepVerdict::Rejected),
            (127, StepVerdict::Rejected),
            (128, StepVerdict::Fault),
        ] {
            let line = format!("error: P/A.lean: Lean exited with code {code}\n");
            assert_eq!(
                classify_build("x", false, &outcome(Some(1), None), line.as_bytes(), w).0,
                verdict,
                "Lean exited with code {code}"
            );
        }
        // Lean's own failure stays the proof's rejection, up to status 127.
        let log = b"/w/run/in/solution/QedSubmission.lean:3:0: error: unknown identifier 'foo'\n";
        for status in [1, 2, 127] {
            let (v, why) = classify_solution_build(&outcome(Some(status), None), log, w);
            assert_eq!(v, StepVerdict::Rejected, "exit {status}");
            assert!(why.contains("unknown identifier"), "{why}");
            let (v, _) = classify_build("x", false, &outcome(Some(status), None), b"error", w);
            assert_eq!(v, StepVerdict::Rejected, "lake exit {status}");
        }
        assert_eq!(
            classify_solution_build(&outcome(Some(0), None), b"", w).0,
            StepVerdict::Ok
        );
    }

    #[test]
    fn a_build_is_classified_from_both_ends_of_its_log() {
        let header = b"$ lean -R /w/run/in/solution\n";
        let head = b"one\ntwo\n";
        let log = [&header[..], &head[..]].concat();
        // Output that fits the head is the head alone, without the command header.
        assert_eq!(
            head_and_tail(head, &log, log.len() as u64, header.len()),
            head.to_vec()
        );
        // No output at all stays "no output", never the command line.
        let empty = head_and_tail(b"", header, header.len() as u64, header.len());
        assert!(empty.is_empty());
        assert_eq!(first_error(&empty, Path::new("/w/run")), "no output");
        // A log longer than both windows: the tail starts at its first complete line.
        let tail = b"tial\nerror: Lean exited with code 139\n";
        let joined = head_and_tail(head, tail, 1 << 20, header.len());
        assert_eq!(
            joined,
            b"one\ntwo\n\nerror: Lean exited with code 139\n".to_vec()
        );
        assert_eq!(lean_child_ended_abnormally(&joined), Some(139));
        // Output longer than the head whose log fits the tail window: the tail without the header.
        let log = [&header[..], b"one\ntwo\n"].concat();
        let joined = head_and_tail(b"one\n", &log, log.len() as u64, header.len());
        assert_eq!(joined, b"one\n\none\ntwo\n".to_vec());
    }

    #[test]
    fn first_error_takes_only_compiler_shaped_lines() {
        let w = Path::new("/w/run");
        let out = b"$ lean x\nthis proof is fine, error free\n/w/run/in/solution/QedSubmission.lean:3:0: error: unknown identifier 'foo'\nmore\n";
        assert_eq!(
            first_error(out, w),
            "in/solution/QedSubmission.lean:3:0: error: unknown identifier 'foo'"
        );
        assert_eq!(first_error(b"nothing\nlast line\n", w), "last line");
        assert_eq!(first_error(b"", w), "no output");
    }

    pub(super) const EXPORT: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.33.1"}}}
{"in":1,"str":{"pre":0,"str":"P"}}
{"in":2,"str":{"pre":0,"str":"p"}}
{"in":3,"str":{"pre":0,"str":"cheat"}}
{"in":4,"str":{"pre":0,"str":"t"}}
{"il":1,"succ":0}
{"ie":0,"sort":0}
"#;
    const AXIOMS: &str = r#"{"axiom":{"name":1,"levelParams":[],"type":0,"isUnsafe":false}}
{"ie":1,"const":{"name":1,"us":[]}}
{"axiom":{"name":2,"levelParams":[],"type":1,"isUnsafe":false}}
{"ie":2,"const":{"name":2,"us":[]}}
{"thm":{"name":4,"levelParams":[],"type":1,"value":2,"all":[4]}}
"#;

    /// The export a kernel checks is written from the file a line at a time, never held whole,
    /// and it is the export QED parsed.
    #[test]
    fn a_restricted_export_is_written_from_the_file() {
        let t = tempfile::tempdir().unwrap();
        let scratch = t.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let plain = t.path().join("plain.ndjson");
        std::fs::write(&plain, EXPORT).unwrap();
        for standard_axioms_only in [false, true] {
            let c = restrict(
                &plain,
                &scratch,
                Limits::default(),
                standard_axioms_only,
                &ExportReads { _permit: None },
            )
            .unwrap();
            assert_eq!(c.path, plain);
            assert_eq!(
                (c.left_out_unsafe, c.left_out_partial, c.left_out_axioms),
                (0, 0, 0)
            );
            assert_eq!(c.sha256, qed_core::sha256_hex(EXPORT.as_bytes()));
        }

        let full = t.path().join("full.ndjson");
        std::fs::write(&full, format!("{EXPORT}{AXIOMS}")).unwrap();
        // Every axiom is kept for a kernel that takes them all.
        let c = restrict(
            &full,
            &scratch,
            Limits::default(),
            false,
            &ExportReads { _permit: None },
        )
        .unwrap();
        assert_eq!(c.path, full);
        let c = restrict(
            &full,
            &scratch,
            Limits::default(),
            true,
            &ExportReads { _permit: None },
        )
        .unwrap();
        // `P` is no standard axiom either, so all three declarations go; expression lines stay.
        assert_eq!(c.left_out_axioms, 3);
        let bytes = std::fs::read(&c.path).unwrap();
        assert_eq!(c.sha256, qed_core::sha256_hex(&bytes));
        let kept: String = AXIOMS
            .lines()
            .filter(|l| l.starts_with(r#"{"ie""#))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(String::from_utf8(bytes).unwrap(), format!("{EXPORT}{kept}"));

        let link = t.path().join("link.ndjson");
        std::os::unix::fs::symlink(&full, &link).unwrap();
        assert!(
            restrict(
                &link,
                &scratch,
                Limits::default(),
                true,
                &ExportReads { _permit: None }
            )
            .is_err()
        );
    }

    /// Lean adds a partial `f._unsafe_rec` for every recursive definition. No kernel checks it,
    /// and nanoda panics on it, so every export kernel gets the export without it, and the step
    /// says how many it left out.
    #[tokio::test]
    async fn every_kernel_checks_the_export_without_partial_and_unsafe_declarations() {
        const RECURSIVE: &str = r#"{"in":5,"str":{"pre":0,"str":"f"}}
{"in":6,"str":{"pre":5,"str":"_unsafe_rec"}}
{"def":{"name":5,"levelParams":[],"type":0,"value":0,"hints":"opaque","safety":"safe","all":[5]}}
{"def":{"name":6,"levelParams":[],"type":0,"value":0,"hints":"opaque","safety":"partial","all":[6]}}
"#;
        let t = tempfile::tempdir().unwrap();
        let scratch = t.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let file = t.path().join("export.ndjson");
        std::fs::write(&file, format!("{EXPORT}{RECURSIVE}")).unwrap();
        let mut input = KernelExport {
            module: None,
            path: &file,
            dir: scratch.clone(),
            checked: [None, None],
        };
        let nanoda = KernelSpec {
            name: "nanoda".into(),
            input: KernelInput::Export,
            argv: vec!["nanoda_bin".into(), "{config}".into()],
            shared_module_imports: false,
            from: "leanprover/lean4:v4.36.0".into(),
            version: "0.4.17".into(),
            counts: true,
            note: String::new(),
            toolchain_dir: None,
            standard_axioms_only: false,
            family: None,
            own: false,
            reader: None,
            export_input: None,
        };
        // As `prepare_kernels` does before any kernel's arguments are made.
        input
            .prepare(
                &IN_PROCESS,
                &BTreeSet::from([nanoda.standard_axioms_only]),
                Limits::default(),
                Duration::from_secs(60),
            )
            .await;
        let mut evidence = BTreeMap::new();
        let (argv, slot) = input
            .arguments(
                &nanoda,
                Limits::default(),
                &[],
                &mut evidence,
                &ExportReads { _permit: None },
            )
            .unwrap();
        let cfg: Value = serde_json::from_slice(&std::fs::read(&argv[1]).unwrap()).unwrap();
        let checked = PathBuf::from(cfg["export_file_path"].as_str().unwrap());
        assert_ne!(checked, file);
        // A slot checks the same file, and its configuration names it as the slot's input.
        assert_eq!(slot.checked, checked);
        let slot_cfg: Value = serde_json::from_slice(slot.config.as_deref().unwrap()).unwrap();
        assert_eq!(slot_cfg["export_file_path"], "{input:export}");
        let mut same = slot_cfg.clone();
        same["export_file_path"] = cfg["export_file_path"].clone();
        assert_eq!(
            same, cfg,
            "the slot's configuration differs only in the path"
        );
        let text = std::fs::read_to_string(&checked).unwrap();
        assert!(
            text.contains(r#""name":5,"#) && !text.contains(r#""name":6,"#),
            "{text}"
        );
        assert_eq!(evidence["left_out_partial"], json!(1));
        assert!(!evidence.contains_key("left_out_unsafe"));
        assert_eq!(
            evidence["checked_export_sha256"],
            json!(qed_core::sha256_hex(text.as_bytes()))
        );
    }

    #[test]
    fn nested_git_package_uses_its_exact_project_library() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        let lock = project.join("lake-manifest.json");
        std::fs::write(&lock, br#"{"packages":[{"name":"base","rev":"abc","subDir":"lean/base"},{"name":"other","rev":"def","subDir":null}]}"#).unwrap();
        let deps = manifest_packages(project).unwrap();
        assert_eq!(
            deps[0]
                .checkout_project(project)
                .join(".lake/build/lib/lean"),
            project.join(".lake/packages/base/lean/base/.lake/build/lib/lean")
        );
        assert_eq!(
            deps[1].checkout_project(project),
            project.join(".lake/packages/other")
        );
        assert_eq!(
            replaced_packages(&deps, &BTreeMap::from([("base".into(), "abc".into())])).len(),
            1
        );
        std::fs::write(
            &lock,
            br#"{"packages":[{"name":"base","subDir":"../other"}]}"#,
        )
        .unwrap();
        assert!(manifest_packages(project).is_err());
    }

    #[test]
    fn a_package_the_environment_has_at_another_revision_is_refused() {
        let env = BTreeMap::from([
            ("mathlib".to_string(), "aaa".to_string()),
            ("batteries".to_string(), "bbb".to_string()),
        ]);
        let p = |name: &str, rev: &str| Package {
            name: name.into(),
            rev: rev.into(),
            url: String::new(),
            subdirectory: None,
        };
        assert!(replaced_packages(&[p("mathlib", "aaa"), p("dep", "x")], &env).is_empty());
        assert_eq!(
            replaced_packages(&[p("mathlib", "aaa"), p("batteries", "ccc")], &env),
            ["batteries at ccc (the environment has bbb)"]
        );
    }

    #[test]
    fn the_final_memory_retry_diagnostic_can_be_its_first_line() {
        let body = b"first final diagnostic\nsecond final diagnostic\n";
        let outcome = Outcome {
            exit_code: Some(1),
            retry_log_head: Some(body.to_vec()),
            ..Default::default()
        };
        let (verdict, why) = classify_kernel(&outcome, body, Path::new("/"));
        assert_eq!(verdict, StepVerdict::Rejected);
        assert!(why.ends_with("first final diagnostic"), "{why}");
        let original = Outcome {
            retry_log_head: None,
            ..outcome
        };
        let (_, why) = classify_kernel(&original, body, Path::new("/"));
        assert!(
            why.ends_with("second final diagnostic"),
            "keep ordinary diagnostic behavior: {why}"
        );
    }

    /// The registry capture, the dependency capture and its trial accept a counted fresh kernel's
    /// step only as the environment's own command for `QedRoot`, argument for argument.
    #[test]
    fn a_fresh_root_replay_is_the_kernels_own_command() {
        let core: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        let step = |command: Vec<String>, input: &str| StepRecord {
            idx: 1,
            name: "kernel:k".into(),
            kind: StepKind::Kernel,
            command,
            image: String::new(),
            sandbox: String::new(),
            started_at: String::new(),
            finished_at: String::new(),
            wall_ms: 0,
            cpu_ms: 0,
            peak_memory_bytes: 0,
            exit_code: Some(0),
            signal: None,
            verdict: StepVerdict::Ok,
            counts: true,
            reason: String::new(),
            log: None,
            outputs: BTreeMap::from([("input".into(), json!(input))]),
        };
        let root = |k: &KernelSpec| -> Vec<String> {
            k.argv
                .iter()
                .map(|a| a.replace("{root}", crate::env::ROOT_MODULE))
                .collect()
        };
        let counted: Vec<&KernelSpec> = core.kernels.iter().filter(|k| k.counts).collect();
        assert_eq!(counted.len(), 2);
        for k in &counted {
            assert!(
                replayed_fresh_root(k, &step(root(k), "fresh")).unwrap(),
                "{}",
                k.name
            );
            assert!(!replayed_fresh_root(k, &step(root(k), "module")).unwrap());
        }
        let l4l = counted
            .iter()
            .find(|k| k.argv[0].ends_with("/qed-lean4lean"))
            .unwrap();
        let good = root(l4l);
        assert_eq!(
            good,
            [
                l4l.argv[0].as_str(),
                "--config:whnf=1000000000",
                "--config:lazyDelta=1000000000",
                "--fresh",
                crate::env::ROOT_MODULE
            ]
        );
        let root_at = good.len() - 1;
        let edit = |f: &dyn Fn(&mut Vec<String>)| {
            let mut c = good.clone();
            f(&mut c);
            replayed_fresh_root(l4l, &step(c, "fresh")).unwrap()
        };
        assert!(
            !edit(&|c| c.push("--config:whnf=1".into())),
            "an extra argument"
        );
        assert!(!edit(&|c| c.insert(1, "-v".into())), "an extra flag");
        assert!(
            !edit(&|c| {
                c.remove(1);
            }),
            "a missing argument"
        );
        assert!(!edit(&|c| c.swap(1, 2)), "a reordered argument");
        assert!(
            !edit(&|c| c[1] = "--config:whnf=100000".into()),
            "a changed fuel"
        );
        assert!(
            !edit(&|c| c[2] = "--config:lazyDelta=1000".into()),
            "a changed lazy delta fuel"
        );
        assert!(!edit(&|c| c[root_at] = "Other".into()), "another root");
        assert!(!edit(&|c| c[0] = "/bin/true".into()), "another binary");
        // A kernel that names `--fresh` or `{root}` other than once is not a fresh root replay.
        let spec = |f: &dyn Fn(&mut KernelSpec)| {
            let mut k = (*l4l).clone();
            f(&mut k);
            replayed_fresh_root(&k, &step(good.clone(), "fresh"))
        };
        for (why, f) in [
            (
                "--fresh twice",
                &(|k: &mut KernelSpec| k.argv.push("--fresh".into())) as &dyn Fn(&mut KernelSpec),
            ),
            ("--fresh missing", &|k: &mut KernelSpec| {
                k.argv.retain(|a| a != "--fresh")
            }),
            ("{root} twice", &|k: &mut KernelSpec| {
                k.argv.push("{root}".into())
            }),
            ("{root} missing", &|k: &mut KernelSpec| {
                k.argv.retain(|a| a != "{root}")
            }),
            ("a module kernel", &|k: &mut KernelSpec| {
                k.input = KernelInput::Module
            }),
            ("an advisory kernel", &|k: &mut KernelSpec| k.counts = false),
        ] {
            assert!(spec(f).is_err(), "{why}");
        }
    }

    #[test]
    fn kernel_exit_codes() {
        let o = |c: Option<i32>, s: Option<i32>| Outcome {
            exit_code: c,
            signal: s,
            ..Default::default()
        };
        assert_eq!(
            classify_kernel(&o(Some(0), None), b"", Path::new("/")).0,
            StepVerdict::Ok
        );
        assert_eq!(
            classify_kernel(&o(Some(1), None), b"", Path::new("/")).0,
            StepVerdict::Rejected
        );
        assert_eq!(
            classify_kernel(&o(Some(101), None), b"", Path::new("/")).0,
            StepVerdict::Fault
        );
        assert_eq!(
            classify_kernel(&o(Some(134), None), b"", Path::new("/")).0,
            StepVerdict::Fault
        );
        assert_eq!(
            classify_kernel(&o(None, Some(9)), b"", Path::new("/")).0,
            StepVerdict::Fault
        );
    }

    /// Every constant the comparator looks up in the challenge comes from the challenge's own
    /// declarations or from its fixed primitive list, so a missing one is a gap in QED's export of
    /// the registered statement. That is no verdict on the solution.
    #[test]
    fn comparator_exit_codes() {
        let o = |c: Option<i32>, s: Option<i32>| Outcome {
            exit_code: c,
            signal: s,
            ..Default::default()
        };
        let run = |c, s, log: &str| classify_comparator(&o(c, s), log.as_bytes(), Path::new("/"));
        assert_eq!(
            run(Some(0), None, "Your solution is okay!\n").0,
            StepVerdict::Ok
        );
        for missing in [
            "error: Const not found in challenge 'semiOutParam'\n",
            "error: Const not found in challenge: 'QED.Statement.main'\n",
        ] {
            let (v, reason) = run(Some(1), None, missing);
            assert_eq!(v, StepVerdict::Fault, "{missing}");
            assert!(reason.contains("export of the statement"), "{reason}");
        }
        for rejected in [
            "error: Challenge and solution theorem statement do not match: 'QED.Statement.main'\n",
            "error: Const does not match between challenge and target 'Nat.add'\n",
            "error: Const not found in solution 'Foo'\n",
            "Running Lean default kernel on solution\nerror: Lean default exited with 1\n",
            "",
        ] {
            assert_eq!(
                run(Some(1), None, rejected).0,
                StepVerdict::Rejected,
                "{rejected}"
            );
        }
        assert_eq!(
            run(
                Some(1),
                None,
                "error: Error while interacting with nanoda kernel: x\n"
            )
            .0,
            StepVerdict::Fault
        );
        // A line the solution's own names could shape is not the comparator's last word.
        assert_eq!(
            run(
                Some(1),
                None,
                "error: Const not found in challenge 'x'\nerror: Lean default exited with 1\n"
            )
            .0,
            StepVerdict::Rejected
        );
        let incomplete = Outcome {
            exit_code: Some(1),
            log_incomplete: true,
            ..Default::default()
        };
        assert_eq!(
            classify_comparator(&incomplete, b"", Path::new("/")).0,
            StepVerdict::Fault
        );
        let rejection = b"error: Lean default exited with 1\n";
        assert_eq!(
            classify_comparator(&incomplete, rejection, Path::new("/")).0,
            StepVerdict::Rejected
        );
        assert_eq!(
            classify_comparator(
                &incomplete,
                b"error: failed to load export\n",
                Path::new("/")
            )
            .0,
            StepVerdict::Fault
        );
        let interrupted = Outcome {
            log_transport_interrupted: true,
            ..incomplete
        };
        assert_eq!(
            classify_comparator(&interrupted, rejection, Path::new("/")).0,
            StepVerdict::Fault
        );
        assert_eq!(run(Some(2), None, "").0, StepVerdict::Fault);
        assert_eq!(run(None, Some(9), "").0, StepVerdict::Fault);
    }
}
