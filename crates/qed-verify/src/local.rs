//! Running one step on this machine, in a sandbox.
//!
//! The sandbox is bubblewrap, started as root without a user namespace so that the process inside
//! is the real unprivileged user `nobody` (uid 65534) after `setpriv` drops every capability:
//! fresh pid, network, ipc, uts and cgroup namespaces; the root file system read-only; `/home`,
//! `/root`, `/tmp` and `/run` replaced by empty tmpfs; only the directories a step names bound back,
//! read-only unless it names them writable; no network unless the step is a fetch. When the
//! supervisor kills bubblewrap at the time limit, the first process of the pid namespace dies with
//! it and the kernel ends every process of the step.
//!
//! In Kubernetes the pod is the sandbox (gVisor, no network, read-only root, uid 65534), and the
//! same commands run without bubblewrap; see `docs/operations.md`.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const NOBODY: u32 = 65534;

/// A process to run in a sandbox.
#[derive(Debug, Clone, Default)]
pub struct Command {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub ro: Vec<PathBuf>,
    pub rw: Vec<PathBuf>,
    /// Standard output goes to this file, which the supervisor creates; otherwise to the log.
    pub stdout_to: Option<PathBuf>,
    pub network: bool,
    pub timeout: Duration,
    /// Largest file the process may write, in bytes.
    pub max_file_bytes: u64,
    pub stage: Stage,
}

/// What a command does, for the cluster: the Kubernetes executor labels each step pod
/// `qed.so/step` with it, and stubbi/cloud's admission and network policies key on that label.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Stage {
    Fetch,
    Build,
    #[default]
    Replay,
}

/// How a process ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    pub wall_ms: u64,
    pub cpu_ms: u64,
    pub peak_memory_bytes: u64,
    /// Set when the sandbox itself could not be started (bubblewrap's own error).
    pub sandbox_error: Option<String>,
}

impl Outcome {
    pub fn ok(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out
    }
}

/// Which isolation local steps get.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    /// bubblewrap + setpriv, as described above. Needs root.
    Bwrap,
    /// No isolation: only for a machine that is thrown away. Recorded as `none`.
    None,
}

impl Sandbox {
    pub fn name(self) -> &'static str {
        match self {
            Sandbox::Bwrap => {
                "bwrap: pid+net+ipc+uts+cgroup namespaces, read-only root, nobody, no capabilities"
            }
            Sandbox::None => "none",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Sandbox::Bwrap => "bwrap",
            Sandbox::None => "none",
        }
    }

    /// Whether bubblewrap works here: root, `bwrap` and `setpriv` present, and a trial run passes.
    pub fn available() -> bool {
        if unsafe { libc::geteuid() } != 0 {
            return false;
        }
        let trial = Command {
            argv: vec!["/bin/true".into()],
            cwd: PathBuf::from("/"),
            timeout: Duration::from_secs(20),
            ..Default::default()
        };
        matches!(run(Sandbox::Bwrap, &trial, &mut |_| {}), Ok(o) if o.ok())
    }
}

/// Covered with an empty tmpfs inside the sandbox.
const COVERED: [&str; 5] = ["/home", "/root", "/tmp", "/run", "/var/tmp"];

fn ancestors_to_create(path: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp);
        if cur.as_os_str().len() > 1
            && cur != path
            && COVERED
                .iter()
                .any(|c| cur.starts_with(c) && cur != Path::new(c))
        {
            out.push(cur.clone());
        }
    }
    out
}

/// The `qed-verify` binary that serves as the measuring shim: `QED_VERIFY_BIN`, this binary when it
/// is `qed-verify`, or a `qed-verify` beside it (the worker's case).
pub fn measuring_shim() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("QED_VERIFY_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(p);
    }
    let exe = std::env::current_exe().ok()?;
    if exe.file_name().is_some_and(|n| n == "qed-verify") {
        return Some(exe);
    }
    let sibling = exe.parent()?.join("qed-verify");
    sibling.is_file().then_some(sibling)
}

/// Read at most `cap` bytes of a regular file written by untrusted code, without following a link.
pub fn read_capped(path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    open_regular(path)?.take(cap).read_to_end(&mut out)?;
    Ok(out)
}

/// The SHA-256 of a regular file written by untrusted code, opened as [`read_capped`] opens it; an
/// error for a link, a FIFO, anything that is not a regular file, or a file longer than `cap`.
pub fn sha256_capped(path: &Path, cap: u64) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = open_regular(path)?.take(cap.saturating_add(1));
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > cap {
            return Err(std::io::Error::other("longer than the cap"));
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Open a regular file written by untrusted code for reading, without following a link.
/// `O_NONBLOCK` keeps `open` from waiting on a FIFO for a writer, and the type check then refuses
/// it. Once the descriptor is known to be a regular file the flag is cleared, so that a file system
/// that honours it for regular files cannot fail a read with `EAGAIN`.
fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let fd = f.as_raw_fd();
    // SAFETY: `fd` belongs to `f`, which stays open across both calls. F_GETFL and F_SETFL only
    // read and set the descriptor's status flags; they take no pointer.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(f)
}

/// The bubblewrap command line for `cmd`.
pub fn bwrap_argv(cmd: &Command) -> Vec<String> {
    let mut a: Vec<String> = [
        "bwrap",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup-try",
        "--die-with-parent",
        "--new-session",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // Every step has a network namespace of its own. A step with a network gets an outbound-only
    // interface from slirp4netns ([`run`]); bubblewrap waits on fd 4 until it is up and reports
    // its child's pid on fd 3.
    a.push("--unshare-net".into());
    if cmd.network {
        a.extend([
            "--info-fd".into(),
            "3".into(),
            "--block-fd".into(),
            "4".into(),
        ]);
    }
    for c in COVERED {
        if Path::new(c).exists() {
            a.extend(["--perms".into(), "0755".into(), "--tmpfs".into(), c.into()]);
        }
    }
    let mut made: Vec<PathBuf> = Vec::new();
    let mut binds: Vec<(&PathBuf, bool)> = cmd.ro.iter().map(|p| (p, false)).collect();
    binds.extend(cmd.rw.iter().map(|p| (p, true)));
    // Parents first, so that a writable directory inside a read-only one stays writable.
    binds.sort_by_key(|(p, _)| p.components().count());
    for (p, rw) in binds {
        for anc in ancestors_to_create(p) {
            if !made.contains(&anc) {
                a.extend([
                    "--perms".into(),
                    "0755".into(),
                    "--dir".into(),
                    anc.display().to_string(),
                ]);
                made.push(anc);
            }
        }
        let flag = if rw { "--bind" } else { "--ro-bind" };
        a.extend([
            flag.into(),
            p.display().to_string(),
            p.display().to_string(),
        ]);
        made.push(p.clone());
    }
    a.extend([
        "--chdir".into(),
        cmd.cwd.display().to_string(),
        "--clearenv".into(),
    ]);
    for (k, v) in &cmd.env {
        a.extend(["--setenv".into(), k.clone(), v.clone()]);
    }
    a.extend(["--setenv".into(), "HOME".into(), "/tmp".into()]);
    a.extend(
        [
            "--",
            "setpriv",
            "--reuid=65534",
            "--regid=65534",
            "--clear-groups",
            "--no-new-privs",
            "--inh-caps=-all",
            "--bounding-set=-all",
            "--",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    a.extend(cmd.argv.iter().cloned());
    a
}

/// The address slirp4netns gives the host's loopback inside a step's network namespace, when the
/// host's loopback is not refused.
const SLIRP_HOST: &str = "10.0.2.2";
/// slirp4netns's resolver inside the namespace.
const SLIRP_DNS: &str = "10.0.2.3";

/// A step's proxy settings that name the host's loopback (`QED_FETCH_PROXY` for development
/// behind a proxy), rewritten to the address the host's loopback has inside the step's namespace.
/// True when any were rewritten: the step then needs the host's loopback.
fn proxy_through_host(env: &mut [(String, String)]) -> bool {
    let mut any = false;
    for (k, v) in env.iter_mut() {
        if !k.to_ascii_lowercase().ends_with("_proxy") {
            continue;
        }
        for local in ["://127.0.0.1:", "://localhost:", "://[::1]:"] {
            if v.contains(local) {
                *v = v.replace(local, &format!("://{SLIRP_HOST}:"));
                any = true;
            }
        }
    }
    any
}

/// A pipe whose ends are moved to fds from 100 up, so that a child can put them at 3 and 4.
fn high_pipe() -> anyhow::Result<(libc::c_int, libc::c_int)> {
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        anyhow::bail!("pipe: {}", std::io::Error::last_os_error());
    }
    let mut out = [0; 2];
    for (i, fd) in fds.iter().enumerate() {
        out[i] = unsafe { libc::fcntl(*fd, libc::F_DUPFD_CLOEXEC, 100) };
        unsafe { libc::close(*fd) };
        if out[i] < 0 {
            anyhow::bail!("fcntl: {}", std::io::Error::last_os_error());
        }
    }
    Ok((out[0], out[1]))
}

/// Read from `fd` until `done` says the bytes are complete, the pipe closes, or `timeout` passes.
fn read_until(fd: libc::c_int, timeout: Duration, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let end = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    while !done(&out) && Instant::now() < end {
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let wait = end.saturating_duration_since(Instant::now()).as_millis() as libc::c_int;
        if unsafe { libc::poll(&mut p, 1, wait.max(1)) } <= 0 {
            break;
        }
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
    out
}

/// Give the network namespace of bubblewrap's child an outbound-only interface: slirp4netns
/// with the host's loopback refused, unless `host_loopback`. Returns the slirp4netns process.
fn start_network(info_r: libc::c_int, host_loopback: bool) -> Result<std::process::Child, String> {
    let info = read_until(info_r, Duration::from_secs(20), |b| b.contains(&b'}'));
    let v: serde_json::Value = serde_json::from_slice(&info)
        .map_err(|_| "bubblewrap did not report its child".to_string())?;
    let pid = v["child-pid"]
        .as_i64()
        .ok_or("bubblewrap did not report its child")?;
    let (ready_r, ready_w) = high_pipe().map_err(|e| e.to_string())?;
    let mut c = std::process::Command::new("slirp4netns");
    c.args(["--configure", "--mtu=65520", "--ready-fd=3"]);
    if !host_loopback {
        c.arg("--disable-host-loopback");
    }
    c.args([pid.to_string().as_str(), "tap0"]);
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        c.pre_exec(move || {
            if libc::dup2(ready_w, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let spawned = c.spawn();
    unsafe { libc::close(ready_w) };
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            unsafe { libc::close(ready_r) };
            return Err(format!(
                "slirp4netns could not start ({e}); QED runs a step with a network only in a network namespace of its own"
            ));
        }
    };
    let ready = read_until(ready_r, Duration::from_secs(20), |b| !b.is_empty());
    unsafe { libc::close(ready_r) };
    if ready.is_empty() {
        let _ = child.kill();
        let _ = child.wait();
        return Err("slirp4netns did not bring the step's network up".into());
    }
    Ok(child)
}

/// Run `cmd`, streaming its output (standard error, and standard output unless it goes to a file)
/// to `log`. Output is read as it comes; nothing is buffered beyond one read.
///
/// In bubblewrap, a step with a network runs in a network namespace of its own whose only way out
/// is slirp4netns, with the host's loopback refused: the project's code (a lakefile runs during
/// `fetch:dependencies`) reaches the Internet, never a service on the host's 127.0.0.1. Only a proxy
/// setting that itself names the host's loopback (`QED_FETCH_PROXY`, for development behind a
/// proxy) opens it, and the step's log says so. Without slirp4netns such a step does not run.
pub fn run(sandbox: Sandbox, cmd: &Command, log: &mut dyn FnMut(&[u8])) -> anyhow::Result<Outcome> {
    // The measuring shim, when there is one and a place to write its figures.
    let stats_dir = tempfile::Builder::new()
        .prefix("qed-stats-")
        .tempdir_in("/var/tmp")
        .ok();
    let shim = measuring_shim();
    let mut cmd = cmd.clone();
    let networked = sandbox == Sandbox::Bwrap && cmd.network;
    let host_loopback = networked && proxy_through_host(&mut cmd.env);
    if host_loopback {
        log(format!(
            "[qed: this fetch step can reach the host's loopback through {SLIRP_HOST}, because QED_FETCH_PROXY names it]\n"
        )
        .as_bytes());
    }
    let stats_file = match (&stats_dir, &shim) {
        (Some(d), Some(exe)) if !cmd.argv.is_empty() => {
            std::fs::set_permissions(
                d.path(),
                std::os::unix::fs::PermissionsExt::from_mode(0o755),
            )?;
            let f = d.path().join("stats.json");
            let mut argv = vec![
                exe.display().to_string(),
                "measure".into(),
                "--stats".into(),
                f.display().to_string(),
                "--".into(),
            ];
            argv.extend(cmd.argv.iter().cloned());
            cmd.argv = argv;
            cmd.rw.push(d.path().to_path_buf());
            if let Some(dir) = exe.parent() {
                cmd.ro.push(dir.to_path_buf());
            }
            Some(f)
        }
        _ => None,
    };
    let resolv = match (&stats_dir, networked) {
        (Some(d), true) => {
            let f = d.path().join("resolv.conf");
            std::fs::write(&f, format!("nameserver {SLIRP_DNS}\n"))?;
            Some(f)
        }
        _ => None,
    };
    let cmd = &cmd;
    let argv = match sandbox {
        Sandbox::Bwrap => {
            let mut a = bwrap_argv(cmd);
            if let Some(f) = &resolv
                && let Some(i) = a.iter().position(|x| x == "--chdir")
            {
                a.splice(
                    i..i,
                    [
                        "--ro-bind".to_string(),
                        f.display().to_string(),
                        "/etc/resolv.conf".to_string(),
                    ],
                );
            }
            a
        }
        Sandbox::None => cmd.argv.clone(),
    };
    for d in &cmd.rw {
        if sandbox == Sandbox::Bwrap {
            std::os::unix::fs::chown(d, Some(NOBODY), Some(NOBODY))?;
        }
    }
    let mut c = std::process::Command::new(&argv[0]);
    c.args(&argv[1..]);
    if sandbox == Sandbox::None {
        c.env_clear();
        for (k, v) in &cmd.env {
            c.env(k, v);
        }
        c.current_dir(&cmd.cwd);
    } else {
        c.env_clear();
        c.env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
        c.current_dir("/");
    }
    c.stdin(Stdio::null());
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let stdout_file = match &cmd.stdout_to {
        Some(p) => {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(p)?;
            if sandbox == Sandbox::Bwrap {
                std::os::unix::fs::fchown(&f, Some(NOBODY), Some(NOBODY))?;
            }
            Some(f)
        }
        None => None,
    };
    match stdout_file {
        Some(f) => {
            c.stdout(Stdio::from(f));
        }
        None => {
            c.stdout(Stdio::piped());
        }
    }
    c.stderr(Stdio::piped());
    let fsize = cmd.max_file_bytes;
    let net = if networked {
        let (info_r, info_w) = high_pipe()?;
        let (block_r, block_w) = high_pipe()?;
        Some((info_r, info_w, block_r, block_w))
    } else {
        None
    };
    let child_fds = net.map(|(_, info_w, block_r, _)| (info_w, block_r));
    unsafe {
        c.pre_exec(move || {
            if let Some((info_w, block_r)) = child_fds
                && (libc::dup2(info_w, 3) < 0 || libc::dup2(block_r, 4) < 0)
            {
                return Err(std::io::Error::last_os_error());
            }
            let core = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            libc::setrlimit(libc::RLIMIT_CORE, &core);
            if fsize > 0 {
                let f = libc::rlimit {
                    rlim_cur: fsize,
                    rlim_max: fsize,
                };
                libc::setrlimit(libc::RLIMIT_FSIZE, &f);
            }
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    let started = Instant::now();
    let spawned = c.spawn();
    if let Some((_, info_w, block_r, _)) = net {
        unsafe {
            libc::close(info_w);
            libc::close(block_r);
        }
    }
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            if let Some((info_r, _, _, block_w)) = net {
                unsafe {
                    libc::close(info_r);
                    libc::close(block_w);
                }
            }
            return Err(e.into());
        }
    };
    let pid = child.id() as libc::pid_t;
    // The step's network: up before bubblewrap runs the command, or the step never runs.
    let mut slirp = None;
    let mut network_error = None;
    if let Some((info_r, _, _, block_w)) = net {
        match start_network(info_r, host_loopback) {
            Ok(s) => {
                slirp = Some(s);
                unsafe { libc::write(block_w, b"1".as_ptr().cast(), 1) };
            }
            Err(e) => {
                network_error = Some(e);
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
        unsafe {
            libc::close(info_r);
            libc::close(block_w);
        }
    }
    let mut readers = Vec::new();
    for stream in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            let mut stream = stream;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        }));
    }
    drop(tx);
    let deadline = started + cmd.timeout;
    let mut timed_out = false;
    let mut status: libc::c_int = 0;
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    let mut sandbox_log = Vec::new();
    loop {
        while let Ok(chunk) = rx.try_recv() {
            if sandbox_log.len() < 4096 {
                sandbox_log.extend_from_slice(&chunk[..chunk.len().min(4096)]);
            }
            log(&chunk);
        }
        let r = unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut ru) };
        if r == pid {
            break;
        }
        if r < 0 {
            anyhow::bail!("wait4 failed: {}", std::io::Error::last_os_error());
        }
        if !timed_out && Instant::now() >= deadline {
            timed_out = true;
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                libc::kill(pid, libc::SIGKILL);
            }
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => {
                if sandbox_log.len() < 4096 {
                    sandbox_log.extend_from_slice(&chunk[..chunk.len().min(4096)]);
                }
                log(&chunk)
            }
            Err(mpsc::RecvTimeoutError::Timeout) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
    }
    // The process is gone. Whatever still holds its pipes (nothing should: the pid namespace died
    // with it) gets a few seconds, then is not listened to any more.
    let give_up = Instant::now() + Duration::from_secs(5);
    while Instant::now() < give_up {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => log(&chunk),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    if let Some(mut s) = slirp {
        let _ = s.kill();
        let _ = s.wait();
    }
    let wall_ms = started.elapsed().as_millis() as u64;
    let (exit_code, signal) = if libc::WIFEXITED(status) {
        (Some(libc::WEXITSTATUS(status)), None)
    } else if libc::WIFSIGNALED(status) {
        (None, Some(libc::WTERMSIG(status)))
    } else {
        (None, None)
    };
    let cpu_ms = (ru.ru_utime.tv_sec as u64 * 1000 + ru.ru_utime.tv_usec as u64 / 1000)
        + (ru.ru_stime.tv_sec as u64 * 1000 + ru.ru_stime.tv_usec as u64 / 1000);
    let sandbox_error = if network_error.is_some() {
        network_error
    } else if sandbox == Sandbox::Bwrap
        && exit_code == Some(1)
        && sandbox_log.starts_with(b"bwrap: ")
    {
        Some(
            String::from_utf8_lossy(&sandbox_log)
                .lines()
                .next()
                .unwrap_or_default()
                .to_string(),
        )
    } else {
        None
    };
    let mut peak_memory_bytes = ru.ru_maxrss as u64 * 1024;
    let mut cpu_ms = cpu_ms;
    if let Some(f) = stats_file
        && let Ok(bytes) = std::fs::read(&f)
        && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes)
    {
        cpu_ms = cpu_ms.max(v["cpu_ms"].as_u64().unwrap_or(0));
        peak_memory_bytes = peak_memory_bytes.max(v["peak_memory_bytes"].as_u64().unwrap_or(0));
    }
    drop(stats_dir);
    Ok(Outcome {
        exit_code,
        signal,
        timed_out,
        wall_ms,
        cpu_ms,
        peak_memory_bytes,
        sandbox_error,
    })
}

/// The measuring shim: run `argv` as a child, wait for it, write its CPU time and peak memory to
/// `stats` as JSON, and end the way the child ended (its exit code, or the same signal). It runs
/// inside the sandbox in front of every step's command, because the supervisor outside cannot see
/// the resource use of processes in another pid namespace. The figures are for the reader; no
/// verdict uses them.
pub fn measure_main(stats: &Path, argv: &[String]) -> ! {
    use std::os::unix::process::ExitStatusExt;
    let started = Instant::now();
    let status = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .status();
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut ru) };
    let cpu_ms = (ru.ru_utime.tv_sec as u64 * 1000 + ru.ru_utime.tv_usec as u64 / 1000)
        + (ru.ru_stime.tv_sec as u64 * 1000 + ru.ru_stime.tv_usec as u64 / 1000);
    let line = format!(
        "{{\"cpu_ms\":{cpu_ms},\"peak_memory_bytes\":{},\"wall_ms\":{}}}\n",
        ru.ru_maxrss as u64 * 1024,
        started.elapsed().as_millis()
    );
    let _ = std::fs::write(stats, line);
    match status {
        Ok(s) => {
            if let Some(code) = s.code() {
                std::process::exit(code);
            }
            if let Some(sig) = s.signal() {
                unsafe {
                    libc::signal(sig, libc::SIG_DFL);
                    libc::kill(libc::getpid(), sig);
                }
            }
            std::process::exit(125)
        }
        Err(e) => {
            eprintln!("qed-verify measure: cannot run {}: {e}", argv[0]);
            std::process::exit(127)
        }
    }
}

/// Copy a file a sandboxed step wrote into a directory it cannot write, refusing links, pipes,
/// directories, files with more than one name and files over `max_bytes`. Returns the SHA-256.
pub fn seal_file(src: &Path, dst: &Path, max_bytes: u64) -> anyhow::Result<String> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(src)
        .map_err(|e| anyhow::anyhow!("{} is missing or is a link ({e})", src.display()))?;
    let md = f.metadata()?;
    anyhow::ensure!(
        md.file_type().is_file(),
        "{} is not a regular file",
        src.display()
    );
    anyhow::ensure!(
        md.nlink() == 1,
        "{} has more than one name (a hard link)",
        src.display()
    );
    anyhow::ensure!(
        md.len() <= max_bytes,
        "{} is larger than {max_bytes} bytes",
        src.display()
    );
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)?;
    let mut h = Sha256::new();
    let mut left = md.len();
    let mut buf = vec![0u8; 1 << 20];
    let mut f = f;
    while left > 0 {
        let n = f.read(&mut buf[..(left.min(1 << 20)) as usize])?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        std::io::Write::write_all(&mut out, &buf[..n])?;
        left -= n as u64;
    }
    std::fs::set_permissions(dst, std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
    Ok(hex::encode(h.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An untrusted path that is a FIFO fails at once, so a run cannot wait for ever on one.
    #[test]
    fn a_capped_read_refuses_links_and_fifos_without_waiting() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        std::fs::write(&f, "abcdef").unwrap();
        assert_eq!(read_capped(&f, 3).unwrap(), b"abc");
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&f, &link).unwrap();
        assert!(read_capped(&link, 3).is_err(), "a link");
        let fifo = d.path().join("fifo");
        let st = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(st.success());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read_capped(&fifo, 3).is_err());
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)),
            Ok(true),
            "a FIFO is refused without waiting for a writer"
        );
    }

    /// The read itself blocks as usual: the flag that kept `open` from waiting is cleared.
    #[test]
    fn a_regular_file_is_read_without_o_nonblock() {
        use std::os::fd::AsRawFd;
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        std::fs::write(&f, "x").unwrap();
        let file = open_regular(&f).unwrap();
        // SAFETY: the descriptor belongs to `file`, which is open; F_GETFL takes no pointer.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        assert!(
            flags >= 0 && flags & libc::O_NONBLOCK == 0,
            "flags {flags:#x}"
        );
    }

    fn cmd(argv: &[&str]) -> Command {
        Command {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            cwd: PathBuf::from("/"),
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            timeout: Duration::from_secs(30),
            ..Default::default()
        }
    }

    #[test]
    fn a_process_tree_ends_at_the_time_limit() {
        let mut c = cmd(&["sh", "-c", "sleep 300 & sleep 300 & echo started; wait"]);
        c.timeout = Duration::from_secs(2);
        let mut out = Vec::new();
        let t = Instant::now();
        let o = run(Sandbox::None, &c, &mut |b| out.extend_from_slice(b)).unwrap();
        assert!(o.timed_out);
        assert!(String::from_utf8_lossy(&out).contains("started"));
        assert!(t.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn exit_codes_and_signals_are_reported() {
        let o = run(Sandbox::None, &cmd(&["sh", "-c", "exit 3"]), &mut |_| {}).unwrap();
        assert_eq!((o.exit_code, o.signal), (Some(3), None));
        let o = run(
            Sandbox::None,
            &cmd(&["sh", "-c", "kill -9 $$"]),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!((o.exit_code, o.signal), (None, Some(9)));
    }

    #[test]
    fn output_is_streamed_whatever_its_size() {
        let mut total = 0usize;
        let o = run(
            Sandbox::None,
            &cmd(&["sh", "-c", "yes QED_AUDIT | head -c 30000000"]),
            &mut |b| total += b.len(),
        )
        .unwrap();
        assert!(o.ok());
        assert_eq!(total, 30_000_000);
    }

    #[test]
    fn seal_refuses_everything_but_a_plain_file() {
        let d = tempfile::tempdir().unwrap();
        let good = d.path().join("good");
        std::fs::write(&good, b"module bytes").unwrap();
        let sha = seal_file(&good, &d.path().join("sealed/good"), 1 << 20).unwrap();
        assert_eq!(sha, qed_core::sha256_hex(b"module bytes"));
        let secret = d.path().join("secret");
        std::fs::write(&secret, b"x").unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let hard = d.path().join("hard");
        std::fs::hard_link(&secret, &hard).unwrap();
        let dir = d.path().join("dir");
        std::fs::create_dir(&dir).unwrap();
        let fifo = d.path().join("fifo");
        let cpath = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        unsafe { libc::mkfifo(cpath.as_ptr(), 0o644) };
        for (bad, word) in [
            (&link, "link"),
            (&hard, "more than one name"),
            (&dir, "regular"),
            (&fifo, "regular"),
        ] {
            let e = seal_file(bad, &d.path().join("sealed/x"), 1 << 20)
                .unwrap_err()
                .to_string();
            assert!(e.contains(word), "{bad:?}: {e}");
        }
        assert!(seal_file(&good, &d.path().join("sealed/y"), 3).is_err());
    }

    #[test]
    fn the_sandbox_sees_a_read_only_world_and_no_network() {
        if !Sandbox::available() {
            eprintln!("bubblewrap sandbox not available here; skipped");
            return;
        }
        let d = tempfile::Builder::new()
            .prefix("qed-sbx-")
            .tempdir_in("/var/tmp")
            .unwrap();
        std::fs::set_permissions(
            d.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let rw = d.path().join("rw");
        std::fs::create_dir(&rw).unwrap();
        let ro = d.path().join("ro");
        std::fs::create_dir(&ro).unwrap();
        std::fs::write(ro.join("f"), b"x").unwrap();
        std::fs::set_permissions(&ro, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let script = format!(
            "id -u; touch {rw}/ok && echo rw-ok; (touch {ro}/no 2>/dev/null && echo RO-WRITABLE); (touch /etc/qed-no 2>/dev/null && echo ETC-WRITABLE); \
             (cat /etc/shadow >/dev/null 2>&1 && echo SHADOW-READABLE); grep -c : /proc/net/dev; ls /proc | grep -c '^[0-9]'",
            rw = rw.display(),
            ro = ro.display()
        );
        let mut c = cmd(&["sh", "-c", &script]);
        c.ro = vec![ro.clone()];
        c.rw = vec![rw.clone()];
        let mut out = Vec::new();
        let o = run(Sandbox::Bwrap, &c, &mut |b| out.extend_from_slice(b)).unwrap();
        let text = String::from_utf8_lossy(&out);
        assert!(o.ok(), "{text}");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "65534");
        assert!(text.contains("rw-ok"));
        for bad in ["RO-WRITABLE", "ETC-WRITABLE", "SHADOW-READABLE"] {
            assert!(!text.contains(bad), "{bad}: {text}");
        }
        assert_eq!(
            lines[lines.len() - 2],
            "1",
            "only the loopback interface: {text}"
        );
        assert!(rw.join("ok").exists());
        assert!(!Path::new("/etc/qed-no").exists());
    }

    /// A step with a network reaches out through slirp4netns, never a service on the host's
    /// loopback; only a proxy setting that names the host's loopback opens it, rewritten to the
    /// address the host has inside the namespace.
    #[test]
    fn a_fetch_step_never_reaches_the_hosts_loopback() {
        let slirp = std::process::Command::new("slirp4netns")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !Sandbox::available() || !slirp {
            eprintln!("bubblewrap or slirp4netns not available here; skipped");
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                use std::io::Write;
                let mut s = s;
                let _ = s.write_all(b"secret\n");
            }
        });
        let probe = format!(
            "grep -c tap0 /proc/net/dev; \
             (exec 3<>/dev/tcp/127.0.0.1/{port} && echo REACHED-127) 2>/dev/null; \
             (exec 3<>/dev/tcp/10.0.2.2/{port} && echo REACHED-HOST) 2>/dev/null; \
             echo \"proxy=$HTTPS_PROXY\"; echo done"
        );
        let mut c = cmd(&["bash", "-c", &probe]);
        c.network = true;
        let mut out = Vec::new();
        let o = run(Sandbox::Bwrap, &c, &mut |b| out.extend_from_slice(b)).unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        assert!(o.ok(), "{text} {:?}", o.sandbox_error);
        assert!(
            text.lines().next() == Some("1"),
            "an interface of its own: {text}"
        );
        assert!(!text.contains("REACHED"), "{text}");

        // A proxy on the host's loopback, as QED_FETCH_PROXY sets it for development.
        c.env
            .push(("HTTPS_PROXY".into(), format!("http://127.0.0.1:{port}")));
        let mut out = Vec::new();
        let o = run(Sandbox::Bwrap, &c, &mut |b| out.extend_from_slice(b)).unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        assert!(o.ok(), "{text}");
        assert!(
            text.contains(&format!("proxy=http://10.0.2.2:{port}")),
            "{text}"
        );
        assert!(text.contains("REACHED-HOST"), "{text}");
        assert!(text.contains("can reach the host's loopback"), "{text}");

        // A step without a network still has none.
        let mut c = cmd(&["bash", "-c", "grep -c : /proc/net/dev"]);
        c.network = false;
        let mut out = Vec::new();
        run(Sandbox::Bwrap, &c, &mut |b| out.extend_from_slice(b)).unwrap();
        assert_eq!(String::from_utf8_lossy(&out).trim(), "1");
    }
}
