//! A library replay root (ADR 0048) through the Kubernetes executor, on the fake cluster with
//! simulated steps. The executor runs a step in the run directory the step names a path in. On
//! 14 Dec 2026 every kernel step of the replay of v4.33.1-fc-9097e2f9 named none, since a root's
//! lean path is all the image's, and faulted with "the step names no path under
//! /var/lib/qed/work".
//!
//! QED no longer runs a replay (ADR 0058), but the executor still runs a root that a verifier
//! asks for, and these cases stay with the attack corpus.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use qed_core::blob::LocalBlobStore;
use qed_core::run::{RunResult, StepVerdict};
use qed_verify::env::{Environment, KernelInput, KernelSpec, Reference};
use qed_verify::library_replay::{Root, split};
use qed_verify::pipeline::{Context, LibraryReplayRecord, NoObserver, run_library_root};

use super::*;

// Under `RULES` 2 the roots of v4.33.1-fc-9097e2f9 that faulted three times stay faults under
// their key, and under 3 and 4 so does `FormalConjectures.ErdosProblems.«184»..`, which the
// runtime ended with exit code 128 on each attempt. Each fix needs a new key to replay them.
const _: () = assert!(qed_verify::library_replay::RULES >= 5);

/// The stand-in library: one root of two targets, `Lib` and `Other`, at three modules a root.
const MODULES: [&str; 3] = ["Lib.A", "Lib.B", "Other"];
const KERNELS: [&str; 2] = ["kernel-a", "kernel-b"];

/// Every step as the fake cluster simulates it: `qed-modcheck --report`'s report of the library,
/// one part and one constant a module, and exit 0. A kernel step copies nothing back, so the
/// report it also writes on the volume goes nowhere.
fn reports_the_library(vol: &Path) -> i32 {
    let dir = vol.join("report");
    std::fs::create_dir_all(&dir).unwrap();
    let lines: String = MODULES
        .iter()
        .map(|m| {
            format!("{{\"module\":\"{m}\",\"parts\":1,\"module_system\":false,\"constants\":1}}\n")
        })
        .collect();
    std::fs::write(dir.join("modcheck.jsonl"), lines).unwrap();
    0
}

/// An environment whose library is [`MODULES`] in `root`, with two counted module kernels that
/// take every target in one process when `shared`. No tool runs: the cluster simulates each step.
fn environment(root: &Path, shared: bool) -> Environment {
    let tc = root.join("toolchain");
    std::fs::create_dir_all(tc.join("bin")).unwrap();
    std::fs::create_dir_all(tc.join("lib/lean")).unwrap();
    let lib = root.join("env/lib/lean");
    for m in MODULES {
        let f = lib.join(format!("{}.olean", m.replace('.', "/")));
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, b"olean").unwrap();
    }
    let tool = |name: &str| root.join("tools").join(name).display().to_string();
    let placeholder = if shared {
        qed_verify::env::MODULES
    } else {
        qed_verify::env::MODULE
    };
    let kernel = |name: &str| KernelSpec {
        name: name.into(),
        input: KernelInput::Module,
        argv: vec![tool(name), placeholder.into()],
        shared_module_imports: shared,
        from: "stand-in".into(),
        version: "1".into(),
        counts: true,
        note: String::new(),
        toolchain_dir: None,
        standard_axioms_only: false,
        family: Some(name.into()),
        own: true,
        reader: None,
        export_input: None,
    };
    Environment {
        id: "v4.33.1-fc-test".into(),
        toolchain: "leanprover/lean4:v4.33.1".into(),
        toolchain_dir: tc,
        lean_path: vec![lib],
        read_only: vec![],
        packages: BTreeMap::from([("pkg".to_string(), "0".repeat(40))]),
        packages_dir: None,
        roots: vec![],
        exporter: root.join("tools/qed-modcheck"),
        module_check: Some(root.join("tools/qed-modcheck")),
        module_check_parts: true,
        reference: root.join("reference.json"),
        kernel_profile: "v4.33-module-replay".into(),
        kernels: KERNELS.iter().map(|k| kernel(k)).collect(),
        comparator: None,
        images: BTreeMap::from([(
            "environment".to_string(),
            format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64)),
        )]),
        step_timeout_secs: 1800,
    }
}

/// The Kubernetes executor, keeping each command it is given. With `starve` set, the first
/// command of that kernel ends as if it used all of its memory, after the executor ran it.
struct Kept<'a> {
    inner: &'a KubeExecutor,
    seen: Mutex<Vec<Command>>,
    starve: Option<String>,
    starved: AtomicBool,
}

#[async_trait]
impl Executor for Kept<'_> {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        self.seen.lock().unwrap().push(cmd.clone());
        let starve = self.starve.as_deref().is_some_and(|k| {
            cmd.argv.first().map(String::as_str) == Some(k)
                && !self.starved.swap(true, Ordering::SeqCst)
        });
        let mut outcome = self.inner.run(cmd, log).await?;
        if starve {
            outcome.out_of_memory = Some(10 << 30);
        }
        Ok(outcome)
    }

    fn minimum_step_timeout(&self) -> Duration {
        self.inner.minimum_step_timeout()
    }

    fn sandbox(&self) -> String {
        self.inner.sandbox()
    }

    fn image(&self) -> String {
        self.inner.image()
    }

    fn host(&self) -> String {
        self.inner.host()
    }
}

/// The library's one root, as the worker plans it.
fn the_root() -> Root {
    let modules: Vec<String> = MODULES.iter().map(|m| m.to_string()).collect();
    let mut roots = split(&modules, MODULES.len());
    assert_eq!(roots.len(), 1, "{roots:?}");
    let root = roots.remove(0);
    assert_eq!(root.targets, ["Lib", "Other"]);
    root
}

/// Replay the root through the Kubernetes executor, in shared mode when `shared`, with the first
/// command of `starve` made to run out of memory. Returns the record and every command the
/// executor got.
async fn replay(shared: bool, starve: Option<&str>) -> (LibraryReplayRecord, Vec<Command>, Setup) {
    replay_on(
        setup_simulated(reports_the_library),
        shared,
        starve,
        None,
        10 << 30,
    )
    .await
}

/// A cluster at production's step memory (10 GiB) and run memory (20 GiB), so that a root's step
/// can ask for up to 20 GiB.
fn production_memory() -> Setup {
    setup_simulated_with(reports_the_library, |s| {
        s.step_memory = "10Gi".into();
        s.run_memory = "20Gi".into();
    })
}

/// [`replay`] on `setup` for an attempt with `memory` bytes, where the first `n` step Jobs of
/// kernel `k` in `ends_128` end with exit code 128 and no reason, as runsc 20261012.0 reports a
/// memory kill.
async fn replay_on(
    setup: Setup,
    shared: bool,
    starve: Option<&str>,
    ends_128: Option<(&str, usize)>,
    memory: u64,
) -> (LibraryReplayRecord, Vec<Command>, Setup) {
    let t = tempfile::tempdir().unwrap();
    let env = environment(t.path(), shared);
    let program = |k: &str| env.kernels.iter().find(|s| s.name == k).unwrap().argv[0].clone();
    if let Some((k, n)) = ends_128 {
        setup.cluster.ends_128.lock().unwrap().push((program(k), n));
    }
    let starve = starve.map(program);
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: "819816b".into(),
        export_sha256: String::new(),
        constants: BTreeMap::new(),
    };
    let blobs = LocalBlobStore::new(t.path().join("blobs"));
    let executor = Kept {
        inner: &setup.exec,
        seen: Mutex::new(vec![]),
        starve,
        starved: AtomicBool::new(false),
    };
    let ctx = Context {
        env: &env,
        reference: &reference,
        reference_sha256: "r".into(),
        executor: &executor,
        blobs: &blobs,
        observer: &NoObserver,
        work: setup.dir.clone(),
        run_id: "0f6b1d2e".into(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: 0,
        limits: Default::default(),
        allow_shared_module_replay: shared,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        modules: None,
        analyzer: &qed_verify::pipeline::IN_PROCESS,
    };
    let record = run_library_root(&ctx, &the_root(), &"0".repeat(64), memory)
        .await
        .unwrap();
    let seen = executor.seen.into_inner().unwrap();
    (record, seen, setup)
}

/// Each command names a path in the root's run directory, which the Kubernetes executor and the
/// batch executor run it in, and the executor accepts its mounts.
fn all_run_in_the_run_directory(setup: &Setup, seen: &[Command]) {
    let work_root = setup.dir.parent().unwrap();
    for cmd in seen {
        assert_eq!(
            spec::run_dir(work_root, cmd).as_deref(),
            Some(setup.dir.as_path()),
            "{:?}",
            cmd.argv
        );
        spec::mounts(&setup.dir, cmd).unwrap();
    }
}

fn passed(record: &LibraryReplayRecord) {
    let steps: Vec<_> = record
        .steps
        .iter()
        .map(|s| (s.name.as_str(), s.verdict, s.reason.as_str()))
        .collect();
    assert_eq!(
        record.result,
        RunResult::Pass,
        "{}: {steps:?}",
        record.reason
    );
    for k in KERNELS {
        let name = format!("kernel:{k}");
        let step = record.steps.iter().find(|s| s.name == name).unwrap();
        assert_eq!(step.verdict, StepVerdict::Ok, "{name}: {}", step.reason);
    }
}

/// Per target and shared, every step of a root runs in its run directory and the root passes.
#[tokio::test]
async fn every_step_of_a_library_root_runs_in_its_run_directory() {
    for shared in [false, true] {
        let (record, seen, setup) = replay(shared, None).await;
        passed(&record);
        all_run_in_the_run_directory(&setup, &seen);
        // `check:modules` and one kernel step per kernel, each in a pod of its own.
        assert_eq!(seen.len(), 1 + KERNELS.len(), "shared: {shared}");
        let steps = setup
            .cluster
            .jobs
            .lock()
            .unwrap()
            .iter()
            .filter(|j| {
                j.spec
                    .as_ref()
                    .unwrap()
                    .template
                    .metadata
                    .as_ref()
                    .unwrap()
                    .labels
                    .as_ref()
                    .unwrap()["qed.so/step"]
                    != "collect"
            })
            .count();
        assert_eq!(steps, seen.len(), "shared: {shared}");
    }
}

/// A shared kernel step of a root that used all of its memory ends there, a fault: no fallback to
/// one process per target (ADR 0026) runs, since the worker splits a root of several targets
/// instead (ADR 0048, decision 8). The other kernel still runs, and the record says what ended it.
#[tokio::test]
async fn a_shared_library_root_step_out_of_memory_is_a_fault_without_a_fallback() {
    let (record, seen, setup) = replay(true, Some("kernel-a")).await;
    assert_eq!(record.result, RunResult::Fault, "{}", record.reason);
    all_run_in_the_run_directory(&setup, &seen);
    let step = kernel_step(&record, "kernel-a");
    assert_eq!(step.verdict, StepVerdict::Fault);
    assert!(!step.outputs.contains_key("shared_module_fallback"));
    assert_eq!(
        step.outputs.get("out_of_memory_limit_bytes"),
        Some(&serde_json::json!(10u64 << 30)),
        "{:?}",
        step.outputs
    );
    assert_eq!(kernel_step(&record, "kernel-b").verdict, StepVerdict::Ok);
    assert_eq!(seen.len(), 1 + KERNELS.len());
    assert_eq!(record.memory_bytes, Some(10 << 30));
}

/// The memory each step Job of kernel `k` asked for, in order.
fn memory_of(setup: &Setup, k: &str) -> Vec<String> {
    let program = format!("/tools/{k}");
    setup
        .cluster
        .jobs
        .lock()
        .unwrap()
        .iter()
        .map(|j| serde_json::to_value(j).unwrap())
        .filter(|j| {
            j["spec"]["template"]["spec"]["containers"][0]["command"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a.as_str().unwrap().ends_with(&program))
        })
        .map(|j| {
            j["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["memory"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

fn kernel_step<'a>(record: &'a LibraryReplayRecord, k: &str) -> &'a qed_core::run::StepRecord {
    let name = format!("kernel:{k}");
    record.steps.iter().find(|s| s.name == name).unwrap()
}

/// The memory each step Job that is no kernel's asked for, in order: `check:modules`.
fn memory_of_module_check(setup: &Setup) -> Vec<String> {
    setup
        .cluster
        .jobs
        .lock()
        .unwrap()
        .iter()
        .map(|j| serde_json::to_value(j).unwrap())
        .filter(|j| {
            let c = &j["spec"]["template"]["spec"]["containers"][0];
            c["command"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a.as_str().unwrap().ends_with("/tools/qed-modcheck"))
        })
        .map(|j| {
            j["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["memory"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

/// On 15 Dec 2026 root `FormalConjectures.ErdosProblems.«184»..` faulted on each of its three
/// attempts with "kernel:lean-4.33.1: the kernel exited with 128, which is no verdict". The
/// cluster's runsc, release 20261012.0 under the systemd cgroup driver, reports a memory kill as
/// exit code 128 with no reason (google/gvisor#14905), and its module `«231»` needs 13.2 GiB
/// natively. Each attempt of a root asks for more memory (as `QED_LIBRARY_REPLAY_MEMORY` set it
/// until ADR 0058): every
/// step of the attempt asks for it from the start, up to the run's memory.
#[tokio::test]
async fn each_step_of_a_library_root_asks_for_its_attempts_memory() {
    for (memory, asked) in [
        (10u64 << 30, "10240Mi"),
        (16 << 30, "16384Mi"),
        (20 << 30, "20480Mi"),
        // No more than the run's memory, which the steps of a root share on one node.
        (24 << 30, "20480Mi"),
        // Less than the step memory, as asked: no less than `QED_STEP_MEMORY_MIN`.
        (4 << 30, "4096Mi"),
    ] {
        for shared in [true, false] {
            let (record, seen, setup) =
                replay_on(production_memory(), shared, None, None, memory).await;
            passed(&record);
            all_run_in_the_run_directory(&setup, &seen);
            assert_eq!(record.memory_bytes, Some(memory));
            assert_eq!(memory_of_module_check(&setup), [asked]);
            for k in KERNELS {
                assert_eq!(memory_of(&setup, k), [asked], "{memory} {shared} {k}");
            }
            assert_eq!(seen.len(), 1 + KERNELS.len());
        }
    }
}

/// A library root's step that asks for more than the step memory needs a node with that much
/// free. When no node has it, the refusal says what the step asked for, so that the worker counts
/// it as an interruption, bounded by `MAX_INTERRUPTIONS`, and then as a fault of its attempt (ADR
/// 0048, decision 4). A step at the step memory waits for room as any step does, and so does a
/// step a quota refuses, whatever it asked for: a run that ends frees the quota.
#[tokio::test]
async fn a_refused_library_root_step_above_the_step_memory_says_what_it_asked() {
    for (memory, node, said) in [
        (20u64 << 30, true, Some(20u64 << 30)),
        (16 << 30, true, Some(16 << 30)),
        (10 << 30, true, None),
        (20 << 30, false, None),
    ] {
        let setup = production_memory();
        // No node, or no quota, has more than 8 GiB free.
        *setup.cluster.no_room_above.lock().unwrap() = Some((8 << 30, node));
        let mut cmd = sh(&setup.dir, "true");
        cmd.memory = Some(memory);
        cmd.retry_memory = Some(memory);
        let (log, _rx) = tokio::sync::mpsc::channel(8);
        let error = setup.exec.run(cmd, log).await.unwrap_err();
        let refusal = crate::room::no_room(&error).expect("a refusal for room");
        assert_eq!(refusal.retry_memory, said, "{memory} {node}");
        assert_eq!(refusal.no_node, node);
        assert_eq!(memory_of_steps(&setup).len(), 1, "one Job, no second run");
    }
}

/// The memory limit of each step Job, in order.
fn memory_of_steps(setup: &Setup) -> Vec<String> {
    setup
        .cluster
        .jobs
        .lock()
        .unwrap()
        .iter()
        .map(|j| serde_json::to_value(j).unwrap())
        .filter(|j| j["spec"]["template"]["metadata"]["labels"]["qed.so/step"] != "collect")
        .map(|j| {
            j["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["memory"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

/// The memory the kill test's roots ask for: the attempt's own, as at their first attempt.
const ROOT_MEMORY: u64 = 10 << 30;

/// A root's kernel step that ends with 128 at its attempt's memory is a fault, never a fail, and
/// nothing says it ran out of memory. It ran once, also at less than the step memory: the next
/// attempt asks for more, and the worker reads exit code 128 as a possible memory kill
/// (`qed_core::library_replay::Resource`).
#[tokio::test]
async fn a_library_root_kernel_that_ends_with_128_is_a_fault() {
    for (memory, asked) in [
        (10u64 << 30, "10240Mi"),
        (20 << 30, "20480Mi"),
        (4 << 30, "4096Mi"),
    ] {
        let (record, _, setup) = replay_on(
            production_memory(),
            true,
            None,
            Some(("kernel-a", usize::MAX)),
            memory,
        )
        .await;
        assert_eq!(record.result, RunResult::Fault, "{}", record.reason);
        assert_eq!(memory_of(&setup, "kernel-a"), [asked]);
        let step = kernel_step(&record, "kernel-a");
        assert_eq!(step.verdict, StepVerdict::Fault);
        assert_eq!(
            step.reason,
            "the kernel exited with 128, which is no verdict"
        );
        assert_eq!(step.exit_code, Some(128));
        assert!(!step.outputs.contains_key("shared_module_fallback"));
        assert!(!step.outputs.contains_key("out_of_memory_limit_bytes"));
    }
}

/// Where a root's step cannot run again with more memory, here at a step memory equal to the
/// run's, and runs per target, exit 128 stays what it was: one Job, a fault, no verdict.
#[tokio::test]
async fn exit_128_of_a_library_root_kernel_without_a_retry_is_a_fault() {
    let setup = setup_simulated(reports_the_library);
    let (record, _, setup) = replay_on(setup, false, None, Some(("kernel-a", 1)), 16 << 30).await;
    assert_eq!(record.result, RunResult::Fault, "{}", record.reason);
    assert_eq!(memory_of(&setup, "kernel-a"), ["14336Mi"]);
    let step = kernel_step(&record, "kernel-a");
    assert_eq!(step.verdict, StepVerdict::Fault);
    assert_eq!(
        step.reason,
        "the kernel exited with 128, which is no verdict"
    );
}

/// The step Jobs (not copies) made on the cluster, by name.
fn step_job_names(setup: &Setup) -> Vec<String> {
    setup
        .cluster
        .jobs
        .lock()
        .unwrap()
        .iter()
        .map(|j| j.metadata.name.clone().unwrap())
        .filter(|n| n.ends_with("-step"))
        .collect()
}

/// What a record says of each step, without when it ran and for how long.
fn verdicts(record: &LibraryReplayRecord) -> Vec<Value> {
    record
        .steps
        .iter()
        .map(|s| {
            let mut outputs = s.outputs.clone();
            outputs.remove("kubernetes_timing");
            serde_json::json!([
                s.name,
                s.command,
                s.image,
                s.exit_code,
                s.signal,
                s.verdict,
                s.reason,
                s.log,
                outputs
            ])
        })
        .collect()
}

/// Start the root on `exec` until `stop`, and drop it there, as a worker that is killed.
async fn killed_at(
    exec: &KubeExecutor,
    setup: &Setup,
    env: &Environment,
    reference: &Reference,
    blobs: &LocalBlobStore,
    stop: impl std::future::Future<Output = ()>,
) {
    let ctx = root_context(exec, setup, env, reference, blobs);
    let (root, kernels) = (the_root(), "0".repeat(64));
    tokio::select! {
        r = run_library_root(&ctx, &root, &kernels, ROOT_MEMORY) => {
            panic!("the root ended before its worker stopped: {:?}", r.map(|r| r.reason))
        }
        () = stop => {}
    }
}

fn root_context<'a>(
    exec: &'a KubeExecutor,
    setup: &Setup,
    env: &'a Environment,
    reference: &'a Reference,
    blobs: &'a LocalBlobStore,
) -> Context<'a> {
    Context {
        env,
        reference,
        reference_sha256: "r".into(),
        executor: exec,
        blobs,
        observer: &NoObserver,
        work: setup.dir.clone(),
        run_id: "0f6b1d2e".into(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        analyzer: &qed_verify::pipeline::IN_PROCESS,
        keep_exports_up_to: 0,
        limits: Default::default(),
        allow_shared_module_replay: false,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        modules: None,
    }
}

/// Wait until a kept step Job of a program in `programs` runs.
async fn one_runs(setup: &Setup, programs: &[&str]) {
    for _ in 0..1000 {
        let live = setup.cluster.kept.lock().unwrap().values().any(|k| {
            k.ended.borrow().is_none()
                && serde_json::to_value(&k.job).unwrap()["spec"]["template"]["spec"]["containers"]
                    [0]["command"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|a| programs.iter().any(|p| a.as_str().unwrap().ends_with(p)))
        });
        if live {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no step Job of {programs:?} ran");
}

/// The worker is killed while a library root runs, once or twice, at the points aqora-io/pisa's
/// `scripts/k8s_scale.py` scales its workers down: while the first step runs, and while the
/// kernels run. Each next worker takes the run up (ADR 0053). The root's record is the one of a
/// run nobody stopped, step for step, and no step Job is made twice: each attempt is followed or
/// read from the journal.
#[tokio::test]
async fn a_library_root_whose_worker_is_killed_ends_as_if_it_was_not() {
    let t = tempfile::tempdir().unwrap();
    let env = environment(t.path(), false);
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: "819816b".into(),
        export_sha256: String::new(),
        constants: BTreeMap::new(),
    };
    let blobs = LocalBlobStore::new(t.path().join("blobs"));
    let plain = setup_simulated(reports_the_library);
    let baseline = run_library_root(
        &root_context(&plain.exec, &plain, &env, &reference, &blobs),
        &the_root(),
        &"0".repeat(64),
        ROOT_MEMORY,
    )
    .await
    .unwrap();
    passed(&baseline);
    let jobs = step_job_names(&plain).len();
    assert_eq!(jobs, 1 + KERNELS.len());
    let check = ["/tools/qed-modcheck"];
    let kernels = ["/tools/kernel-a", "/tools/kernel-b"];
    for kills in [
        vec![&check[..]],
        vec![&kernels[..]],
        vec![&check[..], &kernels[..]],
    ] {
        let setup = setup_simulated(reports_the_library);
        let journal = Arc::new(MemoryJournal::default());
        let worker = || {
            let mut settings = spec::test_settings(setup.dir.parent().unwrap());
            settings.max_output_bytes = 1 << 20;
            settings.chunk_bytes = 1 << 16;
            KubeExecutor::with(setup.cluster.clone(), setup.staging.clone(), settings)
                .unwrap()
                .with_journal(journal.clone(), 1800)
        };
        let (journal_hits, followed) = (
            crate::metrics::steps_adopted("journal"),
            crate::metrics::steps_adopted("job"),
        );
        for (generation, at) in kills.iter().enumerate() {
            let exec = worker();
            if generation > 0 {
                take_up(&exec, &setup.dir, generation as u32).await.unwrap();
            }
            setup
                .cluster
                .held
                .send_replace(at.iter().map(|p| p.to_string()).collect());
            killed_at(
                &exec,
                &setup,
                &env,
                &reference,
                &blobs,
                one_runs(&setup, at),
            )
            .await;
            // The next worker's pod starts with an empty run directory.
            std::fs::remove_dir_all(&setup.dir).unwrap();
            std::fs::create_dir_all(&setup.dir).unwrap();
        }
        let last = worker();
        let adopted = take_up(&last, &setup.dir, kills.len() as u32)
            .await
            .unwrap();
        assert!(adopted.kept >= 1, "{kills:?}: {adopted:?}");
        setup.cluster.held.send_replace(vec![]);
        let ctx = root_context(&last, &setup, &env, &reference, &blobs);
        let record = run_library_root(&ctx, &the_root(), &"0".repeat(64), ROOT_MEMORY)
            .await
            .unwrap();
        passed(&record);
        assert_eq!(verdicts(&record), verdicts(&baseline), "{kills:?}");
        assert_eq!(record.result, baseline.result);
        let made = step_job_names(&setup);
        let mut once = made.clone();
        once.sort();
        once.dedup();
        assert_eq!(
            (made.len(), once.len()),
            (jobs, jobs),
            "{kills:?}: {made:?}"
        );
        assert!(
            crate::metrics::steps_adopted("job") > followed,
            "{kills:?}: a Job that ran on was followed"
        );
        if kills.last() == Some(&&kernels[..]) {
            assert!(
                crate::metrics::steps_adopted("journal") > journal_hits,
                "{kills:?}: the first step was read from the journal"
            );
        }
        last.finish(&setup.dir).await;
        assert!(setup.cluster.kept.lock().unwrap().is_empty(), "{kills:?}");
    }
}
