//! The pipeline's step graph (ADR 0024): steps that do not read each other's outputs run at once
//! where the executor has places, each keeps its place in the record, and the records do not depend
//! on how many steps ran at once.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qed_core::blob::LocalBlobStore;
use qed_core::run::{RunResult, StepKind, StepRecord, StepVerdict};
use tokio::sync::mpsc::Sender;

use super::*;
use crate::env::ComparatorSpec;
use crate::spec::SourceFile;

/// How long a command of [`Fake`] takes; an export takes three times as long.
const HOLD: Duration = Duration::from_millis(150);

/// Runs no process. Each command waits, writes the file a build names after `-o` and standard
/// output where it is asked to, and ends with the exit code `exit` gives it.
struct Fake {
    places: usize,
    exit: fn(&Command) -> i32,
    commands: Mutex<Vec<Command>>,
}

#[async_trait]
impl Executor for Fake {
    async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        self.commands.lock().unwrap().push(cmd.clone());
        let hold = if cmd.stdout_to.is_some() {
            3 * HOLD
        } else {
            HOLD
        };
        tokio::time::sleep(hold).await;
        if let Some(i) = cmd.argv.iter().position(|a| a == "-o") {
            std::fs::write(&cmd.argv[i + 1], b"compiled")?;
        }
        if let Some(p) = &cmd.stdout_to {
            std::fs::write(p, b"not an export\n")?;
        }
        Ok(Outcome {
            exit_code: Some((self.exit)(&cmd)),
            ..Default::default()
        })
    }
    fn steps_at_once(&self) -> usize {
        self.places
    }
    fn sandbox(&self) -> String {
        "test".into()
    }
    fn image(&self) -> String {
        "test".into()
    }
    fn host(&self) -> String {
        "test".into()
    }
}

/// When each step started and finished, as the live record saw it.
#[derive(Default)]
struct Times(Mutex<BTreeMap<String, (Instant, Option<Instant>)>>);

#[async_trait]
impl Observer for Times {
    async fn step_started(&self, _idx: u32, name: &str, _kind: StepKind, _command: &[String]) {
        self.0
            .lock()
            .unwrap()
            .insert(name.into(), (Instant::now(), None));
    }
    async fn step_finished(&self, s: &StepRecord) {
        if let Some(t) = self.0.lock().unwrap().get_mut(&s.name) {
            t.1 = Some(Instant::now());
        }
    }
}

impl Times {
    fn span(&self, step: &str) -> (Instant, Instant) {
        let t = self.0.lock().unwrap();
        match t.get(step) {
            Some(&(start, Some(end))) => (start, end),
            _ => panic!("{step} did not run: {:?}", t.keys()),
        }
    }

    fn overlap(&self, a: &str, b: &str) -> bool {
        let (sa, ea) = self.span(a);
        let (sb, eb) = self.span(b);
        sa < eb && sb < ea
    }
}

fn exits_0(_: &Command) -> i32 {
    0
}

fn kernel(name: &str, input: KernelInput, program: &Path, arg: &str, counts: bool) -> KernelSpec {
    KernelSpec {
        name: name.into(),
        input,
        argv: vec![program.display().to_string(), arg.into()],
        from: "test".into(),
        version: "1".into(),
        counts,
        note: String::new(),
        toolchain_dir: None,
        standard_axioms_only: false,
        family: None,
        own: false,
    }
}

/// A module-replay profile: two counted module kernels, an advisory export kernel and an advisory
/// comparator, as v4.33.1 with a library has.
fn environment(root: &Path) -> Environment {
    let bin = root.join("bin");
    let toolchain_dir = root.join("lean");
    std::fs::create_dir_all(toolchain_dir.join("lib/lean")).unwrap();
    Environment {
        id: "graph-test".into(),
        toolchain: "leanprover/lean4:v4.33.1".into(),
        toolchain_dir: toolchain_dir.clone(),
        lean_path: vec![],
        read_only: vec![],
        packages: Default::default(),
        packages_dir: None,
        roots: vec![],
        exporter: bin.join("qed-export"),
        module_check: Some(bin.join("qed-modcheck")),
        reference: root.join("reference.json"),
        kernel_profile: "test".into(),
        kernels: vec![
            kernel(
                "module-a",
                KernelInput::Module,
                &bin.join("a"),
                "{module}",
                true,
            ),
            kernel(
                "module-b",
                KernelInput::Module,
                &bin.join("b"),
                "{module}",
                true,
            ),
            kernel(
                "export-c",
                KernelInput::Export,
                &bin.join("c"),
                "{export}",
                false,
            ),
        ],
        comparator: Some(ComparatorSpec {
            lake: bin.join("lake"),
            toolchain_dir,
            from: "test".into(),
            counts: false,
            note: String::new(),
        }),
        images: Default::default(),
        step_timeout_secs: 60,
    }
}

fn pair() -> PairSpec {
    PairSpec {
        source: "graph-test".into(),
        external_id: "pair".into(),
        origin: None,
        challenge: vec![SourceFile {
            module: "QedStatement".into(),
            path: "Statement.lean".into(),
            text: "theorem QED.Statement.main : True := sorry\n".into(),
        }],
        solution: SourceFile {
            module: SUBMISSION.into(),
            path: "Proof.lean".into(),
            text: "import QedStatement\ntheorem QED.solution : True := trivial\n".into(),
        },
        target: "QED.Statement.main".into(),
        target_module: "QedStatement".into(),
        candidates: vec!["QED.solution".into()],
        style: PairStyle::Statement,
        theorem_names: vec![],
    }
}

struct Run {
    steps: Vec<StepRecord>,
    result: RunResult,
    times: Times,
    commands: Vec<Command>,
}

/// A pair through the whole pipeline with [`Fake`]. Its exports are not exports, so the analysis
/// faults and the steps after it are skipped; everything before it runs.
async fn run(places: usize, exit: fn(&Command) -> i32) -> Run {
    let root = tempfile::tempdir().unwrap();
    let env = environment(root.path());
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: String::new(),
        export_sha256: String::new(),
        constants: Default::default(),
    };
    let executor = Fake {
        places,
        exit,
        commands: Mutex::default(),
    };
    let blobs = LocalBlobStore::new(root.path().join("blobs"));
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let times = Times::default();
    let ctx = Context {
        env: &env,
        reference: &reference,
        reference_sha256: String::new(),
        executor: &executor,
        blobs: &blobs,
        observer: &times,
        work,
        run_id: "graph-test".into(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: 0,
        limits: Default::default(),
    };
    let a = run_pair(&ctx, &pair()).await.unwrap().attestation;
    Run {
        steps: a.steps,
        result: a.claim.result,
        times,
        commands: executor.commands.into_inner().unwrap(),
    }
}

/// What a record says, without its times and logs.
fn said(steps: &[StepRecord]) -> Vec<(u32, String, StepKind, StepVerdict, bool, String)> {
    steps
        .iter()
        .map(|s| {
            (
                s.idx,
                s.name.clone(),
                s.kind,
                s.verdict,
                s.counts,
                s.reason.clone(),
            )
        })
        .collect()
}

/// The order of a run that takes its steps one after another.
const ORDER: [&str; 12] = [
    "fetch:inputs",
    "build:challenge:QedStatement",
    "export:challenge",
    "build:solution",
    "check:modules",
    "export:solution",
    "analyze",
    "kernel:module-a",
    "kernel:module-b",
    "kernel:export-c",
    "compare:comparator",
    "seal",
];

/// If this fails, steps that do not read each other's outputs run one after another again.
#[tokio::test]
async fn steps_that_do_not_read_each_others_outputs_run_at_once() {
    let r = run(8, exits_0).await;
    let names: Vec<&str> = r.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ORDER);
    for (i, s) in r.steps.iter().enumerate() {
        assert_eq!(s.idx as usize, i, "{}", s.name);
    }
    for (a, b) in [
        ("export:challenge", "build:solution"),
        ("check:modules", "export:solution"),
        ("kernel:module-a", "kernel:module-b"),
        ("kernel:module-a", "export:solution"),
        ("kernel:module-b", "export:solution"),
    ] {
        assert!(r.times.overlap(a, b), "{a} and {b} ran one after another");
    }
    // A step still waits for the steps it reads from.
    for (before, after) in [
        ("build:challenge:QedStatement", "export:challenge"),
        ("build:challenge:QedStatement", "build:solution"),
        ("build:solution", "check:modules"),
        ("build:solution", "export:solution"),
        ("check:modules", "kernel:module-a"),
        ("export:challenge", "analyze"),
        ("export:solution", "analyze"),
    ] {
        assert!(
            r.times.span(before).1 <= r.times.span(after).0,
            "{after} started before {before} ended"
        );
    }
    let analyze = &r.steps[6];
    assert_eq!(analyze.verdict, StepVerdict::Fault, "{}", analyze.reason);
    assert_eq!(r.result, RunResult::Fault);
}

#[tokio::test]
async fn with_one_place_the_steps_run_one_after_another() {
    let r = run(1, exits_0).await;
    let ran: Vec<&StepRecord> = r
        .steps
        .iter()
        .filter(|s| s.sandbox != "trusted" && s.verdict != StepVerdict::Skipped)
        .collect();
    assert_eq!(ran.len(), 7, "{:?}", said(&r.steps));
    for (i, a) in ran.iter().enumerate() {
        for b in &ran[i + 1..] {
            assert!(
                !r.times.overlap(&a.name, &b.name),
                "{} and {} overlapped with one place",
                a.name,
                b.name
            );
        }
    }
}

fn rejects_the_proof(cmd: &Command) -> i32 {
    i32::from(
        cmd.argv
            .iter()
            .any(|a| a.ends_with("build/solution/out.olean")),
    )
}

fn rejects_the_modules(cmd: &Command) -> i32 {
    i32::from(cmd.argv[0].ends_with("qed-modcheck"))
}

/// A step is skipped only when a step it reads from decided the run, whatever ran at once.
#[tokio::test]
async fn the_records_do_not_depend_on_how_many_steps_run_at_once() {
    for exit in [exits_0, rejects_the_proof, rejects_the_modules] {
        let one = run(1, exit).await;
        let many = run(8, exit).await;
        assert_eq!(said(&one.steps), said(&many.steps));
        assert_eq!(one.result, many.result);
    }
    let r = run(8, rejects_the_proof).await;
    assert_eq!(r.result, RunResult::Fail);
    let verdict = |name: &str| {
        r.steps
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.verdict)
            .unwrap()
    };
    assert_eq!(verdict("build:solution"), StepVerdict::Rejected);
    assert_eq!(
        verdict("export:challenge"),
        StepVerdict::Ok,
        "the challenge's export reads nothing of the proof"
    );
    for later in &ORDER[4..11] {
        assert_eq!(verdict(later), StepVerdict::Skipped, "{later}");
    }
    let r = run(8, rejects_the_modules).await;
    assert_eq!(r.result, RunResult::Fail);
    for (name, v) in [
        ("check:modules", StepVerdict::Rejected),
        ("export:solution", StepVerdict::Ok),
        ("kernel:module-a", StepVerdict::Skipped),
        ("kernel:module-b", StepVerdict::Skipped),
    ] {
        let s = r.steps.iter().find(|s| s.name == name).unwrap();
        assert_eq!(s.verdict, v, "{name}: {}", s.reason);
    }
}

/// In module replay `check:modules` writes nothing, so the Kubernetes executor copies nothing back,
/// and it asks for the memory measured for it.
#[tokio::test]
async fn the_module_check_writes_nothing_without_a_fresh_kernel() {
    let r = run(8, exits_0).await;
    let check = r
        .commands
        .iter()
        .find(|c| c.argv[0].ends_with("qed-modcheck"))
        .unwrap();
    assert!(check.rw.is_empty(), "{:?}", check.rw);
    assert_eq!(check.memory, Some(MODULE_CHECK_MEMORY));
    let build = r
        .commands
        .iter()
        .find(|c| {
            c.argv
                .iter()
                .any(|a| a.ends_with("build/solution/out.olean"))
        })
        .unwrap();
    assert_eq!(
        build.memory, None,
        "a build asks for the executor's default"
    );
}

/// The kernels that read an export run at once, each at its place in the profile's order, and ask
/// for memory in proportion to the export.
#[tokio::test]
async fn kernels_run_at_once_in_their_places() {
    let root = tempfile::tempdir().unwrap();
    let mut env = environment(root.path());
    let bin = root.path().join("bin");
    env.kernels = ["x", "y", "z"]
        .iter()
        .map(|n| kernel(n, KernelInput::Export, &bin.join(n), "{export}", true))
        .collect();
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: String::new(),
        export_sha256: String::new(),
        constants: Default::default(),
    };
    let executor = Fake {
        places: 8,
        exit: exits_0,
        commands: Mutex::default(),
    };
    let blobs = LocalBlobStore::new(root.path().join("blobs"));
    let work = root.path().join("work");
    let scratch = work.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let export = work.join("export.ndjson");
    std::fs::write(&export, super::tests::EXPORT).unwrap();
    let times = Times::default();
    let ctx = Context {
        env: &env,
        reference: &reference,
        reference_sha256: String::new(),
        executor: &executor,
        blobs: &blobs,
        observer: &times,
        work,
        run_id: "graph-test".into(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: 0,
        limits: Default::default(),
    };
    let rec = Recorder::new(&ctx);
    let steps = kernels(
        &rec,
        &ctx,
        5,
        Kernels::All,
        false,
        Some(&export),
        &[],
        None,
        &ComparisonExports::default(),
        "",
        &scratch,
        &[],
    )
    .await;
    let places: Vec<(u32, &str)> = steps.iter().map(|s| (s.idx, s.name.as_str())).collect();
    assert_eq!(places, [(5, "kernel:x"), (6, "kernel:y"), (7, "kernel:z")]);
    assert!(steps.iter().all(|s| s.verdict == StepVerdict::Ok));
    assert!(times.overlap("kernel:x", "kernel:y") && times.overlap("kernel:y", "kernel:z"));
    let bytes = super::tests::EXPORT.len() as u64;
    for c in executor.commands.lock().unwrap().iter() {
        assert_eq!(c.memory, Some((512 << 20) + 8 * bytes));
    }
    // Blocked kernels are skipped at their places, and none runs.
    let executor_calls = executor.commands.lock().unwrap().len();
    let skipped = kernels(
        &rec,
        &ctx,
        5,
        Kernels::Exports,
        true,
        Some(&export),
        &[],
        None,
        &ComparisonExports::default(),
        "",
        &scratch,
        &[],
    )
    .await;
    assert!(skipped.iter().all(|s| s.verdict == StepVerdict::Skipped));
    assert_eq!(executor.commands.lock().unwrap().len(), executor_calls);
}
