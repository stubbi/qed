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
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut out = Vec::new();
    f.take(cap).read_to_end(&mut out)?;
    Ok(out)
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
    if !cmd.network {
        a.push("--unshare-net".into());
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

/// Run `cmd`, streaming its output (standard error, and standard output unless it goes to a file)
/// to `log`. Output is read as it comes; nothing is buffered beyond one read.
pub fn run(sandbox: Sandbox, cmd: &Command, log: &mut dyn FnMut(&[u8])) -> anyhow::Result<Outcome> {
    // The measuring shim, when there is one and a place to write its figures.
    let stats_dir = tempfile::Builder::new()
        .prefix("qed-stats-")
        .tempdir_in("/var/tmp")
        .ok();
    let shim = measuring_shim();
    let mut cmd = cmd.clone();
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
    let cmd = &cmd;
    let argv = match sandbox {
        Sandbox::Bwrap => bwrap_argv(cmd),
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
    unsafe {
        c.pre_exec(move || {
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
    let mut child = c.spawn()?;
    let pid = child.id() as libc::pid_t;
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
    let sandbox_error =
        if sandbox == Sandbox::Bwrap && exit_code == Some(1) && sandbox_log.starts_with(b"bwrap: ")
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
}
