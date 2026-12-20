//! QED's own reading of a pair's exports, in a child process of the same binary.
//!
//! Parsing a Formal Conjectures pair's two exports (70 and 83 MB) peaked at 229 MiB (#161), and the
//! file the export kernels check is written after one more parse of the solution's export. glibc
//! keeps memory that a parse freed for the process's later use, so the worker, which parsed in its
//! own process, grew until it reached its memory limit and restarted: every 15 to 35 minutes on 19
//! December 2026. A child parses instead. It writes its answer as JSON on its standard output and
//! exits, and its memory goes back to the operating system. A parser bug, or a parse that runs out
//! of memory, ends the child. The worker, which holds the database role, records a fault and goes
//! on.
//!
//! The child is on the trusted side. It is the same executable (`/proc/self/exe`), it gets the same
//! inputs (the paths of the run's files, the limits and the reference table, as JSON on its standard
//! input) and it runs the same functions as the in-process path: [`pair`] and [`super::restrict`].
//! `tests/analyze_child.rs` runs pairs through both and compares their records.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use qed_core::attestation::ExportRef;
use qed_core::run::StepVerdict;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use super::{
    Checked, ExportReads, PairStatement, cpu_ms_self, export_reads, pair_statement, peak_rss_self,
    read_export, record_pair_verdict, restrict, signal_name,
};
use crate::analysis::{self, Finding, PairVerdict};
use crate::delta::{self, DeltaRequest, InMemoryRegistry};
use crate::env::Reference;
use crate::export::{Export, Limits};
use crate::spec::PairStyle;

/// The hidden subcommand that runs a child: `qed-worker analyze`, `qed-verify analyze`.
pub const SUBCOMMAND: &str = "analyze";

/// The schema of a request and of its reply. A child refuses a request of another, and the parent
/// a reply of another.
const SCHEMA: &str = "qed.analysis/v1";

/// The address space of each child by default: about four times the 229 MiB that the largest
/// measured pair needs, with the binary's own mappings.
pub const DEFAULT_MEMORY_BYTES: u64 = 1 << 30;

/// Children at once by default: one, as the worker parsed one pair at a time before. Children
/// count against the worker container's memory, and where the kernel ends every process of a
/// container that runs out (cgroup v2 `memory.oom.group`), the worker goes with them, so
/// `at_once` times the memory of each must fit beside the worker's own.
pub const DEFAULT_AT_ONCE: usize = 1;

/// The largest reply the parent reads. A pair's report is a few KiB.
const MAX_REPLY_BYTES: usize = 16 << 20;

/// The largest reading the parent reads: a statement for each declaration, up to
/// [`delta::MAX_STATEMENT_BYTES`] in all, and a few hundred bytes of hashes for each of up to
/// [`delta::MAX_DECLARATIONS`].
const MAX_READING_BYTES: usize = 64 << 20;

/// How much of what a child wrote to standard error a fault quotes: the end, where a panic's message
/// or Rust's "memory allocation of … failed" is.
const STDERR_TAIL: usize = 4096;

/// Where the pair analysis and the export kernels' files parse exports.
pub struct Analyzer {
    child: Option<Child>,
}

/// The analyzer of a caller that starts no child: in this process, one run at a time
/// ([`super::EXPORT_READS`]).
pub static IN_PROCESS: Analyzer = Analyzer::in_process();

/// Children of one program, each with a limited address space, a fixed number at once. Readings
/// of delta exports have their own turns and address space, so that an interactive reading never
/// waits for a pair analysis, and a hostile export holds only a reading's turn.
struct Child {
    program: PathBuf,
    memory_bytes: u64,
    turns: tokio::sync::Semaphore,
    delta_memory_bytes: u64,
    delta_turns: tokio::sync::Semaphore,
}

impl Analyzer {
    /// Parse in this process, one run at a time ([`super::EXPORT_READS`]).
    pub const fn in_process() -> Analyzer {
        Analyzer { child: None }
    }

    /// Children of this process's own executable, as the kernel started it, `at_once` at a time,
    /// each with `memory_bytes` of address space.
    pub fn this_binary(memory_bytes: u64, at_once: usize) -> Analyzer {
        Analyzer::child(PathBuf::from("/proc/self/exe"), memory_bytes, at_once)
    }

    /// Children of `program`, which must answer [`SUBCOMMAND`] as this binary does. Tests name the
    /// binary Cargo built.
    pub fn child(program: PathBuf, memory_bytes: u64, at_once: usize) -> Analyzer {
        Analyzer {
            child: Some(Child {
                program,
                memory_bytes,
                turns: tokio::sync::Semaphore::new(at_once.max(1)),
                delta_memory_bytes: delta::CHILD_MEMORY_BYTES,
                delta_turns: tokio::sync::Semaphore::new(delta::CHILD_AT_ONCE),
            }),
        }
    }

    /// The same analyzer, with `bytes` of address space for each reading of a delta export.
    pub fn with_delta_memory(mut self, bytes: u64) -> Analyzer {
        if let Some(c) = &mut self.child {
            c.delta_memory_bytes = bytes;
        }
        self
    }

    /// The pair analysis of `request`, and what it used.
    pub(super) async fn pair(
        &self,
        request: &PairRequest<'_>,
        timeout: Duration,
    ) -> (PairReport, Usage) {
        let Some(child) = &self.child else {
            return in_process(|turn| pair(request, turn)).await;
        };
        match child.ask(Ask::Pair(request), timeout, Turns::Pairs).await {
            Ok((Answer::Pair(report), usage)) => (*report, usage),
            Ok((Answer::Restrict(_) | Answer::Delta(_), usage)) => (
                PairReport::fault("the analysis answered another request".into()),
                usage,
            ),
            Err((reason, usage)) => (PairReport::fault(reason), usage),
        }
    }

    /// The file an export kernel checks ([`super::restrict`]).
    pub(super) async fn restrict(
        &self,
        request: &RestrictRequest,
        timeout: Duration,
    ) -> Result<Checked, String> {
        let Some(child) = &self.child else {
            return in_process(|turn| request.run(turn)).await.0;
        };
        match child
            .ask(Ask::Restrict(request), timeout, Turns::Pairs)
            .await
        {
            Ok((Answer::Restrict(checked), _)) => checked,
            Ok((Answer::Pair(_) | Answer::Delta(_), _)) => {
                Err("the analysis answered another request".into())
            }
            Err((reason, _)) => Err(reason),
        }
    }

    /// The reading of a submitted delta export (ADR 0056, Work 3), and what it used. It runs only
    /// in a child, which holds itself to [`delta::CPU_SECONDS`] of CPU and its own address space,
    /// in turns of its own; under `QED_ANALYSIS=in-process` nothing would limit it, so there is no
    /// reading. A child that reaches its memory or CPU, or does not finish in `timeout`, gives no
    /// reading and `Err` says why. The table must have the request's `name_table_sha256`, which
    /// this process checks once for each table file. The request carries the registry modules of
    /// the submission's closure.
    pub async fn delta(
        &self,
        request: &DeltaRequest,
        timeout: Duration,
    ) -> (Result<delta::Outcome, String>, Usage) {
        let Some(child) = &self.child else {
            return (
                Err("a delta export is read only in an analysis child, and QED_ANALYSIS is in-process".into()),
                Usage::default(),
            );
        };
        let table = request.table.clone();
        let sha = request.name_table_sha256.clone();
        let checked =
            tokio::task::spawn_blocking(move || crate::name_table::check_sha256(&table, &sha))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
        if let Err(e) = checked {
            return (Err(e), Usage::default());
        }
        match child
            .ask(Ask::Delta(request), timeout, Turns::Readings)
            .await
        {
            Ok((Answer::Delta(outcome), usage)) => (Ok(*outcome), usage),
            Ok((_, usage)) => (Err("the analysis answered another request".into()), usage),
            Err((reason, usage)) => (Err(reason), usage),
        }
    }
}

/// What a trusted step used, for its record. A child reports its own CPU time and peak memory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub wall_ms: u64,
    pub cpu_ms: u64,
    pub peak_memory_bytes: u64,
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// `f` in this process, in its turn at [`super::EXPORT_READS`], and what it used.
async fn in_process<T>(f: impl FnOnce(&ExportReads) -> T) -> (T, Usage) {
    let turn = export_reads().await;
    let started = Instant::now();
    let cpu = cpu_ms_self();
    let out = f(&turn);
    let usage = Usage {
        wall_ms: ms(started.elapsed()),
        cpu_ms: cpu_ms_self().saturating_sub(cpu),
        peak_memory_bytes: peak_rss_self(),
    };
    (out, usage)
}

/// What the pair analysis reads: the run's two exports and their describe lines, and what the
/// pair's spec asks of them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PairRequest<'a> {
    pub challenge_export: PathBuf,
    pub solution_export: PathBuf,
    pub challenge_described: PathBuf,
    pub solution_described: PathBuf,
    pub limits: Limits,
    pub reference: Cow<'a, Reference>,
    pub style: PairStyle,
    pub target: String,
    pub target_module: String,
    /// The names the solution's theorem may have: the spec's candidates, or the target when it
    /// names none.
    pub candidates: Vec<String>,
    pub theorem_names: Vec<String>,
}

/// What the file an export kernel checks is written from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct RestrictRequest {
    pub export: PathBuf,
    pub scratch: PathBuf,
    pub limits: Limits,
    pub standard_axioms_only: bool,
}

impl RestrictRequest {
    fn run(&self, turn: &ExportReads) -> Result<Checked, String> {
        restrict(
            &self.export,
            &self.scratch,
            self.limits,
            self.standard_axioms_only,
            turn,
        )
    }
}

/// An export as the analysis parsed it: its [`ExportRef`] without its role and whether it is kept,
/// which the parent decides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Parsed {
    pub sha256: String,
    pub bytes: u64,
    pub format_version: String,
    pub declarations: u64,
}

impl Parsed {
    pub fn of(e: &Export) -> Parsed {
        Parsed {
            sha256: e.sha256.clone(),
            bytes: e.bytes,
            format_version: e.meta.format_version.clone(),
            declarations: e.consts.len() as u64,
        }
    }

    pub fn export_ref(&self, role: &str, stored: bool) -> ExportRef {
        ExportRef {
            role: role.into(),
            sha256: self.sha256.clone(),
            bytes: self.bytes,
            format_version: self.format_version.clone(),
            declarations: self.declarations,
            stored,
        }
    }
}

/// What the pair analysis found, the same wherever it ran.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct PairReport {
    /// The challenge's export, when it parsed.
    pub challenge: Option<Parsed>,
    /// The solution's export, when it parsed.
    pub solution: Option<Parsed>,
    pub verdict: StepVerdict,
    pub reason: String,
    pub outputs: BTreeMap<String, Value>,
    /// The step's log after its command line.
    pub log: String,
    pub pair: Option<PairVerdict>,
    pub statement: Option<PairStatement>,
    pub reference_constants: u64,
}

impl PairReport {
    /// A step that faulted before it read anything: the child gave no answer.
    fn fault(reason: String) -> PairReport {
        PairReport {
            challenge: None,
            solution: None,
            verdict: StepVerdict::Fault,
            reason,
            outputs: BTreeMap::new(),
            log: String::new(),
            pair: None,
            statement: None,
            reference_constants: 0,
        }
    }
}

/// QED's own reading of a pair's two exports: both parse, each passes the core check, and the
/// solution proves the target (or the same names) as the pair's style asks.
pub(super) fn pair(request: &PairRequest<'_>, turn: &ExportReads) -> PairReport {
    let ce = read_export(&request.challenge_export, request.limits, turn);
    let se = read_export(&request.solution_export, request.limits, turn);
    // Display data only: a describe file that cannot be read leaves the statement without the
    // declaration's own binder names.
    let ch_desc = analysis::read_described(&request.challenge_described).unwrap_or_default();
    let sol_desc = analysis::read_described(&request.solution_described).unwrap_or_default();
    let mut report = PairReport {
        challenge: ce.as_ref().ok().map(Parsed::of),
        solution: se.as_ref().ok().map(Parsed::of),
        ..PairReport::fault(String::new())
    };
    let mut log = Vec::new();
    let described = [ch_desc.as_slice(), sol_desc.as_slice()];
    let (verdict, reason, outputs) =
        pair_findings(ce, se, described, request, &mut log, &mut report);
    report.verdict = verdict;
    report.reason = reason;
    report.outputs = outputs;
    // Every line is made by `format!`, so the log is UTF-8.
    report.log = String::from_utf8_lossy(&log).into_owned();
    report
}

/// The verdict, reason and outputs of the analyze step; `report` takes the pair's verdict, its
/// statement and the reference constants compared.
fn pair_findings(
    ce: Result<Export, String>,
    se: Result<Export, String>,
    [ch_desc, sol_desc]: [&[analysis::Described]; 2],
    request: &PairRequest<'_>,
    log: &mut Vec<u8>,
    report: &mut PairReport,
) -> (StepVerdict, String, BTreeMap<String, Value>) {
    let mut out = BTreeMap::new();
    let (ce, se) = match (ce, se) {
        (Ok(c), Ok(s)) => (c, s),
        (Err(e), _) => return (StepVerdict::Fault, format!("challenge: {e}"), out),
        (_, Err(e)) => return (StepVerdict::Fault, format!("solution: {e}"), out),
    };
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
    let reference = request.reference.as_ref();
    for e in [&ce, &se] {
        match analysis::check_core(e, reference) {
            Ok(n) => report.reference_constants += n,
            Err(Finding::Rejected(m)) | Err(Finding::Fault(m)) => {
                return (StepVerdict::Rejected, m, out);
            }
        }
    }
    log.extend_from_slice(
        format!(
            "{} constants compared with the toolchain's own: identical\n",
            report.reference_constants
        )
        .as_bytes(),
    );
    let target = &request.target;
    let result = match request.style {
        PairStyle::Statement => {
            analysis::check_pair(&ce, &se, target, &request.candidates, reference).map(|v| vec![v])
        }
        PairStyle::SameName => {
            analysis::check_same_name(&ce, &se, &request.theorem_names, reference)
        }
    };
    match result {
        Ok(vs) => {
            let Some(v) = vs.into_iter().next() else {
                return (StepVerdict::Fault, "the check named no theorem".into(), out);
            };
            record_pair_verdict(&v, target, &mut out, log);
            report.statement = Some(pair_statement(
                &ce,
                &se,
                ch_desc,
                sol_desc,
                target,
                &request.target_module,
                &v,
            ));
            report.pair = Some(v);
            (StepVerdict::Ok, String::new(), out)
        }
        Err(Finding::Rejected(m)) => (StepVerdict::Rejected, m, out),
        Err(Finding::Fault(m)) => (StepVerdict::Fault, m, out),
    }
}

/// A request as the parent writes it.
#[derive(Serialize)]
struct Envelope<'a> {
    schema: &'static str,
    /// The address space the child holds itself to before it reads an export.
    address_space: u64,
    ask: Ask<'a>,
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "request", rename_all = "snake_case")]
enum Ask<'a> {
    Pair(&'a PairRequest<'a>),
    Restrict(&'a RestrictRequest),
    Delta(&'a DeltaRequest),
}

/// A request as the child reads it: the schema first, so that a request of another schema is
/// refused as such.
#[derive(Deserialize)]
struct Received {
    schema: String,
    address_space: Option<u64>,
    ask: Value,
}

#[derive(Deserialize)]
#[serde(tag = "kind", content = "request", rename_all = "snake_case")]
enum Asked {
    Pair(Box<PairRequest<'static>>),
    Restrict(RestrictRequest),
    Delta(Box<DeltaRequest>),
}

/// A child's reply.
#[derive(Serialize, Deserialize)]
struct Reply {
    schema: String,
    answer: Answer,
    usage: Usage,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", content = "answer", rename_all = "snake_case")]
enum Answer {
    Pair(Box<PairReport>),
    Restrict(Result<Checked, String>),
    Delta(Box<delta::Outcome>),
}

/// Whose turns a child takes.
#[derive(Clone, Copy)]
enum Turns {
    Pairs,
    Readings,
}

impl Child {
    /// Ask a child, in one of this analyzer's turns of `turns`. `Err` says why there is no answer.
    async fn ask(
        &self,
        ask: Ask<'_>,
        timeout: Duration,
        turns: Turns,
    ) -> Result<(Answer, Usage), (String, Usage)> {
        let (memory, semaphore, max_reply) = match turns {
            Turns::Pairs => (self.memory_bytes, &self.turns, MAX_REPLY_BYTES),
            Turns::Readings => (
                self.delta_memory_bytes,
                &self.delta_turns,
                MAX_READING_BYTES,
            ),
        };
        let body = serde_json::to_vec(&Envelope {
            schema: SCHEMA,
            address_space: memory,
            ask,
        })
        .map_err(|e| {
            (
                format!("the analysis request could not be written: {e}"),
                Usage::default(),
            )
        })?;
        let _turn = semaphore.acquire().await.ok();
        let started = Instant::now();
        let reply = tokio::time::timeout(timeout, self.run(&body, memory, max_reply)).await;
        let wall_ms = ms(started.elapsed());
        let failed = |reason: String| {
            Err((
                reason,
                Usage {
                    wall_ms,
                    ..Usage::default()
                },
            ))
        };
        match reply {
            Err(_) => failed(format!(
                "the analysis did not finish in {} s",
                timeout.as_secs()
            )),
            Ok(Err(reason)) => failed(reason),
            Ok(Ok(reply)) => Ok((
                reply.answer,
                Usage {
                    wall_ms,
                    ..reply.usage
                },
            )),
        }
    }

    /// Start a child, give it `body` and read its reply. A child still running when this future
    /// is dropped (the timeout) is killed.
    async fn run(&self, body: &[u8], memory: u64, max_reply: usize) -> Result<Reply, String> {
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.arg(SUBCOMMAND)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // The child limits itself (`limit_self`), so nothing runs between fork and exec and the
        // standard library can start it without copying this process.
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("the analysis could not start: {e}"))?;
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err("the analysis could not start: a pipe to it is missing".into());
        };
        let write = async move {
            // A child that stops early closes its end: its exit status says why.
            let _ = stdin.write_all(body).await;
        };
        let (_, out, err, status) = tokio::join!(
            write,
            read_bounded(stdout, max_reply),
            read_tail(stderr, STDERR_TAIL),
            child.wait()
        );
        let status = status.map_err(|e| format!("the analysis could not be waited for: {e}"))?;
        let err = err.unwrap_or_default();
        let said = String::from_utf8_lossy(&err);
        if !status.success() {
            return Err(stopped(status, said.trim(), memory));
        }
        let out = out.map_err(|e| format!("the analysis's answer could not be read: {e}"))?;
        let reply: Reply = serde_json::from_slice(&out)
            .map_err(|e| format!("the analysis gave an answer QED cannot read: {e}"))?;
        if reply.schema != SCHEMA {
            return Err(format!(
                "the analysis answered in {}, not {SCHEMA}",
                reply.schema
            ));
        }
        Ok(reply)
    }
}

/// Hold this process to `memory` bytes of address space, write no core file, and be first in
/// line for the kernel's out-of-memory killer where it picks one process. A container whose
/// `memory.oom.group` is set loses all of its processes at once, so the address space is the bound
/// that keeps a child from taking the worker with it.
fn limit_self(memory: u64) -> std::io::Result<()> {
    let mut current = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit and setrlimit read and write only the `rlimit` values on this stack frame.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_AS, &mut current) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // Lowering a limit is always allowed; the hard limit may already be lower than `memory`.
        let cap = memory.min(current.rlim_max);
        let limit = libc::rlimit {
            rlim_cur: cap,
            rlim_max: cap,
        };
        if libc::setrlimit(libc::RLIMIT_AS, &limit) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let no_core = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        let _ = libc::setrlimit(libc::RLIMIT_CORE, &no_core);
    }
    // Raising one's own score needs no privilege. Without /proc the child keeps the worker's.
    let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
    Ok(())
}

/// This process's peak resident memory since it started this program: VmHWM, which exec resets.
/// `getrusage` would count what the parent held when it started the child too.
fn peak_resident_since_exec() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|l| l.strip_prefix("VmHWM:"))
                .and_then(|v| v.trim().strip_suffix("kB"))
                .and_then(|v| v.trim().parse::<u64>().ok())
        })
        .map_or_else(peak_rss_self, |kb| kb << 10)
}

/// Why a child that exited without an answer did.
fn stopped(status: ExitStatus, stderr: &str, memory: u64) -> String {
    use std::os::unix::process::ExitStatusExt;
    let how = match (status.code(), status.signal()) {
        (Some(code), _) => format!("exited with {code}"),
        (None, Some(sig)) => format!("was ended by {}", signal_name(sig)),
        (None, None) => "stopped".into(),
    };
    // Rust prints this when an allocation fails, then aborts.
    let memory = if stderr.contains("memory allocation of") {
        format!(" when it reached its {} MiB of memory", memory >> 20)
    } else {
        String::new()
    };
    if stderr.is_empty() {
        format!("the analysis {how}{memory}")
    } else {
        format!("the analysis {how}{memory}: {stderr}")
    }
}

/// All of `r`, or an error when it is longer than `max` bytes. It reads to the end either way,
/// so that the child never waits on a full pipe.
async fn read_bounded(mut r: impl AsyncRead + Unpin, max: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 << 10];
    let mut longer = false;
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        if out.len() + n > max {
            longer = true;
            out = Vec::new();
        } else if !longer {
            out.extend_from_slice(&buf[..n]);
        }
    }
    if longer {
        return Err(std::io::Error::other(format!(
            "it is longer than {max} bytes"
        )));
    }
    Ok(out)
}

/// The last `keep` bytes of `r`, read to its end.
async fn read_tail(mut r: impl AsyncRead + Unpin, keep: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 4096];
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() > keep {
            out.drain(..out.len() - keep);
        }
    }
    Ok(out)
}

/// `<binary> analyze`: read one request from standard input, write the answer to standard output
/// and exit. Exits 0 with an answer and 2 without one. A panic exits 101, and a failed allocation
/// aborts; the parent records each as a fault with the end of standard error.
pub fn child_main() -> ! {
    let input = std::io::stdin().lock();
    let limit = |memory: u64, cpu: Option<u64>| {
        limit_self(memory)?;
        match cpu {
            Some(seconds) => limit_cpu(seconds),
            None => Ok(()),
        }
    };
    let code = match answer_one(input, std::io::stdout().lock(), limit) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("qed analyze: {e:#}");
            2
        }
    };
    std::process::exit(code)
}

/// Hold this process to `seconds` of CPU: the kernel sends SIGXCPU when it has used them, and
/// SIGKILL a second later.
fn limit_cpu(seconds: u64) -> std::io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: seconds as libc::rlim_t,
        rlim_max: (seconds + 1) as libc::rlim_t,
    };
    // SAFETY: setrlimit reads only the `rlimit` value on this stack frame.
    if unsafe { libc::setrlimit(libc::RLIMIT_CPU, &limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Read one request from `input`, hold this process to the address space it names with `limit`
/// (and, for a delta export's reading, to [`delta::CPU_SECONDS`] of CPU), and write the answer to
/// `output`.
fn answer_one(
    input: impl Read,
    mut output: impl Write,
    limit: impl FnOnce(u64, Option<u64>) -> std::io::Result<()>,
) -> anyhow::Result<()> {
    let received: Received = serde_json::from_reader(std::io::BufReader::new(input))?;
    anyhow::ensure!(
        received.schema == SCHEMA,
        "the request is in {}, not {SCHEMA}",
        received.schema
    );
    let address_space = received
        .address_space
        .ok_or_else(|| anyhow::anyhow!("the request names no address space"))?;
    // The limits hold before the request is read into its type, as they did before readings of
    // delta exports, which the kind names.
    let delta = received.ask.get("kind").and_then(Value::as_str) == Some("delta");
    limit(address_space, delta.then_some(delta::CPU_SECONDS))
        .map_err(|e| anyhow::anyhow!("the analysis could not limit its memory: {e}"))?;
    let asked: Asked = serde_json::from_value(received.ask)?;
    anyhow::ensure!(
        delta == matches!(asked, Asked::Delta(_)),
        "the request's kind does not match it"
    );
    // The child holds only its own memory, so its parse waits for no other run.
    let turn = ExportReads::own_process();
    let started = Instant::now();
    let answer = match asked {
        Asked::Pair(request) => Answer::Pair(Box::new(pair(&request, &turn))),
        Asked::Restrict(request) => Answer::Restrict(request.run(&turn)),
        Asked::Delta(request) => Answer::Delta(Box::new(delta::read(
            &request,
            &InMemoryRegistry::new(request.registry.clone()),
        ))),
    };
    let usage = Usage {
        wall_ms: ms(started.elapsed()),
        cpu_ms: cpu_ms_self(),
        peak_memory_bytes: peak_resident_since_exec(),
    };
    let reply = Reply {
        schema: SCHEMA.into(),
        answer,
        usage,
    };
    serde_json::to_writer(&mut output, &reply)?;
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the parent writes, the child reads, for both kinds of request.
    #[test]
    fn a_request_reads_back_as_it_was_written() {
        let reference = Reference {
            toolchain: "leanprover/lean4:v4.33.1".into(),
            lean_githash: "x".into(),
            export_sha256: "e".into(),
            constants: BTreeMap::from([("Nat".to_string(), "h".to_string())]),
        };
        let pair = PairRequest {
            challenge_export: "/w/exports/challenge.ndjson".into(),
            solution_export: "/w/exports/solution.ndjson".into(),
            challenge_described: "/w/c.jsonl".into(),
            solution_described: "/w/s.jsonl".into(),
            limits: Limits::default(),
            reference: Cow::Borrowed(&reference),
            style: PairStyle::SameName,
            target: "T".into(),
            target_module: "QedStatement".into(),
            candidates: vec!["S".into()],
            theorem_names: vec!["A".into(), "B".into()],
        };
        let body = serde_json::to_vec(&Envelope {
            schema: SCHEMA,
            address_space: 1 << 30,
            ask: Ask::Pair(&pair),
        })
        .unwrap();
        let read: Received = serde_json::from_slice(&body).unwrap();
        assert_eq!(read.schema, SCHEMA);
        assert_eq!(read.address_space, Some(1 << 30));
        let Asked::Pair(back) = serde_json::from_value(read.ask).unwrap() else {
            panic!("not a pair request")
        };
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&pair).unwrap()
        );
        let restrict = RestrictRequest {
            export: "/w/exports/solution.ndjson".into(),
            scratch: "/w/scratch".into(),
            limits: Limits::default(),
            standard_axioms_only: true,
        };
        let body = serde_json::to_vec(&Envelope {
            schema: SCHEMA,
            address_space: 1 << 30,
            ask: Ask::Restrict(&restrict),
        })
        .unwrap();
        let read: Received = serde_json::from_slice(&body).unwrap();
        let Asked::Restrict(back) = serde_json::from_value(read.ask).unwrap() else {
            panic!("not a restrict request")
        };
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&restrict).unwrap()
        );
    }

    /// A child refuses a request of another schema, and writes nothing.
    #[test]
    fn a_child_refuses_another_schema() {
        let mut out = Vec::new();
        let err = answer_one(
            &br#"{"schema":"qed.analysis/v0","ask":{"kind":"restrict","request":{}}}"#[..],
            &mut out,
            |_, _| panic!("a request of another schema set a limit"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("qed.analysis/v0"), "{err}");
        assert!(out.is_empty());
    }

    /// A child limits itself to the address space the request names before it reads an export,
    /// and refuses a request that names none.
    #[test]
    fn a_child_takes_its_limit_from_the_request() {
        let request = |address_space: &str| {
            format!(
                r#"{{"schema":"{SCHEMA}",{address_space}"ask":{{"kind":"restrict","request":{{"export":"/nonexistent/solution.ndjson","scratch":"/nonexistent","limits":{},"standard_axioms_only":false}}}}}}"#,
                serde_json::to_string(&Limits::default()).unwrap()
            )
        };
        let mut limited = None;
        let mut out = Vec::new();
        answer_one(
            request(r#""address_space":268435456,"#).as_bytes(),
            &mut out,
            |m, cpu| {
                assert_eq!(
                    cpu, None,
                    "a restrict request is not held to the reader's CPU"
                );
                limited = Some(m);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(limited, Some(256 << 20));
        let reply: Reply = serde_json::from_slice(&out).unwrap();
        assert!(matches!(reply.answer, Answer::Restrict(Err(_))));
        let err = answer_one(request("").as_bytes(), Vec::new(), |_, _| {
            panic!("a request without an address space set a limit")
        })
        .unwrap_err();
        assert!(err.to_string().contains("no address space"), "{err}");
    }

    /// A delta export's reading holds the child to the reader's CPU as well as its memory, and
    /// answers with the reader's outcome.
    #[test]
    fn a_delta_reading_is_held_to_the_readers_cpu() {
        let req = DeltaRequest {
            export: "/nonexistent/export.ndjson".into(),
            table: "/nonexistent/table".into(),
            name_table_sha256: "0".repeat(64),
            image: "img".into(),
            environment: "env".into(),
            lean_version: "4.33.1".into(),
            lean_githash: "abc".into(),
            registry_imports: BTreeMap::new(),
            registry: vec![],
            statements: vec![],
            target: None,
            namespace: BTreeMap::new(),
            canonical_out: None,
            entries_out: None,
        };
        let body = serde_json::to_vec(&Envelope {
            schema: SCHEMA,
            address_space: 1 << 30,
            ask: Ask::Delta(&req),
        })
        .unwrap();
        let mut cpu = None;
        let mut out = Vec::new();
        answer_one(&body[..], &mut out, |_, c| {
            cpu = Some(c);
            Ok(())
        })
        .unwrap();
        assert_eq!(cpu, Some(Some(delta::CPU_SECONDS)));
        let reply: Reply = serde_json::from_slice(&out).unwrap();
        let Answer::Delta(outcome) = reply.answer else {
            panic!("not a delta answer");
        };
        assert!(
            matches!(*outcome, delta::Outcome::Fault { .. }),
            "{outcome:?}"
        );
        // The limits hold before the request is read into its type, for a pair as before: a
        // request of no known kind is limited first, then refused.
        let mut limited = None;
        let unknown = format!(
            r#"{{"schema":"{SCHEMA}","address_space":268435456,"ask":{{"kind":"other","request":{{}}}}}}"#
        );
        let err = answer_one(unknown.as_bytes(), Vec::new(), |m, c| {
            limited = Some((m, c));
            Ok(())
        })
        .unwrap_err();
        assert_eq!(limited, Some((256 << 20, None)), "{err}");
        // A worker that analyses in process reads no delta export: nothing would limit it.
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let (out, _) = rt.block_on(Analyzer::in_process().delta(&req, Duration::from_secs(5)));
        assert!(out.unwrap_err().contains("only in an analysis child"));
        // A table whose bytes are not the ones the request names is no table to read: the worker
        // checks it before any child starts (here, a child program that does not exist).
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("table");
        std::fs::write(&table, b"a table").unwrap();
        let req = DeltaRequest { table, ..req };
        let child = Analyzer::child("/nonexistent/qed-verify".into(), 1 << 30, 1);
        let (out, _) = rt.block_on(child.delta(&req, Duration::from_secs(5)));
        let err = out.unwrap_err();
        assert!(err.contains("SHA-256"), "{err}");
    }

    /// A child that runs out of memory says so, with the limit, in the step's reason.
    #[test]
    fn a_memory_stop_names_the_limit() {
        use std::os::unix::process::ExitStatusExt;
        let why = stopped(
            ExitStatus::from_raw(6),
            "memory allocation of 1048576 bytes failed",
            256 << 20,
        );
        assert_eq!(
            why,
            "the analysis was ended by SIGABRT when it reached its 256 MiB of memory: memory allocation of 1048576 bytes failed"
        );
        assert_eq!(
            stopped(ExitStatus::from_raw(2 << 8), "", 1 << 30),
            "the analysis exited with 2"
        );
    }

    #[tokio::test]
    async fn a_reply_longer_than_the_bound_is_refused_after_it_is_read() {
        let long = [b'x'; 100];
        assert!(read_bounded(&long[..], 99).await.is_err());
        assert_eq!(read_bounded(&long[..], 100).await.unwrap().len(), 100);
        assert_eq!(read_tail(&long[..], 10).await.unwrap(), vec![b'x'; 10]);
    }
}
