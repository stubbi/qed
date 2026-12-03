//! A verification run: its steps in order, each recorded, and the sealed attestation.
//!
//! The same code runs on a developer's machine (the [`LocalExecutor`], bubblewrap), in the worker
//! (a Kubernetes executor in `qed-worker`), and for a witness. What decides the verdict is in this
//! file and in [`crate::analysis`]: the exit codes of the untrusted steps and QED's own reading of
//! the exports. Nothing a sandboxed process prints is believed; its output is only its log.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use qed_core::attestation::{
    Attestation, Claim, DeclarationsDigest, EnvironmentRecord, Evidence, ExportRef, InputFile,
    PairSubject, ProjectSubject, RunInfo, SCHEMA, Subject, Tool,
};
use qed_core::blob::{BlobStore, LogCapture};
use qed_core::run::{RunResult, StepKind, StepRecord, StepVerdict};
use qed_core::witness::{DeclarationHashes, declarations_sha256};
use serde_json::{Value, json};

use crate::analysis::{self, Described, Finding, Listed, PairVerdict};
use crate::env::{Environment, KernelInput, Reference};
use crate::export::{Export, Kind, Limits, STANDARD_AXIOMS};
use crate::libraries::{self, Rules};
use crate::local::{self, Command, Outcome, Sandbox, Stage};
use crate::spec::{
    PairSpec, PairStyle, ProjectSpec, SUBMISSION, check_challenge_module, module_path,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where steps run.
#[async_trait]
pub trait Executor: Send + Sync {
    /// Run `cmd`; every chunk of its output is sent to `log` as it arrives.
    async fn run(
        &self,
        cmd: Command,
        log: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    ) -> anyhow::Result<Outcome>;
    /// Release what the executor holds for the run in `work` (its volume, its staged files). Called
    /// once the run ended, whatever its result.
    async fn finish(&self, _work: &Path) {}
    /// How steps are isolated, for the record.
    fn sandbox(&self) -> String;
    /// The image the steps run in, by digest, or `local:<sha256 of qed-verify>`.
    fn image(&self) -> String;
    fn host(&self) -> String;
    /// Where a step finds `qed-verify` inside its sandbox, for a step that runs QED's own reader
    /// on untrusted files (the lakefile's package name). `None` when steps cannot run it; the step
    /// then does without.
    fn verifier(&self) -> Option<PathBuf> {
        None
    }
}

/// Runs steps on this machine.
pub struct LocalExecutor {
    pub sandbox: Sandbox,
    pub image: String,
    /// The `qed-verify` steps run in their sandbox: the measuring shim's binary by default.
    pub verifier: Option<PathBuf>,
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
            verifier: local::measuring_shim(),
        }
    }
}

#[async_trait]
impl Executor for LocalExecutor {
    async fn run(
        &self,
        cmd: Command,
        log: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    ) -> anyhow::Result<Outcome> {
        let sandbox = self.sandbox;
        tokio::task::spawn_blocking(move || {
            local::run(sandbox, &cmd, &mut |b| {
                let _ = log.send(b.to_vec());
            })
        })
        .await?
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

    fn verifier(&self) -> Option<PathBuf> {
        self.verifier.clone()
    }
}

/// Live progress of a run, for the site (the worker writes it to `run_steps` and `run_log_chunks`).
#[async_trait]
pub trait Observer: Send + Sync {
    async fn step_started(&self, _idx: u32, _name: &str, _kind: StepKind, _command: &[String]) {}
    async fn step_log(&self, _idx: u32, _chunk: &[u8]) {}
    async fn step_finished(&self, _step: &StepRecord) {}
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
}

/// What a run produced.
pub struct RunOutput {
    pub attestation: Attestation,
    pub declarations: Vec<Listed>,
    pub pair: Option<PairVerdict>,
}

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

fn tool_sha256(path: &Path) -> String {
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
    /// The first bytes of the last step's log, for the reason line.
    last_head: Vec<u8>,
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

impl<'a> Recorder<'a> {
    fn new(ctx: &'a Context<'a>) -> Recorder<'a> {
        Recorder {
            ctx,
            steps: Vec::new(),
            last_head: Vec::new(),
        }
    }

    fn next_idx(&self) -> u32 {
        self.steps.len() as u32
    }

    async fn finish(&mut self, rec: StepRecord) {
        self.ctx.observer.step_finished(&rec).await;
        self.steps.push(rec);
    }

    /// Run a sandboxed command as one step.
    #[allow(clippy::too_many_arguments)]
    async fn exec(
        &mut self,
        name: &str,
        kind: StepKind,
        mut cmd: Command,
        counts: bool,
        classify: impl FnOnce(&Outcome, &[u8], &Path) -> (StepVerdict, String),
        mut outputs: BTreeMap<String, Value>,
    ) -> (Outcome, u32) {
        cmd.stage = match kind {
            StepKind::Fetch => Stage::Fetch,
            StepKind::Build => Stage::Build,
            _ => Stage::Replay,
        };
        let idx = self.next_idx();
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
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let header = format!("$ {}\n", command.join(" "));
        let capture = Arc::new(Mutex::new(LogCapture::default()));
        capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(header.as_bytes());
        self.ctx.observer.step_log(idx, header.as_bytes()).await;
        let mut head = Vec::new();
        let run = self.ctx.executor.run(cmd, tx);
        tokio::pin!(run);
        let outcome = loop {
            tokio::select! {
                chunk = rx.recv() => {
                    if let Some(chunk) = chunk {
                        if head.len() < 256 * 1024 {
                            head.extend_from_slice(&chunk[..chunk.len().min(256 * 1024 - head.len())]);
                        }
                        capture.lock().unwrap_or_else(|e| e.into_inner()).push(&chunk);
                        self.ctx.observer.step_log(idx, &chunk).await;
                    }
                }
                r = &mut run => break r,
            }
        };
        while let Ok(chunk) = rx.try_recv() {
            if head.len() < 256 * 1024 {
                head.extend_from_slice(&chunk[..chunk.len().min(256 * 1024 - head.len())]);
            }
            capture
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(&chunk);
            self.ctx.observer.step_log(idx, &chunk).await;
        }
        let (outcome, verdict, reason) = match outcome {
            Ok(o) => {
                let (v, r) = if let Some(e) = &o.sandbox_error {
                    (
                        StepVerdict::Fault,
                        format!("the sandbox could not be set up: {e}"),
                    )
                } else if o.timed_out {
                    (
                        StepVerdict::Fault,
                        format!(
                            "time limit: the step did not finish within {}s",
                            self.ctx.env.step_timeout_secs
                        ),
                    )
                } else {
                    classify(&o, &head, &self.ctx.work)
                };
                (o, v, r)
            }
            Err(e) => (
                Outcome::default(),
                StepVerdict::Fault,
                format!("the step could not be run: {e}"),
            ),
        };
        let cap = Arc::try_unwrap(capture)
            .map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner()))
            .unwrap_or_default();
        let log = cap.store(self.ctx.blobs).await.ok();
        if let Some(sig) = outcome.signal {
            outputs.insert("signal_name".into(), json!(signal_name(sig)));
        }
        self.last_head = head;
        let rec = StepRecord {
            idx,
            name: name.into(),
            kind,
            command,
            image: self.ctx.executor.image(),
            sandbox: self.ctx.executor.sandbox(),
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
        self.finish(rec).await;
        (outcome, idx)
    }

    /// A step QED's own code does in this process (staging inputs, analysis, sealing).
    async fn trusted(
        &mut self,
        name: &str,
        kind: StepKind,
        command: Vec<String>,
        f: impl FnOnce(&mut Vec<u8>) -> (StepVerdict, String, BTreeMap<String, Value>),
    ) -> StepVerdict {
        let idx = self.next_idx();
        self.ctx
            .observer
            .step_started(idx, name, kind, &command)
            .await;
        let started = now();
        let t = std::time::Instant::now();
        let cpu0 = cpu_ms_self();
        let mut log = format!("$ {}\n", command.join(" ")).into_bytes();
        let (verdict, reason, outputs) = f(&mut log);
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
            wall_ms: t.elapsed().as_millis() as u64,
            cpu_ms: cpu_ms_self().saturating_sub(cpu0),
            peak_memory_bytes: peak_rss_self(),
            exit_code: Some(if verdict == StepVerdict::Ok { 0 } else { 1 }),
            signal: None,
            verdict,
            counts: true,
            reason,
            log: logref,
            outputs,
        };
        self.finish(rec).await;
        verdict
    }

    async fn skip(&mut self, name: &str, kind: StepKind, counts: bool, why: &str) {
        let idx = self.next_idx();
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
            verdict: if why.starts_with("not applicable") {
                StepVerdict::NotApplicable
            } else {
                StepVerdict::Skipped
            },
            counts,
            reason: why.into(),
            log: None,
            outputs: BTreeMap::new(),
        };
        self.ctx.observer.step_started(idx, name, kind, &[]).await;
        self.finish(rec).await;
    }

    fn decided(&self) -> bool {
        self.steps
            .iter()
            .any(|s| s.counts && matches!(s.verdict, StepVerdict::Rejected | StepVerdict::Fault))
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
    let first = String::from_utf8_lossy(head)
        .lines()
        .skip(1)
        .find(|l| !l.trim().is_empty())
        .map(|l| l.chars().take(200).collect::<String>())
        .unwrap_or_default();
    match (o.exit_code, o.signal) {
        (Some(0), _) => (StepVerdict::Ok, String::new()),
        (Some(1), _) => (
            StepVerdict::Rejected,
            format!("the kernel rejected it (exit 1): {first}"),
        ),
        (Some(c), _) => (
            StepVerdict::Fault,
            format!("the kernel exited with {c}, which is no verdict: {first}"),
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
fn classify_comparator(o: &Outcome, head: &[u8], _work: &Path) -> (StepVerdict, String) {
    let text = String::from_utf8_lossy(head);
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
        Some(1) if last_error.contains("Error while interacting with") => {
            (StepVerdict::Fault, last_error)
        }
        Some(1) if last_error.starts_with("error: Const not found in challenge") => (
            StepVerdict::Fault,
            format!(
                "QED's export of the statement lacks a constant the comparator needs: {last_error}"
            ),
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
fn open_export(path: &Path) -> Result<std::fs::File, String> {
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

fn read_export(path: &Path, limits: Limits) -> Result<Export, String> {
    Export::parse(open_export(path)?, limits).map_err(|e| format!("the export cannot be read: {e}"))
}

fn export_ref(role: &str, e: &Export, stored: bool) -> ExportRef {
    ExportRef {
        role: role.into(),
        sha256: e.sha256.clone(),
        bytes: e.bytes,
        format_version: e.meta.format_version.clone(),
        declarations: e.consts.len() as u64,
        stored,
    }
}

async fn keep_export(ctx: &Context<'_>, path: &Path, bytes: u64) -> bool {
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
    kernels(
        &mut rec,
        ctx,
        needs_export.then_some(export.as_path()),
        roots,
        &lp,
        &w.join("scratch"),
        &axioms,
    )
    .await;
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

/// The export without the declarations that rest on axioms other than the standard three, for
/// kernels that decline such axioms (con-leche exits 2 on a project's own axiom, and on `sorryAx`
/// too, measured on v4.36.0). Written to `scratch` when anything is left out.
fn restrict(
    export: &Path,
    scratch: &Path,
    limits: Limits,
) -> Result<(PathBuf, usize, String), String> {
    use std::io::{Seek, SeekFrom};
    let mut f = open_export(export)?;
    let parsed = Export::parse(&mut f, limits).map_err(|e| e.to_string())?;
    let (lines, left_out) = parsed.resting_outside(&STANDARD_AXIOMS);
    let parsed_sha256 = parsed.sha256.clone();
    drop(parsed);
    if left_out == 0 {
        return Ok((export.to_path_buf(), 0, parsed_sha256));
    }
    f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let path = scratch.join("restricted.ndjson");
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
    Ok((path, left_out, written))
}

/// Kernel steps for the exports and modules of a run. `axioms` are the axioms the kernels take as
/// given: for a pair the three standard ones, for a project every axiom it declares, because which
/// axioms a declaration rests on is the analysis's finding, and a kernel that refuses an axiom
/// cannot check what uses it.
async fn kernels(
    rec: &mut Recorder<'_>,
    ctx: &Context<'_>,
    export: Option<&Path>,
    modules: &[String],
    lean_path: &str,
    scratch: &Path,
    axioms: &[String],
) {
    let mut restricted: Option<Result<(PathBuf, usize, String), String>> = None;
    for k in &ctx.env.kernels {
        let name = format!("kernel:{}", k.name);
        if rec.decided() {
            rec.skip(
                &name,
                StepKind::Kernel,
                k.counts,
                "an earlier step decided the run",
            )
            .await;
            continue;
        }
        let mut outputs = BTreeMap::new();
        outputs.insert(
            "input".into(),
            json!(match k.input {
                KernelInput::Export => "export",
                KernelInput::Module => "module",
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
        let cmd = match k.input {
            KernelInput::Export => {
                let Some(export) = export else {
                    rec.skip(
                        &name,
                        StepKind::Kernel,
                        k.counts,
                        "not applicable: this run has no export",
                    )
                    .await;
                    continue;
                };
                if let Some(h) = export_sha256(export, ctx.limits.max_bytes) {
                    outputs.insert("export_sha256".into(), json!(h));
                }
                let export: &Path = if k.standard_axioms_only {
                    if restricted.is_none() {
                        restricted = Some(restrict(export, scratch, ctx.limits));
                    }
                    match restricted.as_ref() {
                        Some(Ok((path, left_out, sha))) => {
                            if *left_out > 0 {
                                outputs.insert("left_out".into(), json!(left_out));
                                outputs.insert("checked_export_sha256".into(), json!(sha));
                            }
                            path.as_path()
                        }
                        Some(Err(e)) => {
                            rec.skip(
                                &name,
                                StepKind::Kernel,
                                k.counts,
                                &format!("the export could not be restricted: {e}"),
                            )
                            .await;
                            continue;
                        }
                        None => export,
                    }
                } else {
                    export
                };
                let config = scratch.join(format!("{}.json", k.name.replace(['/', ' '], "-")));
                let cfg = json!({"use_stdin": false, "export_file_path": export.display().to_string(),
                    "permitted_axioms": axioms,
                    "unpermitted_axiom_hard_error": false, "num_threads": 2, "nat_extension": true, "string_extension": true});
                let _ = std::fs::write(&config, serde_json::to_vec(&cfg).unwrap_or_default());
                let argv: Vec<String> = k
                    .argv
                    .iter()
                    .map(|a| {
                        a.replace("{export}", &export.display().to_string())
                            .replace("{config}", &config.display().to_string())
                    })
                    .collect();
                let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
                c.env = ctx.lean_env(lean_path);
                if let Some(d) = &k.toolchain_dir {
                    c.env.retain(|(k, _)| k != "LEAN_SYSROOT" && k != "PATH");
                    c.env.push(("LEAN_SYSROOT".into(), d.display().to_string()));
                    c.env
                        .push(("PATH".into(), format!("{}/bin:/usr/bin:/bin", d.display())));
                }
                if let Some(dir) = export.parent() {
                    c.ro.push(dir.to_path_buf());
                }
                c.ro.push(scratch.to_path_buf());
                c
            }
            KernelInput::Module => {
                if modules.is_empty() {
                    rec.skip(
                        &name,
                        StepKind::Kernel,
                        k.counts,
                        "not applicable: no module to replay",
                    )
                    .await;
                    continue;
                }
                let mut argv = Vec::new();
                for a in &k.argv {
                    if a == "{module}" {
                        argv.extend(modules.iter().cloned());
                    } else {
                        argv.push(a.clone());
                    }
                }
                let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
                c.env = ctx.lean_env(lean_path);
                for p in lean_path.split(':') {
                    c.ro.push(PathBuf::from(p));
                }
                c
            }
        };
        let counts = k.counts;
        rec.exec(
            &name,
            StepKind::Kernel,
            cmd,
            counts,
            classify_kernel,
            outputs,
        )
        .await;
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
) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(solution)?;
    let mut names: BTreeMap<String, u64> = BTreeMap::new();
    let mut full: Vec<String> = vec![String::new()];
    let mut keep = Vec::new();
    let mut decl_line: Option<Value> = None;
    for line in text.lines() {
        let v: Value = serde_json::from_str(line)?;
        if let Some(i) = v.get("in").and_then(|x| x.as_u64()) {
            let n = if let Some(s) = v.get("str") {
                let pre = &full[s["pre"].as_u64().unwrap_or(0) as usize];
                let part = s["str"].as_str().unwrap_or_default();
                if pre.is_empty() {
                    part.to_string()
                } else {
                    format!("{pre}.{part}")
                }
            } else {
                let s = &v["num"];
                let pre = &full[s["pre"].as_u64().unwrap_or(0) as usize];
                format!("{pre}.{}", s["i"])
            };
            anyhow::ensure!(i as usize == full.len(), "name indices out of order");
            full.push(n.clone());
            names.insert(n, i);
        }
        let is_from = v
            .get("thm")
            .map(|t| {
                t["name"]
                    .as_u64()
                    .map(|i| full.get(i as usize).map(|s| s == from))
                    == Some(Some(true))
            })
            .unwrap_or(false);
        if is_from {
            decl_line = Some(v);
        } else {
            keep.push(line.to_string());
        }
    }
    anyhow::ensure!(
        !names.contains_key(to),
        "the solution export already has {to}"
    );
    let mut decl = decl_line
        .ok_or_else(|| anyhow::anyhow!("{from} is not a theorem of the solution export"))?;
    let mut next = full.len() as u64;
    let mut pre = 0u64;
    let mut acc = String::new();
    for part in to.split('.') {
        acc = if acc.is_empty() {
            part.to_string()
        } else {
            format!("{acc}.{part}")
        };
        pre = match names.get(&acc) {
            Some(i) => *i,
            None => {
                keep.push(json!({"in": next, "str": {"pre": pre, "str": part}}).to_string());
                names.insert(acc.clone(), next);
                next += 1;
                next - 1
            }
        };
    }
    decl["thm"]["name"] = json!(pre);
    decl["thm"]["all"] = json!([pre]);
    keep.push(decl.to_string());
    std::fs::write(out, keep.join("\n") + "\n")?;
    Ok(())
}

/// Verify a pair.
pub async fn run_pair(ctx: &Context<'_>, spec: &PairSpec) -> anyhow::Result<RunOutput> {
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
    let env_roots = ctx.env.module_roots(&[]);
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
    for (role, f) in spec
        .challenge
        .iter()
        .map(|f| ("challenge", f))
        .chain(std::iter::once(("solution", &spec.solution)))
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
                "in/challenge"
            } else {
                "in/solution"
            };
            let p = w.join(dir).join(rel);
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
    let sealed_c = w.join("sealed/challenge");
    for (k, f) in spec.challenge.iter().enumerate() {
        let name = format!("build:challenge:{}", f.module);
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
        let src = w.join("in/challenge").join(&rel);
        let lp = ctx.env.lean_path(&[], std::slice::from_ref(&sealed_c));
        let mut c = ctx.base_cmd(
            vec![
                ctx.env.lean().display().to_string(),
                "-R".into(),
                w.join("in/challenge").display().to_string(),
                "-o".into(),
                olean.display().to_string(),
                src.display().to_string(),
            ],
            &out_dir,
        );
        c.env = ctx.lean_env(&lp);
        c.ro.extend([w.join("in/challenge"), sealed_c.clone()]);
        c.rw.push(out_dir.clone());
        let (o, idx) = rec
            .exec(&name, StepKind::Build, c, true, |o, head, work| match o.exit_code {
                Some(0) => (StepVerdict::Ok, String::new()),
                _ => (StepVerdict::Fault, format!("the registered statement module does not compile in this environment: {}", first_error(head, work))),
            }, BTreeMap::new())
            .await;
        if o.ok() {
            let dst = sealed_c.join(rel.replace(".lean", ".olean"));
            match local::seal_file(&olean, &dst, 2 << 30) {
                Ok(sha) => {
                    rec.steps[idx as usize]
                        .outputs
                        .insert("olean_sha256".into(), json!(sha));
                }
                Err(e) => {
                    let s = &mut rec.steps[idx as usize];
                    s.verdict = StepVerdict::Fault;
                    s.reason = format!("the compiled statement could not be sealed: {e}");
                }
            }
        }
    }
    // 3. Export the challenge. The export step also writes each own declaration's position,
    // docstring and binders, for the statement QED shows.
    let ch_export = w.join("exports/challenge.ndjson");
    let described_dir = w.join("exports/describe");
    mkdir(&described_dir)?;
    let ch_described = described_dir.join("challenge.jsonl");
    let sol_described = described_dir.join("solution.jsonl");
    let mods: Vec<String> = spec.challenge.iter().map(|f| f.module.clone()).collect();
    let mut prims: Vec<String> = Vec::new();
    for p in COMPARATOR_PRIMITIVES {
        prims.extend(["--also".to_string(), p.to_string()]);
    }
    if rec.decided() {
        rec.skip(
            "export:challenge",
            StepKind::Export,
            true,
            "an earlier step decided the run",
        )
        .await;
    } else {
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
        c.rw.push(described_dir.clone());
        c.stdout_to = Some(ch_export.clone());
        rec.exec(
            "export:challenge",
            StepKind::Export,
            c,
            true,
            classify_export,
            BTreeMap::new(),
        )
        .await;
    }
    // 4. Build the solution against the sealed challenge.
    let out_dir = w.join("build/solution");
    mkdir(&out_dir)?;
    let sol_olean = out_dir.join("out.olean");
    let sealed_s = w.join("sealed/solution");
    if rec.decided() {
        rec.skip(
            "build:solution",
            StepKind::Build,
            true,
            "an earlier step decided the run",
        )
        .await;
    } else {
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
        let (o, idx) = rec
            .exec(
                "build:solution",
                StepKind::Build,
                c,
                true,
                |o, head, work| match (o.exit_code, o.signal) {
                    (Some(0), _) => (StepVerdict::Ok, String::new()),
                    (Some(_), None) => (
                        StepVerdict::Rejected,
                        format!("the proof does not compile: {}", first_error(head, work)),
                    ),
                    _ => (
                        StepVerdict::Fault,
                        "the compiler was killed (signal or memory limit) before it finished"
                            .into(),
                    ),
                },
                BTreeMap::new(),
            )
            .await;
        if o.ok() {
            let parts = [".server", ".private"].iter().any(|ext| {
                out_dir
                    .join(format!("out.olean{ext}"))
                    .symlink_metadata()
                    .is_ok()
            });
            let s = &mut rec.steps[idx as usize];
            if parts {
                s.verdict = StepVerdict::Rejected;
                s.reason = "the file uses Lean's module system (a `module` header); this verifier checks plain files only".into();
            } else {
                match local::seal_file(
                    &sol_olean,
                    &sealed_s.join(format!("{SUBMISSION}.olean")),
                    2 << 30,
                ) {
                    Ok(sha) => {
                        s.outputs.insert("olean_sha256".into(), json!(sha));
                    }
                    Err(e) => {
                        s.verdict = StepVerdict::Rejected;
                        s.reason = format!("the compiled module cannot be used: {e}");
                    }
                }
            }
        }
    }
    // 5. Export the solution.
    let sol_export = w.join("exports/solution.ndjson");
    let sol_lp = ctx
        .env
        .lean_path(&[], &[sealed_s.clone(), sealed_c.clone()]);
    if rec.decided() {
        rec.skip(
            "export:solution",
            StepKind::Export,
            true,
            "an earlier step decided the run",
        )
        .await;
    } else {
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
        c.rw.push(described_dir.clone());
        c.stdout_to = Some(sol_export.clone());
        rec.exec(
            "export:solution",
            StepKind::Export,
            c,
            true,
            classify_export,
            BTreeMap::new(),
        )
        .await;
    }
    // 6. QED's own analysis of the two exports.
    let mut pair: Option<PairVerdict> = None;
    let mut statement: Option<PairStatement> = None;
    let mut exports: Vec<ExportRef> = Vec::new();
    let mut reference_constants = 0u64;
    if rec.decided() {
        rec.skip(
            "analyze",
            StepKind::Analyze,
            true,
            "an earlier step decided the run",
        )
        .await;
    } else {
        let limits = ctx.limits;
        let ce = read_export(&ch_export, limits);
        let se = read_export(&sol_export, limits);
        let mut keep_c = false;
        let mut keep_s = false;
        if let Ok(e) = &ce {
            keep_c = keep_export(ctx, &ch_export, e.bytes).await;
        }
        if let Ok(e) = &se {
            keep_s = keep_export(ctx, &sol_export, e.bytes).await;
        }
        let target = spec.target.clone();
        let candidates = if spec.candidates.is_empty() {
            vec![target.clone()]
        } else {
            spec.candidates.clone()
        };
        let style = spec.style;
        let names = spec.theorem_names.clone();
        let reference = ctx.reference;
        // Display data only: a describe file that cannot be read leaves the statement without the
        // declaration's own binder names.
        let ch_desc = analysis::read_described(&ch_described).unwrap_or_default();
        let sol_desc = analysis::read_described(&sol_described).unwrap_or_default();
        let mut shown = None;
        let mut pv = None;
        let mut rc = 0;
        let mut ex = Vec::new();
        rec.trusted("analyze", StepKind::Analyze, vec!["qed-verify".into(), "analyze".into(), "challenge.ndjson".into(), "solution.ndjson".into()], |log| {
            let mut out = BTreeMap::new();
            let (ce, se) = match (ce, se) {
                (Ok(c), Ok(s)) => (c, s),
                (Err(e), _) => return (StepVerdict::Fault, format!("challenge: {e}"), out),
                (_, Err(e)) => return (StepVerdict::Fault, format!("solution: {e}"), out),
            };
            ex.push(export_ref("challenge", &ce, keep_c));
            ex.push(export_ref("solution", &se, keep_s));
            out.insert("challenge_export_sha256".into(), json!(ce.sha256));
            out.insert("solution_export_sha256".into(), json!(se.sha256));
            log.extend_from_slice(
                format!(
                    "challenge export {} ({} bytes, {} declarations, format {}, exporter {} {}, Lean {})\nsolution export {} ({} bytes, {} declarations)\n",
                    ce.sha256, ce.bytes, ce.consts.len(), ce.meta.format_version, ce.meta.exporter, ce.meta.exporter_version, ce.meta.lean_version,
                    se.sha256, se.bytes, se.consts.len()
                )
                .as_bytes(),
            );
            for e in [&ce, &se] {
                match analysis::check_core(e, reference) {
                    Ok(n) => rc += n,
                    Err(Finding::Rejected(m)) | Err(Finding::Fault(m)) => return (StepVerdict::Rejected, m, out),
                }
            }
            log.extend_from_slice(format!("{rc} constants compared with the toolchain's own: identical\n").as_bytes());
            let result = match style {
                PairStyle::Statement => analysis::check_pair(&ce, &se, &target, &candidates, reference).map(|v| vec![v]),
                PairStyle::SameName => analysis::check_same_name(&ce, &se, &names, reference),
            };
            match result {
                Ok(vs) if vs.is_empty() => (StepVerdict::Fault, "the check named no theorem".into(), out),
                Ok(vs) => {
                    let Some(v) = vs.into_iter().next() else {
                        return (StepVerdict::Fault, "the check named no theorem".into(), out);
                    };
                    log.extend_from_slice(
                        format!(
                            "{} is a {} of {target}\ntype_sha256 {}\nstatement_sha256 {}\naxioms {:?}\n",
                            v.theorem, v.polarity, v.type_sha256, v.statement_sha256, v.axioms
                        )
                        .as_bytes(),
                    );
                    out.insert("type_sha256".into(), json!(v.type_sha256));
                    out.insert("statement_sha256".into(), json!(v.statement_sha256));
                    shown = Some(pair_statement(&ce, &se, &ch_desc, &sol_desc, spec, &v));
                    pv = Some(v);
                    (StepVerdict::Ok, String::new(), out)
                }
                Err(Finding::Rejected(m)) => (StepVerdict::Rejected, m, out),
                Err(Finding::Fault(m)) => (StepVerdict::Fault, m, out),
            }
        })
        .await;
        pair = pv;
        statement = shown;
        reference_constants = rc;
        exports = ex;
    }
    // 7. The kernels.
    let mut modules: Vec<String> = spec.challenge.iter().map(|f| f.module.clone()).collect();
    modules.push(SUBMISSION.into());
    let standard: Vec<String> = STANDARD_AXIOMS.iter().map(|a| a.to_string()).collect();
    kernels(
        &mut rec,
        ctx,
        Some(&sol_export),
        &modules,
        &sol_lp,
        &w.join("scratch"),
        &standard,
    )
    .await;
    // 8. lake comparator, for a proof whose statement is the target's own.
    if let Some(cmp) = &ctx.env.comparator {
        let applicable = pair
            .as_ref()
            .map(|p| p.comparator_applicable)
            .unwrap_or(true);
        if rec.decided() {
            rec.skip(
                "compare:comparator",
                StepKind::Compare,
                cmp.counts,
                "an earlier step decided the run",
            )
            .await;
        } else if !applicable {
            rec.skip("compare:comparator", StepKind::Compare, cmp.counts, "not applicable: comparator compares theorems with the same statement; a disproof or an unfolded hypothesis is checked by QED's analysis and the kernels").await;
        } else {
            // `applicable` came from the pair verdict, so it is there.
            let Some(p) = pair.as_ref() else {
                anyhow::bail!("the comparator step has no pair verdict to compare");
            };
            let dir = w.join("comparator");
            mkdir(&dir)?;
            let renamed = w.join("exports/solution-as-target.ndjson");
            let prep = match spec.style {
                PairStyle::Statement => {
                    rename_for_comparator(&sol_export, &renamed, &p.theorem, &spec.target)
                        .map(|_| renamed.clone())
                }
                PairStyle::SameName => Ok(sol_export.clone()),
            };
            let theorem_names = match spec.style {
                PairStyle::Statement => vec![spec.target.clone()],
                PairStyle::SameName => spec.theorem_names.clone(),
            };
            match prep {
                Err(e) => {
                    rec.skip(
                        "compare:comparator",
                        StepKind::Compare,
                        cmp.counts,
                        &format!("not applicable: {e}"),
                    )
                    .await
                }
                Ok(sol) => {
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
                    // The comparator writes each kernel's configuration to a temporary file
                    // before it runs the kernel. The sandbox's /tmp belongs to root.
                    let tmp = dir.join("tmp");
                    mkdir(&tmp)?;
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
                    c.rw.push(tmp);
                    let mut outputs = BTreeMap::new();
                    outputs.insert("from".into(), json!(cmp.from));
                    outputs.insert("note".into(), json!(cmp.note));
                    outputs.insert(
                        "solution_export_sha256".into(),
                        json!(export_sha256(&sol, ctx.limits.max_bytes).unwrap_or_default()),
                    );
                    rec.exec(
                        "compare:comparator",
                        StepKind::Compare,
                        c,
                        cmp.counts,
                        classify_comparator,
                        outputs,
                    )
                    .await;
                }
            }
        }
    }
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
                // A pair is listed under its challenge's name; a solution's own deprecation says
                // nothing about that.
                deprecated: None,
            }]
        }
        None => vec![],
    };
    let hashes: Vec<DeclarationHashes> = declarations.iter().map(|d| d.hashes.clone()).collect();
    let dsha = declarations_sha256(&hashes)?;
    let dcount = hashes.len() as u64;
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
        },
        steps,
        run: ctx.run_info(&started),
        attestation_sha256: String::new(),
    }
    .seal()?;
    Ok(RunOutput {
        attestation,
        declarations,
        pair,
    })
}

/// What a pair's theorem page shows of its statement.
#[derive(Debug, Default)]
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
    spec: &PairSpec,
    v: &PairVerdict,
) -> PairStatement {
    let target = spec.target.as_str();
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
        (
            ce,
            target,
            find(ch_desc, target),
            spec.target_module.as_str(),
        )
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

/// The `fetch:source` command:
/// `sh -c FETCH_SCRIPT fetch <repository> <commit> <qed-verify or ""> [<earlier commit>...]`.
/// It clones and checks out the commit with hooks off. Then, before anything else reads the
/// checkout, it asks git which of the earlier commits the worker named the commit descends from
/// (`git merge-base --is-ancestor`) and writes those to `ancestry`. Git reads each commit's parents
/// from the commits themselves: a commit-graph file and replace refs are not used. A local
/// directory is cloned with `--no-local`, through the pack transport, which hashes every object it
/// receives: a clone that copied the source's files would take a forged object under another
/// commit's id, and git does not hash the commits it walks. Then it has QED's lakefile reader
/// write the package name to `lake-package` when a reader is given, and prints the commit it checked
/// out last. A reader that fails or times out (`timeout` exits 124 without a word) leaves no file
/// and a line in the log that says so; the line is no commit, so the commit the trusted side reads
/// is unchanged. Both files are beside the checkout, and the trusted side reads only them.
const FETCH_SCRIPT: &str = "set -e; \
             if [ -d \"$1\" ]; then printf '[safe]\\n\\tdirectory = %s\\n\\tdirectory = %s/.git\\n' \"$1\" \"$1\" > gitconfig; \
             export GIT_CONFIG_GLOBAL=\"$PWD/gitconfig\"; fi; \
             git -c core.hooksPath=/dev/null -c protocol.file.allow=always clone --no-checkout --no-local --quiet \"$1\" src; \
             cd src; git -c core.hooksPath=/dev/null checkout --quiet --detach \"$2\"; \
             reader=$3; shift 3; \
             for c in \"$@\"; do if GIT_NO_REPLACE_OBJECTS=1 git -c core.commitGraph=false merge-base --is-ancestor \"$c\" HEAD 2>/dev/null; then echo \"$c\"; fi; done > ../ancestry; \
             if [ -n \"$reader\" ]; then timeout 60 \"$reader\" lake-package . > ../lake-package \
             || { echo \"[qed: the lakefile reader stopped with status $?; this run records no package name]\" >&2; rm -f ../lake-package; }; fi; \
             git rev-parse HEAD";

/// Verify a project at a commit.
pub async fn run_project(ctx: &Context<'_>, spec: &ProjectSpec) -> anyhow::Result<RunOutput> {
    let started = now();
    let mut rec = Recorder::new(ctx);
    let w = &ctx.work;
    for d in ["exports", "scratch"] {
        mkdir(&w.join(d))?;
    }
    // 1. Fetch the source at its commit. A remote repository is the only step with a network.
    let remote = spec.repo.starts_with("https://");
    // After the checkout, and before any of the project's code runs, the step asks git which of the
    // commits the worker named the commit descends from (`ancestry`), and QED's own lakefile reader
    // (`qed-verify lake-package`, `crate::lakefile`) writes the package name the lakefile declares
    // to `lake-package`, both here in the sandbox. Each is evidence of its own kind: the ancestry
    // can only allow a rename, and the package name is display data (a reader that fails or takes
    // over a minute leaves no file, and the step goes on). The trusted side reads only these files.
    let ancestry = spec.ancestry_to_check();
    let verifier = ctx.executor.verifier();
    let mut argv: Vec<String> = vec![
        "/bin/sh".into(),
        "-c".into(),
        FETCH_SCRIPT.into(),
        "fetch".into(),
        spec.repo.clone(),
        spec.commit.clone(),
        verifier
            .as_ref()
            .map(|v| v.display().to_string())
            .unwrap_or_default(),
    ];
    argv.extend(ancestry.iter().cloned());
    let mut c = ctx.base_cmd(argv, w);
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
    // The reader's directory, for a sandbox that binds paths (outside the run, so a Job does not
    // mount it: the image has its own copy).
    if let Some(dir) = verifier.as_ref().and_then(|v| v.parent()) {
        c.ro.push(dir.to_path_buf());
    }
    let wtmp = w.join("fetch-tmp");
    mkdir(&wtmp)?;
    c.cwd = wtmp.clone();
    c.rw.push(wtmp.clone());
    if remote {
        fetch_network_env(&mut c, &wtmp)?;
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
    let fetched = wtmp.join("src");
    let mut toolchain_file = String::new();
    let mut manifest_sha256 = String::new();
    if o.ok() {
        let head = String::from_utf8_lossy(&rec.last_head)
            .lines()
            .rev()
            .find(|l| l.len() == 40)
            .unwrap_or_default()
            .to_string();
        toolchain_file = local::read_capped(&fetched.join("lean-toolchain"), 4096)
            .map(|b| String::from_utf8_lossy(&b).trim().to_string())
            .unwrap_or_default();
        manifest_sha256 = local::read_capped(&fetched.join("lake-manifest.json"), 1 << 20)
            .map(|b| qed_core::sha256_hex(&b))
            .unwrap_or_default();
        // Display data for the theorem page's `require` entry: the name the sandboxed reader
        // reported, read before `fetch:dependencies` runs the lakefile with write access here.
        let lake_package = crate::lakefile::read_report(&wtmp.join("lake-package"));
        let s = &mut rec.steps[idx as usize];
        s.outputs.insert("commit".into(), json!(head));
        s.outputs
            .insert("lean_toolchain".into(), json!(toolchain_file));
        s.outputs
            .insert("manifest_sha256".into(), json!(manifest_sha256));
        if !ancestry.is_empty() {
            let found = read_ancestry(&wtmp.join("ancestry"), &ancestry);
            s.outputs.insert("ancestry_checked".into(), json!(ancestry));
            s.outputs.insert("descends_from".into(), json!(found));
        }
        if let Some(name) = lake_package {
            s.outputs.insert("lake_package".into(), json!(name));
        }
        if head != spec.commit && !spec.commit.is_empty() && !head.starts_with(&spec.commit) {
            s.verdict = StepVerdict::Fault;
            s.reason = format!("checked out {head}, not {}", spec.commit);
        } else if toolchain_file.trim() != ctx.env.toolchain {
            s.verdict = StepVerdict::Fault;
            s.reason = format!(
                "the project asks for {toolchain_file}; this environment is {}",
                ctx.env.toolchain
            );
        } else if let Err(why) = libraries::refuse_compiled(&fetched, None) {
            s.verdict = StepVerdict::Fault;
            s.reason = why;
        }
    }
    // 1b. Dependencies, at the manifest's revisions: the environment's own build of a package when
    // it has the same revision, otherwise fetched with network access (git hosts only, by
    // NetworkPolicy in production) and built from source by Lake in the next step. No build cache
    // is fetched: the kernels may load only modules QED built (docs/decisions/0005). An
    // environment package is linked read-only. Lake writes trace files next to a package's compiled
    // modules when they are missing, so an environment must be complete (`lake build --no-build`
    // succeeds in it); otherwise the build faults on the read-only file system. Mirroring the build
    // tree as links instead costs a 4 KiB block per link (500 MB for Mathlib, measured).
    let deps = if rec.decided() {
        Vec::new()
    } else {
        manifest_packages(&fetched)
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
        .filter(|d| ctx.env.packages.get(&d.name) == Some(&d.rev))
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
        let mut c = ctx.base_cmd(argv, &fetched);
        c.env = ctx.lean_env(&ctx.env.lean_path(&[], &[]));
        c.env
            .push(("GIT_CONFIG_GLOBAL".into(), gitconfig.display().to_string()));
        c.env.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
        fetch_network_env(&mut c, &wtmp)?;
        c.network = true;
        c.rw.push(fetched.clone());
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
        // The fetch step ran the packages' lakefiles with write access to the checkout.
        if o.ok()
            && let Err(why) = libraries::refuse_compiled(&fetched, Some(&provided))
        {
            let s = &mut rec.steps[idx as usize];
            s.verdict = StepVerdict::Fault;
            s.reason = why;
        }
    }
    // A package the environment provides is read from the environment's own directory, never
    // through the run's tree, which the fetch step could change. Every other package is the
    // run's own, and is checked like the project (`libraries::run_modules`).
    let lib_of = |p: &Path| p.join(".lake/build/lib/lean");
    let env_libs: Vec<PathBuf> = provided.iter().map(|(_, p)| lib_of(p)).collect();
    let run_libs: Vec<PathBuf> = deps
        .iter()
        .filter(|d| !provided.iter().any(|(n, _)| n == &d.name))
        .map(|d| lib_of(&fetched.join(".lake/packages").join(&d.name)))
        .collect();
    // 2. Build with Lake, without a network.
    let mut build_idx = None;
    if rec.decided() {
        rec.skip(
            "build:project",
            StepKind::Build,
            true,
            "an earlier step decided the run",
        )
        .await;
    } else {
        let mut c = ctx.base_cmd(
            vec![
                ctx.env.toolchain_dir.join("bin/lake").display().to_string(),
                "build".into(),
            ],
            &fetched,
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
        c.rw.push(fetched.clone());
        let (_, idx) = rec.exec(
            "build:project",
            StepKind::Build,
            c,
            true,
            |o, head, work| match (o.exit_code, o.signal) {
                (Some(0), _) => (StepVerdict::Ok, String::new()),
                // Writing into the environment's read-only packages is QED's fault, never the
                // project's. A project can print this text too; that only turns its failure into
                // a fault, which is no verdict.
                (Some(_), None) if String::from_utf8_lossy(head).contains("read-only file system") => (
                    StepVerdict::Fault,
                    "the build tried to write into the environment's packages; the environment is not complete".into(),
                ),
                (Some(_), None) => (
                    StepVerdict::Rejected,
                    format!("the project does not build: {}", first_error(head, work)),
                ),
                _ => (
                    StepVerdict::Fault,
                    "the build was killed (signal or memory limit) before it finished".into(),
                ),
            },
            BTreeMap::new(),
        )
        .await;
        build_idx = Some(idx);
    }
    // 3. Export every module the build produced, and describe them for display.
    let build_lib = fetched.join(".lake/build/lib/lean");
    let env_libs: Vec<PathBuf> = env_libs.into_iter().filter(|p| p.is_dir()).collect();
    let env_roots = ctx.env.module_roots(&env_libs);
    let rules = Rules {
        module_kernels: ctx
            .env
            .kernels
            .iter()
            .any(|k| k.counts && k.input == KernelInput::Module),
        env_roots: &env_roots,
    };
    let mut modules = Vec::new();
    let mut packages = Vec::new();
    let mut replay = Vec::new();
    let mut libs = vec![build_lib.clone()];
    if !rec.decided() {
        match libraries::run_modules(&fetched, &build_lib, &run_libs, &rules) {
            Ok(m) => {
                modules = m.own;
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
    // The export step also names the project's own declarations, with their positions,
    // docstrings and binders (`--describe-out`); it runs no code the modules registered. The
    // fetched packages' modules are exported and described too: their constants are the run's,
    // and the statement text never hides one of their instances (`pretty::Printer::run_meaning`).
    let described_dir = w.join("exports/describe");
    let describe = described_dir.join("project.jsonl");
    let lp = ctx.env.lean_path(&env_libs, &libs);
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
        c.ro.push(fetched.clone());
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
        let pe = read_export(&export, ctx.limits);
        let keep = match &pe {
            Ok(e) => keep_export(ctx, &export, e.bytes).await,
            Err(_) => false,
        };
        // The describe lines are display data (and the deprecations search ranks by): the digest of
        // the bytes the reader accepted is sealed with the run, so that anyone can check what QED
        // showed against them. A file the reader refuses has none.
        let (described, describe_sha256) = read_describe(&describe);
        let reference = ctx.reference;
        let mut l2 = Vec::new();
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
            if let Some(h) = &describe_sha256 {
                out.insert("describe_sha256".into(), json!(h));
            }
            match analysis::check_core(&pe, reference) {
                Ok(n) => rc = n,
                Err(Finding::Rejected(m)) | Err(Finding::Fault(m)) => return (StepVerdict::Rejected, m, out),
            }
            ax = pe.consts.iter().filter(|c| c.kind == Kind::Axiom).map(|c| c.name.clone()).collect();
            let listed = described.and_then(|d| analysis::list(&pe, &d, &modules, &packages));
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
        exports = ex;
        reference_constants = rc;
        declared_axioms = ax;
    }
    // 5. Kernels. A module kernel replays every module the run wrote, the project's and its
    // fetched packages', so that nothing a listed theorem rests on is taken from the run unchecked.
    kernels(
        &mut rec,
        ctx,
        Some(&export),
        &replay,
        &lp,
        &w.join("scratch"),
        &declared_axioms,
    )
    .await;
    // 6. Seal.
    let hashes: Vec<DeclarationHashes> = listed.iter().map(|d| d.hashes.clone()).collect();
    let dsha = declarations_sha256(&hashes)?;
    let dcount = hashes.len() as u64;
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
        subject: Subject::Project(ProjectSubject {
            source: spec.source.clone(),
            external_id: spec.external_id.clone(),
            repo: spec.repo.clone(),
            commit: spec.commit.clone(),
            toolchain_file,
            manifest_sha256,
        }),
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
        },
        steps,
        run: ctx.run_info(&started),
        attestation_sha256: String::new(),
    }
    .seal()?;
    Ok(RunOutput {
        attestation,
        declarations: listed,
        pair: None,
    })
}

/// The describe lines the export step wrote, and the digest of exactly the bytes read: no link is
/// followed, a FIFO is refused without waiting, and a file past the cap is refused, each with no
/// digest. The file is in a directory the export step could write.
fn read_describe(path: &Path) -> (Result<Vec<analysis::Described>, String>, Option<String>) {
    match analysis::read_described_sealed(path) {
        Ok((lines, sha256)) => (Ok(lines), Some(sha256)),
        Err(e) => (Err(e), None),
    }
}

/// The SHA-256 of an export a step wrote, read as a regular file of at most `max_bytes`, without
/// following a link or waiting on a FIFO; `None` otherwise.
fn export_sha256(path: &Path, max_bytes: u64) -> Option<String> {
    local::sha256_capped(path, max_bytes).ok()
}

/// The commits of `asked` that the fetch step wrote to its ancestry file: the ones the checked-out
/// commit descends from. Read with a size cap, without following a link; a line that is not one of
/// the commits asked about is ignored. Sorted, without repeats.
fn read_ancestry(path: &Path, asked: &[String]) -> Vec<String> {
    let Ok(bytes) = local::read_capped(path, 64 << 10) else {
        return Vec::new();
    };
    let mut found: Vec<String> = String::from_utf8_lossy(&bytes)
        .lines()
        .map(str::trim)
        .filter(|l| asked.iter().any(|a| a == l))
        .map(String::from)
        .collect();
    found.sort();
    found.dedup();
    found
}

/// A package the project's manifest pins.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Package {
    name: String,
    rev: String,
    url: String,
}

/// The packages the manifest pins at another revision than the environment has.
fn replaced_packages(deps: &[Package], env: &BTreeMap<String, String>) -> Vec<String> {
    deps.iter()
        .filter_map(|d| {
            let have = env.get(&d.name)?;
            (*have != d.rev)
                .then(|| format!("{} at {} (the environment has {have})", d.name, d.rev))
        })
        .collect()
}

/// The packages `lake-manifest.json` pins, read with a size cap. The manifest is untrusted: what is
/// read here only decides which of the environment's packages to mount; Lake does the fetching in
/// the sandbox. Names are restricted so that they stay single path segments.
fn manifest_packages(project: &Path) -> Vec<Package> {
    let Ok(bytes) = local::read_capped(&project.join("lake-manifest.json"), 1 << 20) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    v["packages"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let name = p["name"].as_str()?;
                    let ok = !name.is_empty()
                        && name
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
                    ok.then(|| Package {
                        name: name.to_string(),
                        rev: p["rev"].as_str().unwrap_or_default().to_string(),
                        url: p["url"].as_str().unwrap_or_default().to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// For local runs behind an HTTP proxy: `QED_FETCH_PROXY` is passed to fetch steps, and the CA
/// bundle at `QED_FETCH_CA` is copied next to them. In production fetch pods reach the allowed hosts
/// directly, and neither is set.
fn fetch_network_env(c: &mut Command, dir: &Path) -> anyhow::Result<()> {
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
mod tests {
    use super::*;

    /// Review 2 (B R2-1): the describe digest is the digest of the bytes the reader accepted. A link
    /// (even to a readable regular file), a FIFO and a link to a device give no digest, and none of
    /// them waits.
    #[test]
    fn the_describe_digest_is_of_the_bytes_read_and_nothing_else() {
        use sha2::{Digest, Sha256};
        let t = tempfile::tempdir().unwrap();
        let plain = t.path().join("project.jsonl");
        std::fs::write(&plain, b"\n  \n").unwrap();
        let (lines, digest) = read_describe(&plain);
        assert!(lines.unwrap().is_empty());
        assert_eq!(digest, Some(hex::encode(Sha256::digest(b"\n  \n"))));
        let link = t.path().join("link.jsonl");
        std::os::unix::fs::symlink(&plain, &link).unwrap();
        let zero = t.path().join("zero.jsonl");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        let fifo = t.path().join("fifo.jsonl");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        for p in [link, zero, fifo] {
            let (tx, rx) = std::sync::mpsc::channel();
            let q = p.clone();
            std::thread::spawn(move || {
                let _ = tx.send(read_describe(&q));
            });
            let (lines, digest) = rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("{}: the reader waits", p.display()));
            assert!(lines.is_err(), "{}", p.display());
            assert_eq!(digest, None, "{}", p.display());
        }
    }

    /// An export's digest is read the same way, within the export's size cap.
    #[test]
    fn an_export_digest_follows_no_link_and_keeps_to_the_cap() {
        let t = tempfile::tempdir().unwrap();
        let e = t.path().join("project.ndjson");
        std::fs::write(&e, b"0123456789").unwrap();
        assert!(export_sha256(&e, 10).is_some());
        assert_eq!(export_sha256(&e, 9), None, "past the cap");
        let link = t.path().join("link.ndjson");
        std::os::unix::fs::symlink(&e, &link).unwrap();
        assert_eq!(export_sha256(&link, 10), None, "a link");
        let fifo = t.path().join("fifo.ndjson");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(export_sha256(&fifo, 10), None, "a FIFO");
    }

    /// Review 2 (B R2-4): a commit-graph that a local source carries, with a forged parent, does not
    /// change the ancestry answer: git reads the parents from the commits.
    #[test]
    fn the_ancestry_answer_reads_parents_from_the_commits() {
        let git = |dir: &Path, args: &[&str]| {
            let o = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(o.status.success(), "git {args:?}: {o:?}");
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let repo = tempfile::tempdir().unwrap();
        let r = repo.path();
        git(r, &["init", "-q", "-b", "main"]);
        let mut ids = Vec::new();
        for m in ["a", "b", "c"] {
            git(r, &["commit", "-q", "--allow-empty", "-m", m]);
            ids.push(git(r, &["rev-parse", "HEAD"]));
        }
        git(r, &["checkout", "-q", "--orphan", "other"]);
        git(r, &["commit", "-q", "--allow-empty", "-m", "o"]);
        let orphan = git(r, &["rev-parse", "HEAD"]);
        git(r, &["checkout", "-q", "main"]);
        git(r, &["commit-graph", "write", "--reachable"]);
        // Make b's first parent the orphan in the commit-graph: chunk table, OIDL, CDAT.
        let graph = r.join(".git/objects/info/commit-graph");
        let mut perms = std::fs::metadata(&graph).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o644);
        std::fs::set_permissions(&graph, perms).unwrap();
        let mut data = std::fs::read(&graph).unwrap();
        assert_eq!(&data[..4], b"CGPH");
        let chunk = |id: &[u8]| -> usize {
            (0..=data[6] as usize)
                .map(|i| 8 + 12 * i)
                .find(|o| &data[*o..*o + 4] == id)
                .map(|o| u64::from_be_bytes(data[o + 4..o + 12].try_into().unwrap()) as usize)
                .unwrap()
        };
        let (oidl, cdat) = (chunk(b"OIDL"), chunk(b"CDAT"));
        let index = |hex_id: &str| -> u32 {
            let raw = hex::decode(hex_id).unwrap();
            (0..(cdat - oidl) / 20)
                .find(|i| data[oidl + 20 * i..oidl + 20 * i + 20] == raw[..])
                .unwrap() as u32
        };
        let (b, o) = (index(&ids[1]), index(&orphan));
        let at = cdat + 36 * b as usize + 20;
        data[at..at + 4].copy_from_slice(&o.to_be_bytes());
        std::fs::write(&graph, &data).unwrap();
        let work = tempfile::tempdir().unwrap();
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", FETCH_SCRIPT, "fetch"])
            .arg(r)
            .arg(&ids[2])
            .arg("")
            .arg(&ids[0])
            .arg(&orphan)
            .current_dir(work.path())
            .env("HOME", work.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        // The source's own walk may use its graph and send the wrong objects, and the clone then
        // fails; when it succeeds, the answer comes from the commits.
        let ancestry = std::fs::read_to_string(work.path().join("ancestry")).unwrap_or_default();
        assert!(
            !ancestry.contains(&orphan),
            "a forged graph claimed descent"
        );
        if out.status.success() {
            assert_eq!(
                ancestry,
                format!("{}\n", ids[0]),
                "a forged graph is not read"
            );
        }
    }

    /// Review 3 (B R3-3): a local source that stores a forged commit under another commit's id (B
    /// with the orphan O as its parent) cannot claim descent from O: the clone hashes what it
    /// receives and refuses the source.
    #[test]
    fn a_forged_object_in_a_local_source_claims_nothing() {
        let git = |dir: &Path, args: &[&str]| {
            let o = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(o.status.success(), "git {args:?}: {o:?}");
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let repo = tempfile::tempdir().unwrap();
        let r = repo.path();
        git(r, &["init", "-q", "-b", "main"]);
        let mut ids = Vec::new();
        for m in ["a", "b", "c"] {
            git(r, &["commit", "-q", "--allow-empty", "-m", m]);
            ids.push(git(r, &["rev-parse", "HEAD"]));
        }
        git(r, &["checkout", "-q", "--orphan", "other"]);
        git(r, &["commit", "-q", "--allow-empty", "-m", "o"]);
        let orphan = git(r, &["rev-parse", "HEAD"]);
        git(r, &["checkout", "-q", "main"]);
        let tree = git(r, &["rev-parse", &format!("{}^{{tree}}", ids[1])]);
        let forged = git(r, &["commit-tree", &tree, "-p", &orphan, "-m", "b"]);
        let object = |id: &str| r.join(".git/objects").join(&id[..2]).join(&id[2..]);
        let at = object(&ids[1]);
        let mut perms = std::fs::metadata(&at).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o644);
        std::fs::set_permissions(&at, perms).unwrap();
        std::fs::copy(object(&forged), &at).unwrap();
        let work = tempfile::tempdir().unwrap();
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", FETCH_SCRIPT, "fetch"])
            .arg(r)
            .arg(&ids[2])
            .arg("")
            .arg(&ids[0])
            .arg(&orphan)
            .current_dir(work.path())
            .env("HOME", work.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        let ancestry = std::fs::read_to_string(work.path().join("ancestry")).unwrap_or_default();
        assert!(
            !ancestry.contains(&orphan),
            "a forged object claimed descent: {out:?}"
        );
    }

    /// Only commits QED asked about count as ancestors, whatever else the file holds.
    #[test]
    fn ancestry_is_read_from_the_fetch_steps_file_and_only_for_commits_asked() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("ancestry");
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        std::fs::write(
            &p,
            format!("{b}\nnot-asked\n{a}\n{a}\n{}\n", "c".repeat(40)),
        )
        .unwrap();
        assert_eq!(
            read_ancestry(&p, &[a.clone(), b.clone(), "d".repeat(40)]),
            vec![a.clone(), b.clone()]
        );
        assert!(read_ancestry(&t.path().join("missing"), std::slice::from_ref(&a)).is_empty());
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert!(
            read_ancestry(&link, &[a]).is_empty(),
            "a link is not followed"
        );
    }

    /// The fetch script checks out the commit, writes which of the commits it is asked about the
    /// commit descends from, has the reader it is given write the package name beside the checkout,
    /// keeps going when the reader fails, and prints the commit last, which is what the trusted side
    /// reads from its log.
    #[test]
    fn the_fetch_script_reports_the_reader_s_name_and_ends_with_the_commit() {
        let git = |dir: &Path, args: &[&str]| {
            let o = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(o.status.success(), "git {args:?}: {o:?}");
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(repo.path().join("lakefile.toml"), "name = \"proj\"\n").unwrap();
        git(repo.path(), &["init", "-q"]);
        git(repo.path(), &["add", "-A"]);
        git(repo.path(), &["commit", "-qm", "x"]);
        let commit = git(repo.path(), &["rev-parse", "HEAD"]);
        let tools = tempfile::tempdir().unwrap();
        let stub = |name: &str, body: &str| {
            let p = tools.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
            p.display().to_string()
        };
        let good = stub(
            "good",
            "[ \"$1\" = lake-package ] && [ -f \"$2/lakefile.toml\" ] && echo stub-name",
        );
        let failing = stub("failing", "printf partial; exit 3");
        let stopped =
            "[qed: the lakefile reader stopped with status 3; this run records no package name]";
        for (reader, want, says) in [
            (good.as_str(), Some("stub-name\n"), None),
            (failing.as_str(), None, Some(stopped)),
            ("", None, None),
        ] {
            let work = tempfile::tempdir().unwrap();
            // Standard output and error together, as the step's log holds them.
            let o = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("exec 2>&1; {FETCH_SCRIPT}"), "fetch"])
                .arg(repo.path())
                .arg(&commit)
                .arg(reader)
                .arg(&commit)
                .arg("f".repeat(40))
                .current_dir(work.path())
                .env("HOME", work.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(o.status.success(), "{reader:?}: {o:?}");
            let out = String::from_utf8_lossy(&o.stdout);
            assert_eq!(out.lines().last(), Some(commit.as_str()), "{reader:?}");
            assert_eq!(
                out.lines().rev().find(|l| l.len() == 40),
                Some(commit.as_str()),
                "the line the trusted side reads"
            );
            assert_eq!(
                out.lines()
                    .any(|l| l.starts_with("[qed: the lakefile reader")),
                says.is_some(),
                "{reader:?}: {out}"
            );
            if let Some(line) = says {
                assert!(out.contains(line), "{out}");
            }
            let report = std::fs::read_to_string(work.path().join("lake-package")).ok();
            assert_eq!(report.as_deref(), want, "{reader:?}");
            // A commit is its own ancestor; a commit the repository lacks is not one.
            let ancestry = std::fs::read_to_string(work.path().join("ancestry")).unwrap();
            assert_eq!(ancestry, format!("{commit}\n"), "{reader:?}");
            assert!(work.path().join("src/lakefile.toml").is_file());
        }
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

    const EXPORT: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.33.1"}}}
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

    /// The export the standard-axiom kernels check is written from the file a line at a time,
    /// never held whole, and it is the export QED parsed.
    #[test]
    fn a_restricted_export_is_written_from_the_file() {
        let t = tempfile::tempdir().unwrap();
        let scratch = t.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let plain = t.path().join("plain.ndjson");
        std::fs::write(&plain, EXPORT).unwrap();
        let (path, n, sha) = restrict(&plain, &scratch, Limits::default()).unwrap();
        assert_eq!((path.as_path(), n), (plain.as_path(), 0));
        assert_eq!(sha, qed_core::sha256_hex(EXPORT.as_bytes()));

        let full = t.path().join("full.ndjson");
        std::fs::write(&full, format!("{EXPORT}{AXIOMS}")).unwrap();
        let (path, n, sha) = restrict(&full, &scratch, Limits::default()).unwrap();
        // `P` is no standard axiom either, so all three declarations go; expression lines stay.
        assert_eq!(n, 3);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(sha, qed_core::sha256_hex(&bytes));
        let kept: String = AXIOMS
            .lines()
            .filter(|l| l.starts_with(r#"{"ie""#))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(String::from_utf8(bytes).unwrap(), format!("{EXPORT}{kept}"));

        let link = t.path().join("link.ndjson");
        std::os::unix::fs::symlink(&full, &link).unwrap();
        assert!(restrict(&link, &scratch, Limits::default()).is_err());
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
        };
        assert!(replaced_packages(&[p("mathlib", "aaa"), p("dep", "x")], &env).is_empty());
        assert_eq!(
            replaced_packages(&[p("mathlib", "aaa"), p("batteries", "ccc")], &env),
            ["batteries at ccc (the environment has bbb)"]
        );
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
        assert_eq!(run(Some(2), None, "").0, StepVerdict::Fault);
        assert_eq!(run(None, Some(9), "").0, StepVerdict::Fault);
    }
}
