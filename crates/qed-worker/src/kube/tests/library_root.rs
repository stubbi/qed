//! A library replay root (ADR 0048) through the Kubernetes executor, on the fake cluster with
//! simulated steps. The executor runs a step in the run directory the step names a path in. On
//! 14 Dec 2026 every kernel step of the replay of v4.33.1-fc-9097e2f9 named none, since a root's
//! lean path is all the image's, and faulted with "the step names no path under
//! /var/lib/qed/work".

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use qed_core::blob::LocalBlobStore;
use qed_core::run::{RunResult, StepVerdict};
use qed_verify::env::{Environment, KernelInput, KernelSpec, Reference};
use qed_verify::library_replay::{Root, split};
use qed_verify::pipeline::{Context, LibraryReplayRecord, NoObserver, run_library_root};

use super::*;

// Under `RULES` 2 the roots of v4.33.1-fc-9097e2f9 that faulted three times stay faults under
// their key, and under 3 so does `FormalConjectures.ErdosProblems.«184»..`, which the runtime
// ended with exit code 128 on each attempt. Each fix needs a new key to replay them.
const _: () = assert!(qed_verify::library_replay::RULES >= 4);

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
        // Room for ADR 0026's fallback after a first attempt: the executor enforces 60 s at least.
        step_timeout_secs: 1800,
    }
}

/// The Kubernetes executor, keeping each command it is given. With `starve` set, the first
/// command of that kernel ends as if it used all of its memory, after the executor ran it, so
/// that a shared module replay falls back to one process per target.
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
    replay_on(setup_simulated(reports_the_library), shared, starve, None).await
}

/// A cluster at production's step memory (10 GiB) and run memory (20 GiB), so that a root's step
/// can run again with 16 GiB.
fn production_memory() -> Setup {
    setup_simulated_with(reports_the_library, |s| {
        s.step_memory = "10Gi".into();
        s.run_memory = "20Gi".into();
    })
}

/// [`replay`] on `setup`, where the first `n` step Jobs of kernel `k` in `ends_128` end with
/// exit code 128 and no reason, as runsc 20261012.0 reports a memory kill.
async fn replay_on(
    setup: Setup,
    shared: bool,
    starve: Option<&str>,
    ends_128: Option<(&str, usize)>,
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
        library_replay: None,
    };
    let record = run_library_root(&ctx, &the_root(), &"0".repeat(64))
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

/// A shared module replay that used all of its memory runs again with one process per target
/// (ADR 0026). That command runs in the root's run directory too.
#[tokio::test]
async fn a_library_roots_fallback_runs_in_its_run_directory() {
    let (record, seen, setup) = replay(true, Some("kernel-a")).await;
    passed(&record);
    all_run_in_the_run_directory(&setup, &seen);
    let step = record
        .steps
        .iter()
        .find(|s| s.name == "kernel:kernel-a")
        .unwrap();
    let fallback = step.outputs.get("shared_module_fallback").unwrap();
    assert_eq!(fallback["second"]["exit_code"], 0, "{fallback}");
    assert_eq!(seen.len(), 1 + KERNELS.len() + 1);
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

/// On 15 Dec 2026 root `FormalConjectures.ErdosProblems.«184»..` faulted on each of its three
/// attempts with "kernel:lean-4.33.1: the kernel exited with 128, which is no verdict". The
/// cluster's runsc, release 20261012.0 under the systemd cgroup driver, reports a memory kill as
/// exit code 128 with no reason (google/gvisor#14905). A root's kernel step that ends so runs
/// again with 16 GiB, and in shared mode then with one process per target (ADR 0026), as after a
/// memory kill.
#[tokio::test]
async fn a_library_root_kernel_that_ended_with_128_runs_again() {
    // Shared: the 10 GiB and the 16 GiB attempts end with 128, and the fallback passes.
    let (record, seen, setup) =
        replay_on(production_memory(), true, None, Some(("kernel-a", 2))).await;
    passed(&record);
    all_run_in_the_run_directory(&setup, &seen);
    assert_eq!(
        memory_of(&setup, "kernel-a"),
        ["10240Mi", "16384Mi", "10240Mi"]
    );
    assert_eq!(memory_of(&setup, "kernel-b"), ["10240Mi"]);
    assert_eq!(seen.len(), 1 + KERNELS.len() + 1);
    let step = kernel_step(&record, "kernel-a");
    let fallback = step.outputs.get("shared_module_fallback").unwrap();
    assert_eq!(fallback["first"]["exit_code"], 128, "{fallback}");
    assert_eq!(fallback["first"]["runtime_error_exit"], true, "{fallback}");
    assert_eq!(fallback["first"]["out_of_memory_limit_bytes"], Value::Null);
    assert_eq!(fallback["second"]["exit_code"], 0, "{fallback}");
    for key in [
        "out_of_memory_limit_bytes",
        "earlier_attempt_out_of_memory_bytes",
    ] {
        assert!(!step.outputs.contains_key(key), "{key}: {:?}", step.outputs);
    }

    // Per target: the 10 GiB attempt ends with 128, and the 16 GiB attempt passes.
    let (record, seen, setup) =
        replay_on(production_memory(), false, None, Some(("kernel-a", 1))).await;
    passed(&record);
    all_run_in_the_run_directory(&setup, &seen);
    assert_eq!(memory_of(&setup, "kernel-a"), ["10240Mi", "16384Mi"]);
    let step = kernel_step(&record, "kernel-a");
    assert_eq!(
        step.outputs.get("earlier_attempt_runtime_error_exit_bytes"),
        Some(&serde_json::json!(10u64 << 30))
    );
    assert!(
        !step
            .outputs
            .contains_key("earlier_attempt_out_of_memory_bytes")
    );
}

/// A root's kernel step that ends with 128 on every attempt is a fault, never a fail, and nothing
/// says it ran out of memory.
#[tokio::test]
async fn a_library_root_kernel_that_ends_with_128_each_time_is_a_fault() {
    let (record, _, setup) = replay_on(
        production_memory(),
        true,
        None,
        Some(("kernel-a", usize::MAX)),
    )
    .await;
    assert_eq!(record.result, RunResult::Fault, "{}", record.reason);
    assert_eq!(
        memory_of(&setup, "kernel-a"),
        ["10240Mi", "16384Mi", "10240Mi", "16384Mi"]
    );
    let step = kernel_step(&record, "kernel-a");
    assert_eq!(step.verdict, StepVerdict::Fault);
    assert_eq!(
        step.reason,
        "the kernel exited with 128, which is no verdict; 128 is the container runtime's \
         internal error code, which runsc 20261012.0 also gives a memory kill under the systemd \
         cgroup driver"
    );
    assert!(!step.reason.contains("out of memory"), "{}", step.reason);
}

/// Where a root's step cannot run again with more memory, here at a step memory equal to the
/// run's, and runs per target, exit 128 stays what it was: one Job, a fault, no verdict.
#[tokio::test]
async fn exit_128_of_a_library_root_kernel_without_a_retry_is_a_fault() {
    let setup = setup_simulated(reports_the_library);
    let (record, _, setup) = replay_on(setup, false, None, Some(("kernel-a", 1))).await;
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
        r = run_library_root(&ctx, &root, &kernels) => {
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
        keep_exports_up_to: 0,
        limits: Default::default(),
        allow_shared_module_replay: false,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        modules: None,
        library_replay: None,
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
                exec.adopt(&setup.dir, generation as u32).await.unwrap();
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
        let adopted = last.adopt(&setup.dir, kills.len() as u32).await.unwrap();
        assert!(adopted.kept >= 1, "{kills:?}: {adopted:?}");
        setup.cluster.held.send_replace(vec![]);
        let ctx = root_context(&last, &setup, &env, &reference, &blobs);
        let record = run_library_root(&ctx, &the_root(), &"0".repeat(64))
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
