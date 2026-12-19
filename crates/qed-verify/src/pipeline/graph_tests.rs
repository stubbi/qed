//! The pipeline's step graph (ADR 0024): steps that do not read each other's outputs run at once
//! where the executor has places, a step waits for the steps it reads from, each keeps its place
//! in the record, and the attestation does not depend on how many steps ran at once.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qed_core::attestation::Attestation;
use qed_core::blob::LocalBlobStore;
use qed_core::run::{RunResult, StepKind, StepRecord, StepVerdict};
use tokio::sync::mpsc::Sender;

use super::*;
use crate::env::ComparatorSpec;
use crate::spec::SourceFile;

const HOLD: Duration = Duration::from_millis(100);

/// The tools of the test environment. The fake executor runs none of them.
const BIN: &str = "/opt/graph-test/bin";

/// What a command of [`Fake`] is, from its arguments.
pub(super) fn step_of(cmd: &Command) -> &'static str {
    let out = cmd
        .stdout_to
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    // A kernel given several modules runs under `/bin/sh`, with its program among the arguments.
    let program = cmd
        .argv
        .iter()
        .find_map(|a| a.strip_prefix(BIN).and_then(|p| p.strip_prefix('/')))
        .unwrap_or_default();
    if out.ends_with("challenge.ndjson") {
        "export:challenge"
    } else if out.ends_with("solution.ndjson") {
        "export:solution"
    } else if cmd
        .argv
        .iter()
        .any(|a| a.ends_with("build/solution/out.olean"))
    {
        "build:solution"
    } else if cmd.argv.iter().any(|a| a.ends_with("out.olean")) {
        "build:challenge"
    } else {
        match program {
            "qed-modcheck" => "check:modules",
            "a" => "kernel:module-a",
            "b" => "kernel:module-b",
            "c" => "kernel:export-c",
            "lake" => "compare:comparator",
            _ => "kernel",
        }
    }
}

/// How long each step takes, in [`HOLD`]s. The challenge's export is the slowest, so that a step
/// that waits for it is seen to wait.
fn holds(step: &str) -> u32 {
    match step {
        "export:challenge" => 6,
        "export:solution" | "kernel:export-c" | "compare:comparator" => 2,
        _ => 1,
    }
}

/// The theorem `name : ∀ (x : Prop), x → x := fun x h => h`: the challenge states it as `T`, the
/// solution proves it as `S`.
fn identity(name: &str) -> String {
    let decl = r#"{"thm":{"name":3,"levelParams":[],"type":4,"value":6,"all":[3]}}"#;
    format!(
        r#"{{"meta":{{"exporter":{{"name":"lean4export","version":"3.1.0"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"x","version":"4.33.1"}}}}}}
{{"in":1,"str":{{"pre":0,"str":"x"}}}}
{{"in":2,"str":{{"pre":0,"str":"h"}}}}
{{"in":3,"str":{{"pre":0,"str":"{name}"}}}}
{{"ie":0,"sort":0}}
{{"ie":1,"bvar":0}}
{{"ie":2,"bvar":1}}
{{"ie":3,"forallE":{{"name":2,"type":1,"body":2,"binderInfo":"default"}}}}
{{"ie":4,"forallE":{{"name":1,"type":0,"body":3,"binderInfo":"default"}}}}
{{"ie":5,"lam":{{"name":2,"type":1,"body":1,"binderInfo":"default"}}}}
{{"ie":6,"lam":{{"name":1,"type":0,"body":5,"binderInfo":"default"}}}}
{decl}
"#
    )
}

/// How each step ends: an exit code, or [`OUT_OF_MEMORY`].
pub(super) type Script = fn(&str) -> i32;

/// Ends a step as the Kubernetes executor reports a container the kernel killed for memory.
const OUT_OF_MEMORY: i32 = -9;

/// Ends a step as the Kubernetes executor reports one that exited 0 and whose outputs it could not
/// copy back: nothing the step wrote reaches the run's directory. Run da472352 on 13 Dec 2026, when
/// the object store answered 503.
const OUTPUTS_NOT_COLLECTED: i32 = -503;

/// Ends a step with exit 0 without the file it names after `-o`, as a file that ends its own
/// compiler early with `IO.Process.exit 0` does.
const EXITS_0_WITHOUT_OUTPUT: i32 = -1000;

/// Ends a step with exit 0 and a link where the file it names after `-o` belongs.
const LEAVES_A_LINK: i32 = -1001;

/// Ends a step with exit 0 and a FIFO where the file it names after `-o` belongs, as the Kubernetes
/// executor reports one: it lists the FIFO and never makes it.
const LEAVES_A_FIFO: i32 = -1002;

/// Why the Kubernetes executor could not copy back the outputs in run da472352.
const NOT_COLLECTED: &str = "Generic S3 error: \
     Error performing PUT https://staging.invalid/tmp/runs/r/qed-r-0004-out.plan in 62.5s, after \
     10 retries - Server returned non-2xx status code: 503 Service Unavailable";

/// Runs no process. Each command waits its [`holds`], writes the file a build names after `-o`,
/// writes the exports (real ones where `exports` says so), and ends as `script` says.
pub(super) struct Fake {
    pub(super) places: usize,
    pub(super) script: Script,
    pub(super) exports: bool,
    // When set, the capable kernel A runs out of memory in shared mode. Its standalone
    // second attempt has this exit status (or OUT_OF_MEMORY).
    pub(super) replay_fallback: Option<i32>,
    pub(super) commands: Mutex<Vec<Command>>,
}

#[async_trait]
impl Executor for Fake {
    async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        self.commands.lock().unwrap().push(cmd.clone());
        let step = step_of(&cmd);
        if cmd.prestage == Some(Prestage::PairExportReaders) {
            assert!(matches!(step, "kernel:export-c" | "compare:comparator"));
            let parent = cmd
                .ro
                .iter()
                .find(|p| p.ends_with("scratch") || p.ends_with("comparator"))
                .unwrap()
                .parent()
                .unwrap();
            assert!(
                parent.join("scratch/export-c.json").is_file(),
                "reader config not ready"
            );
            assert!(
                parent.join("comparator/comparator.json").is_file(),
                "comparator config not ready"
            );
        }
        tokio::time::sleep(HOLD * holds(step)).await;
        let code = match (step, self.replay_fallback) {
            ("kernel:module-a", Some(second)) => {
                if cmd.argv.first().is_some_and(|a| a == "/bin/sh") {
                    second
                } else {
                    OUT_OF_MEMORY
                }
            }
            _ => (self.script)(step),
        };
        let writes = code != OUTPUTS_NOT_COLLECTED;
        let output = cmd
            .argv
            .iter()
            .position(|a| a == "-o")
            .map(|i| PathBuf::from(&cmd.argv[i + 1]));
        if let Some(o) = &output
            && writes
        {
            match code {
                EXITS_0_WITHOUT_OUTPUT | LEAVES_A_FIFO => {}
                LEAVES_A_LINK => {
                    let target = o.with_file_name("elsewhere");
                    std::fs::write(&target, b"compiled")?;
                    std::os::unix::fs::symlink(&target, o)?;
                }
                _ => std::fs::write(o, b"compiled")?,
            }
        }
        if let Some(p) = &cmd.stdout_to
            && writes
        {
            let text = match (self.exports, step) {
                (true, "export:challenge") => identity("T"),
                (true, _) => identity("S"),
                (false, _) => "not an export\n".into(),
            };
            std::fs::write(p, text)?;
        }
        Ok(match code {
            OUT_OF_MEMORY => Outcome {
                signal: Some(9),
                out_of_memory: Some(2 << 30),
                ..Default::default()
            },
            OUTPUTS_NOT_COLLECTED => Outcome {
                exit_code: Some(0),
                sandbox_error: Some(NOT_COLLECTED.into()),
                copy_back_failed: true,
                ..Default::default()
            },
            EXITS_0_WITHOUT_OUTPUT | LEAVES_A_LINK => Outcome {
                exit_code: Some(0),
                ..Default::default()
            },
            LEAVES_A_FIFO => Outcome {
                exit_code: Some(0),
                special_files: output.into_iter().collect(),
                ..Default::default()
            },
            code => Outcome {
                exit_code: Some(code),
                ..Default::default()
            },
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
struct Times(
    Mutex<BTreeMap<String, (Instant, Option<Instant>)>>,
    Mutex<BTreeMap<String, usize>>,
);

#[async_trait]
impl Observer for Times {
    async fn step_started(&self, _idx: u32, name: &str, _kind: StepKind, _command: &[String]) {
        self.0
            .lock()
            .unwrap()
            .insert(name.into(), (Instant::now(), None));
        *self.1.lock().unwrap().entry(name.into()).or_default() += 1;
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

    fn before(&self, first: &str, then: &str) -> bool {
        self.span(first).1 <= self.span(then).0
    }
}

fn kernel(name: &str, input: KernelInput, arg: &str, counts: bool) -> KernelSpec {
    KernelSpec {
        name: name.into(),
        input,
        argv: vec![format!("{BIN}/{}", &name[name.len() - 1..]), arg.into()],
        shared_module_imports: false,
        from: "test".into(),
        version: "1".into(),
        counts,
        note: String::new(),
        toolchain_dir: None,
        standard_axioms_only: false,
        family: None,
        own: false,
        export_input: None,
    }
}

/// A module-replay profile: two counted module kernels, an advisory export kernel and an advisory
/// comparator, as v4.33.1 with a library has.
pub(super) fn environment(root: &Path) -> Environment {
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
        exporter: PathBuf::from(format!("{BIN}/qed-export")),
        module_check: Some(PathBuf::from(format!("{BIN}/qed-modcheck"))),
        module_check_parts: false,
        reference: root.join("reference.json"),
        kernel_profile: "test".into(),
        kernels: vec![
            kernel("module-a", KernelInput::Module, "{module}", true),
            kernel("module-b", KernelInput::Module, "{module}", true),
            kernel("export-c", KernelInput::Export, "{export}", false),
        ],
        comparator: Some(ComparatorSpec {
            lake: PathBuf::from(format!("{BIN}/lake")),
            toolchain_dir,
            from: "test".into(),
            counts: false,
            note: String::new(),
        }),
        images: Default::default(),
        step_timeout_secs: 60,
    }
}

pub(super) fn pair() -> PairSpec {
    PairSpec {
        source: "graph-test".into(),
        external_id: "pair".into(),
        origin: None,
        challenge: vec![SourceFile {
            module: "QedStatement".into(),
            path: "Statement.lean".into(),
            text: "theorem T : ∀ (x : Prop), x → x := fun _ h => h\n".into(),
        }],
        solution: SourceFile {
            module: SUBMISSION.into(),
            path: "Proof.lean".into(),
            text: "import QedStatement\ntheorem S : ∀ (x : Prop), x → x := fun _ h => h\n".into(),
        },
        target: "T".into(),
        target_module: "QedStatement".into(),
        candidates: vec!["S".into()],
        style: PairStyle::Statement,
        theorem_names: vec![],
    }
}

struct Run {
    attestation: Attestation,
    times: Times,
    commands: Vec<Command>,
}

impl Run {
    fn verdict(&self, step: &str) -> StepVerdict {
        self.step(step).verdict
    }

    fn step(&self, step: &str) -> &StepRecord {
        self.attestation
            .steps
            .iter()
            .find(|s| s.name == step)
            .unwrap_or_else(|| panic!("no step {step}"))
    }
}

/// A pair through the whole pipeline with [`Fake`], in a work directory of its own under `root`.
async fn run_in(root: &Path, places: usize, script: Script, exports: bool) -> Run {
    run_in_mode(root, places, script, exports, None, false).await
}

async fn run_in_mode(
    root: &Path,
    places: usize,
    script: Script,
    exports: bool,
    replay_fallback: Option<i32>,
    allow_shared_module_replay: bool,
) -> Run {
    run_with_options(
        root,
        places,
        script,
        exports,
        replay_fallback,
        allow_shared_module_replay,
        false,
        false,
        false,
        false,
        false,
    )
    .await
}

async fn run_with_comparator(
    root: &Path,
    places: usize,
    script: Script,
    exports: bool,
    counts: bool,
) -> Run {
    run_with_options(
        root, places, script, exports, None, false, counts, false, false, false, false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_with_options(
    root: &Path,
    places: usize,
    script: Script,
    exports: bool,
    replay_fallback: Option<i32>,
    allow_shared_module_replay: bool,
    counts: bool,
    replay_memory_canary: bool,
    stage_codec_canary: bool,
    comparator_derive_canary: bool,
    pair_readers_prestage_canary: bool,
) -> Run {
    let mut env = environment(root);
    env.comparator.as_mut().unwrap().counts = counts;
    if pair_readers_prestage_canary {
        env.kernels
            .iter_mut()
            .find(|k| k.name == "export-c")
            .unwrap()
            .argv
            .push("{config}".into());
    }
    if replay_fallback.is_some() {
        let kernel = env
            .kernels
            .iter_mut()
            .find(|k| k.name == "module-a")
            .unwrap();
        kernel.shared_module_imports = true;
        kernel.argv[1] = "{modules}".into();
    }
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: String::new(),
        export_sha256: String::new(),
        constants: Default::default(),
    };
    let executor = Fake {
        places,
        script,
        exports,
        replay_fallback,
        commands: Mutex::default(),
    };
    let blobs = LocalBlobStore::new(root.join("blobs"));
    let work = root.join(format!("work-{places}"));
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
        allow_shared_module_replay,
        replay_memory_canary,
        stage_codec_canary,
        comparator_derive_canary,
        warm_placement_canary: false,
        pair_readers_prestage_canary,
        library_replay: None,
        analyzer: &IN_PROCESS,
        modules: None,
    };
    let attestation = run_pair(&ctx, &pair()).await.unwrap().attestation;
    Run {
        attestation,
        times,
        commands: executor.commands.into_inner().unwrap(),
    }
}

async fn run(places: usize, script: Script, exports: bool) -> Run {
    let root = tempfile::tempdir().unwrap();
    run_in(root.path(), places, script, exports).await
}

/// The attestation without what differs from one run to the next of the same pair: times, logs
/// and resource use, and the seal over them.
pub(super) fn blanked(a: &Attestation) -> serde_json::Value {
    let mut v = serde_json::to_value(a).unwrap();
    v["attestation_sha256"] = json!("");
    v["run"]["started_at"] = json!("");
    v["run"]["finished_at"] = json!("");
    for s in v["steps"].as_array_mut().unwrap() {
        for key in [
            "started_at",
            "finished_at",
            "wall_ms",
            "cpu_ms",
            "peak_memory_bytes",
            "log",
        ] {
            s[key] = serde_json::Value::Null;
        }
    }
    v
}

pub(super) fn all_exit_0(_: &str) -> i32 {
    0
}

pub(super) fn rejects_the_proof(step: &str) -> i32 {
    i32::from(step == "build:solution")
}

pub(super) fn rejects_the_modules(step: &str) -> i32 {
    i32::from(step == "check:modules")
}

pub(super) fn faults_the_challenges_export(step: &str) -> i32 {
    if step == "export:challenge" { 2 } else { 0 }
}

pub(super) fn a_module_kernel_rejects(step: &str) -> i32 {
    i32::from(step == "kernel:module-a")
}

pub(super) fn the_export_kernel_runs_out_of_memory(step: &str) -> i32 {
    if step == "kernel:export-c" {
        OUT_OF_MEMORY
    } else {
        0
    }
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

/// If this fails, steps that do not read each other's outputs run one after another again, or a
/// step no longer waits for a step it reads from.
#[tokio::test]
async fn independent_steps_run_at_once_and_each_waits_for_its_inputs() {
    let r = run(8, all_exit_0, true).await;
    let a = &r.attestation;
    assert_eq!(a.claim.result, RunResult::Pass, "{}", a.claim.reason);
    let names: Vec<&str> = a.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ORDER);
    for (i, s) in a.steps.iter().enumerate() {
        assert_eq!(s.idx as usize, i, "{}", s.name);
        assert_ne!(s.verdict, StepVerdict::Skipped, "{}: {}", s.name, s.reason);
    }
    for (x, y) in [
        ("export:challenge", "build:solution"),
        ("check:modules", "export:solution"),
        ("kernel:module-a", "kernel:module-b"),
        ("kernel:module-a", "export:solution"),
        ("kernel:module-b", "export:solution"),
        ("kernel:export-c", "compare:comparator"),
        ("export:challenge", "kernel:module-a"),
    ] {
        assert!(r.times.overlap(x, y), "{x} and {y} ran one after another");
    }
    for (first, then) in [
        ("build:challenge:QedStatement", "export:challenge"),
        ("build:challenge:QedStatement", "build:solution"),
        ("build:solution", "check:modules"),
        ("build:solution", "export:solution"),
        ("check:modules", "kernel:module-a"),
        ("check:modules", "kernel:module-b"),
        ("export:challenge", "analyze"),
        ("export:solution", "analyze"),
        ("analyze", "kernel:export-c"),
        ("analyze", "compare:comparator"),
    ] {
        assert!(
            r.times.before(first, then),
            "{then} started before {first} ended"
        );
    }
}

#[tokio::test]
async fn shared_replay_resource_fault_runs_the_same_ordered_modules_again_at_one_step_index() {
    for places in [1, 8] {
        for (second, verdict) in [
            (0, StepVerdict::Ok),
            (1, StepVerdict::Rejected),
            (OUT_OF_MEMORY, StepVerdict::Fault),
        ] {
            let root = tempfile::tempdir().unwrap();
            let run = run_in_mode(root.path(), places, all_exit_0, true, Some(second), true).await;
            let step = run.step("kernel:module-a");
            assert_eq!(step.verdict, verdict);
            assert_eq!(step.outputs["module_replay_mode"], "shared");
            let evidence = &step.outputs["shared_module_fallback"];
            assert_eq!(evidence["first"]["out_of_memory_limit_bytes"], 2u64 << 30);
            assert!(evidence["second"].is_object());
            assert_eq!(run.step("kernel:module-b").verdict, StepVerdict::Ok);
            assert_eq!(run.times.1.lock().unwrap()["kernel:module-a"], 1);
            let commands: Vec<_> = run
                .commands
                .iter()
                .filter(|c| step_of(c) == "kernel:module-a")
                .collect();
            assert_eq!(commands.len(), 2);
            let (first, retry) = (commands[0], commands[1]);
            assert_eq!(first.argv[1..], ["QedStatement", SUBMISSION]);
            assert_eq!(retry.argv[0], "/bin/sh");
            assert_eq!(
                &retry.argv[4..],
                [
                    first.argv[0].as_str(),
                    "QedStatement",
                    first.argv[0].as_str(),
                    SUBMISSION
                ]
            );
            assert_eq!(first.ro, retry.ro);
            assert_eq!(first.env, retry.env);
            assert_eq!(first.memory, retry.memory);
            assert!(retry.timeout < first.timeout);
            assert_eq!(evidence["fallback_command"], json!(retry.argv));
            assert_eq!(
                run.attestation
                    .steps
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>(),
                ORDER
            );
            assert!(
                run.attestation
                    .steps
                    .iter()
                    .enumerate()
                    .all(|(i, s)| i as u32 == s.idx)
            );
            assert_eq!(
                run.attestation.claim.result == RunResult::Pass,
                verdict == StepVerdict::Ok
            );
        }
    }
}

#[tokio::test]
async fn a_capable_kernel_uses_per_module_replay_when_the_gate_is_off() {
    let root = tempfile::tempdir().unwrap();
    let run = run_in_mode(root.path(), 8, all_exit_0, true, Some(0), false).await;
    let step = run.step("kernel:module-a");
    assert_eq!(step.verdict, StepVerdict::Ok);
    assert_eq!(step.outputs["module_replay_mode"], "per-module");
    assert!(!step.outputs.contains_key("shared_module_fallback"));
    assert_eq!(run.attestation.claim.result, RunResult::Pass);
    let commands: Vec<_> = run
        .commands
        .iter()
        .filter(|c| step_of(c) == "kernel:module-a")
        .collect();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].argv[0], "/bin/sh");
    assert_eq!(commands[0].argv[5], "QedStatement");
    assert_eq!(commands[0].argv[7], SUBMISSION);
    assert!(commands[0].rw.is_empty());
}

#[tokio::test]
async fn with_one_place_the_steps_run_one_after_another() {
    let r = run(1, all_exit_0, true).await;
    assert_eq!(r.attestation.claim.result, RunResult::Pass);
    let ran: Vec<&StepRecord> = r
        .attestation
        .steps
        .iter()
        .filter(|s| s.sandbox != "trusted" && s.verdict == StepVerdict::Ok)
        .collect();
    assert_eq!(ran.len(), 9);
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

/// The whole attestation, but for times, logs and resource use, is the same however many steps
/// ran at once, in passing, failing and faulting runs.
#[tokio::test]
async fn the_attestation_does_not_depend_on_how_many_steps_run_at_once() {
    for (script, exports) in [
        (all_exit_0 as Script, true),
        (rejects_the_proof, true),
        (rejects_the_modules, true),
        (faults_the_challenges_export, true),
        (a_module_kernel_rejects, false),
        (the_export_kernel_runs_out_of_memory, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let one = run_in(root.path(), 1, script, exports).await;
        let many = run_in(root.path(), 8, script, exports).await;
        assert_eq!(
            blanked(&one.attestation),
            blanked(&many.attestation),
            "{:?}",
            many.attestation.claim
        );
    }
}

#[tokio::test]
async fn a_rejected_proof_skips_what_reads_it_and_not_the_challenges_export() {
    let r = run(8, rejects_the_proof, true).await;
    assert_eq!(r.attestation.claim.result, RunResult::Fail);
    assert_eq!(r.verdict("build:solution"), StepVerdict::Rejected);
    assert_eq!(r.verdict("export:challenge"), StepVerdict::Ok);
    for later in &ORDER[4..11] {
        assert_eq!(r.verdict(later), StepVerdict::Skipped, "{later}");
    }
}

#[tokio::test]
async fn a_rejected_module_check_skips_only_the_module_kernels() {
    let r = run(8, rejects_the_modules, true).await;
    assert_eq!(r.attestation.claim.result, RunResult::Fail);
    for (step, v) in [
        ("check:modules", StepVerdict::Rejected),
        ("export:solution", StepVerdict::Ok),
        ("analyze", StepVerdict::Ok),
        ("kernel:module-a", StepVerdict::Skipped),
        ("kernel:module-b", StepVerdict::Skipped),
        ("kernel:export-c", StepVerdict::Ok),
        ("compare:comparator", StepVerdict::Ok),
    ] {
        assert_eq!(r.verdict(step), v, "{step}: {}", r.step(step).reason);
    }
}

/// The analysis reads both exports: when the challenge's faults, it and what follows it are
/// skipped, while the solution's build and the module side run.
#[tokio::test]
async fn a_faulted_challenge_export_skips_the_analysis_and_what_follows_it() {
    let r = run(8, faults_the_challenges_export, true).await;
    assert_eq!(r.attestation.claim.result, RunResult::Fault);
    for (step, v) in [
        ("export:challenge", StepVerdict::Fault),
        ("build:solution", StepVerdict::Ok),
        ("check:modules", StepVerdict::Ok),
        ("export:solution", StepVerdict::Ok),
        ("kernel:module-a", StepVerdict::Ok),
        ("kernel:module-b", StepVerdict::Ok),
        ("analyze", StepVerdict::Skipped),
        ("kernel:export-c", StepVerdict::Skipped),
        ("compare:comparator", StepVerdict::Skipped),
    ] {
        assert_eq!(r.verdict(step), v, "{step}: {}", r.step(step).reason);
    }
}

/// ADR 0024, decision 3: a counted kernel on another branch that rejects makes a run fail whose
/// analysis faulted; when steps ran one after another, the fault would have skipped it.
#[tokio::test]
async fn a_rejection_on_another_branch_turns_a_fault_into_a_fail() {
    let r = run(8, a_module_kernel_rejects, false).await;
    assert_eq!(r.verdict("analyze"), StepVerdict::Fault);
    assert_eq!(r.verdict("kernel:module-a"), StepVerdict::Rejected);
    assert_eq!(r.verdict("kernel:module-b"), StepVerdict::Ok);
    assert_eq!(r.attestation.claim.result, RunResult::Fail);
    assert!(
        r.attestation.claim.reason.starts_with("kernel:module-a"),
        "{}",
        r.attestation.claim.reason
    );
}

/// A step the executor ended for its memory faults and says so, with the limit it had.
#[tokio::test]
async fn a_step_that_ran_out_of_memory_says_so() {
    let r = run(8, the_export_kernel_runs_out_of_memory, true).await;
    let k = r.step("kernel:export-c");
    assert_eq!(k.verdict, StepVerdict::Fault);
    assert_eq!(
        k.reason,
        "out of memory: the step used all of the 2048 MiB it may use"
    );
    assert_eq!(k.outputs["out_of_memory_limit_bytes"], json!(2u64 << 30));
    assert_eq!(
        r.attestation.claim.result,
        RunResult::Pass,
        "an advisory kernel decides nothing"
    );
}

fn loses_what_the_first_two_steps_wrote(step: &str) -> i32 {
    match step {
        "export:challenge" | "build:solution" => OUTPUTS_NOT_COLLECTED,
        _ => 0,
    }
}

/// Run da472352 on 13 Dec 2026: the object store answered 503 while the challenge's export and the
/// solution's build ran at once. Both exited 0, and the executor could not collect what either
/// wrote. The build was recorded as a rejection of the proof, because its module was not there,
/// and a correct proof failed. A step whose outputs were lost gave no verdict.
#[tokio::test]
async fn a_build_whose_outputs_were_not_collected_is_a_fault() {
    for places in [1, 8] {
        let r = run(places, loses_what_the_first_two_steps_wrote, true).await;
        let build = r.step("build:solution");
        assert_eq!(build.verdict, StepVerdict::Fault, "{}", build.reason);
        assert_eq!(
            build.reason,
            format!("the step ran, but its outputs could not be copied back: {NOT_COLLECTED}")
        );
        assert!(!build.outputs.contains_key("olean_sha256"));
        assert_eq!(r.verdict("export:challenge"), StepVerdict::Fault);
        assert!(
            r.attestation
                .steps
                .iter()
                .all(|s| s.verdict != StepVerdict::Rejected),
            "{:?}",
            r.attestation.claim
        );
        assert_eq!(r.attestation.claim.result, RunResult::Fault);
    }
}

fn loses_the_challenges_module(step: &str) -> i32 {
    if step == "build:challenge" {
        OUTPUTS_NOT_COLLECTED
    } else {
        0
    }
}

/// The challenge's build already faults when its module cannot be sealed; it gives the reason the
/// module is missing.
#[tokio::test]
async fn a_challenge_build_whose_outputs_were_not_collected_says_why() {
    let r = run(8, loses_the_challenges_module, true).await;
    let build = r.step("build:challenge:QedStatement");
    assert_eq!(build.verdict, StepVerdict::Fault);
    assert_eq!(
        build.reason,
        format!("the step ran, but its outputs could not be copied back: {NOT_COLLECTED}")
    );
    assert_eq!(r.attestation.claim.result, RunResult::Fault);
}

fn leaves_no_module(step: &str) -> i32 {
    if step == "build:solution" {
        EXITS_0_WITHOUT_OUTPUT
    } else {
        0
    }
}

/// A compiler that reports success and leaves no module said nothing about the proof. The file can
/// cause this itself (`n21_exits_0_early`); a fault is retried and never becomes a pass.
#[tokio::test]
async fn a_build_that_exits_0_without_its_module_is_a_fault() {
    let r = run(8, leaves_no_module, true).await;
    let build = r.step("build:solution");
    assert_eq!(build.verdict, StepVerdict::Fault, "{}", build.reason);
    assert!(
        build
            .reason
            .starts_with("the compiler reported success, but its module was not found"),
        "{}",
        build.reason
    );
    assert!(build.reason.ends_with("this is no verdict on the proof"));
    for later in &ORDER[4..11] {
        assert_eq!(r.verdict(later), StepVerdict::Skipped, "{later}");
    }
    assert_eq!(r.attestation.claim.result, RunResult::Fault);
}

fn leaves_a_link_for_its_module(step: &str) -> i32 {
    if step == "build:solution" {
        LEAVES_A_LINK
    } else {
        0
    }
}

fn leaves_a_fifo_for_its_module(step: &str) -> i32 {
    if step == "build:solution" {
        LEAVES_A_FIFO
    } else {
        0
    }
}

/// What the file's own code can leave where its module belongs stays its rejection, locally and as
/// the Kubernetes executor reports a FIFO it never made.
#[tokio::test]
async fn a_link_or_a_fifo_in_place_of_the_module_is_still_a_rejection() {
    for (script, word) in [
        (leaves_a_link_for_its_module as Script, "link"),
        (leaves_a_fifo_for_its_module, "not a regular file"),
    ] {
        let r = run(8, script, true).await;
        let build = r.step("build:solution");
        assert_eq!(build.verdict, StepVerdict::Rejected, "{}", build.reason);
        assert!(
            build
                .reason
                .starts_with("the compiled module cannot be used: ")
                && build.reason.contains(word),
            "{}",
            build.reason
        );
        assert_eq!(r.attestation.claim.result, RunResult::Fail);
    }
}

/// Only the selected counted capable module uses the tier. If its executor returns full-limit
/// OOM after the tier attempt, the singleton fallback clears the tier and memory hint.
#[tokio::test]
async fn replay_memory_canary_never_sizes_other_commands_or_the_singleton_fallback() {
    let root = tempfile::tempdir().unwrap();
    let r = run_with_options(
        root.path(),
        8,
        all_exit_0,
        true,
        Some(0),
        true,
        false,
        true,
        true,
        false,
        false,
    )
    .await;
    let module: Vec<_> = r
        .commands
        .iter()
        .filter(|c| step_of(c) == "kernel:module-a")
        .collect();
    assert_eq!(module.len(), 2);
    assert!(module[0].replay_memory_canary);
    assert_eq!(module[0].memory, Some(local::REPLAY_MEMORY_CANARY_BYTES));
    assert!(!module[1].replay_memory_canary);
    assert_eq!(module[1].memory, None);
    for c in &r.commands {
        assert!(
            c.stage_codec_canary,
            "every selected run command, including fallback, has the same codec"
        );
        if step_of(c) != "kernel:module-a" {
            assert!(!c.replay_memory_canary);
        }
    }
    assert_eq!(r.verdict("kernel:module-a"), StepVerdict::Ok);
}

/// Only the two initial, independent pair steps request shared file preparation.
#[tokio::test]
async fn pair_preparation_does_not_change_step_mounts() {
    let r = run(8, all_exit_0, true).await;
    for c in &r.commands {
        assert!(!c.stage_codec_canary);
        let step = step_of(c);
        assert_eq!(
            c.prestage,
            match step {
                "export:challenge" | "build:solution" => Some(local::Prestage::PairStart),
                _ => None,
            },
            "{step}",
        );
        if step == "export:challenge" {
            assert!(
                !c.ro
                    .iter()
                    .chain(&c.rw)
                    .any(|p| p.ends_with("in/solution") || p.ends_with("build/solution"))
            );
        }
        if step == "build:solution" {
            assert!(
                !c.ro
                    .iter()
                    .chain(&c.rw)
                    .any(|p| p.ends_with("exports/describe-challenge"))
            );
        }
    }
}

/// In module replay `check:modules` writes nothing, so the Kubernetes executor copies nothing back.
/// Only advisory export readers ask for less than the executor's default memory.
#[tokio::test]
async fn the_module_check_writes_nothing_and_only_advisory_readers_are_sized() {
    let root = tempfile::tempdir().unwrap();
    let r = run_in(root.path(), 8, all_exit_0, true).await;
    let of = |step: &str| {
        r.commands
            .iter()
            .find(|c| step_of(c) == step)
            .unwrap_or_else(|| panic!("no {step}"))
    };
    assert!(
        of("check:modules").rw.is_empty(),
        "{:?}",
        of("check:modules").rw
    );
    for step in ["check:modules", "build:solution", "kernel:module-a"] {
        assert_eq!(of(step).memory, None, "{step}");
    }
    assert!(of("kernel:export-c").memory.is_some());
    let cmp = of("compare:comparator");
    assert!(cmp.rw.is_empty() && cmp.scratch.len() == 1, "{cmp:?}");
    assert!(!r.step("compare:comparator").counts);
    let argument_path = |flag: &str| {
        let i = cmp.argv.iter().position(|a| a == flag).unwrap();
        PathBuf::from(&cmp.argv[i + 1])
    };
    let challenge = argument_path("--challenge-from-export");
    let solution = argument_path("--solution-from-export");
    let size = |p: &Path| std::fs::metadata(p).unwrap().len();
    assert_eq!(solution.file_name().unwrap(), "solution-as-target.ndjson");
    assert_ne!(
        size(&solution),
        size(&solution.with_file_name("solution.ndjson")),
        "the renamed export must exercise the actual comparator input size"
    );
    assert_eq!(
        cmp.memory,
        Some((512 << 20) + 8 * (size(&challenge) + size(&solution)))
    );

    // The v4.36 profile's counted comparator must still receive the full
    // executor limit, even when the exports have identical sizes.
    let required_root = tempfile::tempdir().unwrap();
    let required = run_with_comparator(required_root.path(), 8, all_exit_0, true, true).await;
    assert!(required.step("compare:comparator").counts);
    assert_eq!(required.attestation.claim.result, RunResult::Pass);
    let required_cmp = required
        .commands
        .iter()
        .find(|c| step_of(c) == "compare:comparator")
        .unwrap();
    assert_eq!(required_cmp.memory, None);
}

#[tokio::test]
async fn local_advisory_derivation_removes_only_the_duplicate_staged_export() {
    let baseline_root = tempfile::tempdir().unwrap();
    let baseline = run_in(baseline_root.path(), 8, all_exit_0, true).await;
    let selected_root = tempfile::tempdir().unwrap();
    let selected = run_with_options(
        selected_root.path(),
        8,
        all_exit_0,
        true,
        None,
        true,
        false,
        false,
        false,
        true,
        false,
    )
    .await;
    let compare = |r: &Run| {
        r.commands
            .iter()
            .find(|c| step_of(c) == "compare:comparator")
            .unwrap()
            .clone()
    };
    let direct = compare(&baseline);
    let wrapped = compare(&selected);
    assert_eq!(wrapped.argv[1], "comparator-derive");
    let separator = wrapped.argv.iter().position(|a| a == "--").unwrap();
    let normalize = |a: &str, root: &Path| {
        a.replace(&root.display().to_string(), "/root").replace(
            "comparator/tmp/solution-as-target.ndjson",
            "exports/solution-as-target.ndjson",
        )
    };
    assert_eq!(
        direct
            .argv
            .iter()
            .map(|a| normalize(a, baseline_root.path()))
            .collect::<Vec<_>>(),
        wrapped.argv[separator + 1..]
            .iter()
            .map(|a| normalize(a, selected_root.path()))
            .collect::<Vec<_>>()
    );
    assert!(wrapped.rw.is_empty() && !wrapped.network && wrapped.scratch.len() == 1);
    assert_eq!(
        direct
            .ro
            .iter()
            .map(|p| normalize(&p.display().to_string(), baseline_root.path()))
            .collect::<Vec<_>>(),
        wrapped
            .ro
            .iter()
            .map(|p| normalize(&p.display().to_string(), selected_root.path()))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        direct
            .scratch
            .iter()
            .map(|p| normalize(&p.display().to_string(), baseline_root.path()))
            .collect::<Vec<_>>(),
        wrapped
            .scratch
            .iter()
            .map(|p| normalize(&p.display().to_string(), selected_root.path()))
            .collect::<Vec<_>>()
    );
    assert_eq!(wrapped.memory, direct.memory);
    assert_eq!(wrapped.timeout, direct.timeout);
    let step = selected.step("compare:comparator");
    let legacy_step = baseline.step("compare:comparator");
    let original = selected
        .attestation
        .evidence
        .exports
        .iter()
        .find(|e| e.role == "solution")
        .unwrap();
    assert_eq!(
        step.outputs["original_solution_export_sha256"],
        json!(original.sha256)
    );
    assert_eq!(
        step.outputs["original_solution_export_bytes"],
        json!(original.bytes)
    );
    assert_eq!(
        step.outputs["solution_export_sha256"],
        legacy_step.outputs["solution_export_sha256"]
    );
    assert_eq!(
        step.outputs["solution_derivation"],
        json!("comparator-job/v1")
    );
    assert!(
        !selected_root
            .path()
            .join("work-8/exports/solution-as-target.ndjson")
            .exists()
    );
    assert_eq!(
        selected.attestation.claim.result,
        baseline.attestation.claim.result
    );
    assert_eq!(step.verdict, legacy_step.verdict);
    assert!(!step.counts);
    let fault_root = tempfile::tempdir().unwrap();
    let fault = run_with_options(
        fault_root.path(),
        8,
        |step| if step == "compare:comparator" { 70 } else { 0 },
        true,
        None,
        true,
        false,
        false,
        false,
        true,
        false,
    )
    .await;
    assert_eq!(fault.step("compare:comparator").verdict, StepVerdict::Fault);
    assert_eq!(
        fault.attestation.claim.result,
        baseline.attestation.claim.result
    );

    let counted_root = tempfile::tempdir().unwrap();
    let counted = run_with_options(
        counted_root.path(),
        8,
        all_exit_0,
        true,
        None,
        true,
        true,
        false,
        false,
        true,
        false,
    )
    .await;
    assert!(counted.step("compare:comparator").counts);
    let cmp = compare(&counted);
    assert_eq!(cmp.argv[0], format!("{BIN}/lake"));
    assert_eq!(cmp.memory, None);
    assert!(
        counted_root
            .path()
            .join("work-8/exports/solution-as-target.ndjson")
            .exists()
    );
}

#[tokio::test]
async fn advisory_pair_reader_batch_only_dispatches_after_both_configs_exist() {
    for (place, selected, counted, expected) in [
        (1, true, false, 2),
        (8, true, false, 2),
        (8, false, false, 0),
        (8, true, true, 0),
    ] {
        let root = tempfile::tempdir().unwrap();
        let r = run_with_options(
            root.path(),
            place,
            all_exit_0,
            true,
            None,
            true,
            counted,
            false,
            false,
            true,
            selected,
        )
        .await;
        assert_eq!(r.attestation.claim.result, RunResult::Pass);
        assert_eq!(
            r.commands
                .iter()
                .filter(|c| c.prestage == Some(Prestage::PairExportReaders))
                .count(),
            expected
        );
        for cmd in &r.commands {
            if cmd.prestage == Some(Prestage::PairExportReaders) {
                assert!(cmd.rw.is_empty() && cmd.stdout_to.is_none() && !cmd.network);
            }
        }
    }
    let root = tempfile::tempdir().unwrap();
    let skipped = run_with_options(
        root.path(),
        8,
        rejects_the_proof,
        true,
        None,
        true,
        false,
        false,
        false,
        true,
        true,
    )
    .await;
    assert!(
        !skipped
            .commands
            .iter()
            .any(|c| c.prestage == Some(Prestage::PairExportReaders))
    );
}

/// The kernels that read an export run at once, each at its place in the profile's order; an
/// advisory one asks for memory in proportion to the export, a counted one for the default.
#[tokio::test]
async fn kernels_run_at_once_in_their_places() {
    let root = tempfile::tempdir().unwrap();
    let mut env = environment(root.path());
    env.kernels = vec![
        kernel("x", KernelInput::Export, "{export}", true),
        kernel("y", KernelInput::Export, "{export}", true),
        kernel("z", KernelInput::Export, "{export}", false),
    ];
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: String::new(),
        export_sha256: String::new(),
        constants: Default::default(),
    };
    let executor = Fake {
        places: 8,
        script: all_exit_0,
        exports: true,
        replay_fallback: None,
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
        allow_shared_module_replay: false,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        library_replay: None,
        analyzer: &IN_PROCESS,
        modules: None,
    };
    let rec = Recorder::new(&ctx);
    let none = ComparisonExports::default();
    let args = |blocked| {
        kernels(
            &rec,
            &ctx,
            5,
            Kernels::All,
            blocked,
            Some(&export),
            &[],
            None,
            &none,
            "",
            &scratch,
            &[],
        )
    };
    let steps = args(false).await;
    let places: Vec<(u32, &str)> = steps.iter().map(|s| (s.idx, s.name.as_str())).collect();
    assert_eq!(places, [(5, "kernel:x"), (6, "kernel:y"), (7, "kernel:z")]);
    assert!(steps.iter().all(|s| s.verdict == StepVerdict::Ok));
    assert!(times.overlap("kernel:x", "kernel:y") && times.overlap("kernel:y", "kernel:z"));
    let bytes = super::tests::EXPORT.len() as u64;
    let asked: Vec<Option<u64>> = executor
        .commands
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.memory)
        .collect();
    assert_eq!(asked, [None, None, Some((512 << 20) + 8 * bytes)]);
    // Blocked kernels are skipped at their places, and none runs.
    let ran = executor.commands.lock().unwrap().len();
    let skipped = args(true).await;
    assert!(skipped.iter().all(|s| s.verdict == StepVerdict::Skipped));
    assert_eq!(executor.commands.lock().unwrap().len(), ran);
}

/// A verdict of `S` for `T`, as the analysis would give it, with the universe parameters `own`
/// read as `read_as` when they differ.
fn verdict(own: &[&str], read_as: &[&str]) -> PairVerdict {
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    PairVerdict {
        theorem: "S".into(),
        polarity: "proof".into(),
        axioms: vec![],
        type_sha256: "aa".into(),
        statement_sha256: "bb".into(),
        target_statement_sha256: "bb".into(),
        comparator_applicable: true,
        universe_renaming: (own != read_as).then(|| analysis::UniverseRenaming {
            own: names(own),
            read_as: names(read_as),
        }),
    }
}

/// The analyze step records a renaming of universe parameters only when there is one, so the
/// record of every other run stays as it was (ADR 0049).
#[test]
fn the_analysis_records_a_universe_renaming_only_when_there_is_one() {
    let (mut out, mut log) = (BTreeMap::new(), Vec::new());
    record_pair_verdict(&verdict(&["u"], &["u"]), "T", &mut out, &mut log);
    assert_eq!(
        String::from_utf8(log).unwrap(),
        "S is a proof of T\ntype_sha256 aa\nstatement_sha256 bb\naxioms []\n"
    );
    assert_eq!(
        out.keys().collect::<Vec<_>>(),
        ["statement_sha256", "type_sha256"]
    );
    let (mut out, mut log) = (BTreeMap::new(), Vec::new());
    record_pair_verdict(&verdict(&["u_1"], &["u"]), "T", &mut out, &mut log);
    assert_eq!(
        String::from_utf8(log).unwrap(),
        "S is a proof of T\nuniverse parameters [\"u_1\"] read as the target's [\"u\"]\ntype_sha256 aa\nstatement_sha256 bb\naxioms []\n"
    );
    assert_eq!(
        out["universe_parameters"],
        json!({"own": ["u_1"], "read_as": ["u"]})
    );
}

/// `S.{u_1} : Sort u_1 → Sort u_1`.
fn polymorphic_solution() -> String {
    r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.33.1"}}}
{"in":1,"str":{"pre":0,"str":"x"}}
{"in":2,"str":{"pre":0,"str":"u_1"}}
{"in":3,"str":{"pre":0,"str":"S"}}
{"il":1,"param":2}
{"ie":0,"sort":1}
{"ie":1,"forallE":{"name":1,"type":0,"body":0,"binderInfo":"default"}}
{"thm":{"name":3,"levelParams":[2],"type":1,"value":0,"all":[3]}}
"#
    .into()
}

/// [`comparator_command`] for [`pair`] with `verdict` and the solution export `solution`, under a
/// comparator that counts or not.
fn compare_step(root: &Path, counts: bool, verdict: &PairVerdict, solution: &str) -> CompareStep {
    let mut env = environment(root);
    env.comparator.as_mut().unwrap().counts = counts;
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: String::new(),
        export_sha256: String::new(),
        constants: Default::default(),
    };
    let executor = Fake {
        places: 1,
        script: all_exit_0,
        exports: true,
        replay_fallback: None,
        commands: Mutex::default(),
    };
    let blobs = LocalBlobStore::new(root.join("blobs"));
    let times = Times::default();
    let work = root.join("work");
    std::fs::create_dir_all(work.join("exports")).unwrap();
    let (ch, sol) = (
        work.join("exports/challenge.ndjson"),
        work.join("exports/solution.ndjson"),
    );
    std::fs::write(&ch, identity("T")).unwrap();
    std::fs::write(&sol, solution).unwrap();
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
        allow_shared_module_replay: false,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        library_replay: None,
        analyzer: &IN_PROCESS,
        modules: None,
    };
    comparator_command(&ctx, &pair(), false, Some(verdict), &ch, &sol, &[]).unwrap()
}

/// The solution's export with the name `T`, and `T.helper` declared under it, as Lean adds
/// `T.match_1` for a `match` in the target; with `declared`, `T` itself is declared too.
fn under_the_target(declared: bool) -> String {
    let mut text = identity("S")
        + "{\"in\":4,\"str\":{\"pre\":0,\"str\":\"T\"}}\n{\"in\":5,\"str\":{\"pre\":4,\"str\":\"helper\"}}\n{\"axiom\":{\"name\":5,\"levelParams\":[],\"type\":0,\"isUnsafe\":false}}\n";
    if declared {
        text += "{\"axiom\":{\"name\":4,\"levelParams\":[],\"type\":0,\"isUnsafe\":false}}\n";
    }
    text
}

/// A submission cannot switch off a comparator that counts. A copy for it that cannot be made
/// (here because the solution's export already declares `T`, or because the copy cannot take the
/// target's universe parameters) is a fault where it counts, and is not applicable only where it
/// is advisory.
#[test]
fn a_counted_comparator_whose_copy_cannot_be_made_faults() {
    for (solution, v, why) in [
        (
            under_the_target(true),
            verdict(&[], &[]),
            "already declares T",
        ),
        (
            identity("S"),
            verdict(&["u_1"], &["u"]),
            "universe parameters",
        ),
    ] {
        for counts in [false, true] {
            let root = tempfile::tempdir().unwrap();
            match (counts, compare_step(root.path(), counts, &v, &solution)) {
                (true, CompareStep::Fault(m)) => assert!(m.contains(why), "{m}"),
                (false, CompareStep::Unrun(m)) => {
                    assert!(m.starts_with("not applicable") && m.contains(why), "{m}")
                }
                (_, CompareStep::Run(..)) => panic!("{why}, counts {counts}: ran"),
                (_, CompareStep::Unrun(m) | CompareStep::Fault(m)) => {
                    panic!("{why}, counts {counts}: {m}")
                }
            }
        }
    }
}

/// A name under the target, such as `T.match_1` for a `match` in the target's statement, does not
/// stop the copy: the comparator runs, whether it counts or not.
#[test]
fn a_name_under_the_target_does_not_stop_the_comparator() {
    for counts in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let step = compare_step(
            root.path(),
            counts,
            &verdict(&[], &[]),
            &under_the_target(false),
        );
        match step {
            CompareStep::Run(..) => {}
            CompareStep::Unrun(m) | CompareStep::Fault(m) => panic!("counts {counts}: {m}"),
        }
    }
}

/// The comparator step records the universe renaming its copy was made with (ADR 0049), whether
/// it counts or not, and nothing more when there is none.
#[test]
fn the_comparator_records_the_universe_renaming_of_its_copy() {
    for counts in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let renamed = compare_step(
            root.path(),
            counts,
            &verdict(&["u_1"], &["u"]),
            &polymorphic_solution(),
        );
        let CompareStep::Run(_, outputs) = renamed else {
            panic!("the copy was not made")
        };
        assert_eq!(
            outputs["universe_parameters"],
            json!({"own": ["u_1"], "read_as": ["u"]})
        );
        let copy =
            std::fs::read_to_string(root.path().join("work/exports/solution-as-target.ndjson"))
                .unwrap();
        assert!(copy.contains(r#""str":"u""#), "{copy}");
        let root = tempfile::tempdir().unwrap();
        let plain = compare_step(root.path(), counts, &verdict(&[], &[]), &identity("S"));
        let CompareStep::Run(_, outputs) = plain else {
            panic!("the copy was not made")
        };
        assert!(!outputs.contains_key("universe_parameters"));
    }
}
