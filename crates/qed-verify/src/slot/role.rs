//! The roles a slot serves, and how a slot runs a request's one command.
//!
//! A role says what a slot loads before its lease, which requests it admits, and its size caps.
//! Every role runs the request's command as a child process: environment cleared but for the
//! plan's, standard input empty, standard output and standard error read by the slot, `RLIMIT_CPU`
//! at the plan's CPU seconds, no core dumps, in a process group of its own that the slot kills
//! at the plan's wall limit. The inputs are sealed memory files the child reads through
//! `/proc/self/fd/<n>`: a slot pod has no writable file system and no volume.
//!
//! The kernel role's resident mode (ADR 0056, decision 5: the kernel imports the pinned library
//! closure once, before the lease, and checks one export against it) plugs in at
//! [`KernelMode`]. Until the kernels' slot-mode functions exist, only the one-shot mode serves: the
//! kernel reads a self-contained export, so the closure the pool names is empty, and the slot's
//! trusted state is the kernel's binary, which it reads and hashes before its lease.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::frame::{self, Caps, Fault, Header, InputMeta, InputSink, SlotResult};
use super::{Args, Served};

/// The roles a slot can be made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RoleKind {
    /// A trivial role for tests: no trusted state; the command's standard output is its one output.
    /// Built only for tests and with the feature `test-role`.
    #[cfg(any(test, feature = "test-role"))]
    Test,
    /// An export kernel of the environment's profile (ADR 0056: the counted kernels first).
    Kernel,
}

impl RoleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            #[cfg(any(test, feature = "test-role"))]
            RoleKind::Test => "test",
            RoleKind::Kernel => "kernel",
        }
    }

    pub fn parse(s: &str) -> Option<RoleKind> {
        match s {
            #[cfg(any(test, feature = "test-role"))]
            "test" => Some(RoleKind::Test),
            "kernel" => Some(RoleKind::Kernel),
            _ => None,
        }
    }

    /// What one request of the role may carry (ADR 0055, decision 3: a kernel reads a closure
    /// export of at most 256 MiB; it writes no output but its log).
    pub fn caps(self) -> Caps {
        match self {
            #[cfg(any(test, feature = "test-role"))]
            RoleKind::Test => Caps {
                input_bytes: 1 << 20,
                output_bytes: 1 << 20,
                log_bytes: 1 << 20,
            },
            RoleKind::Kernel => Caps {
                input_bytes: 256 << 20,
                output_bytes: 1 << 20,
                log_bytes: 16 << 20,
            },
        }
    }
}

/// How a kernel slot runs its kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelMode {
    /// The kernel's own binary, once, on a self-contained export.
    OneShot,
    /// The kernel's slot mode, with the pool's library closure imported before the lease (ADR
    /// 0056, decision 5). Not built yet: a slot started so refuses to start.
    Resident,
}

/// One role of a slot.
pub(crate) trait Role {
    fn kind(&self) -> RoleKind;
    /// Load the role's trusted state, before any lease.
    fn prepare(&mut self, log: &mut dyn Write) -> anyhow::Result<()>;
    /// Whether the request is one this slot was made for.
    fn admit(&self, header: &Header) -> Result<(), String>;
    /// Run the request's command and say how it ended.
    fn serve(&mut self, header: &Header, inputs: Inputs, log: &mut dyn Write) -> Served;
}

pub(crate) fn from_args(args: &Args) -> anyhow::Result<Box<dyn Role>> {
    let kind = RoleKind::parse(&args.role)
        .ok_or_else(|| anyhow::anyhow!("no slot role {:?}; use test or kernel", args.role))?;
    match kind {
        #[cfg(any(test, feature = "test-role"))]
        RoleKind::Test => Ok(Box::new(Test)),
        RoleKind::Kernel => {
            let kernel = args
                .kernel
                .clone()
                .ok_or_else(|| anyhow::anyhow!("a kernel slot needs --kernel"))?;
            let binary = args
                .binary
                .clone()
                .ok_or_else(|| anyhow::anyhow!("a kernel slot needs --binary"))?;
            anyhow::ensure!(binary.is_absolute(), "--binary must be an absolute path");
            Ok(Box::new(Kernel {
                kernel,
                binary,
                mode: args.mode,
                sha256: None,
            }))
        }
    }
}

#[cfg(any(test, feature = "test-role"))]
struct Test;

#[cfg(any(test, feature = "test-role"))]
impl Role for Test {
    fn kind(&self) -> RoleKind {
        RoleKind::Test
    }
    fn prepare(&mut self, _: &mut dyn Write) -> anyhow::Result<()> {
        Ok(())
    }
    fn admit(&self, header: &Header) -> Result<(), String> {
        match header.role.as_str() {
            "test" => Ok(()),
            other => Err(format!("a test slot got a request for role {other:?}")),
        }
    }
    fn serve(&mut self, header: &Header, inputs: Inputs, log: &mut dyn Write) -> Served {
        run(header, inputs, true, self.kind().caps(), log)
    }
}

struct Kernel {
    kernel: String,
    binary: PathBuf,
    mode: KernelMode,
    /// The binary's SHA-256, read before the lease.
    sha256: Option<String>,
}

impl Role for Kernel {
    fn kind(&self) -> RoleKind {
        RoleKind::Kernel
    }

    fn prepare(&mut self, log: &mut dyn Write) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.mode == KernelMode::OneShot,
            "the kernels' resident slot mode is not built yet; start the slot with --mode one-shot"
        );
        // Read the whole binary once: it is in the page cache when the lease comes, and its hash
        // is in the slot's log.
        let mut file = std::fs::File::open(&self.binary)
            .map_err(|e| anyhow::anyhow!("open {}: {e}", self.binary.display()))?;
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        let sha256 = hex::encode(hash.finalize());
        let _ = writeln!(
            log,
            "qed-slot: kernel {} is {} (sha256 {sha256})",
            self.kernel,
            self.binary.display()
        );
        self.sha256 = Some(sha256);
        Ok(())
    }

    fn admit(&self, header: &Header) -> Result<(), String> {
        if header.role != "kernel" {
            return Err(format!(
                "a kernel slot got a request for role {:?}",
                header.role
            ));
        }
        if header.kernel.as_deref() != Some(self.kernel.as_str()) {
            return Err(format!(
                "a slot of kernel {} got a request for {:?}",
                self.kernel, header.kernel
            ));
        }
        if header.argv.first().map(PathBuf::from).as_ref() != Some(&self.binary) {
            return Err(format!(
                "the request runs {:?}, not the kernel this slot loaded",
                header.argv.first()
            ));
        }
        Ok(())
    }

    fn serve(&mut self, header: &Header, inputs: Inputs, log: &mut dyn Write) -> Served {
        run(header, inputs, false, self.kind().caps(), log)
    }
}

/// A request's inputs as the slot holds them: one sealed memory file each.
pub(crate) struct Inputs {
    metas: Vec<InputMeta>,
    files: Vec<OwnedFd>,
    /// The input being written, and for a template the text it is kept as until all came.
    writing: Option<(std::fs::File, Option<Vec<u8>>)>,
    templates: Vec<(usize, Vec<u8>)>,
}

/// The most a template input may hold.
const MAX_TEMPLATE: u64 = 64 << 10;

impl Inputs {
    pub(crate) fn new() -> Inputs {
        Inputs {
            metas: Vec::new(),
            files: Vec::new(),
            writing: None,
            templates: Vec::new(),
        }
    }

    fn path(fd: RawFd) -> String {
        format!("/proc/self/fd/{fd}")
    }

    /// Replace every input placeholder in `text` with that input's path.
    fn fill(&self, text: &str) -> Result<String, String> {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find("{input:") {
            out.push_str(&rest[..at]);
            let after = &rest[at + "{input:".len()..];
            let end = after
                .find('}')
                .ok_or_else(|| format!("an unclosed input placeholder in {text:?}"))?;
            let name = &after[..end];
            let index = self
                .metas
                .iter()
                .position(|m| m.name == name)
                .ok_or_else(|| format!("no input {name:?}"))?;
            out.push_str(&Inputs::path(self.files[index].as_raw_fd()));
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// Fill and seal the templates once every input came. Each is written again in a file of its
    /// own, which takes the template's place.
    fn settle(&mut self) -> Result<(), String> {
        for (index, raw) in std::mem::take(&mut self.templates) {
            let text = String::from_utf8(raw)
                .map_err(|_| format!("template {} is not UTF-8", self.metas[index].name))?;
            let filled = self.fill(&text)?;
            let fd = sealed(&self.metas[index].name, filled.as_bytes())
                .map_err(|e| format!("template {}: {e}", self.metas[index].name))?;
            self.files[index] = fd;
        }
        Ok(())
    }
}

/// A memory file holding `bytes`, sealed against any change.
fn sealed(name: &str, bytes: &[u8]) -> std::io::Result<OwnedFd> {
    let mut file = memfd(name)?;
    file.write_all(bytes)?;
    seal(file)
}

fn memfd(name: &str) -> std::io::Result<std::fs::File> {
    let name = std::ffi::CString::new(format!("qed-input-{name}"))
        .map_err(|_| std::io::Error::other("an input name with a NUL"))?;
    // SAFETY: `name` is a NUL-terminated string that lives across the call; memfd_create returns
    // a new descriptor or -1 and touches no other memory.
    let fd =
        unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a descriptor memfd_create just returned, owned by nothing else.
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

fn seal(file: std::fs::File) -> std::io::Result<OwnedFd> {
    let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL;
    // SAFETY: fcntl(F_ADD_SEALS) takes the descriptor `file` owns and an integer.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(OwnedFd::from(file))
}

impl InputSink for Inputs {
    fn begin(&mut self, index: usize, meta: &InputMeta) -> std::io::Result<()> {
        debug_assert_eq!(index, self.metas.len());
        if meta.template && meta.bytes > MAX_TEMPLATE {
            return Err(std::io::Error::other(format!(
                "template {} holds {} bytes, more than {MAX_TEMPLATE}",
                meta.name, meta.bytes
            )));
        }
        let file = memfd(&meta.name)?;
        let text = meta.template.then(Vec::new);
        self.metas.push(meta.clone());
        self.writing = Some((file, text));
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match &mut self.writing {
            Some((_, Some(text))) => {
                text.extend_from_slice(bytes);
                Ok(())
            }
            Some((file, None)) => file.write_all(bytes),
            None => Err(std::io::Error::other("bytes before an input began")),
        }
    }

    fn end(&mut self) -> std::io::Result<()> {
        let Some((file, text)) = self.writing.take() else {
            return Err(std::io::Error::other("an input ended that never began"));
        };
        let index = self.metas.len() - 1;
        if let Some(text) = text {
            self.templates.push((index, text));
        }
        // A template's own file stays empty until it is filled; it is sealed all the same, and
        // replaced then.
        self.files.push(seal(file)?);
        Ok(())
    }
}

/// Read one request into sealed memory files, as the slot does.
pub(crate) fn read(
    input: &mut impl Read,
    caps: &Caps,
) -> Result<(Header, frame::LeaseKey, Inputs), Fault> {
    let mut inputs = Inputs::new();
    let (header, key) = frame::read_request_into(input, caps, &mut inputs)?;
    Ok((header, key, inputs))
}

/// Run the request's command with its inputs. With `capture_stdout`, the command's standard
/// output is the answer's one output, `stdout`; else it goes to the log with standard error.
fn run(
    header: &Header,
    mut inputs: Inputs,
    capture_stdout: bool,
    caps: Caps,
    log: &mut dyn Write,
) -> Served {
    let fault = |why: String| Served {
        outputs: Vec::new(),
        result: SlotResult {
            fault: Some(why),
            ..Default::default()
        },
    };
    if let Err(why) = inputs.settle() {
        return fault(why);
    }
    let fill = |s: &str| inputs.fill(s);
    let argv: Result<Vec<String>, String> = header.argv.iter().map(|a| fill(a)).collect();
    let env: Result<Vec<(String, String)>, String> = header
        .env
        .iter()
        .map(|(k, v)| Ok((k.clone(), fill(v)?)))
        .collect();
    let (argv, env) = match (argv, env) {
        (Ok(a), Ok(e)) => (a, e),
        (Err(why), _) | (_, Err(why)) => return fault(why),
    };
    let fds: Vec<RawFd> = inputs.files.iter().map(AsRawFd::as_raw_fd).collect();
    let mut c = std::process::Command::new(&argv[0]);
    c.args(&argv[1..])
        .env_clear()
        .envs(env)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let cpu = header.cpu_secs.max(1);
    // SAFETY: the closure runs in the child between fork and exec, and calls only fcntl,
    // setrlimit and setpgid, which are async-signal-safe; it reads `fds` and `cpu`, which were
    // moved into it before the fork, and allocates nothing.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut c, move || {
            for fd in &fds {
                // The inputs stay open across exec, at the numbers their paths name.
                if libc::fcntl(*fd, libc::F_SETFD, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            let core = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            let cpu = libc::rlimit {
                rlim_cur: cpu,
                rlim_max: cpu + 1,
            };
            if libc::setrlimit(libc::RLIMIT_CORE, &core) != 0
                || libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    let started = Instant::now();
    let mut child = match c.spawn() {
        Ok(child) => child,
        Err(e) => return fault(format!("the command could not start: {e}")),
    };
    // The child has its own copies; the slot's go now.
    drop(inputs);
    let pid = child.id() as libc::pid_t;
    let (tx, rx) = mpsc::channel::<(bool, Vec<u8>)>();
    let mut readers = Vec::new();
    for (is_stdout, stream) in [
        (
            true,
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ),
        (
            false,
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ),
    ] {
        let Some(mut stream) = stream else { continue };
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            let mut buf = vec![0u8; 1 << 16];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => {
                        if tx.send((is_stdout, buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return,
                }
            }
        }));
    }
    drop(tx);
    let deadline = started + Duration::from_secs(header.timeout_secs.max(1));
    let mut stdout = Vec::new();
    let mut stdout_over = false;
    let mut logged = 0u64;
    let mut log_truncated = false;
    let mut take = |is_stdout: bool, chunk: Vec<u8>, log: &mut dyn Write| {
        if is_stdout && capture_stdout {
            if (stdout.len() + chunk.len()) as u64 <= caps.output_bytes {
                stdout.extend_from_slice(&chunk);
            } else {
                stdout_over = true;
            }
            return;
        }
        let room = caps.log_bytes.saturating_sub(logged);
        let n = (chunk.len() as u64).min(room) as usize;
        let _ = log.write_all(&chunk[..n]);
        logged += n as u64;
        if n < chunk.len() && !log_truncated {
            log_truncated = true;
            let _ = writeln!(
                log,
                "\n[qed-slot: the log reached {} bytes; the rest is left out]",
                caps.log_bytes
            );
        }
    };
    let mut status: libc::c_int = 0;
    // SAFETY: a zeroed rusage is a valid value of the plain C struct.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let mut timed_out = false;
    loop {
        // SAFETY: wait4 writes only `status` and `usage`, which live on this frame.
        let r = unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut usage) };
        if r == pid {
            break;
        }
        if r < 0 {
            let e = std::io::Error::last_os_error();
            // SAFETY: kill takes integers only.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            return fault(format!("wait4: {e}"));
        }
        if !timed_out && Instant::now() >= deadline {
            timed_out = true;
            // SAFETY: kill takes integers only; the group is the child's own (setpgid above).
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                libc::kill(pid, libc::SIGKILL);
            }
        }
        if let Ok((is_stdout, chunk)) = rx.recv_timeout(Duration::from_millis(20)) {
            take(is_stdout, chunk, log);
        }
    }
    // Whatever is left in the pipes, for a few seconds at most: a grandchild may hold them.
    let give_up = Instant::now() + Duration::from_secs(2);
    while Instant::now() < give_up {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok((is_stdout, chunk)) => take(is_stdout, chunk, log),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    // SAFETY: kill takes integers only; anything left in the child's group goes.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    let wall_ms = started.elapsed().as_millis() as u64;
    let cpu_ms = (usage.ru_utime.tv_sec as u64 * 1000 + usage.ru_utime.tv_usec as u64 / 1000)
        + (usage.ru_stime.tv_sec as u64 * 1000 + usage.ru_stime.tv_usec as u64 / 1000);
    let (exit_code, signal) = if libc::WIFEXITED(status) {
        (Some(libc::WEXITSTATUS(status)), None)
    } else if libc::WIFSIGNALED(status) {
        (None, Some(libc::WTERMSIG(status)))
    } else {
        (None, None)
    };
    // A command ended at the slot's CPU or wall limit says nothing about its input: the worker
    // runs the step again on the Job path, with the step's own limits.
    let budget = timed_out || signal == Some(libc::SIGXCPU) || cpu_ms >= cpu * 1000;
    let mut outputs = Vec::new();
    if capture_stdout {
        if stdout_over {
            return fault(format!(
                "the command's standard output is over the role's {} bytes",
                caps.output_bytes
            ));
        }
        outputs.push(("stdout".to_string(), stdout));
    }
    Served {
        outputs,
        result: SlotResult {
            exit_code,
            signal,
            timed_out,
            budget,
            fault: None,
            outputs: 0,
            wall_ms,
            cpu_ms,
            log_truncated,
        },
    }
}
