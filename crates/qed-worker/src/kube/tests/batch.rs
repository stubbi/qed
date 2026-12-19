//! The batch pod of a pair group (ADR 0046, decision 3) against the fake cluster.
//!
//! Without `QED_FAKE_CLUSTER_RUNSC`, the fake runs a batch pod's supervisor without a sandbox: the
//! supervisor's own code runs the plan's members as plain processes, each path of the pod taken to
//! where its mount puts it, and the report then names the nested sandbox a pod uses. These tests
//! need no privilege, so CI runs them. With `QED_FAKE_CLUSTER_RUNSC` and the verifier image's root
//! filesystem (`QED_FAKE_CLUSTER_ROOTFS`), the pod runs `qed-verify batch` under runsc with each
//! member in bubblewrap, which is part of the batch pod's qualification under the pinned runsc.

use qed_verify::batch::{self as supervisor, Plan, PlannedCommand};
use qed_verify::group::{BatchCommand, PairGroup};
use qed_verify::local::Prestage;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::*;

/// The batch's own directory on the volume, where its pod mounts it.
pub(super) fn batch_dir_on(vol: &Path, pod: &Value) -> PathBuf {
    let mount = pod["containers"][0]["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["mountPath"] == spec::BATCH_DIR)
        .expect("a batch pod mounts its own directory");
    vol.join(mount["subPath"].as_str().unwrap())
}

/// What the fake cluster does after a batch pod's supervisor, with the batch's directory on the
/// volume; a code it gives is the pod's exit code instead.
type AfterBatch = fn(&Path) -> Option<i32>;

/// A member whose command is this finds no room on the volume: the supervisor does not start it.
const NO_ROOM: &str = "/qed-test/no-room";

/// What `qed-verify batch` does in the pod, without the sandboxes: each path of the plan is taken
/// to where the pod's mounts put it, and the members run as plain processes.
pub(super) fn supervise_without_sandbox(vol: &Path, pod: &Value) -> (i32, String) {
    let c = &pod["containers"][0];
    let args: Vec<String> = c["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect();
    assert_eq!(args[..2], [spec::VERIFY_BIN, "batch"]);
    let arg = |k: &str| args[args.iter().position(|a| a == k).unwrap() + 1].clone();
    let empty = tempfile::tempdir().unwrap();
    let mut mounts: Vec<(PathBuf, PathBuf)> = Vec::new();
    for m in c["volumeMounts"].as_array().unwrap() {
        let name = m["name"].as_str().unwrap();
        let source = match name {
            "run" => vol.join(m["subPath"].as_str().unwrap_or("")),
            _ => empty.path().join(name),
        };
        std::fs::create_dir_all(&source).unwrap();
        mounts.push((PathBuf::from(m["mountPath"].as_str().unwrap()), source));
    }
    let at = |p: &Path| -> PathBuf {
        mounts
            .iter()
            .filter(|(dest, _)| p.starts_with(dest))
            .max_by_key(|(dest, _)| dest.components().count())
            .map(|(dest, source)| source.join(p.strip_prefix(dest).unwrap()))
            .unwrap_or_else(|| p.to_path_buf())
    };
    let all = |ps: &[PathBuf]| ps.iter().map(|p| at(p)).collect::<Vec<_>>();
    let plan_file = at(Path::new(&arg("--plan")));
    let sha = arg("--plan-sha256");
    let bytes = std::fs::read(&plan_file).unwrap();
    if hex::encode(Sha256::digest(&bytes)) != sha {
        return (
            1,
            "the batch plan does not have the SHA-256 the worker named".into(),
        );
    }
    let plan = match Plan::parse(&bytes) {
        Ok(plan) => plan,
        Err(e) => return (1, format!("{e:#}")),
    };
    let members = plan
        .members
        .iter()
        .map(|m| PlannedCommand {
            cwd: at(&m.cwd),
            ro: all(&m.ro),
            rw: all(&m.rw),
            scratch: all(&m.scratch),
            stdout_to: m.stdout_to.as_deref().map(at),
            hide: all(&m.hide),
            reserve_bytes: if m.argv[0] == NO_ROOM {
                u64::MAX
            } else {
                m.reserve_bytes
            },
            ..m.clone()
        })
        .collect();
    let report = at(Path::new(&arg("--report")));
    let until = std::time::Instant::now() + Duration::from_secs(arg("--seconds").parse().unwrap());
    match supervisor::supervise(
        &Plan::new(members),
        &sha,
        Sandbox::None,
        &report,
        &[plan_file.as_path()],
        until,
    ) {
        Ok(r) => {
            let file = report.join(supervisor::REPORT_FILE);
            let mut v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            v["sandbox"] = json!(Sandbox::Nested.short());
            std::fs::write(&file, serde_json::to_vec(&v).unwrap()).unwrap();
            (0, format!("{} members\n", r.members.len()))
        }
        Err(e) => (1, format!("{e:#}")),
    }
}

/// A group's run directory with `members` members, each `m<k>` with `in/source.txt` holding
/// `secret-<k>`, an empty `out/` and `exports/`.
fn setup_group(members: usize, after_batch: Option<AfterBatch>) -> Setup {
    setup_group_with(members, after_batch, |_| {})
}

fn setup_group_with(
    members: usize,
    after_batch: Option<AfterBatch>,
    adjust: impl FnOnce(&mut JobSettings),
) -> Setup {
    let root = tempfile::Builder::new()
        .prefix("qed-kube-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let work = root.path().join("work");
    let dir = work.join("qed-run-5d0c7a2e-1b9f-4c3a-8e6d-7f0a1b2c3d4e");
    for k in 0..members {
        for sub in ["in", "out", "exports"] {
            std::fs::create_dir_all(dir.join(format!("m{k}/{sub}"))).unwrap();
        }
        std::fs::write(
            dir.join(format!("m{k}/in/source.txt")),
            format!("secret-{k}\n"),
        )
        .unwrap();
    }
    let staging = Arc::new(MemoryStaging::default());
    let cluster = Arc::new(FakeCluster {
        volumes: root.path().join("volumes"),
        staging: staging.clone(),
        jobs: Mutex::new(vec![]),
        read_only: vec![],
        runsc: runsc::Runtime::from_env(),
        step_fixture: None,
        deleted: Mutex::new(vec![]),
        simulate: None,
        after_batch,
        ends_128: Mutex::default(),
        kept: Mutex::default(),
        held: tokio::sync::watch::channel(vec![]).0,
        no_room_above: Mutex::default(),
        remove_takes: Mutex::default(),
    });
    let mut settings = spec::test_settings(&work);
    settings.max_output_bytes = 1 << 20;
    settings.chunk_bytes = 1 << 16;
    adjust(&mut settings);
    let exec = KubeExecutor::with(cluster.clone(), staging.clone(), settings).unwrap();
    Setup {
        _root: root,
        exec,
        cluster,
        staging,
        dir,
    }
}

/// Member `k`'s command: `script` in its own `out/`, reading its own `in/`.
fn member(dir: &Path, k: usize, script: &str) -> Command {
    let m = dir.join(format!("m{k}"));
    Command {
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        cwd: m.join("out"),
        ro: vec![m.join("in")],
        rw: vec![m.join("out")],
        timeout: Duration::from_secs(60),
        max_file_bytes: 8 << 20,
        stage: Stage::Build,
        ..Default::default()
    }
}

/// Run `cmds` as one batch; each outcome with the log its member's channel got.
async fn batch(exec: &dyn Executor, cmds: Vec<Command>) -> Vec<(anyhow::Result<Outcome>, String)> {
    let mut commands = Vec::new();
    let mut receivers = Vec::new();
    for cmd in cmds {
        let (log, rx) = tokio::sync::mpsc::channel(LOG_QUEUE_CHUNKS);
        commands.push(BatchCommand {
            cmd,
            log,
            batch: "b".into(),
        });
        receivers.push(rx);
    }
    let logs = futures::future::join_all(receivers.into_iter().map(|mut rx| async move {
        let mut log = Vec::new();
        while let Some(chunk) = rx.recv().await {
            log.extend(chunk);
        }
        String::from_utf8_lossy(&log).into_owned()
    }));
    let (outcomes, logs) = tokio::join!(exec.run_batch(commands), logs);
    outcomes.into_iter().zip(logs).collect()
}

/// Run `cmd` through `exec`; its outcome, or the error a pair group gives, with its log.
async fn run_member(exec: &dyn Executor, cmd: Command) -> (anyhow::Result<Outcome>, String) {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let mut log = Vec::new();
    let drain = async {
        while let Some(chunk) = rx.recv().await {
            log.extend(chunk);
        }
    };
    let (outcome, ()) = tokio::join!(exec.run(cmd, tx), drain);
    (outcome, String::from_utf8_lossy(&log).into_owned())
}

fn job_named(s: &Setup, suffix: &str) -> Value {
    let jobs = s.cluster.jobs.lock().unwrap();
    let job = jobs
        .iter()
        .find(|j| j.metadata.name.as_deref().unwrap().ends_with(suffix))
        .unwrap_or_else(|| panic!("no Job {suffix}"));
    serde_json::to_value(job).unwrap()
}

fn volume(s: &Setup) -> PathBuf {
    s.cluster.volumes.join(
        s.dir
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_ascii_lowercase(),
    )
}

/// The batch pod's main path: one copy in, one pod, one copy out; each member's outcome, log and
/// outputs its own; standard output where its step expects it.
#[tokio::test]
async fn a_batch_runs_its_members_in_one_pod_between_one_copy_in_and_one_copy_out() {
    let s = setup_group(3, None);
    let d = &s.dir;
    let mut first = member(d, 0, "cat ../in/source.txt > result; echo zero");
    first.scratch = vec![d.join("m0/tmp")];
    let mut exported = member(d, 2, "echo exported; echo to-the-log >&2");
    exported.stdout_to = Some(d.join("m2/exports/x.ndjson"));
    // Beyond the group's limit for a member, and with the copy a pair alone would prepare.
    exported.timeout = Duration::from_secs(3600);
    exported.prestage = Some(Prestage::PairStart);
    let ran = batch(
        &s.exec,
        vec![first, member(d, 1, "echo one >&2; exit 1"), exported],
    )
    .await;

    let names = s.cluster.names();
    assert_eq!(names.len(), 3, "{names:?}");
    for (name, end) in names.iter().zip(["-0001-in", "-0001-batch", "-0001-out"]) {
        assert!(name.ends_with(end), "{names:?}");
    }
    let outcomes: Vec<&Outcome> = ran
        .iter()
        .map(|(o, log)| o.as_ref().unwrap_or_else(|e| panic!("{e:#}: {log}")))
        .collect();
    let codes: Vec<_> = outcomes.iter().map(|o| o.exit_code).collect();
    assert_eq!(codes, [Some(0), Some(1), Some(0)]);
    assert!(
        outcomes
            .iter()
            .all(|o| o.sandbox_error.is_none() && o.log_incomplete),
        "a log read back from a pod is never known to be complete"
    );
    let logs: Vec<&str> = ran.iter().map(|(_, log)| log.as_str()).collect();
    assert_eq!(logs, ["zero\n", "one\n", "to-the-log\n"]);
    assert_eq!(
        std::fs::read_to_string(d.join("m0/out/result")).unwrap(),
        "secret-0\n"
    );
    assert_eq!(
        std::fs::read_to_string(d.join("m2/exports/x.ndjson")).unwrap(),
        "exported\n"
    );
    assert!(
        !d.join(".qed/batches/1").exists(),
        "the worker keeps no copy of the batch's own files"
    );

    // The plan the pod ran: each member's limit the lesser of its own and the group's, its
    // standard output in the batch's directory, the run's directory and the batch's hidden.
    let plan_file = volume(&s).join(".qed/batches/1/plan.json");
    let bytes = std::fs::read(&plan_file).unwrap();
    let plan = Plan::parse(&bytes).unwrap();
    let limits: Vec<u64> = plan.members.iter().map(|m| m.timeout_ms).collect();
    assert_eq!(limits, [60_000, 60_000, 600_000]);
    assert_eq!(
        plan.members[2].stdout_to.as_deref(),
        Some(Path::new("/qed-batch/m2/stdout"))
    );
    for m in &plan.members {
        assert_eq!(m.hide, [d.clone(), PathBuf::from(spec::BATCH_DIR)]);
        assert_eq!(
            (m.reserve_bytes, m.reserve_inodes),
            (1 << 30, 10_000),
            "a member keeps room on what it writes"
        );
    }

    // The pod, made as a step's pod is.
    let job = job_named(&s, "-0001-batch");
    assert_eq!(job["metadata"]["labels"]["qed.so/step"], "build");
    let pod = &job["spec"]["template"]["spec"];
    assert_eq!(pod["runtimeClassName"], "gvisor-qed");
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert_eq!(pod["priorityClassName"], "qed-verify");
    assert_eq!(pod["securityContext"]["runAsUser"], 65534);
    assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
    let c = &pod["containers"][0];
    assert_eq!(c["securityContext"]["readOnlyRootFilesystem"], true);
    assert_eq!(c["securityContext"]["allowPrivilegeEscalation"], false);
    assert_eq!(c["securityContext"]["capabilities"]["drop"], json!(["ALL"]));
    assert!(
        c["env"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e.get("valueFrom").is_none())
    );
    let sha = hex::encode(Sha256::digest(&bytes));
    // Each member's limit and 15 s: 75 + 75 + 615.
    assert_eq!(
        c["command"],
        json!([
            spec::VERIFY_BIN,
            "batch",
            "--plan",
            "/qed-batch/plan.json",
            "--plan-sha256",
            sha,
            "--report",
            "/qed-batch/report",
            "--seconds",
            "765"
        ])
    );
    assert_eq!(pod["activeDeadlineSeconds"], 765 + 300);
    assert_eq!(c["resources"]["requests"]["memory"], "14336Mi");
    // One step's 8Gi and member 0's scratch directory.
    assert_eq!(c["resources"]["limits"]["ephemeral-storage"], "9Gi");
    let mut mounts: Vec<(String, String, bool)> = c["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["mountPath"].as_str().unwrap().to_string(),
                m["subPath"]
                    .as_str()
                    .unwrap_or(m["name"].as_str().unwrap())
                    .to_string(),
                m["readOnly"] == true,
            )
        })
        .collect();
    mounts.sort();
    let mut expected = vec![
        (
            "/qed-batch".to_string(),
            ".qed/batches/1".to_string(),
            false,
        ),
        ("/tmp".into(), "tmp".into(), false),
        (
            d.join("m0/tmp").display().to_string(),
            "scratch-0-0".into(),
            false,
        ),
    ];
    for k in 0..3 {
        let m = d.join(format!("m{k}"));
        expected.push((m.join("in").display().to_string(), format!("m{k}/in"), true));
        expected.push((
            m.join("out").display().to_string(),
            format!("m{k}/out"),
            false,
        ));
    }
    expected.sort();
    assert_eq!(
        mounts, expected,
        "each member's own paths, the batch's and /tmp"
    );
    assert!(
        pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "scratch-0-0" && v["emptyDir"]["sizeLimit"] == "1Gi")
    );
}

/// A member that cannot run, or that the supervisor does not start, is a fault of its own: the
/// copy back still finds its standard output file, and the other members keep their outcomes and
/// outputs.
#[tokio::test]
async fn a_member_that_cannot_run_faults_alone() {
    let s = setup_group(3, None);
    let d = &s.dir;
    let mut missing = member(d, 0, "");
    missing.argv = vec!["/nonexistent/qed-member".into()];
    missing.stdout_to = Some(d.join("m0/exports/x.ndjson"));
    let mut no_room = member(d, 1, "");
    no_room.argv = vec![NO_ROOM.into()];
    no_room.stdout_to = Some(d.join("m1/exports/x.ndjson"));
    let ran = batch(
        &s.exec,
        vec![
            missing,
            no_room,
            member(d, 2, "cat ../in/source.txt > result"),
        ],
    )
    .await;
    for (k, (outcome, _)) in ran[..2].iter().enumerate() {
        let o = outcome.as_ref().unwrap();
        assert!(o.sandbox_error.is_some() && o.exit_code.is_none(), "{o:?}");
        let out = d.join(format!("m{k}/exports/x.ndjson"));
        assert_eq!(std::fs::read(out).unwrap(), b"");
    }
    let why = ran[1]
        .0
        .as_ref()
        .unwrap()
        .sandbox_error
        .clone()
        .unwrap_or_default();
    assert!(why.contains("reserves"), "{why}");
    let third = ran[2].0.as_ref().unwrap();
    assert_eq!(third.exit_code, Some(0), "{third:?}");
    assert_eq!(
        std::fs::read_to_string(d.join("m2/out/result")).unwrap(),
        "secret-2\n"
    );
}

fn failed(_: &Path) -> Option<i32> {
    Some(1)
}

fn no_report(dir: &Path) -> Option<i32> {
    std::fs::remove_file(dir.join("report").join(supervisor::REPORT_FILE)).unwrap();
    None
}

fn edit_report(dir: &Path, edit: fn(&mut Value)) -> Option<i32> {
    let file = dir.join("report").join(supervisor::REPORT_FILE);
    let mut v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    edit(&mut v);
    std::fs::write(&file, serde_json::to_vec(&v).unwrap()).unwrap();
    None
}

fn another_sandbox(dir: &Path) -> Option<i32> {
    edit_report(dir, |v| v["sandbox"] = json!("none"))
}

fn another_plan(dir: &Path) -> Option<i32> {
    edit_report(dir, |v| v["plan_sha256"] = json!("0".repeat(64)))
}

fn a_member_missing(dir: &Path) -> Option<i32> {
    edit_report(dir, |v| {
        v["members"].as_array_mut().unwrap().pop();
    })
}

fn another_log(dir: &Path) -> Option<i32> {
    let log = supervisor::log_path(&dir.join("report"), 0);
    let mut bytes = std::fs::read(&log).unwrap();
    bytes.extend_from_slice(b"forged\n");
    std::fs::write(&log, bytes).unwrap();
    None
}

/// The trusted side reads a member's outcome only from a pod that succeeded, with a report for
/// exactly this plan and sandbox and logs that match it. Anything else gives no member an
/// outcome, so the group runs each pair again alone.
#[tokio::test]
async fn a_batch_pod_or_report_that_does_not_check_out_gives_no_member_an_outcome() {
    let cases: [(AfterBatch, &str); 6] = [
        (failed, "did not succeed"),
        (no_report, "left no report"),
        (another_sandbox, "ran in"),
        (another_plan, "another plan"),
        (a_member_missing, "names 1 members"),
        (another_log, "is not the one the report describes"),
    ];
    for (after, why) in cases {
        let s = setup_group(2, Some(after));
        let d = &s.dir;
        let ran = batch(
            &s.exec,
            vec![member(d, 0, "echo zero"), member(d, 1, "echo one")],
        )
        .await;
        for (outcome, log) in &ran {
            let error = format!("{:#}", outcome.as_ref().unwrap_err());
            assert!(error.contains(why), "{why}: {error}");
            assert_eq!(log, "", "a member without an outcome gets no log");
        }
    }
}

/// What a batch pod never runs, members that would see or write each other's paths, and members
/// of two environments are refused before any Job: every member then runs its pair again alone.
#[tokio::test]
async fn a_batch_that_cannot_share_a_pod_makes_no_job() {
    let s = setup_group_with(2, None, |s| {
        for id in ["e1", "e2"] {
            s.environment_images
                .insert(id.into(), format!("ghcr.io/stubbi/qed-env@sha256:{id}"));
        }
    });
    let d = &s.dir;
    let library = |k: usize, id: &str| {
        let mut c = member(d, k, "true");
        c.ro.push(crate::config::environment_root(id).join("lib"));
        c
    };
    let ran = batch(&s.exec, vec![library(0, "e1"), library(1, "e2")]).await;
    for (outcome, _) in &ran {
        let error = format!("{:#}", outcome.as_ref().unwrap_err());
        assert!(error.contains("one environment"), "{error}");
    }
    let mut fetch = member(d, 1, "true");
    fetch.network = true;
    let mut other_run = member(d, 1, "true");
    let elsewhere = d.parent().unwrap().join("qed-run-other");
    other_run.cwd = elsewhere.join("out");
    other_run.ro = vec![elsewhere.join("in")];
    other_run.rw = vec![elsewhere.join("out")];
    let mut replay = member(d, 1, "true");
    replay.stage = Stage::Replay;
    let mut sized = member(d, 1, "true");
    sized.memory = Some(1 << 30);
    for (second, why) in [
        (fetch, "network"),
        (other_run, "one group run"),
        (replay, "one pod class"),
        (sized, "one pod class"),
        (member(d, 0, "true"), "both use"),
    ] {
        let ran = batch(&s.exec, vec![member(d, 0, "true"), second]).await;
        for (outcome, _) in &ran {
            let error = format!("{:#}", outcome.as_ref().unwrap_err());
            assert!(error.contains(why), "{why}: {error}");
        }
    }
    assert!(s.cluster.names().is_empty(), "{:?}", s.cluster.names());
}

/// A pair group on the Kubernetes executor: one pod for a batch of both members, whose steps
/// record the batch and the sandbox; a pod that fails sends both to run alone.
#[tokio::test]
async fn a_pair_group_shares_one_pod_per_batch() {
    for after in [None, Some(failed as AfterBatch)] {
        let s = setup_group(2, after);
        let d = &s.dir;
        assert!(s.exec.batches_share_a_sandbox());
        let group = PairGroup::new(
            &s.exec,
            2,
            Duration::from_secs(30),
            Duration::from_millis(50),
            64 << 20,
        );
        let (zero, one) = (group.member(0), group.member(1));
        let (a, b) = tokio::join!(
            run_member(&zero, member(d, 0, "echo zero")),
            run_member(&one, member(d, 1, "echo one")),
        );
        let names = s.cluster.names();
        assert_eq!(
            names.iter().filter(|n| n.ends_with("-batch")).count(),
            1,
            "{names:?}"
        );
        match after {
            None => {
                for ((o, log), (k, text)) in [a, b].iter().zip([(0, "zero\n"), (1, "one\n")]) {
                    let o = o.as_ref().unwrap();
                    assert_eq!(o.exit_code, Some(0), "{log}");
                    assert_eq!(log, text);
                    let placed = o.batch.as_ref().unwrap();
                    assert_eq!((placed.members, placed.position), (2, k));
                    // Review of #281, round 1 (M2): no module built here is recorded for reuse.
                    assert_eq!(placed.sandbox, "batch:gvisor-qed+bwrap-userns");
                    assert!(
                        !placed
                            .sandbox
                            .starts_with(qed_core::module::JOB_SANDBOX_PREFIX)
                    );
                }
            }
            Some(_) => {
                for (o, _) in [a, b] {
                    let error = format!("{:#}", o.unwrap_err());
                    assert!(error.contains("runs again alone"), "{error}");
                }
                assert!(group.runs_alone(0).is_some() && group.runs_alone(1).is_some());
            }
        }
    }
}

/// Review of #281, round 1 (security H1): two batch pods of one group never run at once on the
/// group's volume. A member's free space is checked before it starts and after it ends without
/// success; a member of another pod could otherwise fill the volume while this one writes and free
/// it before the check, and a full volume would read as a failed build.
#[tokio::test]
async fn review_two_batch_pods_of_one_group_never_run_at_once_on_its_volume() {
    for (run_memory, production) in [("10Gi", false), ("20Gi", true)] {
        let cluster = Arc::new(HoldingCluster::new(
            Duration::from_millis(800),
            Duration::from_millis(50),
        ));
        let (_root, exec, dir) = holding(cluster.clone(), |s| {
            s.step_memory = "10Gi".into();
            s.run_memory = run_memory.into();
            s.run_steps = 6;
        });
        let member = |k: usize, w: &str| {
            let p = dir.join(format!("m{k}/{w}"));
            std::fs::create_dir_all(&p).unwrap();
            Command {
                argv: vec!["/bin/true".into()],
                cwd: p.clone(),
                rw: vec![p],
                timeout: Duration::from_secs(60),
                stage: Stage::Build,
                ..Default::default()
            }
        };
        let (x, y) = (member(0, "build/c1"), member(1, "build/solution"));
        tokio::join!(batch(&exec, vec![x]), batch(&exec, vec![y]));
        assert_eq!(cluster.jobs("batch").len(), 2, "{run_memory}");
        assert!(
            !cluster.overlapped("batch"),
            "two batch pods of one group ran at once on its volume (QED_RUN_MEMORY {run_memory}, \
             production: {production})"
        );
    }
}

/// Review of #281, round 2 (security, correctness): a group's turn on its volume ends when its
/// batch pod has ended, not when the worker stops waiting for it. Here the API server fails while
/// the first pod still runs; the next batch pod of the group must not start beside it. A pod whose
/// end the worker did not see may run until its deadline, so the group's later batches make no
/// pod at all: their members run alone.
#[tokio::test]
async fn review_a_batch_pod_the_worker_lost_still_holds_the_volume() {
    let cluster = Arc::new(HoldingCluster::new(
        Duration::from_millis(800),
        Duration::from_millis(50),
    ));
    *cluster.lose_batches.lock().unwrap() = 1;
    let (_root, exec, dir) = holding(cluster.clone(), |s| {
        s.step_memory = "10Gi".into();
        s.run_memory = "20Gi".into();
        s.run_steps = 6;
    });
    let member = |k: usize, w: &str| {
        let p = dir.join(format!("m{k}/{w}"));
        std::fs::create_dir_all(&p).unwrap();
        Command {
            argv: vec!["/bin/true".into()],
            cwd: p.clone(),
            rw: vec![p],
            timeout: Duration::from_secs(60),
            stage: Stage::Build,
            ..Default::default()
        }
    };
    let (x, y) = (member(0, "build/c1"), member(1, "build/solution"));
    let (lost, later) = tokio::join!(batch(&exec, vec![x]), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        batch(&exec, vec![y]).await
    });
    assert!(lost[0].0.is_err(), "the first batch pod was lost");
    let error = format!("{:#}", later[0].0.as_ref().unwrap_err());
    assert!(
        error.contains("may still run on the group's volume"),
        "{error}"
    );
    assert_eq!(
        cluster.jobs("batch").len(),
        1,
        "no batch pod of the group starts after one the worker lost"
    );
    assert!(
        !cluster.overlapped("batch"),
        "a batch pod of the group started while one the worker lost still ran on its volume"
    );
}

/// A batch pod lost to a refusal for room leaves the group's later batches waiting for room, as a
/// refused run does, rather than sending their members alone.
#[tokio::test]
async fn after_a_batch_pod_refused_for_room_the_later_batches_wait_for_room() {
    let cluster = Arc::new(HoldingCluster::new(
        Duration::from_millis(800),
        Duration::from_millis(50),
    ));
    *cluster.lose_batches.lock().unwrap() = 1;
    *cluster.lose_for_room.lock().unwrap() = true;
    let (_root, exec, dir) = holding(cluster.clone(), |s| {
        s.step_memory = "10Gi".into();
        s.run_memory = "20Gi".into();
    });
    let member = |k: usize| {
        let p = dir.join(format!("m{k}/build"));
        std::fs::create_dir_all(&p).unwrap();
        Command {
            argv: vec!["/bin/true".into()],
            cwd: p.clone(),
            rw: vec![p],
            timeout: Duration::from_secs(60),
            stage: Stage::Build,
            ..Default::default()
        }
    };
    let lost = batch(&exec, vec![member(0)]).await;
    let later = batch(&exec, vec![member(1)]).await;
    for (outcome, _) in lost.iter().chain(&later) {
        let error = outcome.as_ref().unwrap_err();
        assert!(crate::room::no_room(error).is_some(), "{error:#}");
    }
    assert_eq!(cluster.jobs("batch").len(), 1);
}
