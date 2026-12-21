//! `qed-verify slot --role <role>`: the trusted entrypoint of a ready sandbox (ADR 0055,
//! decisions 2 to 4; docs/verification.md, "Slots").
//!
//! A slot pod starts this command before any lease. It loads the role's trusted state, then
//! blocks on its standard input for one framed request ([`frame`]): the plan of one command, its
//! inputs with their SHA-256, and a key for this lease alone. It checks the request against its
//! role, runs the command once, and writes the command's outputs and its result as frames sealed
//! under that key on standard output. Standard error is the step's log. Then it exits, with the
//! command's own exit code, and the worker deletes the pod: no slot serves a second request.
//!
//! Containerd writes a container's standard output to the node's pod log whether or not anyone
//! is attached, so sealing keeps a run's outputs there as ciphertext only. Standard input is not
//! logged. The exit code the worker records comes from the container's status in the API server;
//! the result frame only has to agree with it.

pub mod frame;
mod role;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub use role::{KernelMode, RoleKind};

use frame::{AnswerWriter, FAULT_EXIT, Fault, SlotResult};

/// How long a request may take to arrive once its first byte came. Before that the slot waits
/// for its lease for as long as its pod lives.
pub const REQUEST_SECS: u64 = 120;

/// What a step needs to run in a slot, as the trusted pipeline sets it on a command
/// (`local::Command::slot`). An executor without slots runs the command as it is; one with slots
/// may run this plan instead, and runs the command when the slot cannot serve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub role: RoleKind,
    /// The environment the step runs in; a slot pool serves one.
    pub environment: String,
    /// The step's name in the run's record, such as `kernel:nanoda`.
    pub step: String,
    /// For a kernel role: the kernel's name in the environment's profile.
    pub kernel: String,
    /// The command, with `{input:<name>}` where an input's path goes. Its first word is the
    /// binary the pool's slots load before their lease.
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub inputs: Vec<PlanInput>,
}

/// One input of a [`Plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanInput {
    /// `[a-z0-9_-]{1,64}`.
    pub name: String,
    pub source: PlanSource,
    /// Its text names other inputs as `{input:<name>}`, which the slot replaces with their paths.
    pub template: bool,
}

/// Where an input's bytes come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanSource {
    /// A file under the run's directory.
    File(PathBuf),
    /// Bytes the pipeline made.
    Bytes(Vec<u8>),
}

/// How a slot served a step, as the step's record says (`outputs.slot`) and the run's attestation
/// carries it. The step record's sandbox is [`Placement::sandbox`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Placement {
    /// `slot:<runtime class>`.
    pub sandbox: String,
    pub role: String,
    /// The pool's identity (ADR 0055, decision 3; docs/verification.md, "Slots").
    pub pool: String,
    pub pod: String,
    /// The lease, as `slot_leases` has it. The run is recorded only with the lease recorded in the
    /// same transaction.
    pub lease: uuid::Uuid,
    pub generation: i64,
    /// How long the slot was ready before its lease.
    pub ready_ms: u64,
    /// From the attach to the slot's result frame.
    pub attach_ms: u64,
    /// From the result frame to the exit the worker watched.
    pub exit_to_watch_ms: u64,
}

/// The placeholder of input `name` in a plan.
pub fn placeholder(name: &str) -> String {
    format!("{{input:{name}}}")
}

/// What `qed-verify slot` was started with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub role: String,
    /// For a kernel role: the kernel's name and binary, and how the slot runs it.
    pub kernel: Option<String>,
    pub binary: Option<PathBuf>,
    pub mode: KernelMode,
    /// Operator-selected library pins and ordered import roots, before any request.
    pub resident: Option<String>,
    /// The digest of the import closure the slot loaded before its lease (`--closure`); `None`
    /// for a self-contained export. A request must name the same, or none when this is `None`.
    pub closure: Option<String>,
}

/// Run a slot: prepare the role, read one request, serve it and answer. Returns the exit code.
pub fn main(args: &Args) -> i32 {
    forbid_inspection();
    let stdout = std::io::stdout().lock();
    serve_streams(args, std::io::stdin(), stdout, &mut std::io::stderr())
}

/// What [`main`] does, on any streams: prepare the role named in `args`, read one request from
/// `input`, serve it and answer on `output`, with the log on `log`. Returns the exit code. A
/// worker's tests run slots in their own process with it.
pub fn serve_streams(
    args: &Args,
    input: impl Read + Send + 'static,
    output: impl Write,
    log: &mut dyn Write,
) -> i32 {
    let mut role = match role::from_args(args) {
        Ok(role) => role,
        Err(e) => {
            let _ = writeln!(log, "qed-slot: {e:#}");
            return FAULT_EXIT;
        }
    };
    let started = Instant::now();
    if let Err(e) = role.prepare(log) {
        let _ = writeln!(
            log,
            "qed-slot: the role's trusted state could not be loaded: {e:#}"
        );
        return FAULT_EXIT;
    }
    let _ = writeln!(
        log,
        "qed-slot: ready as {} after {} ms",
        role.kind().as_str(),
        started.elapsed().as_millis()
    );
    let _ = log.flush();
    let mut input = Deadlined::of(input, Duration::from_secs(REQUEST_SECS));
    serve(
        role.as_mut(),
        args.closure.as_deref(),
        &mut input,
        output,
        log,
    )
}

/// A slot's standard input: read up to the request's end, then asked whether more came.
pub(crate) trait Stdin: Read {
    /// Bytes that came after the request so far, without waiting for more.
    fn trailing(&mut self) -> Result<(), Fault>;
}

impl Stdin for &[u8] {
    fn trailing(&mut self) -> Result<(), Fault> {
        match self.len() {
            0 => Ok(()),
            n => Err(Fault::Trailing(n as u64)),
        }
    }
}

/// Read one request from `input`, serve it with `role` and answer on `output`. `closure` is the
/// import closure the slot loaded, which the request must name.
pub(crate) fn serve(
    role: &mut dyn role::Role,
    closure: Option<&str>,
    input: &mut impl Stdin,
    output: impl Write,
    log: &mut dyn Write,
) -> i32 {
    let caps = role.kind().caps();
    let (header, key, inputs) = match role::read(input, &caps) {
        Ok(r) => r,
        Err(e) => {
            // No key, or none to trust: the worker sees no result and runs the step elsewhere.
            let _ = writeln!(log, "qed-slot: the request was refused: {e}");
            return FAULT_EXIT;
        }
    };
    if let Err(e) = input.trailing() {
        let _ = writeln!(log, "qed-slot: the request was refused: {e}");
        return FAULT_EXIT;
    }
    let mut answer = match AnswerWriter::start(output, &key, header.lease, header.generation, caps)
    {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(log, "qed-slot: the answer could not be started: {e}");
            return FAULT_EXIT;
        }
    };
    drop(key);
    let fault = |answer: AnswerWriter<_>, log: &mut dyn Write, why: String| {
        let _ = writeln!(log, "qed-slot: {why}");
        let result = SlotResult {
            fault: Some(why),
            ..Default::default()
        };
        let _ = answer.result(&result);
        FAULT_EXIT
    };
    if header.closure.as_deref() != closure {
        return fault(
            answer,
            log,
            format!(
                "the request names closure {:?} and this slot loaded {:?}",
                header.closure, closure
            ),
        );
    }
    if let Err(why) = role.admit(&header) {
        return fault(
            answer,
            log,
            format!("the request is not this slot's: {why}"),
        );
    }
    let served = role.serve(&header, inputs, log);
    // Whatever came on standard input while the command ran makes its result void.
    if let Err(e) = input.trailing() {
        return fault(answer, log, e.to_string());
    }
    for (name, bytes) in &served.outputs {
        if let Err(e) = answer.output(name, bytes) {
            return fault(answer, log, format!("output {name}: {e:#}"));
        }
    }
    let status = served.result.exit_status();
    match answer.result(&served.result) {
        Ok(()) => status,
        Err(e) => {
            let _ = writeln!(log, "qed-slot: the answer could not be written: {e}");
            FAULT_EXIT
        }
    }
}

/// Keep the command this slot runs, which runs as the same user, from reading the slot's memory
/// (the lease's key) or its descriptors through `/proc` or `ptrace`.
fn forbid_inspection() {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: prctl(PR_SET_DUMPABLE, 0) takes integer arguments only and changes a flag of
        // this process; it reads and writes no memory of ours.
        let r = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
        if r != 0 {
            eprintln!(
                "qed-slot: could not mark the process undumpable: {}",
                std::io::Error::last_os_error()
            );
        }
    }
}

/// Standard input read by a thread of its own, so that a request that started has
/// [`REQUEST_SECS`] to finish. Before its first byte the slot waits as long as its pod lives.
pub(crate) struct Deadlined {
    rx: mpsc::Receiver<std::io::Result<Vec<u8>>>,
    buf: Vec<u8>,
    at: usize,
    window: Duration,
    deadline: Option<Instant>,
    eof: bool,
}

impl Deadlined {
    pub(crate) fn of(mut source: impl Read + Send + 'static, window: Duration) -> Deadlined {
        let (tx, rx) = mpsc::sync_channel(16);
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 1 << 16];
            loop {
                match source.read(&mut buf) {
                    Ok(0) => {
                        let _ = tx.send(Ok(Vec::new()));
                        return;
                    }
                    Ok(n) => {
                        if tx.send(Ok(buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                }
            }
        });
        Deadlined {
            rx,
            buf: Vec::new(),
            at: 0,
            window,
            deadline: None,
            eof: false,
        }
    }
}

impl Stdin for Deadlined {
    fn trailing(&mut self) -> Result<(), Fault> {
        if self.at < self.buf.len() {
            return Err(Fault::Trailing((self.buf.len() - self.at) as u64));
        }
        match self.rx.try_recv() {
            Ok(Ok(chunk)) if chunk.is_empty() => {
                self.eof = true;
                Ok(())
            }
            Ok(Ok(chunk)) => Err(Fault::Trailing(chunk.len() as u64)),
            Ok(Err(e)) => Err(Fault::Io(e.to_string())),
            Err(_) => Ok(()),
        }
    }
}

impl Read for Deadlined {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.buf.len() {
            if self.eof {
                return Ok(0);
            }
            let next = match self.deadline {
                None => self.rx.recv().map_err(|_| None),
                Some(d) => self
                    .rx
                    .recv_timeout(d.saturating_duration_since(Instant::now()))
                    .map_err(|e| match e {
                        mpsc::RecvTimeoutError::Timeout => Some(()),
                        mpsc::RecvTimeoutError::Disconnected => None,
                    }),
            };
            match next {
                Ok(Ok(chunk)) if chunk.is_empty() => {
                    self.eof = true;
                    return Ok(0);
                }
                Ok(Ok(chunk)) => {
                    self.deadline.get_or_insert(Instant::now() + self.window);
                    self.buf = chunk;
                    self.at = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(Some(())) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!(
                            "the request did not end within {} s of its first byte",
                            self.window.as_secs()
                        ),
                    ));
                }
                Err(None) => {
                    self.eof = true;
                    return Ok(0);
                }
            }
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// What a role gave for one request.
pub(crate) struct Served {
    pub outputs: Vec<(String, Vec<u8>)>,
    pub result: SlotResult,
}

#[cfg(test)]
mod tests;
