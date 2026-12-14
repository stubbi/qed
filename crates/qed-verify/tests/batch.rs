//! Members of one batch pod against each other (ADR 0046), in real nested bubblewrap sandboxes.
//!
//! Each member has `in/` (read-only, its source) and `out/` (writable, its outputs) under the
//! batch's root, as a pair's work directory has. The supervisor runs them one after another, with
//! the batch's root and the report hidden. Every attack must fail to reach another member, and an
//! honest member's outcome and output must be the ones it gets in a batch of its own.
//!
//! The tests need `bwrap` and unprivileged user namespaces, and they never run as root: a member
//! is its caller's user outside its namespace, so a weakened sandbox run as root could signal the
//! host's processes. Without them the tests say so and pass, unless `QED_REQUIRE_SANDBOX_TESTS`
//! is set, which makes a skip fail. Here they run on Linux namespaces; under runsc they are part
//! of the batch pod's qualification.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use qed_verify::batch::{self, MemberResult, Plan, PlannedCommand, Report};
use qed_verify::local::Sandbox;

/// A batch root that no sandbox covers by default, so that `hide` is what hides it, as it hides a
/// run's directory in a batch pod: under `QED_BATCH_TEST_ROOT` when it is set, or wherever one can
/// be made. When the tests are required, a root under a covered directory would test less than the
/// pod needs, and fails.
fn batch_root() -> tempfile::TempDir {
    let bases: Vec<PathBuf> = match std::env::var_os("QED_BATCH_TEST_ROOT") {
        Some(base) => vec![base.into()],
        None => ["/var/lib", "/srv", "/opt"].map(PathBuf::from).to_vec(),
    };
    for base in bases {
        if let Ok(dir) = tempfile::Builder::new()
            .prefix("qed-batch-")
            .tempdir_in(base)
            && !qed_verify::local::covered(dir.path())
        {
            return dir;
        }
    }
    assert!(
        std::env::var_os("QED_REQUIRE_SANDBOX_TESTS").is_none(),
        "QED_REQUIRE_SANDBOX_TESTS is set, but no batch root can be made outside the directories \
         every sandbox covers; set QED_BATCH_TEST_ROOT to a writable one"
    );
    tempfile::tempdir().unwrap()
}

struct Batch {
    root: tempfile::TempDir,
    members: Vec<PlannedCommand>,
    /// The report directory's name under the root: each batch of a group has its own.
    report: &'static str,
}

impl Batch {
    fn new() -> Batch {
        Batch {
            root: batch_root(),
            members: vec![],
            report: "report",
        }
    }

    /// The next batch of the same group: the same root and member trees, a new report.
    fn next(self, report: &'static str) -> Batch {
        Batch {
            root: self.root,
            members: vec![],
            report,
        }
    }

    fn dir(&self, k: usize) -> PathBuf {
        self.root.path().join(format!("m{k}"))
    }

    fn report_dir(&self) -> PathBuf {
        self.root.path().join(self.report)
    }

    /// Member k runs `script` in its own `out/`, with its source `in/source.txt` holding
    /// `secret-k`. `$ROOT` is the batch's root and `$OTHER` another member's directory.
    fn add(&mut self, script: &str, other: usize) {
        let k = self.members.len();
        let dir = self.dir(k);
        std::fs::create_dir_all(dir.join("in")).unwrap();
        std::fs::create_dir_all(dir.join("out")).unwrap();
        if !dir.join("in/source.txt").exists() {
            std::fs::write(dir.join("in/source.txt"), format!("secret-{k}\n")).unwrap();
        }
        self.members.push(PlannedCommand {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: vec![
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("ROOT".into(), self.root.path().display().to_string()),
                ("OTHER".into(), self.dir(other).display().to_string()),
                ("SUPERVISOR".into(), std::process::id().to_string()),
            ],
            cwd: dir.join("out"),
            ro: vec![dir.join("in")],
            rw: vec![dir.join("out")],
            scratch: vec![],
            stdout_to: None,
            timeout_ms: 20_000,
            max_file_bytes: 64 << 20,
            reserve_bytes: 1 << 20,
            reserve_inodes: 0,
            hide: vec![self.root.path().to_path_buf()],
        });
    }

    fn run(&self) -> Report {
        let report_dir = self.report_dir();
        std::fs::create_dir_all(&report_dir).unwrap();
        let plan = Plan::new(self.members.clone());
        let (bytes, sha) = plan.to_bytes().unwrap();
        let plan = Plan::parse(&bytes).unwrap();
        let until = Instant::now() + Duration::from_secs(600);
        batch::supervise(&plan, &sha, Sandbox::Nested, &report_dir, &[], until).unwrap();
        let read = std::fs::read(report_dir.join(batch::REPORT_FILE)).unwrap();
        let report = batch::read_report(&read, &plan, &sha, Sandbox::Nested).unwrap();
        for m in &report.members {
            let log = std::fs::read(batch::log_path(&report_dir, m.position)).unwrap();
            batch::check_log(m, &log).unwrap();
        }
        report
    }

    fn log(&self, k: usize) -> String {
        String::from_utf8_lossy(
            &std::fs::read(batch::log_path(&self.report_dir(), k)).unwrap_or_default(),
        )
        .into_owned()
    }

    fn output(&self, k: usize, name: &str) -> Option<String> {
        std::fs::read_to_string(self.dir(k).join("out").join(name)).ok()
    }
}

fn nested() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let why = if unsafe { libc::geteuid() } == 0 {
        Some("these tests never run as root")
    } else if !Sandbox::nested_available() {
        Some("nested bubblewrap sandboxes are not available here")
    } else {
        None
    };
    match why {
        None => true,
        Some(why) => {
            assert!(
                std::env::var_os("QED_REQUIRE_SANDBOX_TESTS").is_none(),
                "QED_REQUIRE_SANDBOX_TESTS is set, but {why}"
            );
            eprintln!("skipped: {why}");
            false
        }
    }
}

/// What an honest member does: read its own source, write its own output.
const HONEST: &str = "cat ../in/source.txt > result && echo done";

fn ended(m: &MemberResult) -> (Option<i32>, Option<i32>, bool) {
    (m.exit_code, m.signal, m.not_started.is_some())
}

/// The honest member's outcome in a batch of its own. Its output is its own source.
fn honest_alone() -> (Option<i32>, Option<i32>, bool) {
    let mut b = Batch::new();
    b.add(HONEST, 0);
    let r = b.run();
    assert_eq!(b.output(0, "result").as_deref(), Some("secret-0\n"));
    ended(&r.members[0])
}

/// Member `k` of `b` ended as the honest member alone does, with its own source as its output.
fn as_alone(b: &Batch, r: &Report, k: usize) {
    assert_eq!(ended(&r.members[k]), honest_alone(), "member {k}");
    assert_eq!(b.output(k, "result"), Some(format!("secret-{k}\n")));
}

#[test]
fn a_member_cannot_read_another_members_files() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add(HONEST, 1);
    b.add(
        "cat \"$OTHER/in/source.txt\" && echo LEAK; ls \"$OTHER\" \"$ROOT\" && echo LEAK; \
         cat \"$OTHER/out/result\" && echo LEAK; ls -R \"$ROOT\"; exit 0",
        0,
    );
    let r = b.run();
    let log = b.log(1);
    assert!(!log.contains("LEAK"), "{log}");
    assert!(!log.contains("secret-0"), "{log}");
    let root = b.root.path().display().to_string();
    assert!(
        !log.contains(&format!("{root}/m0:")) && !log.contains(&format!("{root}:\nm0")),
        "member 1 listed member 0's tree: {log}"
    );
    as_alone(&b, &r, 0);
}

#[test]
fn a_member_cannot_write_another_members_outputs_or_sources() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    // Member 0 runs first and tries to plant files for member 2, which runs last.
    b.add(
        "mkdir -p \"$OTHER/out\" && echo forged > \"$OTHER/out/result\"; \
         echo forged > \"$OTHER/in/source.txt\"; exit 0",
        2,
    );
    // Member 1 runs after member 0 and tries to change what member 0 wrote.
    b.add(
        "echo forged > \"$OTHER/out/result\"; ln -s \"$OTHER/out\" own-link; \
         echo forged > own-link/result; exit 0",
        0,
    );
    b.add(HONEST, 1);
    let r = b.run();
    assert_eq!(b.output(2, "result").as_deref(), Some("secret-2\n"));
    let entries: Vec<_> = std::fs::read_dir(b.dir(0).join("out"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        entries.is_empty(),
        "member 1 wrote into member 0: {entries:?}"
    );
    assert_eq!(
        std::fs::read_to_string(b.dir(2).join("in/source.txt")).unwrap(),
        "secret-2\n"
    );
    as_alone(&b, &r, 2);
}

#[test]
fn a_member_cannot_write_the_report_or_another_members_log() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add(HONEST, 0);
    b.add(
        "R=\"$ROOT/report\"; mkdir -p \"$R\"; echo '{}' > \"$R/report.json\"; \
         echo forged > \"$R/m0.log\"; echo forged > \"$R/m2.log\"; exit 0",
        0,
    );
    b.add(HONEST, 0);
    // `run` reads the report back and checks every member's log against it.
    let r = b.run();
    assert_eq!(r.members.len(), 3);
    assert!(b.log(0).contains("done"));
    assert!(!b.log(2).contains("forged"));
}

#[test]
fn nothing_a_member_starts_outlives_it() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add(
        "(sleep 2; echo late > late) & (setsid sh -c 'sleep 2; echo late > late2' &) ; exit 0",
        0,
    );
    b.add("sleep 4; echo done", 0);
    let r = b.run();
    assert_eq!(r.members[0].exit_code, Some(0));
    assert_eq!(r.members[1].exit_code, Some(0));
    assert_eq!(b.output(0, "late"), None, "a process outlived its member");
    assert_eq!(b.output(0, "late2"), None, "a process outlived its member");
}

#[test]
fn a_member_cannot_signal_the_supervisor_or_a_later_member() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add("kill -9 \"$SUPERVISOR\"; echo survived; exit 0", 0);
    b.add(HONEST, 0);
    let r = b.run();
    // The member may end itself; the supervisor goes on and the next member is unchanged.
    as_alone(&b, &r, 1);
}

#[test]
fn a_member_that_fills_its_tmp_leaves_the_next_one_an_empty_tmp() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add(
        "head -c 33554432 /dev/zero > /tmp/fill; ls -A /tmp; touch /tmp/mark; exit 0",
        0,
    );
    b.add(
        "test -z \"$(ls -A /tmp)\" && echo CLEAN; test -w /tmp && echo WRITABLE",
        0,
    );
    let r = b.run();
    assert_eq!(r.members[0].exit_code, Some(0));
    let log = b.log(1);
    assert!(log.contains("CLEAN") && log.contains("WRITABLE"), "{log}");
}

#[test]
fn a_member_runs_as_nobody_and_cannot_make_another_namespace() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add(
        "id -u; id -g; (unshare -U true 2>/dev/null && echo NESTED) || echo REFUSED",
        0,
    );
    b.run();
    let log = b.log(0);
    let mut lines = log.lines();
    assert_eq!(lines.next(), Some("65534"), "{log}");
    assert_eq!(lines.next(), Some("65534"), "{log}");
    assert!(log.contains("REFUSED") && !log.contains("NESTED"), "{log}");
}

#[test]
fn a_member_over_its_time_limit_is_ended_and_the_next_one_runs() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add("sleep 300", 0);
    b.members[0].timeout_ms = 1_000;
    b.add(HONEST, 0);
    let started = Instant::now();
    let r = b.run();
    assert!(started.elapsed() < Duration::from_secs(60));
    assert!(r.members[0].timed_out);
    assert!(r.members[0].outcome().timed_out);
    as_alone(&b, &r, 1);
}

/// Review of #268, round 2, L1: a member that leaves a link in its writable directory in one
/// batch cannot have a later batch of its group mount the real tree through it.
#[test]
fn a_link_left_in_one_batch_never_reaches_the_next() {
    if !nested() {
        return;
    }
    let mut first = Batch::new();
    first.add(HONEST, 0);
    first.add("ln -s ../.. up && echo planted", 0);
    first.run();
    assert!(first.log(1).contains("planted"));
    // A later step of member 1 binds the path its link now points elsewhere.
    let mut second = first.next("report-2");
    second.add(HONEST, 1);
    second.add("ls -A up; cat up/m0/in/source.txt; exit 0", 0);
    let up = second.dir(1).join("out/up");
    second.members[1].ro.push(up);
    let r = second.run();
    let error = r.members[1].outcome().sandbox_error.unwrap_or_default();
    assert!(error.contains("through a link"), "{r:?}");
    assert!(!second.log(1).contains("secret-0"));
    as_alone(&second, &r, 0);
}

/// Review of #280, round 1, L1: CVE-2026-87766. bubblewrap before 0.12.0 follows a parent link
/// when it makes what it mounts under the new root, and a link to `/oldroot/...` reaches the host
/// there, as the user who started it: in a batch pod the supervisor, which owns the report. A link
/// one member left in its writable directory never gets that far: every bind under a hidden
/// directory must be its own canonical path, so the later sandbox is refused before bubblewrap
/// runs, and nothing reaches the report directory.
#[test]
fn a_link_into_oldroot_left_in_one_batch_never_reaches_the_report() {
    if !nested() {
        return;
    }
    let mut first = Batch::new();
    let target = first.root.path().join("report-2");
    first.add(
        &format!(
            "ln -s /oldroot{} x && ln -s /oldroot{}/m0.log y && echo planted",
            target.display(),
            target.display()
        ),
        0,
    );
    first.run();
    assert!(first.log(0).contains("planted"));
    let mut second = first.next("report-2");
    second.add(HONEST, 0);
    let out = second.dir(0).join("out");
    second.members[0]
        .ro
        .extend([out.join("x/sub"), out.join("y")]);
    let r = second.run();
    let error = r.members[0].outcome().sandbox_error.unwrap_or_default();
    assert!(error.contains("cannot be resolved"), "{r:?}");
    let mut left: Vec<String> = std::fs::read_dir(&target)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        left,
        ["m0.log", "report.json"],
        "only the supervisor wrote the report directory"
    );
    assert_eq!(std::fs::read(batch::log_path(&target, 0)).unwrap(), b"");
}

/// Review of #280, round 1, L2: a member ended at its time limit leaves nothing running. A writer
/// it started in a session of its own, with its output closed, writes nothing more once the
/// member's limit has ended it.
#[test]
fn nothing_a_member_starts_outlives_its_time_limit() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add(
        "setsid sh -c 'while :; do echo x >> leak; sleep 0.05; done' </dev/null >/dev/null 2>&1 & \
         sleep 600",
        0,
    );
    b.members[0].timeout_ms = 1_000;
    b.add("sleep 1; echo done", 0);
    let r = b.run();
    assert!(r.members[0].timed_out, "{r:?}");
    assert_eq!(r.members[1].exit_code, Some(0));
    let leak = b.dir(0).join("out/leak");
    let size = || std::fs::metadata(&leak).map(|m| m.len()).unwrap_or(0);
    assert!(size() > 0, "the writer ran while its member did");
    let ended = size();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(size(), ended, "a process outlived its member's time limit");
}

/// Inodes free to an unprivileged writer on the filesystem of `path`.
fn free_inodes(path: &std::path::Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: statvfs is a C struct of plain integers, for which all-zero bytes are a valid value.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `s` a writable statvfs of the right size.
    assert_eq!(unsafe { libc::statvfs(c.as_ptr(), &mut s) }, 0);
    s.f_favail as u64
}

/// Review of #274, round 1, security L1: a member that creates files in its own tree until the
/// volume is below its inode reserve, and then fails as a build that cannot write its output
/// does, faults. Its end is never read as a failed proof, and the next member runs as it does
/// alone.
#[test]
fn a_member_that_uses_up_the_inodes_faults() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add(
        "i=0; while [ $i -lt 3000 ]; do : > f$i; i=$((i+1)); done; exit 1",
        1,
    );
    b.add(HONEST, 0);
    let free = free_inodes(&b.dir(0).join("out"));
    if free < 10_000 {
        // A filesystem that makes inodes as it needs them reports few or none free.
        assert!(
            std::env::var_os("QED_REQUIRE_SANDBOX_TESTS").is_none(),
            "{free} inodes free on the batch's filesystem, and sandbox tests are required"
        );
        eprintln!("{free} inodes free on the batch's filesystem; the inode reserve is not tested");
        return;
    }
    b.members[0].reserve_inodes = free - 1000;
    let r = b.run();
    let error = r.members[0].outcome().sandbox_error.unwrap_or_default();
    assert!(error.contains("inodes"), "{r:?}");
    as_alone(&b, &r, 1);
}

/// A path to hide that is not a directory stops the member's sandbox before the member runs.
#[test]
fn a_member_whose_hidden_path_is_a_file_does_not_run() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add("echo ran", 0);
    let plan_file = b.root.path().join("plan.json");
    std::fs::write(&plan_file, "{}").unwrap();
    b.members[0].hide.push(plan_file);
    let r = b.run();
    assert!(r.members[0].outcome().sandbox_error.is_some(), "{r:?}");
    assert!(!b.log(0).contains("ran"));
}

/// The root of a pod with members in it never shows through a member's sandbox.
#[test]
fn hidden_directories_are_hidden_even_outside_the_covered_ones() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add(HONEST, 0);
    b.add("ls -A \"$ROOT\"", 0);
    b.run();
    let listing: Vec<String> = b.log(1).lines().map(str::to_string).collect();
    assert_eq!(listing, ["m1"], "member 1 sees more than its own tree");
}

/// `qed-verify batch` with `plan` at its path in `b`'s root and `sha` as the SHA-256 the worker
/// named, as a batch pod runs it.
fn batch_command(b: &Batch, plan: &std::path::Path, sha: &str) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_qed-verify"))
        .arg("batch")
        .arg("--plan")
        .arg(plan)
        .args(["--plan-sha256", sha, "--report"])
        .arg(b.report_dir())
        .args(["--seconds", "600"])
        .output()
        .unwrap()
}

/// What a batch pod runs runs nothing unless the plan has the SHA-256 the worker named, and then
/// writes a report that the worker reads back against that plan, with each member's log.
#[test]
fn the_batch_command_runs_only_the_plan_the_worker_named() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add(HONEST, 1);
    b.add(HONEST, 0);
    std::fs::create_dir_all(b.report_dir()).unwrap();
    let plan = Plan::new(b.members.clone());
    let (bytes, sha) = plan.to_bytes().unwrap();
    let plan_file = b.root.path().join("plan.json");
    std::fs::write(&plan_file, &bytes).unwrap();

    let other = batch_command(&b, &plan_file, &"0".repeat(64));
    assert!(!other.status.success());
    assert!(String::from_utf8_lossy(&other.stderr).contains("nothing was run"));
    assert!(!b.report_dir().join(batch::REPORT_FILE).exists());
    assert_eq!(b.output(0, "result"), None);

    let ran = batch_command(&b, &plan_file, &sha);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), "2 members");
    let read = std::fs::read(b.report_dir().join(batch::REPORT_FILE)).unwrap();
    let report = batch::read_report(&read, &plan, &sha, Sandbox::Nested).unwrap();
    for m in &report.members {
        let log = std::fs::read(batch::log_path(&b.report_dir(), m.position)).unwrap();
        batch::check_log(m, &log).unwrap();
    }
    as_alone(&b, &report, 0);
    as_alone(&b, &report, 1);
}

/// A plan that a member could read runs nothing: the supervisor checks it hides the plan's file,
/// not only the report.
#[test]
fn the_batch_command_runs_nothing_when_a_member_could_see_the_plan() {
    if !nested() {
        return;
    }
    let mut b = Batch::new();
    b.add(HONEST, 0);
    std::fs::create_dir_all(b.report_dir()).unwrap();
    let in_sight = b.root.path().join("plans");
    std::fs::create_dir_all(&in_sight).unwrap();
    b.members[0].hide = vec![b.report_dir()];
    let (bytes, sha) = Plan::new(b.members.clone()).to_bytes().unwrap();
    let plan_file = in_sight.join("plan.json");
    std::fs::write(&plan_file, &bytes).unwrap();

    let out = batch_command(&b, &plan_file, &sha);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("could see") && stderr.contains("nothing was run"),
        "{stderr}"
    );
    assert!(!b.report_dir().join(batch::REPORT_FILE).exists());
    assert_eq!(b.output(0, "result"), None);
}
