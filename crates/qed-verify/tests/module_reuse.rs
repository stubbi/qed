//! Reusing compiled challenge modules (ADR 0023), through the real pipeline on a fake toolchain.
//!
//! Shell scripts stand in for `lean`, `qed-export`, `qed-modcheck` and two counted module
//! kernels, so these tests run without Lean. The fake `lean` writes a module that holds its source;
//! the fake exporter states the statement the compiled module holds, read from that module, never
//! from the source; each kernel logs the SHA-256 of the module file it replayed. Everything else is
//! QED's own code: the steps, the sealing, the analysis of the exports and the verdict.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use qed_core::attestation::Attestation;
use qed_core::blob::{BlobStore, LocalBlobStore};
use qed_core::module::{self, REUSE_REFUSED, REUSED_FROM, REUSED_VERIFICATION, UNSEALED_PARTS};
use qed_core::run::{RunResult, StepRecord, StepVerdict};
use qed_verify::env::{Environment, KernelInput, KernelSpec, Reference};
use qed_verify::local::{Command, Outcome, Sandbox};
use qed_verify::pipeline::{self, Context, Executor, LocalExecutor, NoObserver, RunOutput};
use qed_verify::reuse::{self, ModuleRegistry, ReusableModule};
use qed_verify::spec::{PairSpec, PairStyle, SUBMISSION, SourceFile};

const META: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"fake","version":"4.33.1"}}}"#;

/// The challenge's target, `QED.Statement.main`, stated as an axiom: A is `∀ p : Prop, p → p`,
/// B is `∀ p : Prop, p → p → p`.
fn challenge_export(b: bool) -> String {
    let names = r#"{"in":1,"str":{"pre":0,"str":"QED"}}
{"in":2,"str":{"pre":1,"str":"Statement"}}
{"in":3,"str":{"pre":2,"str":"main"}}
{"in":4,"str":{"pre":0,"str":"p"}}
{"in":5,"str":{"pre":0,"str":"h"}}"#;
    let body = if b {
        r#"{"ie":0,"sort":0}
{"ie":1,"bvar":0}
{"ie":2,"bvar":1}
{"ie":3,"bvar":2}
{"ie":4,"forallE":{"name":5,"type":2,"body":3,"binderInfo":"default"}}
{"ie":5,"forallE":{"name":5,"type":1,"body":4,"binderInfo":"default"}}
{"ie":6,"forallE":{"name":4,"type":0,"body":5,"binderInfo":"default"}}
{"axiom":{"name":3,"levelParams":[],"type":6,"isUnsafe":false}}"#
    } else {
        r#"{"ie":0,"sort":0}
{"ie":1,"bvar":0}
{"ie":2,"bvar":1}
{"ie":3,"forallE":{"name":5,"type":1,"body":2,"binderInfo":"default"}}
{"ie":4,"forallE":{"name":4,"type":0,"body":3,"binderInfo":"default"}}
{"axiom":{"name":3,"levelParams":[],"type":4,"isUnsafe":false}}"#
    };
    format!("{META}\n{names}\n{body}\n")
}

/// The solution's theorem `QED.solution`, a proof of A or of B.
fn solution_export(b: bool) -> String {
    let names = r#"{"in":1,"str":{"pre":0,"str":"QED"}}
{"in":2,"str":{"pre":1,"str":"solution"}}
{"in":3,"str":{"pre":0,"str":"p"}}
{"in":4,"str":{"pre":0,"str":"h"}}"#;
    let body = if b {
        r#"{"ie":0,"sort":0}
{"ie":1,"bvar":0}
{"ie":2,"bvar":1}
{"ie":3,"bvar":2}
{"ie":4,"forallE":{"name":4,"type":2,"body":3,"binderInfo":"default"}}
{"ie":5,"forallE":{"name":4,"type":1,"body":4,"binderInfo":"default"}}
{"ie":6,"forallE":{"name":3,"type":0,"body":5,"binderInfo":"default"}}
{"ie":7,"lam":{"name":4,"type":2,"body":1,"binderInfo":"default"}}
{"ie":8,"lam":{"name":4,"type":1,"body":7,"binderInfo":"default"}}
{"ie":9,"lam":{"name":3,"type":0,"body":8,"binderInfo":"default"}}
{"thm":{"name":2,"levelParams":[],"type":6,"value":9,"all":[2]}}"#
    } else {
        r#"{"ie":0,"sort":0}
{"ie":1,"bvar":0}
{"ie":2,"bvar":1}
{"ie":3,"forallE":{"name":4,"type":1,"body":2,"binderInfo":"default"}}
{"ie":4,"forallE":{"name":3,"type":0,"body":3,"binderInfo":"default"}}
{"ie":5,"lam":{"name":4,"type":1,"body":1,"binderInfo":"default"}}
{"ie":6,"lam":{"name":3,"type":0,"body":5,"binderInfo":"default"}}
{"thm":{"name":2,"levelParams":[],"type":4,"value":6,"all":[2]}}"#
    };
    format!("{META}\n{names}\n{body}\n")
}

/// Find a module's compiled file on `LEAN_PATH`, as Lean does: the first directory that has it.
const FIND: &str = r#"find_olean() {
  rel=$(printf '%s' "$1" | tr . /).olean
  old=$IFS; IFS=:
  for d in $LEAN_PATH; do
    if [ -f "$d/$rel" ]; then IFS=$old; printf '%s\n' "$d/$rel"; return 0; fi
  done
  IFS=$old; return 1
}"#;

struct Toolchain {
    _dir: tempfile::TempDir,
    root: PathBuf,
    env: Environment,
    reference: Reference,
}

impl Toolchain {
    fn new() -> Toolchain {
        let dir = tempfile::Builder::new()
            .prefix("qed-reuse-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let root = dir.path().to_path_buf();
        let tc = root.join("tc");
        std::fs::create_dir_all(tc.join("bin")).unwrap();
        std::fs::create_dir_all(tc.join("lib/lean")).unwrap();
        std::fs::create_dir_all(root.join("tools")).unwrap();
        for (b, file) in [(false, "a"), (true, "b")] {
            std::fs::write(root.join(format!("ch_{file}.ndjson")), challenge_export(b)).unwrap();
            std::fs::write(root.join(format!("sol_{file}.ndjson")), solution_export(b)).unwrap();
        }
        let log = root.join("calls.log");
        let r = root.display();
        let script = |path: PathBuf, body: String| {
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
        };
        // lean -R <root> -o <out> <src>: the module holds its source, and, as `include_str` or
        // `IO.FS.readFile` in an `elab` could, any `QedExtra.lean` beside it. A source that asks
        // for the module system gets a second part.
        script(
            tc.join("bin/lean"),
            format!(
                "echo \"lean $5\" >> {log}\n\
                 if grep -q 'does not compile' \"$5\"; then exit 1; fi\n\
                 {{ echo compiled; cat \"$5\"; cat \"$(dirname \"$5\")/QedExtra.lean\" 2>/dev/null; }} > \"$4\"\n\
                 if grep -q 'module system' \"$5\"; then echo part > \"$4.server\"; fi",
                log = log.display()
            ),
        );
        script(
            root.join("tools/qed-export"),
            format!(
                r#"{FIND}
while [ "$#" -gt 0 ]; do
  case "$1" in
    --describe-out) describe="$2"; shift 2 ;;
    --also) shift 2 ;;
    *) last="$1"; shift ;;
  esac
done
: > "$describe"
if [ "$last" = QedSubmission ]; then
  f=$(find_olean QedSubmission) || exit 1
  if grep -q "proves: B" "$f"; then cat {r}/sol_b.ndjson; else cat {r}/sol_a.ndjson; fi
else
  f=$(find_olean QedStatement) || exit 1
  if grep -q "statement: B" "$f"; then cat {r}/ch_b.ndjson; else cat {r}/ch_a.ndjson; fi
fi"#
            ),
        );
        script(
            root.join("tools/qed-modcheck"),
            format!("echo \"modcheck $*\" >> {}", log.display()),
        );
        for k in ["kernel-a", "kernel-b"] {
            script(
                root.join("tools").join(k),
                format!(
                    "{FIND}\nf=$(find_olean \"$1\") || {{ echo \"Could not find any oleans for: $1\"; exit 1; }}\necho \"{k} $1 $(sha256sum < \"$f\" | cut -d' ' -f1)\" >> {}",
                    log.display()
                ),
            );
        }
        let kernel = |name: &str, own: bool| KernelSpec {
            name: name.into(),
            input: KernelInput::Module,
            argv: vec![
                root.join("tools").join(name).display().to_string(),
                "{module}".into(),
            ],
            shared_module_imports: false,
            from: "fake".into(),
            version: "1".into(),
            counts: true,
            note: String::new(),
            toolchain_dir: None,
            standard_axioms_only: false,
            family: Some(name.into()),
            own,
            export_input: None,
        };
        let env = Environment {
            id: "v4.33.1-fake".into(),
            toolchain: "leanprover/lean4:v4.33.1".into(),
            toolchain_dir: tc,
            lean_path: vec![],
            read_only: vec![],
            packages: BTreeMap::new(),
            packages_dir: None,
            roots: vec![],
            exporter: root.join("tools/qed-export"),
            module_check: Some(root.join("tools/qed-modcheck")),
            module_check_parts: false,
            reference: root.join("reference.json"),
            kernel_profile: "fake-module-replay".into(),
            kernels: vec![kernel("kernel-a", true), kernel("kernel-b", false)],
            comparator: None,
            images: BTreeMap::new(),
            step_timeout_secs: 60,
        };
        let reference = Reference {
            toolchain: env.toolchain.clone(),
            lean_githash: "fake".into(),
            export_sha256: String::new(),
            constants: BTreeMap::new(),
        };
        Toolchain {
            _dir: dir,
            root,
            env,
            reference,
        }
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    fn forget_calls(&self) {
        let _ = std::fs::remove_file(self.root.join("calls.log"));
    }

    /// A run's fresh work directory, kept until the test ends.
    fn work(&self) -> PathBuf {
        let w = tempfile::Builder::new()
            .prefix("run-")
            .tempdir_in(&self.root)
            .unwrap()
            .keep();
        std::fs::set_permissions(&w, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        w
    }

    async fn run(
        &self,
        spec: &PairSpec,
        blobs: &dyn BlobStore,
        modules: Option<&dyn ModuleRegistry>,
    ) -> (RunOutput, PathBuf) {
        let executor = Recording::default();
        self.run_with(&executor, spec, blobs, modules).await
    }

    async fn run_with(
        &self,
        executor: &dyn Executor,
        spec: &PairSpec,
        blobs: &dyn BlobStore,
        modules: Option<&dyn ModuleRegistry>,
    ) -> (RunOutput, PathBuf) {
        let work = self.work();
        let ctx = Context {
            env: &self.env,
            reference: &self.reference,
            reference_sha256: "fake".into(),
            executor,
            blobs,
            observer: &NoObserver,
            work: work.clone(),
            run_id: "reuse-test".into(),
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
            analyzer: &pipeline::IN_PROCESS,
            modules,
        };
        let out = pipeline::run_pair(&ctx, spec).await.unwrap();
        assert!(out.attestation.check_seal());
        (out, work)
    }
}

/// The local executor, keeping every command it ran.
struct Recording {
    inner: LocalExecutor,
    commands: Mutex<Vec<Command>>,
}

impl Default for Recording {
    fn default() -> Recording {
        Recording {
            inner: LocalExecutor::new(Sandbox::None),
            commands: Mutex::default(),
        }
    }
}

#[async_trait::async_trait]
impl Executor for Recording {
    async fn run(
        &self,
        cmd: Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<Outcome> {
        self.commands.lock().unwrap().push(cmd.clone());
        self.inner.run(cmd, log).await
    }
    /// Recorded like the Kubernetes executor's steps, which are the only builds QED records.
    /// The scripts run unsandboxed: these tests check what QED does with what a step wrote.
    fn sandbox(&self) -> String {
        "job:fake".into()
    }
    fn image(&self) -> String {
        self.inner.image()
    }
    fn host(&self) -> String {
        self.inner.host()
    }
    fn steps_at_once(&self) -> usize {
        self.inner.steps_at_once()
    }
}

/// A pair: a definitions module, the statement module that imports it and states A or B, and a
/// solution that proves A or B.
fn pair(defs: &str, statement_b: bool, proves_b: bool) -> PairSpec {
    let file = |module: &str, text: String| SourceFile {
        module: module.into(),
        path: format!("{module}.lean"),
        text,
    };
    let letter = |b: bool| if b { "B" } else { "A" };
    PairSpec {
        source: "reuse-test".into(),
        external_id: "pair".into(),
        origin: None,
        challenge: vec![
            file("QedDefs", format!("-- definitions {defs}\n")),
            file(
                "QedStatement",
                format!(
                    "import QedDefs\n-- statement: {}\naxiom QED.Statement.main : True\n",
                    letter(statement_b)
                ),
            ),
        ],
        solution: file(
            SUBMISSION,
            format!(
                "import QedStatement\n-- proves: {}\ntheorem QED.solution : True := trivial\n",
                letter(proves_b)
            ),
        ),
        target: "QED.Statement.main".into(),
        target_module: "QedStatement".into(),
        candidates: vec!["QED.solution".into()],
        style: PairStyle::Statement,
        theorem_names: vec![],
    }
}

/// Store every module of `a` that QED may record, as the worker does after a run.
async fn store_built(blobs: &dyn BlobStore, work: &Path, a: &Attestation) -> Vec<reuse::Stored> {
    let mut out = Vec::new();
    for built in reuse::recordable_files(work, a) {
        out.extend(reuse::store(blobs, built, reuse::STORE_TIMEOUT).await);
    }
    out
}

/// The registry as the worker keeps it, in memory: what [`store_built`] stored, keyed.
#[derive(Default)]
struct Registry {
    records: Mutex<HashMap<String, ReusableModule>>,
    asked: Mutex<Vec<String>>,
    /// A read timeout other than the default.
    read_timeout: Option<Duration>,
}

impl Registry {
    async fn record(
        &self,
        blobs: &dyn BlobStore,
        work: &Path,
        a: &Attestation,
        verification: &str,
    ) {
        for s in store_built(blobs, work, a).await {
            self.records.lock().unwrap().insert(
                s.module.key.clone(),
                ReusableModule {
                    compiled_sha256: s.module.compiled_sha256.clone(),
                    compiled_bytes: s.bytes,
                    verification_id: verification.into(),
                    attestation: a.clone(),
                },
            );
        }
    }

    fn put(&self, key: &str, m: ReusableModule) {
        self.records.lock().unwrap().insert(key.into(), m);
    }

    fn len(&self) -> usize {
        self.records.lock().unwrap().len()
    }
}

#[async_trait::async_trait]
impl ModuleRegistry for Registry {
    async fn find(&self, key: &str) -> Option<ReusableModule> {
        self.asked.lock().unwrap().push(key.into());
        self.records.lock().unwrap().get(key).cloned()
    }

    fn read_timeout(&self) -> Duration {
        self.read_timeout.unwrap_or(reuse::READ_TIMEOUT)
    }
}

/// A blob store that waits `delay` before it streams an object or stores a file: the calls that
/// move compiled modules.
struct Slow {
    inner: LocalBlobStore,
    delay: Duration,
}

#[async_trait::async_trait]
impl BlobStore for Slow {
    async fn put(&self, bytes: Vec<u8>) -> anyhow::Result<String> {
        self.inner.put(bytes).await
    }
    async fn get(&self, sha256: &str) -> anyhow::Result<Vec<u8>> {
        self.inner.get(sha256).await
    }
    async fn exists(&self, sha256: &str) -> anyhow::Result<bool> {
        self.inner.exists(sha256).await
    }
    async fn stream(&self, sha256: &str) -> anyhow::Result<qed_core::blob::BlobStream> {
        tokio::time::sleep(self.delay).await;
        self.inner.stream(sha256).await
    }
    async fn put_file(&self, path: &Path) -> anyhow::Result<String> {
        tokio::time::sleep(self.delay).await;
        self.inner.put_file(path).await
    }
}

fn step<'a>(a: &'a Attestation, name: &str) -> &'a StepRecord {
    a.steps
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no step {name}"))
}

fn out<'a>(s: &'a StepRecord, key: &str) -> Option<&'a str> {
    s.outputs.get(key).and_then(|v| v.as_str())
}

fn builds_of(calls: &[String], module_file: &str) -> usize {
    calls
        .iter()
        .filter(|c| c.starts_with("lean ") && c.ends_with(module_file))
        .count()
}

fn statement_sha256(o: &RunOutput) -> String {
    o.pair
        .as_ref()
        .map(|p| p.statement_sha256.clone())
        .expect("a pair verdict")
}

/// A second run of the same pair reuses both statement modules the first run built, runs no
/// build for them, and still exports them and replays them in both counted kernels.
#[tokio::test]
async fn a_second_run_reuses_the_first_runs_modules_and_the_kernels_replay_them() {
    reuse_and_replay(1).await;
}

#[tokio::test]
async fn parallel_steps_replay_the_same_reused_modules() {
    reuse_and_replay(4).await;
}

async fn reuse_and_replay(places: usize) {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let registry = Registry::default();
    let spec = pair("one", false, false);

    let (first, work) = t.run(&spec, &blobs, Some(&registry)).await;
    let a1 = &first.attestation;
    assert_eq!(a1.claim.result, RunResult::Pass, "{}", a1.claim.reason);
    assert_eq!(
        registry.asked.lock().unwrap().len(),
        2,
        "one lookup per module"
    );
    for m in ["QedDefs", "QedStatement"] {
        let s = step(a1, &format!("build:challenge:{m}"));
        assert_eq!(s.sandbox, "job:fake", "{m} was built in this run");
        assert!(out(s, REUSED_FROM).is_none());
        assert!(module::is_sha256(out(s, module::MODULE_KEY).unwrap()));
    }
    let built = module::recordable(a1);
    assert_eq!(built.len(), 2);
    assert_eq!(
        built[1].inputs.imports,
        vec![built[0].compiled_sha256.clone()],
        "the statement module's key names the definitions module it was compiled against"
    );
    assert_eq!(
        out(step(a1, "build:challenge:QedStatement"), module::MODULE_KEY),
        Some(built[1].key.as_str()),
        "the key the run recorded is the one anyone recomputes from the attestation"
    );
    registry.record(&blobs, &work, a1, "v1").await;
    assert_eq!(registry.len(), 2);

    t.forget_calls();
    let mut executor = Recording::default();
    executor.inner.steps_at_once = places;
    let (second, _) = t.run_with(&executor, &spec, &blobs, Some(&registry)).await;
    let a2 = &second.attestation;
    assert_eq!(
        a2.steps
            .iter()
            .map(|s| (s.idx, &s.name))
            .collect::<Vec<_>>(),
        a1.steps
            .iter()
            .map(|s| (s.idx, &s.name))
            .collect::<Vec<_>>(),
        "reuse keeps the step indices of the original run"
    );
    assert_eq!(a2.claim.result, RunResult::Pass, "{}", a2.claim.reason);
    let calls = t.calls();
    assert_eq!(builds_of(&calls, "QedDefs.lean"), 0, "{calls:#?}");
    assert_eq!(builds_of(&calls, "QedStatement.lean"), 0, "{calls:#?}");
    assert_eq!(builds_of(&calls, "QedSubmission.lean"), 1, "{calls:#?}");
    for (i, m) in ["QedDefs", "QedStatement"].iter().enumerate() {
        let s = step(a2, &format!("build:challenge:{m}"));
        assert_eq!(s.verdict, StepVerdict::Ok);
        assert!(s.counts);
        assert_eq!(s.sandbox, "trusted", "no pod or process compiled {m}");
        assert_eq!(s.command, ["qed-verify", "reuse", built[i].key.as_str()]);
        assert_eq!(out(s, REUSED_FROM), Some(a1.attestation_sha256.as_str()));
        assert_eq!(out(s, REUSED_VERIFICATION), Some("v1"));
        assert_eq!(
            out(s, "olean_sha256"),
            Some(built[i].compiled_sha256.as_str())
        );
        // Both counted kernels replayed the reused module, the very bytes the record names.
        for k in ["kernel-a", "kernel-b"] {
            let line = format!("{k} {m} {}", built[i].compiled_sha256);
            assert!(calls.contains(&line), "{line} not in {calls:#?}");
        }
    }
    for s in [
        "export:challenge",
        "check:modules",
        "export:solution",
        "analyze",
    ] {
        assert_eq!(step(a2, s).verdict, StepVerdict::Ok, "{s} ran");
    }
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("modcheck") && c.contains("QedStatement")),
        "{calls:#?}"
    );
    assert_eq!(
        statement_sha256(&second),
        statement_sha256(&first),
        "the statement comes from this run's own export"
    );
    assert!(
        module::recordable(a2).is_empty(),
        "a reused module is not recorded again"
    );
    assert_eq!(
        module::challenge_modules(a2)
            .iter()
            .map(|m| m.key.clone())
            .collect::<Vec<_>>(),
        built.iter().map(|m| m.key.clone()).collect::<Vec<_>>(),
        "a reusing run's keys are the keys of what it reused"
    );
}

/// The log of a reused build describes later checks as conditional, since a solution that
/// fails to compile stops the module kernels.
#[tokio::test]
async fn a_reused_build_does_not_claim_that_skipped_checks_ran() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let registry = Registry::default();
    let (first, work) = t.run(&pair("one", false, false), &blobs, None).await;
    registry
        .record(&blobs, &work, &first.attestation, "v1")
        .await;
    let mut spec = pair("one", false, false);
    spec.solution.text.push_str("-- does not compile\n");
    let (failed, _) = t.run(&spec, &blobs, Some(&registry)).await;
    let a = &failed.attestation;
    assert_eq!(a.claim.result, RunResult::Fail);
    assert_eq!(step(a, "build:solution").verdict, StepVerdict::Rejected);
    assert_eq!(step(a, "kernel:kernel-a").verdict, StepVerdict::Skipped);
    let s = step(a, "build:challenge:QedStatement");
    assert_eq!(s.sandbox, "trusted");
    let log = blobs.get(&s.log.as_ref().unwrap().sha256).await.unwrap();
    let log = String::from_utf8(log).unwrap();
    assert!(
        log.contains("Later checks use the reused module if they run."),
        "{log}"
    );
}

/// A statement mismatch rejects the pair but does not skip the independent module kernels.
#[tokio::test]
async fn a_rejected_statement_still_records_accepted_challenge_modules() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let registry = Registry::default();
    let mut executor = Recording::default();
    executor.inner.steps_at_once = 4;
    let (failed, work) = t
        .run_with(&executor, &pair("one", false, true), &blobs, None)
        .await;
    let a = &failed.attestation;
    assert_eq!(a.claim.result, RunResult::Fail);
    assert_eq!(step(a, "analyze").verdict, StepVerdict::Rejected);
    assert_eq!(step(a, "kernel:kernel-a").verdict, StepVerdict::Ok);
    assert_eq!(step(a, "kernel:kernel-b").verdict, StepVerdict::Ok);
    registry.record(&blobs, &work, a, "v1").await;
    assert_eq!(registry.len(), 2);
    t.forget_calls();
    let (again, _) = t
        .run_with(
            &executor,
            &pair("one", false, false),
            &blobs,
            Some(&registry),
        )
        .await;
    assert_eq!(again.attestation.claim.result, RunResult::Pass);
    assert_eq!(builds_of(&t.calls(), "QedDefs.lean"), 0);
    assert_eq!(builds_of(&t.calls(), "QedStatement.lean"), 0);
}

/// A run without a registry builds every module and asks nothing: local runs are unchanged.
#[tokio::test]
async fn a_run_without_a_registry_builds_every_module() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let (o, _) = t.run(&pair("one", false, false), &blobs, None).await;
    assert_eq!(o.attestation.claim.result, RunResult::Pass);
    let calls = t.calls();
    assert_eq!(builds_of(&calls, "QedDefs.lean"), 1);
    assert_eq!(builds_of(&calls, "QedStatement.lean"), 1);
}

/// A changed definitions module is built again, and so is the statement module that imports it,
/// though its own source did not change: its key names the module it was compiled against.
#[tokio::test]
async fn a_module_is_reused_only_with_the_imports_it_was_compiled_against() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let registry = Registry::default();
    let (first, work) = t
        .run(&pair("one", false, false), &blobs, Some(&registry))
        .await;
    registry
        .record(&blobs, &work, &first.attestation, "v1")
        .await;
    t.forget_calls();
    let (second, _) = t
        .run(&pair("two", false, false), &blobs, Some(&registry))
        .await;
    assert_eq!(second.attestation.claim.result, RunResult::Pass);
    let calls = t.calls();
    assert_eq!(builds_of(&calls, "QedDefs.lean"), 1, "{calls:#?}");
    assert_eq!(builds_of(&calls, "QedStatement.lean"), 1, "{calls:#?}");
}

/// A record whose attestation does not show this key compiled to the record's module is refused,
/// with the reason in the build step, and the module is built.
#[tokio::test]
async fn a_record_its_attestation_does_not_back_is_refused() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let registry = Registry::default();
    let (a, work_a) = t
        .run(&pair("one", false, false), &blobs, Some(&registry))
        .await;
    let (b, work_b) = t
        .run(&pair("one", true, true), &blobs, Some(&registry))
        .await;
    let stored_a = store_built(&blobs, &work_a, &a.attestation).await;
    let stored_b = store_built(&blobs, &work_b, &b.attestation).await;
    // B's statement module, offered under A's key with B's own (honest) attestation.
    registry.put(
        &stored_a[1].module.key,
        ReusableModule {
            compiled_sha256: stored_b[1].module.compiled_sha256.clone(),
            compiled_bytes: stored_b[1].bytes,
            verification_id: "vb".into(),
            attestation: b.attestation.clone(),
        },
    );
    t.forget_calls();
    let (again, _) = t
        .run(&pair("one", false, false), &blobs, Some(&registry))
        .await;
    let a2 = &again.attestation;
    assert_eq!(a2.claim.result, RunResult::Pass, "{}", a2.claim.reason);
    let s = step(a2, "build:challenge:QedStatement");
    assert_eq!(s.sandbox, "job:fake", "built, not reused");
    assert!(
        out(s, REUSE_REFUSED).is_some_and(|r| r.contains("records no accepted build")),
        "{:?}",
        s.outputs
    );
    assert_eq!(builds_of(&t.calls(), "QedStatement.lean"), 1);
    assert_eq!(statement_sha256(&again), statement_sha256(&a));
}

/// A record that names the wrong compiled module, with an attestation forged to match it as a
/// database writer could, cannot make a pass for the statement the module does not hold. The run
/// shows the statement of the module it exported and its kernels checked: a solution of the source's
/// statement is rejected, and a solution of the module's statement passes as a proof of that
/// statement, not of the source's (ADR 0023, "What the kernels and the statement hash catch").
#[tokio::test]
async fn a_wrong_module_cannot_pass_for_a_statement_it_does_not_hold() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let registry = Registry::default();
    let (a, work_a) = t
        .run(&pair("one", false, false), &blobs, Some(&registry))
        .await;
    let (b, work_b) = t
        .run(&pair("one", true, true), &blobs, Some(&registry))
        .await;
    assert_ne!(statement_sha256(&a), statement_sha256(&b));
    let stored_a = store_built(&blobs, &work_a, &a.attestation).await;
    let stored_b = store_built(&blobs, &work_b, &b.attestation).await;
    let wrong = &stored_b[1].module.compiled_sha256;

    // A's attestation, rewritten to say A's statement source compiled to B's module, and sealed
    // again. The seal is a digest with no signature: anyone who can write the record can do this.
    let mut forged = a.attestation.clone();
    let idx = stored_a[1].module.idx as usize;
    forged.steps[idx]
        .outputs
        .insert("olean_sha256".into(), serde_json::json!(wrong));
    let forged = Attestation {
        attestation_sha256: String::new(),
        ..forged
    }
    .seal()
    .unwrap();
    let defs = &stored_a[0].module;
    let key = module::KeyInputs {
        imports: vec![defs.compiled_sha256.clone()],
        ..stored_a[1].module.inputs.clone()
    }
    .key();
    assert_eq!(key, stored_a[1].module.key);
    assert!(
        reuse::refusal(
            &key,
            &ReusableModule {
                compiled_sha256: wrong.clone(),
                compiled_bytes: stored_b[1].bytes,
                verification_id: "forged".into(),
                attestation: forged.clone(),
            }
        )
        .is_none(),
        "the forgery is consistent, so the run uses it"
    );
    registry.put(
        &key,
        ReusableModule {
            compiled_sha256: wrong.clone(),
            compiled_bytes: stored_b[1].bytes,
            verification_id: "forged".into(),
            attestation: forged,
        },
    );

    // The source states A and the solution proves A: rejected, the module states B.
    let (proof_of_a, _) = t
        .run(&pair("one", false, false), &blobs, Some(&registry))
        .await;
    let att = &proof_of_a.attestation;
    assert_eq!(
        out(step(att, "build:challenge:QedStatement"), "olean_sha256"),
        Some(wrong.as_str()),
        "the wrong module was used"
    );
    assert_eq!(att.claim.result, RunResult::Fail, "{}", att.claim.reason);
    assert!(
        att.claim.reason.contains("statement mismatch"),
        "{}",
        att.claim.reason
    );

    // The source states A and the solution proves B: it passes, as a proof of B, the statement
    // the module holds and the kernels checked, and that is the statement the run lists.
    let (proof_of_b, _) = t
        .run(&pair("one", false, true), &blobs, Some(&registry))
        .await;
    assert_eq!(
        proof_of_b.attestation.claim.result,
        RunResult::Pass,
        "{}",
        proof_of_b.attestation.claim.reason
    );
    assert_eq!(statement_sha256(&proof_of_b), statement_sha256(&b));
    assert_ne!(statement_sha256(&proof_of_b), statement_sha256(&a));
}

/// A record whose bytes in the blob store are not the record's module is refused.
#[tokio::test]
async fn a_record_whose_module_is_missing_is_refused() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let registry = Registry::default();
    let (a, work) = t
        .run(&pair("one", false, false), &blobs, Some(&registry))
        .await;
    let stored = store_built(&blobs, &work, &a.attestation).await;
    // The same records, served from an empty blob store.
    let empty_dir = tempfile::tempdir().unwrap();
    let empty = LocalBlobStore::new(empty_dir.path());
    for s in &stored {
        registry.put(
            &s.module.key,
            ReusableModule {
                compiled_sha256: s.module.compiled_sha256.clone(),
                compiled_bytes: s.bytes,
                verification_id: "v1".into(),
                attestation: a.attestation.clone(),
            },
        );
    }
    t.forget_calls();
    let (again, _) = t
        .run(&pair("one", false, false), &empty, Some(&registry))
        .await;
    assert_eq!(again.attestation.claim.result, RunResult::Pass);
    let s = step(&again.attestation, "build:challenge:QedDefs");
    assert_eq!(
        out(s, REUSE_REFUSED),
        Some(reuse::REFUSED_UNREADABLE),
        "what the store said goes to the log, not into the attestation: {:?}",
        s.outputs
    );
    assert_eq!(builds_of(&t.calls(), "QedDefs.lean"), 1);
}

fn with_extra(mut spec: PairSpec, extra: &str) -> PairSpec {
    spec.challenge.push(SourceFile {
        module: "QedExtra".into(),
        path: "QedExtra.lean".into(),
        text: format!("{extra}\n"),
    });
    spec
}

/// A statement module's build cannot read another challenge file, so nothing outside its key
/// shapes what it compiles to, and a run's verdict does not depend on what earlier runs recorded.
/// Here a later challenge file, `QedExtra`, says B, and a build that could read it would fold B
/// into the statement module (as `include_str` could).
#[tokio::test]
async fn a_build_reads_no_other_challenge_file_so_reuse_cannot_change_a_verdict() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let registry = Registry::default();
    let first = with_extra(pair("one", false, true), "-- statement: B");
    let (one, work) = t.run(&first, &blobs, Some(&registry)).await;
    registry.record(&blobs, &work, &one.attestation, "v1").await;
    let second = with_extra(pair("one", false, true), "-- extra");
    let (with_registry, _) = t.run(&second, &blobs, Some(&registry)).await;
    let (without, _) = t.run(&second, &blobs, None).await;
    assert_eq!(
        with_registry.attestation.claim.result, without.attestation.claim.result,
        "the same inputs give the same verdict, whatever was recorded before"
    );
    assert_eq!(
        without.attestation.claim.result,
        RunResult::Fail,
        "{}",
        without.attestation.claim.reason
    );
    assert_eq!(
        one.attestation.claim.result,
        RunResult::Fail,
        "the statement module states A: QedExtra's B never reached it"
    );
}

/// Each challenge build mounts its own source's directory, holding that one file, and the sealed
/// modules: the paths its key names.
#[tokio::test]
async fn each_challenge_build_mounts_only_its_own_source_and_the_sealed_modules() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let executor = Recording::default();
    let spec = with_extra(pair("one", false, false), "-- extra");
    let (o, work) = t.run_with(&executor, &spec, &blobs, None).await;
    assert_eq!(o.attestation.claim.result, RunResult::Pass);
    let lean = t.env.lean().display().to_string();
    let builds: Vec<Command> = executor
        .commands
        .lock()
        .unwrap()
        .iter()
        .filter(|c| {
            c.argv.first() == Some(&lean) && c.argv.iter().any(|a| a.contains("/in/challenge/"))
        })
        .cloned()
        .collect();
    assert_eq!(builds.len(), 3);
    for (k, c) in builds.iter().enumerate() {
        let root = work.join(format!("in/challenge/c{k}"));
        let in_run: Vec<&PathBuf> = c.ro.iter().filter(|p| p.starts_with(&work)).collect();
        assert_eq!(
            in_run,
            vec![&root, &work.join("sealed/challenge")],
            "build {k} reads only its own source and the sealed modules"
        );
        let files: Vec<_> = std::fs::read_dir(&root).unwrap().collect();
        assert_eq!(files.len(), 1, "{} holds one source", root.display());
        assert_eq!(c.argv[2], root.display().to_string(), "-R is its own root");
    }
}

/// A record whose attestation is honest for the key, but whose compiled SHA-256 and bytes are
/// another module's, is refused: the attestation sealed something else for this key.
#[tokio::test]
async fn a_record_whose_module_is_not_what_its_attestation_sealed_is_refused() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let registry = Registry::default();
    let (a, work_a) = t
        .run(&pair("one", false, false), &blobs, Some(&registry))
        .await;
    let (b, work_b) = t
        .run(&pair("one", true, true), &blobs, Some(&registry))
        .await;
    let stored_a = store_built(&blobs, &work_a, &a.attestation).await;
    let stored_b = store_built(&blobs, &work_b, &b.attestation).await;
    registry.put(
        &stored_a[1].module.key,
        ReusableModule {
            compiled_sha256: stored_b[1].module.compiled_sha256.clone(),
            compiled_bytes: stored_b[1].bytes,
            verification_id: "v1".into(),
            attestation: a.attestation.clone(),
        },
    );
    t.forget_calls();
    let (again, _) = t
        .run(&pair("one", false, false), &blobs, Some(&registry))
        .await;
    let att = &again.attestation;
    assert_eq!(att.claim.result, RunResult::Pass, "{}", att.claim.reason);
    let s = step(att, "build:challenge:QedStatement");
    assert_eq!(s.sandbox, "job:fake", "built, not reused");
    assert!(
        out(s, REUSE_REFUSED)
            .is_some_and(|r| r.contains("sealed") && r.contains("not the record's")),
        "{:?}",
        s.outputs
    );
    assert_eq!(
        out(s, "olean_sha256"),
        Some(stored_a[1].module.compiled_sha256.as_str())
    );
    assert_eq!(builds_of(&t.calls(), "QedStatement.lean"), 1);
}

/// A build that wrote a part besides `out.olean` says so, and its module is never recorded: a
/// record covers every file Lean wrote.
#[tokio::test]
async fn a_module_with_an_unsealed_part_is_not_recorded() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let mut spec = pair("one", false, false);
    spec.challenge[0].text = "-- definitions in the module system\n".into();
    let (o, work) = t.run(&spec, &blobs, None).await;
    let a = &o.attestation;
    assert_eq!(a.claim.result, RunResult::Pass, "{}", a.claim.reason);
    let defs = step(a, "build:challenge:QedDefs");
    assert_eq!(
        defs.outputs.get(UNSEALED_PARTS),
        Some(&serde_json::json!(["out.olean.server"]))
    );
    assert!(
        !step(a, "build:challenge:QedStatement")
            .outputs
            .contains_key(UNSEALED_PARTS)
    );
    let recorded: Vec<String> = module::recordable(a)
        .into_iter()
        .map(|m| m.inputs.module)
        .collect();
    assert_eq!(recorded, ["QedStatement"]);
    let stored = store_built(&blobs, &work, a).await;
    assert_eq!(stored.len(), 1);
    let defs_sha = out(defs, "olean_sha256").unwrap();
    assert!(!blobs.exists(defs_sha).await.unwrap(), "not stored");
}

/// A store that hands back other bytes under a record's SHA-256 gets them refused: the run checks
/// the bytes it places, and the attestation never names bytes the kernels did not read.
#[tokio::test]
async fn a_module_whose_stored_bytes_changed_is_refused() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let registry = Registry::default();
    let (first, work) = t
        .run(&pair("one", false, false), &blobs, Some(&registry))
        .await;
    registry
        .record(&blobs, &work, &first.attestation, "v1")
        .await;
    let defs = &module::recordable(&first.attestation)[0];
    let stored = blobs_dir
        .path()
        .join(qed_core::blob::key_for(&defs.compiled_sha256));
    let mut bytes = std::fs::read(&stored).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&stored, &bytes).unwrap();
    t.forget_calls();
    let (again, _) = t
        .run(&pair("one", false, false), &blobs, Some(&registry))
        .await;
    let s = step(&again.attestation, "build:challenge:QedDefs");
    assert_eq!(
        out(s, REUSE_REFUSED),
        Some(reuse::REFUSED_WRONG_BYTES),
        "{:?}",
        s.outputs
    );
    assert_ne!(s.sandbox, "trusted", "built, not reused");
    assert_eq!(out(s, "olean_sha256"), Some(defs.compiled_sha256.as_str()));
    assert_eq!(builds_of(&t.calls(), "QedDefs.lean"), 1);
}

/// A record whose module the store does not hand over within the registry's read timeout is
/// refused, and the run builds the module.
#[tokio::test]
async fn a_module_the_store_reads_too_slowly_is_built() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let first_registry = Registry::default();
    let (first, work) = t
        .run(&pair("one", false, false), &blobs, Some(&first_registry))
        .await;
    let registry = Registry {
        read_timeout: Some(Duration::from_millis(100)),
        ..Registry::default()
    };
    registry
        .record(&blobs, &work, &first.attestation, "v1")
        .await;
    let slow = Slow {
        inner: LocalBlobStore::new(blobs_dir.path()),
        delay: Duration::from_millis(400),
    };
    t.forget_calls();
    let (again, _) = t
        .run(&pair("one", false, false), &slow, Some(&registry))
        .await;
    assert_eq!(again.attestation.claim.result, RunResult::Pass);
    let s = step(&again.attestation, "build:challenge:QedDefs");
    assert_eq!(
        out(s, REUSE_REFUSED),
        Some("reading the compiled module took longer than 0.1 s"),
        "{:?}",
        s.outputs
    );
    assert_eq!(builds_of(&t.calls(), "QedDefs.lean"), 1);
}

/// A module the store does not take within the timeout is left out, and one it takes in time is
/// stored.
#[tokio::test]
async fn a_module_the_store_takes_too_slowly_is_left_out() {
    let t = Toolchain::new();
    let blobs_dir = tempfile::tempdir().unwrap();
    let slow = Slow {
        inner: LocalBlobStore::new(blobs_dir.path()),
        delay: Duration::from_millis(400),
    };
    let (a, work) = t.run(&pair("one", false, false), &slow.inner, None).await;
    let built = reuse::recordable_files(&work, &a.attestation);
    assert_eq!(built.len(), 2);
    let late = reuse::store(&slow, built[0].clone(), Duration::from_millis(100)).await;
    assert!(late.is_none(), "past the timeout");
    assert!(!slow.exists(&built[0].module.compiled_sha256).await.unwrap());
    let stored = reuse::store(&slow, built[0].clone(), Duration::from_secs(5)).await;
    assert_eq!(
        stored.map(|s| s.module.compiled_sha256),
        Some(built[0].module.compiled_sha256.clone())
    );
}
