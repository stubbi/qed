use std::cell::Cell;
use std::time::Instant;

use super::supervise::supervise_with;
use super::*;

fn member(argv: &[&str], rw: &[&Path]) -> PlannedCommand {
    PlannedCommand {
        argv: argv.iter().map(|s| s.to_string()).collect(),
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        cwd: PathBuf::from("/"),
        ro: vec![],
        rw: rw.iter().map(|p| p.to_path_buf()).collect(),
        scratch: vec![],
        stdout_to: None,
        timeout_ms: 20_000,
        max_file_bytes: 1 << 20,
        reserve_bytes: 0,
        reserve_inodes: 0,
        hide: vec![],
    }
}

fn far() -> Instant {
    Instant::now() + Duration::from_secs(600)
}

/// The supervisor without a sandbox, which these tests may run: plenty of space everywhere.
fn supervise(plan: &Plan, sha: &str, report_dir: &Path, until: Instant) -> anyhow::Result<Report> {
    supervise_with(plan, sha, Sandbox::None, report_dir, &[], until, &|_| {
        Some(Free::PLENTY)
    })
}

#[test]
fn a_plan_is_read_back_only_within_its_bounds() {
    let plan = Plan::new(vec![member(&["true"], &[])]);
    let (bytes, _) = plan.to_bytes().unwrap();
    assert_eq!(Plan::parse(&bytes).unwrap(), plan);

    let mut other = plan.clone();
    other.schema = "qed.batch-plan/v0".into();
    assert!(Plan::parse(&serde_json::to_vec(&other).unwrap()).is_err());

    assert!(Plan::parse(&serde_json::to_vec(&Plan::new(vec![])).unwrap()).is_err());
    let many = Plan::new(vec![member(&["true"], &[]); MAX_MEMBERS + 1]);
    assert!(Plan::parse(&serde_json::to_vec(&many).unwrap()).is_err());

    for bad in [PathBuf::from("relative"), PathBuf::from("/w/../etc")] {
        let mut m = member(&["true"], &[]);
        m.rw.push(bad.clone());
        let p = serde_json::to_vec(&Plan::new(vec![m])).unwrap();
        assert!(Plan::parse(&p).is_err(), "{}", bad.display());
    }

    let mut unknown: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    unknown["members"][0]["network"] = serde_json::json!(true);
    assert!(Plan::parse(&serde_json::to_vec(&unknown).unwrap()).is_err());

    assert!(Plan::parse(&vec![b' '; MAX_PLAN_BYTES + 1]).is_err());
}

/// Review of #268, round 1, finding 3: a member whose own paths contain what it must not see,
/// or that hides the whole file system, is refused before anything runs.
#[test]
fn a_plan_whose_member_binds_what_it_hides_is_refused() {
    let root = Path::new("/var/lib/qed-group");
    let own = |m: &mut PlannedCommand| {
        m.ro.push(root.join("m1/in"));
        m.rw.push(root.join("m1/out"));
        m.hide.push(root.to_path_buf());
    };
    let mut ok = member(&["true"], &[]);
    own(&mut ok);
    assert!(Plan::parse(&serde_json::to_vec(&Plan::new(vec![ok.clone()])).unwrap()).is_ok());
    for ancestor in [Path::new("/"), Path::new("/var/lib"), root] {
        let mut m = ok.clone();
        m.ro.push(ancestor.to_path_buf());
        let p = serde_json::to_vec(&Plan::new(vec![m])).unwrap();
        assert!(Plan::parse(&p).is_err(), "{}", ancestor.display());
    }
    let mut everything = ok.clone();
    everything.hide.push(PathBuf::from("/"));
    let p = serde_json::to_vec(&Plan::new(vec![everything])).unwrap();
    assert!(Plan::parse(&p).is_err());
}

/// Review of #268, round 1, finding 7: what only runs alone is never planned.
#[test]
fn only_plain_commands_are_planned() {
    let plain = Command {
        argv: vec!["lean".into()],
        ..Default::default()
    };
    assert!(PlannedCommand::of(&plain, Reserve::default(), &[]).is_ok());
    let alone: [fn(&mut Command); 8] = [
        |c| c.network = true,
        |c| c.strict_dependency_readback = true,
        |c| c.replay_memory_canary = true,
        |c| c.replay_retry_deadline = Some(std::time::Instant::now()),
        |c| c.stage_codec_canary = true,
        |c| c.warm_placement_canary = true,
        |c| c.prestage = Some(local::Prestage::PairStart),
        |c| c.hide = vec![PathBuf::from("/w")],
    ];
    for (k, set) in alone.iter().enumerate() {
        let mut c = plain.clone();
        set(&mut c);
        assert!(
            PlannedCommand::of(&c, Reserve::default(), &[]).is_err(),
            "case {k}"
        );
    }
}

/// The supervisor's own run of a report and its logs, without a sandbox, read back as the
/// trusted side reads them.
#[test]
fn members_run_one_after_another_and_the_report_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let report_dir = dir.path().join("report");
    std::fs::create_dir(&report_dir).unwrap();
    let plan = Plan::new(vec![
        member(&["sh", "-c", "echo first; exit 0"], &[]),
        member(&["sh", "-c", "echo second >&2; exit 1"], &[]),
        member(&["sh", "-c", "kill -SEGV $$"], &[]),
    ]);
    let (_, sha) = plan.to_bytes().unwrap();
    let report = supervise(&plan, &sha, &report_dir, far()).unwrap();
    let bytes = std::fs::read(report_dir.join(REPORT_FILE)).unwrap();
    let read = read_report(&bytes, &plan, &sha, Sandbox::None).unwrap();
    assert_eq!(read, report);
    assert!(read_report(&bytes, &plan, &sha, Sandbox::Nested).is_err());
    let codes: Vec<_> = read
        .members
        .iter()
        .map(|m| (m.exit_code, m.signal))
        .collect();
    assert_eq!(codes, [(Some(0), None), (Some(1), None), (None, Some(11))]);
    for m in &read.members {
        let log = std::fs::read(log_path(&report_dir, m.position)).unwrap();
        check_log(m, &log).unwrap();
    }
    let first = std::fs::read(log_path(&report_dir, 0)).unwrap();
    assert_eq!(first, b"first\n");
    assert!(check_log(&read.members[0], b"forged\n").is_err());
    assert!(read_report(&bytes, &plan, &"0".repeat(64), Sandbox::None).is_err());
}

/// Review of #268, round 1, finding 2: a member's outcome is read as the Kubernetes executor
/// reads a step of its own, and its log keeps the end the comparator's verdict reads.
#[test]
fn a_members_outcome_reads_as_a_step_of_its_own_and_its_log_keeps_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let report_dir = dir.path().join("report");
    std::fs::create_dir(&report_dir).unwrap();
    let loud = "head -c 7340032 /dev/zero | tr '\\0' x; echo; echo 'error: the last line'; exit 1";
    let plan = Plan::new(vec![member(&["sh", "-c", loud], &[])]);
    let (_, sha) = plan.to_bytes().unwrap();
    let report = supervise(&plan, &sha, &report_dir, far()).unwrap();
    let m = &report.members[0];
    assert_eq!(m.log_total_bytes, 7_340_032 + 1 + 21);
    assert!(m.log_bytes <= MAX_MEMBER_LOG_BYTES);
    let log = std::fs::read(log_path(&report_dir, 0)).unwrap();
    check_log(m, &log).unwrap();
    assert!(log.ends_with(b"error: the last line\n"));
    assert!(String::from_utf8_lossy(&log).contains("[qed: log truncated:"));
    let o = m.outcome();
    assert!(
        o.log_incomplete,
        "a pod's log is never known to be complete"
    );
    assert!(!o.log_transport_interrupted);
    assert_eq!(o.exit_code, Some(1));
}

#[test]
fn a_member_without_its_time_or_space_does_not_start_and_faults() {
    let dir = tempfile::tempdir().unwrap();
    let report_dir = dir.path().join("report");
    std::fs::create_dir(&report_dir).unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let mut greedy = member(&["true"], &[&out]);
    greedy.reserve_bytes = u64::MAX;
    let plan = Plan::new(vec![member(&["true"], &[]), greedy]);
    let (_, sha) = plan.to_bytes().unwrap();
    let late = supervise(&plan, &sha, &report_dir, Instant::now()).unwrap();
    assert!(late.members.iter().all(|m| m.not_started.is_some()));
    for m in &late.members {
        let log = std::fs::read(log_path(&report_dir, m.position)).unwrap();
        check_log(m, &log).unwrap();
    }
    let o = late.members[0].outcome();
    assert!(o.sandbox_error.is_some() && o.exit_code.is_none());

    let again = dir.path().join("again");
    std::fs::create_dir(&again).unwrap();
    let r = super::supervise(&plan, &sha, Sandbox::None, &again, &[], far()).unwrap();
    assert_eq!(r.members[0].exit_code, Some(0));
    assert!(
        r.members[1]
            .not_started
            .as_deref()
            .unwrap()
            .contains("reserves")
    );

    // Review of #274, round 2, security L1: the real reading of free inodes, where the
    // filesystem has an inode table.
    let mut inodes = member(&["true"], &[&out]);
    inodes.reserve_inodes = u64::MAX;
    let plan = Plan::new(vec![inodes]);
    let (_, sha) = plan.to_bytes().unwrap();
    let third = dir.path().join("third");
    std::fs::create_dir(&third).unwrap();
    let r = super::supervise(&plan, &sha, Sandbox::None, &third, &[], far()).unwrap();
    if inode_table(&out) {
        let why = r.members[0].not_started.clone().unwrap_or_default();
        assert!(why.contains("inodes"), "{r:?}");
    } else {
        assert_eq!(r.members[0].exit_code, Some(0), "{r:?}");
    }
}

/// The worker copies each member's standard output back from where the plan put it, so every
/// member has that file after the batch: what it wrote, or an empty file when it did not start or
/// could not run.
#[test]
fn every_member_with_a_standard_output_file_has_it_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let report_dir = dir.path().join("report");
    std::fs::create_dir(&report_dir).unwrap();
    let out = |k: usize| dir.path().join(format!("m{k}.stdout"));
    let mut wrote = member(&["sh", "-c", "echo exported"], &[]);
    wrote.stdout_to = Some(out(0));
    let mut missing = member(&["/nonexistent/qed-member"], &[]);
    missing.stdout_to = Some(out(1));
    let mut late = member(&["sh", "-c", "echo never"], &[]);
    late.stdout_to = Some(out(2));
    late.timeout_ms = 3_600_000;
    let plan = Plan::new(vec![wrote, missing, late]);
    let (_, sha) = plan.to_bytes().unwrap();
    let report = supervise(&plan, &sha, &report_dir, far()).unwrap();
    assert_eq!(std::fs::read(out(0)).unwrap(), b"exported\n");
    assert!(report.members[1].outcome().sandbox_error.is_some());
    assert_eq!(std::fs::read(out(1)).unwrap(), b"");
    assert!(report.members[2].not_started.is_some());
    assert_eq!(std::fs::read(out(2)).unwrap(), b"");
}

/// Whether the filesystem of `path` has a fixed table of inodes, read here apart from the
/// supervisor's own reading.
fn inode_table(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: statvfs is a C struct of plain integers, for which all-zero bytes are a valid value.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `s` a writable statvfs of the right size.
    assert_eq!(unsafe { libc::statvfs(c.as_ptr(), &mut s) }, 0);
    s.f_files > 0
}

/// Review of #274, round 2, correctness L4: a filesystem without an inode table (btrfs, a tmpfs
/// with `nr_inodes=0`, procfs) reports no inodes at all, which is no limit, never none free.
#[test]
fn a_filesystem_without_an_inode_table_has_no_inode_limit() {
    assert_eq!(super::supervise::free_of(0, 4096, 0, 0).inodes, u64::MAX);
    assert_eq!(super::supervise::free_of(10, 4096, 1000, 7).inodes, 7);
    assert_eq!(super::supervise::free_of(10, 4096, 1000, 7).bytes, 40960);
    if !inode_table(Path::new("/proc")) {
        let mut m = member(&["true"], &[Path::new("/proc")]);
        m.reserve_inodes = 1;
        let free = |p: &Path| super::supervise::free_space(p);
        let why = super::supervise::short_of_space(&m, &free);
        assert_eq!(why, None);
    }
}

/// Review of #268, round 1, finding 4: a member that ends without success once a filesystem it
/// writes is below its reserve faults; a full volume is no verdict. Success stands.
#[test]
fn an_unsuccessful_end_on_a_full_volume_is_a_fault() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let report_dir = dir.path().join("report");
    std::fs::create_dir(&report_dir).unwrap();
    let mut fails = member(&["sh", "-c", "exit 1"], &[&out]);
    fails.reserve_bytes = 1 << 20;
    let mut succeeds = fails.clone();
    succeeds.argv = vec!["true".into()];
    let mut scratch = fails.clone();
    scratch.rw.clear();
    scratch.scratch.push(out.clone());
    let plan = Plan::new(vec![fails, succeeds, scratch]);
    let (_, sha) = plan.to_bytes().unwrap();
    // Each member has its reserve when it starts and less once it has run: the first member
    // reads before and after, the second only before (it succeeded), the third before and after.
    let readings = [2 << 20, 4096, 2 << 20, 2 << 20, 4096];
    let calls = Cell::new(0usize);
    let free = |_: &Path| {
        let k = calls.get();
        calls.set(k + 1);
        readings.get(k).map(|&bytes| Free {
            bytes,
            inodes: u64::MAX,
        })
    };
    let r = supervise_with(&plan, &sha, Sandbox::None, &report_dir, &[], far(), &free).unwrap();
    let errors: Vec<bool> = r
        .members
        .iter()
        .map(|m| m.outcome().sandbox_error.is_some())
        .collect();
    assert_eq!(errors, [true, false, true], "{r:?}");
    assert!(
        r.members[0]
            .sandbox_error
            .as_deref()
            .unwrap()
            .contains("reserves")
    );
}

/// Review of #268, round 1, finding 3: nothing runs unless the report and the plan are out of
/// every member's sight.
#[test]
fn nothing_runs_while_a_member_could_see_the_report_or_the_plan() {
    let dir = tempfile::tempdir().unwrap();
    let report_dir = dir.path().join("report");
    std::fs::create_dir(&report_dir).unwrap();
    let mut sees = member(&["true"], &[]);
    sees.ro.push(dir.path().to_path_buf());
    let plan = Plan::new(vec![member(&["true"], &[]), sees]);
    let (_, sha) = plan.to_bytes().unwrap();
    assert!(supervise(&plan, &sha, &report_dir, far()).is_err());
    assert!(!report_dir.join(REPORT_FILE).exists(), "nothing ran");

    let plan = Plan::new(vec![member(&["true"], &[])]);
    let (_, sha) = plan.to_bytes().unwrap();
    let in_sight = Path::new("/etc/qed-plan.json");
    let r = supervise_with(
        &plan,
        &sha,
        Sandbox::None,
        &report_dir,
        &[in_sight],
        far(),
        &|_| Some(Free::PLENTY),
    );
    assert!(r.is_err(), "the plan outside any hidden directory");
}

#[test]
fn a_report_that_does_not_match_its_plan_is_refused() {
    let plan = Plan::new(vec![member(&["true"], &[]), member(&["true"], &[])]);
    let (_, sha) = plan.to_bytes().unwrap();
    let ok = MemberResult {
        position: 0,
        not_started: None,
        exit_code: Some(0),
        signal: None,
        timed_out: false,
        sandbox_error: None,
        wall_ms: 1,
        cpu_ms: 1,
        peak_memory_bytes: 1,
        log_bytes: 0,
        log_total_bytes: 0,
        log_sha256: hex::encode(Sha256::digest(b"")),
        log_incomplete: false,
    };
    let second = MemberResult {
        position: 1,
        ..ok.clone()
    };
    let report = |members: Vec<MemberResult>| {
        serde_json::to_vec(&Report {
            schema: REPORT_SCHEMA.into(),
            plan_sha256: sha.clone(),
            sandbox: Sandbox::Nested.short().into(),
            members,
        })
        .unwrap()
    };
    let nested = Sandbox::Nested;
    assert!(
        read_report(
            &report(vec![ok.clone(), second.clone()]),
            &plan,
            &sha,
            nested
        )
        .is_ok()
    );
    assert!(read_report(&report(vec![ok.clone()]), &plan, &sha, nested).is_err());
    assert!(
        read_report(
            &report(vec![second.clone(), ok.clone()]),
            &plan,
            &sha,
            nested
        )
        .is_err()
    );
    let both = MemberResult {
        signal: Some(9),
        ..second.clone()
    };
    assert!(read_report(&report(vec![ok.clone(), both]), &plan, &sha, nested).is_err());
    let unstarted_with_code = MemberResult {
        not_started: Some("no time".into()),
        ..second.clone()
    };
    let r = report(vec![ok.clone(), unstarted_with_code]);
    assert!(read_report(&r, &plan, &sha, nested).is_err());
    assert!(read_report(&vec![b' '; MAX_REPORT_BYTES + 1], &plan, &sha, nested).is_err());
}

/// Review of #274, round 1, security L1: a member's files can use up a volume's inodes while
/// bytes are left, and Lean then exits 1 as on a wrong proof. A member starts only with its inode
/// reserve free, and one that ends without success below it faults. Success stands.
#[test]
fn a_member_short_of_inodes_does_not_start_and_ending_below_them_faults() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let report_dir = dir.path().join("report");
    std::fs::create_dir(&report_dir).unwrap();
    let mut fails = member(&["sh", "-c", "exit 1"], &[&out]);
    fails.reserve_inodes = 1000;
    let mut succeeds = fails.clone();
    succeeds.argv = vec!["true".into()];
    let starved = fails.clone();
    let plan = Plan::new(vec![fails, succeeds, starved]);
    let (_, sha) = plan.to_bytes().unwrap();
    // The first member starts with its inodes and ends below them; the second starts with them
    // and succeeds; the third finds too few to start.
    let readings = [5000, 10, 5000, 10];
    let calls = Cell::new(0usize);
    let free = |_: &Path| {
        let k = calls.get();
        calls.set(k + 1);
        readings.get(k).map(|&inodes| Free {
            bytes: u64::MAX,
            inodes,
        })
    };
    let r = supervise_with(&plan, &sha, Sandbox::None, &report_dir, &[], far(), &free).unwrap();
    let error = |k: usize| r.members[k].sandbox_error.clone().unwrap_or_default();
    assert!(error(0).contains("inodes"), "{r:?}");
    assert_eq!(r.members[1].exit_code, Some(0));
    assert!(r.members[1].sandbox_error.is_none());
    let why = r.members[2].not_started.clone().unwrap_or_default();
    assert!(why.contains("inodes"), "{r:?}");
}

/// Review of #274, round 1, security L5: every member hides what another member writes, and what
/// another member binds back from under a hidden directory. A plan that leaves one out, or lets a
/// member bind into another's tree, runs nothing. Paths the members share outside the hidden
/// directories, such as the toolchain, are bound by each.
#[test]
fn a_plan_in_which_a_member_could_see_another_is_refused() {
    let root = Path::new("/var/lib/qed-group");
    let own = |k: usize| {
        let mut m = member(&["true"], &[]);
        m.ro.push(root.join(format!("m{k}/in")));
        m.ro.push(PathBuf::from("/usr/lib/lean"));
        m.rw.push(root.join(format!("m{k}/out")));
        m.stdout_to = Some(root.join(format!("m{k}/log/stdout")));
        m.hide.push(root.to_path_buf());
        m
    };
    let parse = |members: Vec<PlannedCommand>| {
        Plan::parse(&serde_json::to_vec(&Plan::new(members)).unwrap())
    };
    assert!(parse(vec![own(0), own(1)]).is_ok());

    // Nothing under the group's tree is shared, not even an input both read.
    let shared = root.join("shared/lib");
    let (mut a, mut b) = (own(0), own(1));
    a.ro.push(shared.clone());
    b.ro.push(shared.clone());
    assert!(parse(vec![a, b]).is_err());

    // Member 1 hides nothing of the group's tree.
    let mut blind = own(1);
    blind.hide.clear();
    blind.hide.push(PathBuf::from("/var/lib/elsewhere"));
    let e = parse(vec![own(0), blind]).unwrap_err().to_string();
    assert!(e.contains("member 1 could see"), "{e}");

    // The group's tree under a directory every sandbox covers needs no hide of its own, and still
    // no member may bind another's input there (review of #274, round 2, security L3).
    let covered = Path::new("/var/tmp/qed-group");
    let under = |k: usize| {
        let mut m = member(&["true"], &[]);
        m.ro.push(covered.join(format!("m{k}/in")));
        m.rw.push(covered.join(format!("m{k}/out")));
        m
    };
    assert!(parse(vec![under(0), under(1)]).is_ok());
    let mut reads = under(1);
    reads.ro.push(covered.join("m0/in"));
    assert!(parse(vec![under(0), reads]).is_err());

    // Member 1 binds member 0's outputs, its standard output's directory, or its input.
    for path in [
        root.join("m0/out"),
        root.join("m0/out/sub"),
        root.join("m0"),
        root.join("m0/log"),
        root.join("m0/in"),
    ] {
        let mut reads = own(1);
        reads.ro.push(path.clone());
        assert!(parse(vec![own(0), reads]).is_err(), "{}", path.display());
    }
}
