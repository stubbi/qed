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
/// Maximum chunks buffered between a step's output reader and its consumer.
pub const LOG_QUEUE_CHUNKS: usize = 16;
/// Only the exact counted replay canary uses this lower tier and its full-limit retry.
pub const REPLAY_MEMORY_CANARY_BYTES: u64 = 5 << 30;
pub const REPLAY_MEMORY_FULL_BYTES: u64 = 10 << 30;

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
    /// Writable directories whose contents nobody reads after the step (a tool's temporary
    /// files). The Kubernetes executor gives each an empty directory of the pod's own and copies
    /// nothing back; the local sandbox binds them like `rw`.
    pub scratch: Vec<PathBuf>,
    /// Trusted pipeline metadata for a shared copy-in to a Kubernetes run's volume. It never
    /// adds a path to a command's mounts and is ignored by the local executor.
    pub prestage: Option<Prestage>,
    /// For the ordinary standalone build, include the future empty export directory in the
    /// already necessary input archive. This never adds mounts or starts a separate copy.
    pub prestage_source_export_dirs: bool,
    /// The most memory the step is expected to need, in bytes, where QED measured it. The
    /// Kubernetes executor requests this instead of its per-step default; `None` takes the default.
    pub memory: Option<u64>,
    /// Trusted pipeline metadata: the memory, in bytes, a step that used all of its memory runs
    /// with once more, where that is more than the step memory. The Kubernetes executor bounds it
    /// by the run's memory; a local sandbox has no memory limit and ignores it. Only a library
    /// replay root's steps set it (ADR 0048).
    pub retry_memory: Option<u64>,
    /// Trusted pipeline-only canary. A reduced-memory failure cannot settle a counted replay.
    pub replay_memory_canary: bool,
    /// Trusted absolute deadline for a full-limit retry of this replay canary.
    pub replay_retry_deadline: Option<Instant>,
    /// Trusted run metadata; every step and retry of a selected pair uses the same codec.
    pub stage_codec_canary: bool,
    /// Trusted exact-pair soft first-placement hint; never a candidate setting.
    pub warm_placement_canary: bool,
    /// Trusted selected private base/trial only; never a submitted proof option.
    pub strict_dependency_readback: bool,
    /// Directories a [`Sandbox::Nested`] covers with an empty tmpfs before it binds the command's
    /// own paths: a batch pod's other members and its report (ADR 0046). Set only by the trusted
    /// batch plan; the other sandboxes and the Kubernetes executor ignore it.
    pub hide: Vec<PathBuf>,
    /// How a slot may run the step instead (ADR 0055), set only by the trusted pipeline. An
    /// executor without slots runs the command as it is.
    pub slot: Option<crate::slot::Plan>,
}

/// Fixed sets of files the trusted pipeline can prepare together before independent steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Prestage {
    /// The pair's sealed challenge, solution source, and the two fresh empty output directories.
    PairStart,
    /// Both reader configurations are ready. Only worker-written scratch/comparator roots.
    PairExportReaders,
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
    /// The log may omit bytes from the original output stream.
    pub log_incomplete: bool,
    /// Transport failed before EOF, so the final diagnostics may also be missing.
    pub log_transport_interrupted: bool,
    /// Set when the sandbox itself could not be started (bubblewrap's own error).
    pub sandbox_error: Option<String>,
    /// Set when the step was ended for using all the memory it may use: that limit, in bytes, or 0
    /// where the executor does not know it.
    pub out_of_memory: Option<u64>,
    /// An earlier attempt of the step was ended for using all of this much memory, and the step ran
    /// again with more; this outcome is the second attempt's.
    pub ran_out_of_memory_at: Option<u64>,
    /// The Kubernetes executor's container ended with [`RUNTIME_ERROR_EXIT`], no signal, and the
    /// reason `Error` or none. The cluster's runtime reports a memory kill so, so a step that runs
    /// again after a memory kill runs again after this end too ([`Outcome::may_be_out_of_memory`]).
    /// It is never recorded as a memory kill: the runtime may have failed otherwise, or the process
    /// may have exited with 128 itself.
    pub runtime_error_exit: bool,
    /// An earlier attempt of the step with this memory limit ended with [`RUNTIME_ERROR_EXIT`]
    /// ([`Outcome::runtime_error_exit`]), and the step ran again with more; this outcome is the
    /// later attempt's.
    pub ran_again_after_runtime_error_at: Option<u64>,
    /// For Kubernetes: the main container's reported time between start and termination. Null
    /// when either timestamp is unavailable; not the legacy worker/API wall interval. After a
    /// retry, this is the last attempt's value; see `kubernetes_timing` for all attempts.
    pub container_wall_ms: Option<u64>,
    /// Extra Job and Pod timing observed by the Kubernetes adapter for this attempt only.
    pub kubernetes_pod_timing: Option<crate::telemetry::KubernetesPodTiming>,
    /// Trusted worker phase measurements, including every attempt of a Kubernetes step.
    pub kubernetes_timing: Option<crate::telemetry::KubernetesStepTiming>,
    /// Bounded diagnostic prefix from the final retry only; the authoritative log contains all
    /// attempts. Never derive this boundary from the contents of a process's log.
    pub retry_log_head: Option<Vec<u8>>,
    /// Paths where the step left a FIFO, socket or device. The Kubernetes executor lists such a
    /// file among a step's outputs and never makes it in the run's directory, so a reader finds
    /// nothing there; this records that the step put something there.
    pub special_files: Vec<PathBuf>,
    /// The batch of a pair group that ran this command (ADR 0046), recorded as `outputs.batch`.
    pub batch: Option<crate::group::BatchPlacement>,
    /// The step ran to its end, and the executor could not copy back what it wrote. Set with
    /// `sandbox_error`, which then says why the copy failed.
    pub copy_back_failed: bool,
    /// A slot served the step (ADR 0055), recorded as `outputs.slot`.
    pub slot: Option<crate::slot::Placement>,
    /// A slot was to serve the step and could not; the step ran as it does without slots. Recorded
    /// as `outputs.slot_fault`.
    pub slot_fault: Option<String>,
}

impl Outcome {
    /// The step ended with exit 0 within its limits, and the executor brought back what it wrote.
    /// Only then may the pipeline read the step's outputs. A sandbox error after exit 0 is an
    /// executor that could not collect them, which says nothing about the step's inputs.
    pub fn ok(&self) -> bool {
        self.exit_code == Some(0)
            && !self.timed_out
            && self.sandbox_error.is_none()
            && !self.copy_back_failed
            && self.out_of_memory.is_none()
    }

    /// The step was ended for using all of its memory, or ended as the cluster's runtime reports
    /// that ([`Outcome::runtime_error_exit`]). This decides only whether a step runs again with
    /// more memory, or with one process per module (ADR 0026). It is never a verdict.
    pub fn may_be_out_of_memory(&self) -> bool {
        self.out_of_memory.is_some() || self.runtime_error_exit
    }
}

/// The exit code containerd and runsc give a container they could not start or whose end they
/// could not read. runsc 20261012.0, which the cluster runs under the systemd cgroup driver, gives
/// it a memory kill too: systemd removes the container's scope as soon as its process dies, so the
/// shim's exit-time check for a memory kill fails with ENOENT, and the kill is reported as 128
/// instead of 137 with the reason `OOMKilled` (google/gvisor#14905 and #15753, merged
/// 14 Oct 2026). Remove this, with [`Outcome::runtime_error_exit`] and what reads it, once the
/// cluster's runtime reports such a kill as 137.
pub const RUNTIME_ERROR_EXIT: i32 = 128;

/// Why a step that ended with [`RUNTIME_ERROR_EXIT`] runs again as after a memory kill, for its
/// log and its reason.
pub const RUNTIME_ERROR_WHY: &str = "128 is the container runtime's internal error code, which \
    runsc 20261012.0 also gives a memory kill under the systemd cgroup driver";

/// What the log of a step that used all of `used` bytes of memory says before the step runs again
/// with `again` bytes. It starts with a newline: the killed attempt's last line may lack its own,
/// and a root's kernel step reads the lines of its log (ADR 0048).
pub fn memory_retry_notice(used: u64, again: u64) -> Vec<u8> {
    format!(
        "\n[qed: the step used all of its {} MiB; it runs again with {} MiB]\n",
        used >> 20,
        again >> 20
    )
    .into_bytes()
}

/// What the log of a step that ended with [`RUNTIME_ERROR_EXIT`] with `limit` bytes says before
/// the step runs again with `again` bytes. Like [`memory_retry_notice`], it starts with a newline.
pub fn runtime_error_retry_notice(limit: u64, again: u64) -> Vec<u8> {
    format!(
        "\n[qed: the step ended with exit code 128 at {} MiB. {RUNTIME_ERROR_WHY}. It runs again \
         with {} MiB]\n",
        limit >> 20,
        again >> 20
    )
    .into_bytes()
}

/// Capture the final invocation's diagnostic prefix while preserving every byte in the
/// original log stream. The producer owns its channel, so EOF joins the same invocation.
pub async fn capture_retry_log<F, Fut>(
    log: &tokio::sync::mpsc::Sender<Vec<u8>>,
    run: F,
) -> anyhow::Result<Outcome>
where
    F: FnOnce(tokio::sync::mpsc::Sender<Vec<u8>>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Outcome>>,
{
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(LOG_QUEUE_CHUNKS);
    let drain = async {
        let mut head = Vec::new();
        while let Some(chunk) = rx.recv().await {
            let keep = chunk
                .len()
                .min((256usize * 1024).saturating_sub(head.len()));
            head.extend_from_slice(&chunk[..keep]);
            let _ = log.send(chunk).await;
        }
        head
    };
    let (result, head) = tokio::join!(run(tx), drain);
    result.map(|mut outcome| {
        if outcome.retry_log_head.is_none() {
            outcome.retry_log_head = Some(head);
        }
        outcome
    })
}

/// Which isolation local steps get.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    /// bubblewrap + setpriv, as described above. Needs root.
    Bwrap,
    /// bubblewrap in a user namespace of its own, for a member of a batch pod, which runs as
    /// uid 65534 without privilege (ADR 0046): user, pid, network, ipc, uts and cgroup
    /// namespaces, uid and gid 65534 inside, no further user namespaces, the root read-only with
    /// [`Command::hide`] covered as well, and only the command's own paths bound back.
    Nested,
    /// No isolation: only for a machine that is thrown away. Recorded as `none`.
    None,
}

impl Sandbox {
    pub fn name(self) -> &'static str {
        match self {
            Sandbox::Bwrap => {
                "bwrap: pid+net+ipc+uts+cgroup namespaces, read-only root, nobody, no capabilities"
            }
            Sandbox::Nested => {
                "bwrap-userns: user+pid+net+ipc+uts+cgroup namespaces, read-only root, other members hidden, nobody"
            }
            Sandbox::None => "none",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Sandbox::Bwrap => "bwrap",
            Sandbox::Nested => "bwrap-userns",
            Sandbox::None => "none",
        }
    }

    /// Whether [`Sandbox::Nested`] works here: `bwrap` present, user namespaces allowed, and a
    /// trial run passes. It needs no privilege.
    pub fn nested_available() -> bool {
        let trial = Command {
            argv: vec!["/bin/true".into()],
            cwd: PathBuf::from("/"),
            timeout: Duration::from_secs(20),
            ..Default::default()
        };
        matches!(run(Sandbox::Nested, &trial, &mut |_| {}), Ok(o) if o.ok())
    }

    fn is_bwrap(self) -> bool {
        matches!(self, Sandbox::Bwrap | Sandbox::Nested)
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

/// Whether `path` is under a directory every bubblewrap sandbox covers with an empty tmpfs.
pub fn covered(path: &Path) -> bool {
    COVERED.iter().any(|c| path.starts_with(c))
}

/// The directories of [`Command::hide`] a nested sandbox covers itself (those not already
/// covered), checked so that hiding fails closed: each is a real directory, never a link, none of
/// the command's own paths equals or contains one, and every path the command binds under a
/// hidden or covered directory is its own canonical path.
///
/// bubblewrap follows links when it opens a bind's source, so a member that left a link in a
/// directory it could write (`out/up -> ../..`) would get the real tree under it mounted over the
/// hide when a later step binds the link. A text comparison of paths cannot see that; this check
/// resolves each such bind. Members of a batch run one after another and the next one starts only
/// after this check, so nothing can change a path between the check and the mount.
pub fn nested_hidden(cmd: &Command) -> anyhow::Result<Vec<PathBuf>> {
    let mut hidden = Vec::new();
    for h in &cmd.hide {
        anyhow::ensure!(
            h.is_absolute() && h.parent().is_some(),
            "{} cannot be hidden",
            h.display()
        );
        if let Some(b) = cmd
            .ro
            .iter()
            .chain(&cmd.rw)
            .chain(&cmd.scratch)
            .find(|b| h.starts_with(b))
        {
            anyhow::bail!(
                "the step binds {}, which holds {}, a path it must not see",
                b.display(),
                h.display()
            );
        }
        let is_dir = std::fs::symlink_metadata(h).is_ok_and(|m| m.file_type().is_dir());
        anyhow::ensure!(is_dir, "{} is not a directory to hide", h.display());
        if !covered(h) {
            hidden.push(h.clone());
        }
    }
    let shared = |p: &Path| covered(p) || cmd.hide.iter().any(|h| p.starts_with(h));
    for b in cmd
        .ro
        .iter()
        .chain(&cmd.rw)
        .chain(&cmd.scratch)
        .map(PathBuf::as_path)
        .chain(cmd.stdout_to.iter().filter_map(|p| p.parent()))
        .filter(|b| shared(b))
    {
        let canonical = std::fs::canonicalize(b)
            .map_err(|e| anyhow::anyhow!("{} cannot be resolved: {e}", b.display()))?;
        anyhow::ensure!(
            canonical == b,
            "{} is reached through a link, to {}; the step does not run",
            b.display(),
            canonical.display()
        );
    }
    Ok(hidden)
}

fn ancestors_to_create(path: &Path, covered: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp);
        if cur.as_os_str().len() > 1
            && cur != path
            && covered
                .iter()
                .any(|c| cur.starts_with(c) && cur != Path::new(c))
        {
            out.push(cur.clone());
        }
    }
    out
}

fn resolver_target(destination: &Path, covered: &[&str]) -> std::io::Result<PathBuf> {
    let mut path = destination.to_path_buf();
    // A symlink inside a masked directory will not exist in the sandbox.
    'links: for _ in 0..40 {
        let mut prefix = PathBuf::new();
        let mut rest = path.components();
        while let Some(component) = rest.next() {
            prefix.push(component.as_os_str());
            if !prefix.symlink_metadata()?.is_symlink() {
                continue;
            }
            let parent = prefix.parent().unwrap_or(Path::new("/")).canonicalize()?;
            if covered.iter().any(|dir| parent.starts_with(dir)) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    format!(
                        "resolver symlink {} is hidden by the sandbox",
                        prefix.display()
                    ),
                ));
            }
            let mut next = parent.join(prefix.read_link()?);
            next.extend(rest);
            path = next;
            continue 'links;
        }
        return path.canonicalize();
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "too many resolver symlinks",
    ))
}

fn resolver_bind_args(
    source: &Path,
    destination: &Path,
    covered: &[&str],
) -> std::io::Result<Vec<String>> {
    let target = resolver_target(destination, covered).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("cannot resolve {}: {error}", destination.display()),
        )
    })?;
    if !target.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} does not resolve to a regular file",
                destination.display()
            ),
        ));
    }

    // /etc/resolv.conf can point into a covered tree. Recreate only its empty parents.
    // Bind the resolved path because bubblewrap sets up mounts before entering the new root.
    let target_name = target.to_str().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "resolver path is not UTF-8",
        )
    })?;
    let mut args = Vec::new();
    for parent in ancestors_to_create(&target, covered) {
        args.extend([
            "--perms".into(),
            "0755".into(),
            "--dir".into(),
            parent.display().to_string(),
        ]);
    }
    args.extend([
        "--ro-bind".into(),
        source.display().to_string(),
        target_name.into(),
    ]);
    Ok(args)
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
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut out = Vec::new();
    f.take(cap).read_to_end(&mut out)?;
    Ok(out)
}

const MAX_MEASUREMENT_BYTES: usize = 64 * 1024;

fn read_measurement(path: &Path) -> Option<(u64, u64)> {
    let bytes = read_capped(path, (MAX_MEASUREMENT_BYTES + 1) as u64).ok()?;
    if bytes.len() > MAX_MEASUREMENT_BYTES {
        return None;
    }
    let value = serde_json::from_slice::<serde_json::Value>(&bytes).ok()?;
    Some((
        value["cpu_ms"].as_u64().unwrap_or(0),
        value["peak_memory_bytes"].as_u64().unwrap_or(0),
    ))
}

fn write_measurement(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    // The preceding command could have left a file at this path, including a symlink or FIFO.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(bytes)
}

/// The bubblewrap command line for `cmd`.
pub fn bwrap_argv(cmd: &Command) -> Vec<String> {
    sandbox_argv(cmd, Sandbox::Bwrap, &[])
}

/// The bubblewrap command line for `cmd` in `sandbox`, [`Sandbox::Bwrap`] or [`Sandbox::Nested`],
/// with `hidden` from [`nested_hidden`] covered in a nested sandbox.
fn sandbox_argv(cmd: &Command, sandbox: Sandbox, hidden: &[PathBuf]) -> Vec<String> {
    let nested = sandbox == Sandbox::Nested;
    let mut a: Vec<String> = vec!["bwrap".into()];
    if nested {
        // The batch supervisor has no privilege: the member gets a user namespace of its own,
        // is nobody inside it, and may not make another.
        a.extend(
            [
                "--unshare-user",
                "--uid",
                "65534",
                "--gid",
                "65534",
                "--disable-userns",
            ]
            .iter()
            .map(|s| s.to_string()),
        );
    }
    a.extend(
        [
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
        .map(|s| s.to_string()),
    );
    // Every step has a network namespace of its own. A step with a network gets an outbound-only
    // interface from slirp4netns ([`run`]); bubblewrap waits on fd 4 until it is up and reports
    // its child's pid on fd 3.
    a.push("--unshare-net".into());
    if cmd.network && !nested {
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
    let hidden = if nested { hidden } else { &[] };
    for h in hidden {
        a.extend([
            "--perms".into(),
            "0755".into(),
            "--tmpfs".into(),
            h.display().to_string(),
        ]);
    }
    let covered: Vec<&str> = COVERED
        .iter()
        .copied()
        .chain(hidden.iter().filter_map(|h| h.to_str()))
        .collect();
    let mut made: Vec<PathBuf> = Vec::new();
    let mut binds: Vec<(&PathBuf, bool)> = cmd.ro.iter().map(|p| (p, false)).collect();
    binds.extend(cmd.rw.iter().chain(&cmd.scratch).map(|p| (p, true)));
    // Parents first, so that a writable directory inside a read-only one stays writable.
    binds.sort_by_key(|(p, _)| p.components().count());
    for (p, rw) in binds {
        for anc in ancestors_to_create(p, &covered) {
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
    if nested {
        a.push("--".into());
        a.extend(cmd.argv.iter().cloned());
        return a;
    }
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
        Sandbox::Nested => sandbox_argv(cmd, Sandbox::Nested, &nested_hidden(cmd)?),
        Sandbox::Bwrap => {
            let mut a = bwrap_argv(cmd);
            if let Some(f) = &resolv
                && let Some(i) = a.iter().position(|x| x == "--chdir")
            {
                let args = resolver_bind_args(f, Path::new("/etc/resolv.conf"), &COVERED)?;
                a.splice(i..i, args);
            }
            a
        }
        Sandbox::None => cmd.argv.clone(),
    };
    for d in cmd.rw.iter().chain(&cmd.scratch) {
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
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(LOG_QUEUE_CHUNKS);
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
    let read_failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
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
        let read_failed = read_failed.clone();
        readers.push(std::thread::spawn(move || {
            let mut stream = stream;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        read_failed.store(true, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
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
        // Check the process and deadline between batches even if it is still writing.
        for _ in 0..LOG_QUEUE_CHUNKS {
            let Ok(chunk) = rx.try_recv() else { break };
            if sandbox_log.len() < 4096 {
                let take = chunk.len().min(4096 - sandbox_log.len());
                sandbox_log.extend_from_slice(&chunk[..take]);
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
                    let take = chunk.len().min(4096 - sandbox_log.len());
                    sandbox_log.extend_from_slice(&chunk[..take]);
                }
                log(&chunk)
            }
            Err(mpsc::RecvTimeoutError::Timeout) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
    }
    // The process is gone. Whatever still holds its pipes (nothing should: the pid namespace died
    // with it) gets a few seconds, then is not listened to any more.
    let give_up = Instant::now() + Duration::from_secs(5);
    let mut streams_closed = false;
    while Instant::now() < give_up {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => log(&chunk),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                streams_closed = true;
                break;
            }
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
    } else if sandbox.is_bwrap() && exit_code == Some(1) && sandbox_log.starts_with(b"bwrap: ") {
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
        && let Some((measured_cpu, measured_memory)) = read_measurement(&f)
    {
        cpu_ms = cpu_ms.max(measured_cpu);
        peak_memory_bytes = peak_memory_bytes.max(measured_memory);
    }
    drop(stats_dir);
    let log_incomplete = !streams_closed || read_failed.load(std::sync::atomic::Ordering::Relaxed);
    Ok(Outcome {
        exit_code,
        signal,
        timed_out,
        wall_ms,
        cpu_ms,
        peak_memory_bytes,
        log_incomplete,
        log_transport_interrupted: log_incomplete,
        sandbox_error,
        // A local sandbox has no memory limit of its own.
        out_of_memory: None,
        ran_out_of_memory_at: None,
        runtime_error_exit: false,
        ran_again_after_runtime_error_at: None,
        container_wall_ms: None,
        kubernetes_pod_timing: None,
        kubernetes_timing: None,
        retry_log_head: None,
        // Special files stay where the step left them, and a reader finds them there.
        special_files: Vec::new(),
        batch: None,
        // A local step writes its outputs in place.
        copy_back_failed: false,
        slot: None,
        slot_fault: None,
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
    let _ = write_measurement(stats, line.as_bytes());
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

/// Why [`seal_file`] sealed nothing. Which of these it is decides whose doing it was.
#[derive(Debug, thiserror::Error)]
pub enum SealError {
    /// Nothing is at the path.
    #[error("{0} was not found")]
    Missing(String),
    /// What is at the path cannot be used: a link, a FIFO, a socket, a directory, a file with more
    /// than one name or one over the limit. The step that wrote it can make each of these.
    #[error("{0}")]
    Unusable(String),
    /// QED could not read the file or write its copy.
    #[error("{0}")]
    Copy(String),
}

/// What it means that `src` could not be opened for sealing. The step that wrote it can cause a
/// link (`ELOOP`), a file where a directory belongs (`ENOTDIR`), a directory (`EISDIR`) and a socket
/// (`ENXIO`): those are what it left. Nothing there is [`SealError::Missing`]. Every other error is
/// the host's, so QED could not make the copy: `EMFILE`, `ENFILE`, `EIO`, `ENOMEM`, `ENOSPC`, and
/// also `EACCES` and `EPERM`. No permission a step sets stops the worker: beside bubblewrap the
/// worker runs as root, and in Kubernetes it makes every output itself, 0644 or 0755. Only a local
/// run without a sandbox, as a user who is not root, lets a step make its module unreadable; that
/// faults, and a fault is no verdict.
fn open_error(src: &Path, e: std::io::Error) -> SealError {
    let path = src.display();
    match e.raw_os_error() {
        Some(libc::ENOENT) => SealError::Missing(path.to_string()),
        Some(libc::ELOOP | libc::ENOTDIR | libc::EISDIR | libc::ENXIO) => {
            SealError::Unusable(format!("{path} is a link or cannot be opened ({e})"))
        }
        _ => SealError::Copy(format!("{path}: {e}")),
    }
}

/// Copy a file a sandboxed step wrote into a directory it cannot write, refusing links, pipes,
/// directories, files with more than one name and files over `max_bytes`. Returns the SHA-256.
pub fn seal_file(src: &Path, dst: &Path, max_bytes: u64) -> Result<String, SealError> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let path = src.display();
    let copy = |e: std::io::Error| SealError::Copy(format!("{path}: {e}"));
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(src)
        .map_err(|e| open_error(src, e))?;
    let md = f.metadata().map_err(copy)?;
    if !md.file_type().is_file() {
        return Err(SealError::Unusable(format!("{path} is not a regular file")));
    }
    if md.nlink() != 1 {
        return Err(SealError::Unusable(format!(
            "{path} has more than one name (a hard link)"
        )));
    }
    if md.len() > max_bytes {
        return Err(SealError::Unusable(format!(
            "{path} is larger than {max_bytes} bytes"
        )));
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(copy)?;
    }
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(copy)?;
    let mut h = Sha256::new();
    let mut left = md.len();
    let mut buf = vec![0u8; 1 << 20];
    let mut f = f;
    while left > 0 {
        let n = f
            .read(&mut buf[..(left.min(1 << 20)) as usize])
            .map_err(copy)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        std::io::Write::write_all(&mut out, &buf[..n]).map_err(copy)?;
        left -= n as u64;
    }
    std::fs::set_permissions(dst, std::os::unix::fs::PermissionsExt::from_mode(0o644))
        .map_err(copy)?;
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

    /// A batch member's sandbox covers what the plan hides before it binds the member's own
    /// paths, needs no privilege, and has no network.
    #[test]
    fn a_nested_sandbox_hides_what_the_plan_hides_then_binds_the_members_paths() {
        let c = Command {
            argv: vec!["true".into()],
            cwd: PathBuf::from("/etc/m0/out"),
            ro: vec![PathBuf::from("/etc/m0/in")],
            rw: vec![PathBuf::from("/etc/m0/out")],
            hide: vec![PathBuf::from("/etc")],
            network: true,
            ..Default::default()
        };
        // `nested_hidden` checks the paths on disk; here only the command line is built.
        let a = sandbox_argv(&c, Sandbox::Nested, &[PathBuf::from("/etc")]);
        let at = |w: &[&str]| a.windows(w.len()).position(|x| x == w);
        let hidden = at(&["--tmpfs", "/etc"]).expect("the hidden directory is covered");
        let bind = at(&["--bind", "/etc/m0/out", "/etc/m0/out"]).expect("its writable path");
        assert!(hidden < bind, "{a:?}");
        assert!(at(&["--ro-bind", "/etc/m0/in", "/etc/m0/in"]).is_some());
        assert!(at(&["--dir", "/etc/m0"]).is_some());
        for flag in [
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--unshare-net",
        ] {
            assert!(a.iter().any(|x| x == flag), "{flag}: {a:?}");
        }
        assert!(at(&["--uid", "65534"]).is_some() && at(&["--gid", "65534"]).is_some());
        assert!(
            !a.iter().any(|x| x == "setpriv" || x == "--info-fd"),
            "{a:?}"
        );
        let plain = sandbox_argv(&c, Sandbox::Bwrap, &[PathBuf::from("/etc")]);
        assert!(
            !plain.windows(2).any(|x| x == ["--tmpfs", "/etc"]),
            "only a nested sandbox reads `hide`"
        );
    }

    /// Review of #268, round 1, finding 3: what a member must not see is never skipped. A path to
    /// hide that is a file, a link or missing, or that one of the member's own paths holds,
    /// stops the sandbox before anything runs.
    #[test]
    fn hiding_fails_closed() {
        let dir = tempfile::tempdir_in("/var/lib")
            .or_else(|_| tempfile::tempdir())
            .unwrap();
        let root = dir.path().join("group");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(dir.path().join("plan.json"), "{}").unwrap();
        std::os::unix::fs::symlink(&root, dir.path().join("link")).unwrap();
        let member = |hide: &Path, ro: &[&Path]| Command {
            argv: vec!["true".into()],
            cwd: PathBuf::from("/"),
            ro: ro.iter().map(|p| p.to_path_buf()).collect(),
            hide: vec![hide.to_path_buf()],
            ..Default::default()
        };
        let expected: Vec<PathBuf> = if covered(&root) {
            vec![]
        } else {
            vec![root.clone()]
        };
        assert_eq!(nested_hidden(&member(&root, &[])).unwrap(), expected);
        for bad in ["plan.json", "link", "missing"] {
            assert!(
                nested_hidden(&member(&dir.path().join(bad), &[])).is_err(),
                "{bad}"
            );
        }
        for ancestor in [Path::new("/"), dir.path(), &root] {
            assert!(
                nested_hidden(&member(&root, &[ancestor])).is_err(),
                "{}",
                ancestor.display()
            );
        }
        assert!(nested_hidden(&member(Path::new("/"), &[])).is_err());
    }

    /// Review of #268, round 2, L1: a bind that a member's own link leads elsewhere stops the
    /// sandbox, wherever the link is on its path.
    #[test]
    fn a_bind_through_a_link_stops_the_sandbox() {
        let dir = tempfile::tempdir_in("/var/lib")
            .or_else(|_| tempfile::tempdir())
            .unwrap();
        let root = dir.path().join("group");
        let out = root.join("m1/out");
        std::fs::create_dir_all(&out).unwrap();
        std::os::unix::fs::symlink("../..", out.join("up")).unwrap();
        std::fs::create_dir(out.join("real")).unwrap();
        std::os::unix::fs::symlink("real", out.join("alias")).unwrap();
        let member = |ro: PathBuf| Command {
            argv: vec!["true".into()],
            cwd: PathBuf::from("/"),
            ro: vec![ro],
            rw: vec![out.clone()],
            hide: vec![root.clone()],
            ..Default::default()
        };
        assert!(nested_hidden(&member(out.join("real"))).is_ok());
        for through in [out.join("up"), out.join("up/m1"), out.join("alias")] {
            let e = nested_hidden(&member(through.clone())).unwrap_err();
            assert!(
                e.to_string().contains("through a link"),
                "{}: {e}",
                through.display()
            );
        }
        let mut writes = member(out.join("real"));
        writes.stdout_to = Some(out.join("alias/stdout"));
        assert!(
            nested_hidden(&writes).is_err(),
            "the directory of its standard output"
        );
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
    fn optional_measurement_requires_a_bounded_regular_file() {
        let d = tempfile::tempdir().unwrap();
        let stats = d.path().join("stats.json");
        let json = br#"{"cpu_ms":7,"peak_memory_bytes":1024}"#;
        write_measurement(&stats, json).unwrap();
        assert_eq!(read_measurement(&stats), Some((7, 1024)));

        let link = d.path().join("link");
        std::os::unix::fs::symlink(&stats, &link).unwrap();
        assert_eq!(read_measurement(&link), None);
        assert_eq!(
            write_measurement(&link, b"other").unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(read_measurement(&stats), Some((7, 1024)));

        let mut oversized = json.to_vec();
        oversized.resize(MAX_MEASUREMENT_BYTES + 1, b' ');
        std::fs::write(&stats, oversized).unwrap();
        assert_eq!(read_measurement(&stats), None);

        let fifo = d.path().join("fifo");
        let raw_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // The owned C string is NUL-terminated and lives through mkfifo.
        assert_eq!(unsafe { libc::mkfifo(raw_path.as_ptr(), 0o600) }, 0);
        let (send, receive) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let read = read_measurement(&fifo);
            let write = write_measurement(&fifo, json).unwrap_err().kind();
            send.send((read, write)).unwrap();
        });
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(5)).unwrap(),
            (None, std::io::ErrorKind::AlreadyExists)
        );
        worker.join().unwrap();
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
            let e = seal_file(bad, &d.path().join("sealed/x"), 1 << 20).unwrap_err();
            assert!(matches!(e, SealError::Unusable(_)), "{bad:?}: {e:?}");
            assert!(e.to_string().contains(word), "{bad:?}: {e}");
        }
        assert!(matches!(
            seal_file(&good, &d.path().join("sealed/y"), 3),
            Err(SealError::Unusable(_))
        ));
        // Nothing there is told apart: the step may not have written it, or it was lost.
        assert!(matches!(
            seal_file(&d.path().join("none"), &d.path().join("sealed/z"), 1 << 20),
            Err(SealError::Missing(_))
        ));
        // The copy's own failure is QED's.
        assert!(matches!(
            seal_file(&good, &d.path().join("sealed/good"), 1 << 20),
            Err(SealError::Copy(_))
        ));
        // A file where a directory belongs, and a socket, are the step's doing.
        let socket = d.path().join("socket");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        for bad in [good.join("out.olean"), socket] {
            assert!(
                matches!(
                    seal_file(&bad, &d.path().join("sealed/w"), 1 << 20),
                    Err(SealError::Unusable(_))
                ),
                "{bad:?}"
            );
        }
    }

    /// An open error the step can cause is its rejection; one of the host's is QED's fault.
    #[test]
    fn seal_tells_the_steps_open_errors_from_the_hosts() {
        let src = Path::new("/work/build/solution/out.olean");
        let of = |errno| open_error(src, std::io::Error::from_raw_os_error(errno));
        assert!(matches!(of(libc::ENOENT), SealError::Missing(_)));
        for errno in [libc::ELOOP, libc::ENOTDIR, libc::EISDIR, libc::ENXIO] {
            assert!(matches!(of(errno), SealError::Unusable(_)), "{errno}");
        }
        // No permission a step sets stops the worker: it runs as root beside bubblewrap, and in
        // Kubernetes it makes every output itself, 0644 or 0755.
        for errno in [
            libc::EACCES,
            libc::EPERM,
            libc::EMFILE,
            libc::ENFILE,
            libc::EIO,
            libc::ENOMEM,
            libc::ENOSPC,
            libc::EINTR,
        ] {
            assert!(matches!(of(errno), SealError::Copy(_)), "{errno}");
        }
    }

    #[test]
    fn resolver_bind_recreates_parents_hidden_by_the_sandbox() {
        use std::os::unix::fs::symlink;

        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let source = root.join("generated-resolv.conf");
        std::fs::write(&source, "nameserver 10.0.2.3\n").unwrap();
        let etc = root.join("etc");
        std::fs::create_dir(&etc).unwrap();
        let dest = etc.join("resolv.conf");
        let mask = root.join("run");
        let covered = [mask.to_str().unwrap()];
        let parent = mask.join("systemd/resolve");
        std::fs::create_dir_all(&parent).unwrap();
        let host = parent.join("stub-resolv.conf");

        symlink("../run/systemd/resolve/stub-resolv.conf", &dest).unwrap();
        assert!(resolver_bind_args(&source, &dest, &covered).is_err());
        std::fs::create_dir(&host).unwrap();
        assert!(resolver_bind_args(&source, &dest, &covered).is_err());
        std::fs::remove_dir(&host).unwrap();
        std::fs::write(&host, "nameserver 127.0.0.53\n").unwrap();

        let args = resolver_bind_args(&source, &dest, &covered).unwrap();
        assert_eq!(
            args,
            [
                "--perms",
                "0755",
                "--dir",
                mask.join("systemd").to_str().unwrap(),
                "--perms",
                "0755",
                "--dir",
                parent.to_str().unwrap(),
                "--ro-bind",
                source.to_str().unwrap(),
                host.to_str().unwrap()
            ]
        );
        let absolute = etc.join("absolute.conf");
        symlink(&host, &absolute).unwrap();
        assert_eq!(
            resolver_bind_args(&source, &absolute, &covered).unwrap(),
            args
        );
        assert_eq!(resolver_bind_args(&source, &host, &covered).unwrap(), args);

        let hidden = mask.join("redirect");
        symlink(&parent, &hidden).unwrap();
        let through_hidden = etc.join("through-hidden.conf");
        symlink("../run/redirect/stub-resolv.conf", &through_hidden).unwrap();
        assert_eq!(
            resolver_bind_args(&source, &through_hidden, &covered)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::Unsupported
        );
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
             echo \"resolver=$(cat /etc/resolv.conf)\"; \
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
        assert!(
            text.contains(&format!("resolver=nameserver {SLIRP_DNS}")),
            "{text}"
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
