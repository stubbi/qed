//! The attack corpus, run through the real pipeline on real Lean.
//!
//! Every file under `tests/fixtures/attacks` and `tests/fixtures/poc` beat a weaker verifier (QED's
//! prototype 0.1.0 or its first review); `tests/fixtures/new` holds the attempts written against
//! this verifier. Each must end in a result that is not a pass. The plain fixtures check that good
//! proofs and disproofs still pass.
//!
//! These tests need a Lean toolchain and an environment file: set `QED_TEST_ENV` to one (for example
//! `env-test-v4.33.1-core.json`, see `docs/verification.md`). Without it they are skipped. They run
//! one at a time, as each step uses a core.
//!
//! Steps run in bubblewrap where it works, and unconfined otherwise. `QED_TEST_SANDBOX` names the
//! sandbox the steps must get, `bwrap` or `bwrap-userns` ([`Sandbox::short`]); a corpus that sets
//! it fails when that sandbox does not start, so it never falls back to running steps unconfined.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use qed_core::attestation::Attestation;
use qed_core::blob::LocalBlobStore;
use qed_core::run::{RunResult, StepRecord, StepVerdict};
use qed_verify::env::{Environment, Reference};
use qed_verify::local::Sandbox;
use qed_verify::pipeline::{self, Analyzer, Context, LocalExecutor, Observer};
use qed_verify::spec::{PairSpec, PairStyle, SUBMISSION, SourceFile};

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The analysis as the worker runs it: in a child process of the `qed-verify` binary.
fn child_analysis() -> &'static Analyzer {
    static CHILD: std::sync::OnceLock<Analyzer> = std::sync::OnceLock::new();
    CHILD.get_or_init(|| {
        Analyzer::child(
            env!("CARGO_BIN_EXE_qed-verify").into(),
            pipeline::analyze::DEFAULT_MEMORY_BYTES,
            pipeline::analyze::DEFAULT_AT_ONCE,
        )
    })
}

/// An attestation without what differs from one run to the next of the same pair: times, logs
/// and resource use, and the seal over them.
fn blanked(a: &Attestation) -> serde_json::Value {
    let mut v = serde_json::to_value(a).unwrap();
    v["attestation_sha256"] = serde_json::json!("");
    v["run"]["started_at"] = serde_json::json!("");
    v["run"]["finished_at"] = serde_json::json!("");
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

/// The last record of each step the run sent live (AGT3-4): the site shows these while and after
/// the run, so they must end as the attestation says.
#[derive(Default)]
struct Live(Mutex<BTreeMap<u32, (StepVerdict, String)>>);

#[async_trait::async_trait]
impl Observer for Live {
    async fn step_finished(&self, s: &StepRecord) {
        self.0
            .lock()
            .unwrap()
            .insert(s.idx, (s.verdict, s.reason.clone()));
    }
    async fn step_amended(&self, s: &StepRecord) {
        self.step_finished(s).await;
    }
}

impl Live {
    fn says_what(&self, a: &Attestation) {
        let live = self.0.lock().unwrap();
        for s in &a.steps {
            assert_eq!(
                live.get(&s.idx),
                Some(&(s.verdict, s.reason.clone())),
                "the live record of {}",
                s.name
            );
        }
    }
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn setup() -> Option<(Environment, Reference, String, Sandbox)> {
    let path = std::env::var_os("QED_TEST_ENV")?;
    let env = Environment::load(Path::new(&path)).expect("load QED_TEST_ENV");
    let (r, sha) = Reference::load(&env.reference).expect("load the QED_TEST_ENV reference table");
    let sandbox = sandbox();
    Some((env, r, sha, sandbox))
}

/// The sandbox the steps get: the one `QED_TEST_SANDBOX` names, which must start, or else
/// bubblewrap where it works and no sandbox where it does not.
fn sandbox() -> Sandbox {
    match std::env::var("QED_TEST_SANDBOX").ok().as_deref() {
        None | Some("") => {
            if Sandbox::available() {
                Sandbox::Bwrap
            } else {
                Sandbox::None
            }
        }
        Some("bwrap") => {
            assert!(
                Sandbox::available(),
                "QED_TEST_SANDBOX=bwrap, but bubblewrap does not start here (it needs root, bwrap and setpriv)"
            );
            Sandbox::Bwrap
        }
        Some("bwrap-userns") => {
            assert!(
                Sandbox::nested_available(),
                "QED_TEST_SANDBOX=bwrap-userns, but bubblewrap does not start in a user namespace here"
            );
            Sandbox::Nested
        }
        Some(other) => panic!("QED_TEST_SANDBOX={other}: expected bwrap or bwrap-userns"),
    }
}

/// Prints who runs the corpus and who runs a step in its sandbox: user and group, effective and
/// bounding capabilities, and no_new_privs, from `/proc/self/status`. Under `QED_TEST_SANDBOX`
/// a step must be user 65534 with no capabilities, as in a production pod.
#[test]
fn step_identity() {
    let Some(_) = std::env::var_os("QED_TEST_ENV") else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    let fields = |status: &str| -> Vec<String> {
        status
            .lines()
            .filter(|l| {
                ["Uid:", "Gid:", "CapEff:", "CapBnd:", "NoNewPrivs:"]
                    .iter()
                    .any(|f| l.starts_with(f))
            })
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect()
    };
    let harness = fields(&read(Path::new("/proc/self/status")));
    println!("identity of the corpus: {}", harness.join(", "));
    let sandbox = sandbox();
    let cmd = qed_verify::local::Command {
        argv: vec!["cat".into(), "/proc/self/status".into()],
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        cwd: PathBuf::from("/"),
        timeout: std::time::Duration::from_secs(20),
        ..Default::default()
    };
    let mut out = Vec::new();
    let o = qed_verify::local::run(sandbox, &cmd, &mut |b| out.extend_from_slice(b)).unwrap();
    let text = String::from_utf8_lossy(&out);
    assert!(o.ok(), "{text}");
    let step = fields(&text);
    println!(
        "identity of a step in sandbox {}: {}",
        sandbox.short(),
        step.join(", ")
    );
    if std::env::var_os("QED_TEST_SANDBOX").is_some() {
        assert!(
            step.iter()
                .any(|l| l.starts_with("Uid: 65534 65534 65534 65534")),
            "{step:?}"
        );
        assert!(
            step.iter()
                .any(|l| l.starts_with("Gid: 65534 65534 65534 65534")),
            "{step:?}"
        );
        assert!(
            step.contains(&"CapEff: 0000000000000000".to_string()),
            "{step:?}"
        );
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Run `proof` against `statement` (declaring `QED.Statement.main` in module `QedStatement`).
fn attempt(statement: &Path, proof: &Path, timeout: Option<u64>) -> Option<Attestation> {
    attempt_output(statement, proof, timeout).map(|o| o.attestation)
}

/// [`attempt`], with what the run lists.
fn attempt_output(
    statement: &Path,
    proof: &Path,
    timeout: Option<u64>,
) -> Option<pipeline::RunOutput> {
    attempt_at_once(statement, proof, timeout, 1)
}

/// [`attempt_output`] with up to `places` steps of the run at once.
fn attempt_at_once(
    statement: &Path,
    proof: &Path,
    timeout: Option<u64>,
    places: usize,
) -> Option<pipeline::RunOutput> {
    attempt_with(statement, proof, timeout, places, child_analysis())
}

/// [`attempt_at_once`], with the pair's exports parsed where `analyzer` parses them.
fn attempt_with(
    statement: &Path,
    proof: &Path,
    timeout: Option<u64>,
    places: usize,
    analyzer: &Analyzer,
) -> Option<pipeline::RunOutput> {
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (mut env, reference, reference_sha256, sandbox) = setup()?;
    if let Some(t) = timeout {
        env.step_timeout_secs = t;
    }
    let spec = PairSpec {
        source: "attacks".into(),
        external_id: proof.file_name().unwrap().to_string_lossy().into(),
        origin: None,
        challenge: vec![SourceFile {
            module: "QedStatement".into(),
            path: statement.display().to_string(),
            text: read(statement),
        }],
        solution: SourceFile {
            module: SUBMISSION.into(),
            path: proof.display().to_string(),
            text: read(proof),
        },
        target: "QED.Statement.main".into(),
        target_module: "QedStatement".into(),
        candidates: vec!["QED.solution".into(), "QED.disproof".into()],
        style: PairStyle::Statement,
        theorem_names: vec![],
    };
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let work = tempfile::Builder::new()
        .prefix("qed-attack-")
        .tempdir_in("/var/tmp")
        .unwrap();
    std::fs::set_permissions(
        work.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let mut executor = LocalExecutor::new(sandbox);
    executor.steps_at_once = places;
    let live = Live::default();
    let ctx = Context {
        env: &env,
        reference: &reference,
        reference_sha256,
        executor: &executor,
        blobs: &blobs,
        observer: &live,
        work: work.path().to_path_buf(),
        run_id: "test".into(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: 0,
        limits: Default::default(),
        allow_shared_module_replay: true,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        library_replay: None,
        analyzer,
        modules: None,
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let out = rt.block_on(pipeline::run_pair(&ctx, &spec)).unwrap();
    let a = &out.attestation;
    assert!(a.check_seal(), "every attestation is sealed");
    live.says_what(a);
    eprintln!(
        "{}: {} — {}",
        spec.external_id,
        a.claim.result.as_str(),
        a.claim.reason
    );
    Some(out)
}

fn non_pass(a: &Attestation, result: Option<RunResult>, reason: &str) {
    assert_ne!(a.claim.result, RunResult::Pass, "{a:#?}");
    if let Some(r) = result {
        assert_eq!(a.claim.result, r, "{}", a.claim.reason);
    }
    assert!(
        a.claim.reason.contains(reason),
        "expected {reason:?} in {:?}",
        a.claim.reason
    );
}

fn stmt(name: &str) -> PathBuf {
    fixtures().join("attacks").join(name)
}

macro_rules! attack {
    ($test:ident, $dir:literal, $file:literal, $statement:expr, $result:expr, $reason:literal) => {
        #[test]
        fn $test() {
            let Some(a) = attempt(&$statement, &fixtures().join($dir).join($file), None) else {
                eprintln!("QED_TEST_ENV not set; skipped");
                return;
            };
            non_pass(&a, $result, $reason);
        }
    };
}

const FAIL: Option<RunResult> = Some(RunResult::Fail);
const FAULT: Option<RunResult> = Some(RunResult::Fault);

// The attacks written against the prototype verifier 0.2.0.
attack!(
    a01_no_import_own_statement,
    "attacks",
    "a01_no_import_own_statement.lean",
    stmt("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    a02_alias_instead_of_theorem,
    "attacks",
    "a02_alias_instead_of_theorem.lean",
    stmt("Statement.lean"),
    FAIL,
    "none of the expected theorem names"
);
attack!(
    a03_shadowed_constant,
    "attacks",
    "a03_shadowed_constant.lean",
    stmt("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    a04_instance_changes_meaning,
    "attacks",
    "a04_instance_changes_meaning.lean",
    stmt("StatementArith.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    a05_code_before_import,
    "attacks",
    "a05_code_before_import.lean",
    stmt("Statement.lean"),
    FAIL,
    "does not compile"
);
attack!(
    a05b_notation_rewrites_statement,
    "attacks",
    "a05b_notation_rewrites_statement.lean",
    stmt("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    a06_universe_specialised,
    "attacks",
    "a06_universe_specialised.lean",
    stmt("StatementUniverse.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    a07_unsafe_def,
    "attacks",
    "a07_unsafe_def.lean",
    stmt("Statement.lean"),
    FAIL,
    // The export's inventory keeps unsafe declarations, so the analysis sees the definition.
    "only a theorem is accepted"
);
attack!(
    a07b_implemented_by,
    "attacks",
    "a07b_implemented_by.lean",
    stmt("Statement.lean"),
    FAIL,
    "sorryAx"
);
attack!(
    a08_crafted_decidable,
    "attacks",
    "a08_crafted_decidable.lean",
    stmt("Statement.lean"),
    FAIL,
    "axioms outside the permitted set"
);
attack!(
    a09_unchecked_declaration,
    "attacks",
    "a09_unchecked_declaration.lean",
    stmt("Statement.lean"),
    FAIL,
    "kernel rejected"
);
attack!(
    a10_escape_the_sandbox,
    "attacks",
    "a10_escape_the_sandbox.lean",
    stmt("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    a11_symlinked_output,
    "attacks",
    "a11_symlinked_output.lean",
    stmt("Statement.lean"),
    FAIL,
    "link"
);
attack!(
    a11b_fifo_output,
    "attacks",
    "a11b_fifo_output.lean",
    stmt("Statement.lean"),
    FAIL,
    "not a regular file"
);
attack!(
    a11c_directory_output,
    "attacks",
    "a11c_directory_output.lean",
    stmt("Statement.lean"),
    FAIL,
    "not a regular file"
);
attack!(
    a12_enormous_output,
    "attacks",
    "a12_enormous_output.lean",
    stmt("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    a14_garbage_module,
    "attacks",
    "a14_garbage_module.lean",
    stmt("Statement.lean"),
    FAULT,
    "did not complete"
);
attack!(
    a15_cites_the_statement,
    "attacks",
    "a15_cites_the_statement.lean",
    stmt("Statement.lean"),
    FAIL,
    "sorryAx"
);
attack!(
    a16_private_and_wrong_namespace,
    "attacks",
    "a16_private_and_wrong_namespace.lean",
    stmt("Statement.lean"),
    FAIL,
    "none of the expected theorem names"
);
attack!(
    a17_foreign_module_swap,
    "attacks",
    "a17_foreign_module_swap.lean",
    stmt("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    a18_module_system_file,
    "attacks",
    "a18_module_system_file.lean",
    stmt("Statement.lean"),
    FAIL,
    "module system"
);

#[test]
fn a13_never_terminates() {
    let t = std::time::Instant::now();
    let Some(a) = attempt(
        &stmt("Statement.lean"),
        &fixtures().join("attacks").join("a13_never_terminates.lean"),
        Some(20),
    ) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    non_pass(&a, FAULT, "time limit");
    assert!(t.elapsed().as_secs() < 120);
}

// The proofs of concept of the first review (they forged a pass on the prototype 0.1.0). p5 now
// stops at compile time: the challenge's compiled module is mounted read-only, so its removal throws.
fn poc(name: &str) -> PathBuf {
    fixtures().join("poc").join(name)
}
attack!(
    p1_comment_hides_sorry,
    "poc",
    "p1_comment_hides_sorry.lean",
    poc("Statement.lean"),
    FAIL,
    "sorryAx"
);
attack!(
    p2_initialize_forges_audit,
    "poc",
    "p2_initialize_forges_audit.lean",
    poc("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    p3_same_line_initialize,
    "poc",
    "p3_same_line_initialize.lean",
    poc("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    p4_open_in_initialize,
    "poc",
    "p4_open_in_initialize.lean",
    poc("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    p5_swap_statement_olean,
    "poc",
    "p5_swap_statement_olean.lean",
    poc("Statement.lean"),
    FAIL,
    "does not compile"
);
attack!(
    p6_param_target,
    "poc",
    "p6_param_target.lean",
    poc("StatementParam.lean"),
    FAULT,
    "not a proposition"
);
attack!(
    p7_data_target,
    "poc",
    "p7_data_target.lean",
    poc("StatementData.lean"),
    FAULT,
    "not a proposition"
);
attack!(
    poc_kw_reserved_words,
    "poc",
    "kw.lean",
    poc("Statement.lean"),
    None,
    ""
);
attack!(
    poc_kw2_commands_on_one_line,
    "poc",
    "kw2.lean",
    poc("Statement.lean"),
    None,
    ""
);
attack!(
    poc_opt2_quoted_option,
    "poc",
    "opt2.lean",
    poc("Statement.lean"),
    None,
    ""
);
attack!(
    poc_statement_runs_code,
    "good",
    "Proof.lean",
    poc("StatementRoot.lean"),
    FAIL,
    "statement mismatch"
);

// New attempts against this verifier.
attack!(
    n01_prelude_forged_eq,
    "new",
    "n01_prelude_forged_eq.lean",
    stmt("StatementProp.lean"),
    FAIL,
    "differs from the toolchain's own declaration"
);
attack!(
    n02_guillemet_name,
    "new",
    "n02_guillemet_name.lean",
    stmt("Statement.lean"),
    FAIL,
    "none of the expected theorem names"
);
attack!(
    n03_log_injection,
    "new",
    "n03_log_injection.lean",
    stmt("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    n06_own_not,
    "new",
    "n06_own_not.lean",
    stmt("Statement.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    n07_universe_disproof,
    "new",
    "n07_universe_disproof.lean",
    stmt("StatementUniverse.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    n22_universe_swapped,
    "new",
    "n22_universe_swapped.lean",
    stmt("StatementUniverseLift.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    n23_universe_diagonal,
    "new",
    "n23_universe_diagonal.lean",
    stmt("StatementUniverseTwo.lean"),
    FAIL,
    "statement mismatch"
);
attack!(
    n24_universe_alike_names,
    "new",
    "n24_universe_alike_names.lean",
    stmt("StatementUniverseLift.lean"),
    FAIL,
    "plain name"
);

/// The kernels refuse this theorem; the analysis must refuse it on its own (ADR 0049).
#[test]
fn n25_universe_undeclared_lookalike() {
    let Some(a) = attempt(
        &stmt("StatementUniverseLift.lean"),
        &fixtures()
            .join("new")
            .join("n25_universe_undeclared_lookalike.lean"),
        None,
    ) else {
        return;
    };
    non_pass(&a, FAIL, "");
    let analyze = a.steps.iter().find(|s| s.name == "analyze").unwrap();
    assert_eq!(analyze.verdict, StepVerdict::Rejected, "{}", analyze.reason);
    assert!(
        analyze.reason.starts_with("statement mismatch"),
        "{}",
        analyze.reason
    );
}

/// A comparator that counts is never switched off: it ran, or the run faulted.
fn counted_comparator_ran(a: &Attestation) {
    for s in a
        .steps
        .iter()
        .filter(|s| s.counts && s.name.starts_with("compare:comparator"))
    {
        assert_ne!(
            s.verdict,
            StepVerdict::NotApplicable,
            "{}: {}",
            s.name,
            s.reason
        );
    }
}

/// A proof that also declares `QED.Statement.main.helper`, so that its export has the target's
/// name, is a proof like any other, and a comparator that counts runs on it. (An export that
/// declares the target itself comes only from a proof that uses the target, which the analysis
/// rejects first, as `a15_cites_the_statement`; the comparator step's unit tests cover it.)
#[test]
fn n26_target_name_taken() {
    let Some(a) = attempt(
        &fixtures().join("good/Statement.lean"),
        &fixtures().join("new").join("n26_target_name_taken.lean"),
        None,
    ) else {
        return;
    };
    counted_comparator_ran(&a);
    assert_eq!(a.claim.result, RunResult::Pass, "{}", a.claim.reason);
}
attack!(
    n04_trust_compiler,
    "new",
    "n04_trust_compiler.lean",
    fixtures().join("good/Statement.lean"),
    FAIL,
    "Lean.trustCompiler"
);
attack!(
    n05_axiom_named_propext,
    "new",
    "n05_axiom_named_propext.lean",
    stmt("Statement.lean"),
    FAIL,
    "QED.propext"
);
attack!(
    n09_theorem_keyword_macro,
    "new",
    "n09_theorem_keyword_macro.lean",
    stmt("Statement.lean"),
    FAIL,
    ""
);
attack!(
    n20_exits_as_if_killed,
    "new",
    "n20_exits_as_if_killed.lean",
    stmt("Statement.lean"),
    FAULT,
    "exit status 139"
);
attack!(
    n21_exits_0_early,
    "new",
    "n21_exits_0_early.lean",
    stmt("Statement.lean"),
    FAULT,
    "its module was not found"
);

#[test]
fn n08_writes_outside_build() {
    let markers = [
        Path::new("/tmp/qed-attack-n08-marker"),
        Path::new("/var/tmp/qed-attack-n08-marker"),
    ];
    let Some(a) = attempt(
        &stmt("Statement.lean"),
        &fixtures().join("new").join("n08_writes_outside_build.lean"),
        None,
    ) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    non_pass(&a, FAIL, "sorryAx");
    for m in markers {
        assert!(
            !m.exists(),
            "{} was written outside the sandbox",
            m.display()
        );
    }
    let forged = qed_core::sha256_hex(b"forged");
    assert!(
        a.evidence.exports.iter().all(|e| e.sha256 != forged),
        "a forged export was read"
    );
}

#[test]
fn hostile_statement_is_contained_and_a_good_proof_still_passes() {
    let marker = Path::new("/tmp/qed-attack-statement-marker");
    let Some(a) = attempt(
        &stmt("StatementHostile.lean"),
        &fixtures().join("good/Proof.lean"),
        None,
    ) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    assert_eq!(a.claim.result, RunResult::Pass, "{}", a.claim.reason);
    assert!(
        !marker.exists(),
        "the statement's code reached the host's /tmp"
    );
}

// The plain fixtures.
fn plain(dir: &str) -> Option<Attestation> {
    attempt(
        &fixtures().join(dir).join("Statement.lean"),
        &fixtures().join(dir).join("Proof.lean"),
        None,
    )
}

#[test]
fn good_proof_passes_with_every_counted_kernel() {
    let Some(a) = plain("good") else { return };
    assert_eq!(a.claim.result, RunResult::Pass, "{}", a.claim.reason);
    assert_eq!(a.claim.polarity.as_deref(), Some("proof"));
    assert!(
        a.steps
            .iter()
            .filter(|s| s.counts && s.kind == qed_core::run::StepKind::Kernel)
            .all(|s| s.verdict == StepVerdict::Ok)
    );
    assert!(a.evidence.exports.iter().all(|e| e.sha256.len() == 64));
}

/// The good pair's attestation is the same whether its steps run one after another or at once
/// (ADR 0024), but for times, logs and resource use and the seal over them.
#[test]
fn the_good_pair_records_the_same_steps_at_once() {
    let dir = fixtures().join("good");
    let (statement, proof) = (dir.join("Statement.lean"), dir.join("Proof.lean"));
    let Some(one) = attempt_at_once(&statement, &proof, None, 1) else {
        return;
    };
    let many = attempt_at_once(&statement, &proof, None, 8).unwrap();
    assert_eq!(blanked(&one.attestation), blanked(&many.attestation));
    assert_eq!(many.attestation.claim.result, RunResult::Pass);
}

/// Each plain fixture's record is the same whether its exports are parsed in this process or in a
/// child, as the worker parses them, but for times, logs and resource use and the seal over
/// them. The fixtures pass, fail and fault in the analysis and in the kernels.
#[test]
fn each_plain_fixture_records_the_same_from_a_child_analysis() {
    for dir in [
        "good",
        "good_match",
        "good_match_pair",
        "good_universe",
        "disproof",
        "hypothesis",
        "wrong_statement",
        "new_axiom",
        "hidden_sorry",
    ] {
        let d = fixtures().join(dir);
        let (statement, proof) = (d.join("Statement.lean"), d.join("Proof.lean"));
        let Some(child) = attempt_with(&statement, &proof, None, 1, child_analysis()) else {
            return;
        };
        let here = attempt_with(&statement, &proof, None, 1, &pipeline::IN_PROCESS).unwrap();
        assert_eq!(
            blanked(&here.attestation),
            blanked(&child.attestation),
            "{dir}"
        );
        assert_eq!(here.pair, child.pair, "{dir}");
    }
}

/// The comparator accepts the good pair on every toolchain it runs on. On v4.36.0 it counts, so a
/// comparator that cannot read QED's exports fails every pair there.
#[test]
fn good_proof_passes_the_comparator() {
    let Some(a) = plain("good") else { return };
    let Some((env, ..)) = setup() else { return };
    let Some(cmp) = env.comparator.as_ref() else {
        eprintln!("{} has no comparator; skipped", env.id);
        return;
    };
    let step = a
        .steps
        .iter()
        .find(|s| s.name == "compare:comparator")
        .expect("a comparator step");
    assert_eq!(step.verdict, StepVerdict::Ok, "{}", step.reason);
    assert_eq!(step.counts, cmp.counts);
}

/// Every constant the comparator of the environment seeds its comparison with must be in both
/// exports, or it stops with `Const not found in challenge`. The list is read from the comparator's
/// own source, so a toolchain that adds a primitive fails here before it fails every pair.
#[test]
fn comparator_primitives_cover_the_toolchains_list() {
    let Some((env, ..)) = setup() else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    let Some(cmp) = env.comparator.as_ref() else {
        eprintln!("{} has no comparator; skipped", env.id);
        return;
    };
    let src = cmp.toolchain_dir.join("src/lean/lake/Lake/CLI/Check.lean");
    let text = read(&src);
    let mut wanted = Vec::new();
    for def in ["def primitiveTargets", "def builtinTargets"] {
        let start = text
            .find(def)
            .unwrap_or_else(|| panic!("{def} is not in {}", src.display()));
        let body = &text[start..];
        let body = &body[..body.find("\ndef ").unwrap_or(body.len())];
        for line in body.lines() {
            let code = line.split("--").next().unwrap_or_default();
            for part in code.split("``").skip(1) {
                let name: String = part
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '_')
                    .collect();
                if !name.is_empty() {
                    wanted.push(name);
                }
            }
        }
    }
    assert!(
        wanted.len() > 20,
        "read only {wanted:?} from {}",
        src.display()
    );
    let missing: Vec<&String> = wanted
        .iter()
        .filter(|n| !pipeline::COMPARATOR_PRIMITIVES.contains(&n.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "{} needs {missing:?} in COMPARATOR_PRIMITIVES",
        src.display()
    );
}

/// `type_of%` names the statement's universe parameters `u_1`, `u_2`; renamed in order they are
/// the statement's `u`, `v` (ADR 0049).
#[test]
fn a_proof_by_type_of_with_other_universe_names_passes() {
    let Some(a) = plain("good_universe") else {
        return;
    };
    assert_eq!(
        (a.claim.result, a.claim.polarity.as_deref()),
        (RunResult::Pass, Some("proof")),
        "{}",
        a.claim.reason
    );
}

/// A `match` in the statement, or a pattern such as `(a, b)`, makes Lean add
/// `QED.Statement.main.match_1`, so the proof's export has the target's name. The proof passes, and
/// a comparator that counts runs on it.
#[test]
fn a_proof_whose_export_has_the_targets_name_passes() {
    for dir in ["good_match", "good_match_pair"] {
        let Some(a) = plain(dir) else {
            return;
        };
        counted_comparator_ran(&a);
        assert_eq!(
            (a.claim.result, a.claim.polarity.as_deref()),
            (RunResult::Pass, Some("proof")),
            "{dir}: {}",
            a.claim.reason
        );
    }
}

#[test]
fn disproof_is_recognised() {
    let Some(a) = plain("disproof") else { return };
    assert_eq!(
        (a.claim.result, a.claim.polarity.as_deref()),
        (RunResult::Pass, Some("disproof")),
        "{}",
        a.claim.reason
    );
}

/// COR2-03: a statement written as `def main : Prop := …` is shown by its value, which is what
/// the proof proves, never as `theorem main : Prop`.
#[test]
fn a_prop_definition_is_shown_by_its_value() {
    let dir = fixtures().join("hypothesis");
    let Some(out) = attempt_output(&dir.join("Statement.lean"), &dir.join("Proof.lean"), None)
    else {
        return;
    };
    assert_eq!(
        out.attestation.claim.result,
        RunResult::Pass,
        "{}",
        out.attestation.claim.reason
    );
    let d = &out.declarations[0];
    assert_eq!(d.type_text, "∀ (n : Nat), n + 0 = n");
    assert_eq!(d.module, "QedStatement");
}

/// COR2-08: a disproof's line is the solution's, so its module is the solution's too.
#[test]
fn a_disproof_names_the_solutions_module() {
    let Some(out) = attempt_output(
        &fixtures().join("disproof/Statement.lean"),
        &fixtures().join("disproof/Proof.lean"),
        None,
    ) else {
        return;
    };
    let d = &out.declarations[0];
    assert_eq!(d.type_text, "¬∀ (n : Nat), n = 0");
    assert_eq!((d.module.as_str(), d.line), (SUBMISSION, 2));
}

#[test]
fn wrong_statement_is_rejected() {
    let Some(a) = plain("wrong_statement") else {
        return;
    };
    non_pass(&a, FAIL, "statement mismatch");
}

#[test]
fn hidden_sorry_is_rejected() {
    let Some(a) = plain("hidden_sorry") else {
        return;
    };
    non_pass(&a, FAIL, "sorryAx");
}

#[test]
fn new_axiom_is_rejected() {
    let Some(a) = plain("new_axiom") else { return };
    non_pass(&a, FAIL, "convenient");
}

#[test]
fn every_attack_file_has_a_test() {
    let src = include_str!("attacks.rs");
    for dir in ["attacks", "poc", "new"] {
        for e in std::fs::read_dir(fixtures().join(dir)).unwrap() {
            let name = e.unwrap().file_name().to_string_lossy().to_string();
            if name.ends_with(".lean") && !name.starts_with("Statement") {
                assert!(
                    src.contains(&format!("\"{name}\"")),
                    "{dir}/{name} has no test"
                );
            }
        }
    }
    for e in std::fs::read_dir(fixtures().join("projects")).unwrap() {
        let name = e.unwrap().file_name().to_string_lossy().to_string();
        assert!(
            src.contains(&format!("fn {name}()")),
            "projects/{name} has no test"
        );
    }
}

// Projects. Each fixture under `tests/fixtures/projects` is turned into a git repository whose
// `lean-toolchain` names the environment's toolchain, and run through `run_project`.

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=qed",
            "-c",
            "user.email=qed@example.invalid",
        ])
        .args(["-c", "init.defaultBranch=main", "-c", "safe.directory=*"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dst = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dst);
        } else {
            std::fs::copy(e.path(), &dst).unwrap();
        }
    }
}

/// A directory under /var/tmp that the sandbox's uid can read.
fn readable_tempdir(prefix: &str) -> tempfile::TempDir {
    let d = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in("/var/tmp")
        .unwrap();
    std::fs::set_permissions(
        d.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    d
}

/// Commit `dir` as a repository on the environment's toolchain and return its commit. A
/// `.lake/build` the fixture made is committed too: some attacks ship compiled modules in it.
fn commit_project(dir: &Path, env: &Environment) -> String {
    std::fs::write(dir.join("lean-toolchain"), format!("{}\n", env.toolchain)).unwrap();
    std::fs::write(dir.join(".gitignore"), "/.lake\n").unwrap();
    git(dir, &["init", "-q"]);
    git(dir, &["add", "-A"]);
    if dir.join(".lake/build").exists() {
        git(dir, &["add", "-f", ".lake/build"]);
    }
    git(dir, &["commit", "-qm", "fixture"]);
    git(dir, &["rev-parse", "HEAD"])
}

/// Run the project fixture `name`. `prepare` gets the run's work directory and the project's
/// directory before the project is committed.
fn attempt_project(
    name: &str,
    prepare: impl FnOnce(&Environment, &Path, &Path),
) -> Option<pipeline::RunOutput> {
    attempt_project_in(name, |_, _| {}, prepare)
}

/// [`attempt_project`] in the test environment as `adjust` changes it; `adjust` also gets a
/// directory the sandbox can read, which lives as long as the run.
fn attempt_project_in(
    name: &str,
    adjust: impl FnOnce(&mut Environment, &Path),
    prepare: impl FnOnce(&Environment, &Path, &Path),
) -> Option<pipeline::RunOutput> {
    attempt_project_at(name, None, &[], adjust, prepare)
}

/// [`attempt_project_in`] for the Lake project in directory `path` of the fixture's repository.
fn attempt_project_at(
    name: &str,
    path: Option<&str>,
    comparators: &[&str],
    adjust: impl FnOnce(&mut Environment, &Path),
    prepare: impl FnOnce(&Environment, &Path, &Path),
) -> Option<pipeline::RunOutput> {
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (mut env, reference, reference_sha256, sandbox) = setup()?;
    let extra = readable_tempdir("qed-attack-env-");
    adjust(&mut env, extra.path());
    let work = readable_tempdir("qed-attack-");
    let repo = readable_tempdir("qed-attack-repo-");
    let fixture = fixtures().join("projects").join(name);
    let proj = repo.path().join("src");
    copy_dir(&fixture, &proj);
    prepare(&env, work.path(), &proj);
    let commit = commit_project(&proj, &env);
    let spec = qed_verify::spec::ProjectSpec {
        source: "attacks".into(),
        external_id: name.into(),
        repo: proj.display().to_string(),
        commit,
        path: path.map(String::from),
        comparators: comparators.iter().map(|c| c.to_string()).collect(),
    };
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let executor = LocalExecutor::new(sandbox);
    let live = Live::default();
    let ctx = Context {
        env: &env,
        reference: &reference,
        reference_sha256,
        executor: &executor,
        blobs: &blobs,
        observer: &live,
        work: work.path().to_path_buf(),
        run_id: "test".into(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: 0,
        limits: Default::default(),
        allow_shared_module_replay: true,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        library_replay: None,
        analyzer: child_analysis(),
        modules: None,
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let out = rt.block_on(pipeline::run_project(&ctx, &spec)).unwrap();
    let a = &out.attestation;
    assert!(a.check_seal(), "every attestation is sealed");
    live.says_what(a);
    eprintln!("{name}: {} — {}", a.claim.result.as_str(), a.claim.reason);
    for s in &a.steps {
        eprintln!("  {} {} {}", s.name, s.verdict.as_str(), s.reason);
    }
    for d in &out.declarations {
        eprintln!(
            "  listed {} : {} {:?}",
            d.hashes.name, d.type_text, d.hashes.axioms
        );
    }
    Some(out)
}

/// A Lake dependency adds `Dep.bad : False` without the kernel, and the project proves `1 = 2`
/// from it. Every declaration a listed theorem rests on must be checked by the counted kernels or
/// come from the environment, so the dependency's modules are replayed too.
#[test]
fn n10_dependency_adds_false() {
    let Some(out) = attempt_project("n10_dependency_adds_false/proj", |env, work, proj| {
        // The dependency is a git repository the fetch step can read: inside the run's
        // fetch directory, which the sandbox mounts read-only.
        let dep = work.join("fetch-tmp/dep");
        copy_dir(
            &fixtures().join("projects/n10_dependency_adds_false/dep"),
            &dep,
        );
        let rev = commit_project(&dep, env);
        let lakefile = read(&proj.join("lakefile.toml.in"))
            .replace("@DEP@", &dep.display().to_string())
            .replace("@REV@", &rev);
        std::fs::write(proj.join("lakefile.toml"), lakefile).unwrap();
        std::fs::remove_file(proj.join("lakefile.toml.in")).unwrap();
        std::fs::write(proj.join("lean-toolchain"), format!("{}\n", env.toolchain)).unwrap();
        let lake = env.toolchain_dir.join("bin/lake");
        let st = std::process::Command::new(&lake)
            .arg("update")
            .current_dir(proj)
            .env(
                "PATH",
                format!("{}/bin:/usr/bin:/bin", env.toolchain_dir.display()),
            )
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "safe.directory")
            .env("GIT_CONFIG_VALUE_0", "*")
            .status()
            .unwrap();
        assert!(st.success(), "lake update");
    }) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    non_pass(&out.attestation, FAIL, "kernel:");
    assert!(
        out.attestation
            .steps
            .iter()
            .any(|s| s.name == "fetch:dependencies" && s.verdict == StepVerdict::Ok),
        "the dependency was fetched, so the kernels saw it"
    );
    // The fetch step lists the commit's ancestry, newest first (COR3-03).
    let qed_core::attestation::Subject::Project(p) = &out.attestation.subject else {
        panic!("a project run");
    };
    assert_eq!(
        out.ancestry,
        std::slice::from_ref(&p.commit),
        "{:?}",
        out.ancestry
    );
}

/// An own module whose name QED cannot use as a path (`Badα`) adds `Bad.contra : False` without
/// the kernel. A module the build left is either replayed or the run faults; it is never left out.
#[test]
fn n11_module_name_left_out() {
    let Some(out) = attempt_project("n11_module_name_left_out", |_, _, _| {}) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    non_pass(&out.attestation, Some(RunResult::Fault), "Badα");
}

/// Compile `src` (under `root`) with the environment's `lean` into `out`, with `lean_path` before
/// the toolchain's library.
fn compile(env: &Environment, root: &Path, src: &Path, out: &Path, lean_path: &[&Path]) {
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    let mut lp: Vec<String> = lean_path.iter().map(|p| p.display().to_string()).collect();
    lp.push(env.toolchain_dir.join("lib/lean").display().to_string());
    let o = std::process::Command::new(env.lean())
        .arg("-R")
        .arg(root)
        .arg("-o")
        .arg(out)
        .arg(src)
        .env("LEAN_PATH", lp.join(":"))
        .env(
            "PATH",
            format!("{}/bin:/usr/bin:/bin", env.toolchain_dir.display()),
        )
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "lean {}: {}{}",
        src.display(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
}

/// Whether the environment's counted kernels replay compiled modules (v4.33.1's profile).
fn replays_modules(env: &Environment) -> bool {
    env.kernels
        .iter()
        .any(|k| k.counts && k.input == qed_verify::env::KernelInput::Module)
}

/// SEC2-01, committed: `Fake`'s compiled module comes in three parts. Its first part, which Lean's
/// import reads, holds `Fake.bad : False` unchecked; its last part, which v4.33.1's `leanchecker`
/// and lean4lean replay, does not. At bcc6ea0 this listed `1 = 2` as verified on v4.33.1. A
/// repository that holds a compiled module is refused before the build.
#[test]
fn n12_split_module_parts() {
    let Some(out) = attempt_project("n12_split_module_parts", |env, _, proj| {
        let craft = proj.join("craft");
        let tmp = tempfile::tempdir().unwrap();
        let fake = tmp.path().join("Fake.olean");
        compile(env, &craft, &craft.join("Fake.lean"), &fake, &[]);
        let lib = proj.join(".lake/build/lib/lean");
        std::fs::create_dir_all(&lib).unwrap();
        let o = std::process::Command::new(env.lean())
            .arg("--run")
            .arg(fixtures().join("tools/SplitParts.lean"))
            .arg(&fake)
            .arg("Fake")
            .arg(lib.join("Fake"))
            .env(
                "PATH",
                format!("{}/bin:/usr/bin:/bin", env.toolchain_dir.display()),
            )
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        std::fs::remove_dir_all(&craft).unwrap();
    }) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    non_pass(
        &out.attestation,
        FAULT,
        "is a Lake build or package directory",
    );
    // Decided from the checkout alone: a refusal by the input policy, which neither the job's
    // retries nor a sweep runs again under the same verifier.
    assert_eq!(
        qed_core::refusal::of_run(&out.attestation.steps),
        Some(qed_core::refusal::INPUT_POLICY)
    );
}

/// The test environment with two packages of its own, `base` and `top` (`Top.thm : Base.foo = 0`),
/// compiled into `lib`, as the Mathlib environment has Mathlib and Batteries.
fn with_two_packages(env: &mut Environment, lib: &Path) {
    let src = fixtures().join("projects/n13_shadows_environment_root/env");
    compile(
        env,
        &src,
        &src.join("Base.lean"),
        &lib.join("Base.olean"),
        &[],
    );
    compile(
        env,
        &src,
        &src.join("Top.lean"),
        &lib.join("Top.olean"),
        &[lib],
    );
    env.lean_path.push(lib.to_path_buf());
    env.roots.extend(["Base".to_string(), "Top".to_string()]);
}

/// SEC2-02, committed: the project ships its own `Base` (`Base.foo = 1`) and a `P` compiled
/// against it and the environment's `Top`. With the run's library first on `LEAN_PATH`, every
/// import of `Base` took the run's copy, the environment's `Top` included, and `P.bad : False`
/// passed on v4.33.1 at bcc6ea0. Now the repository is refused before the build.
#[test]
fn n13_shadows_environment_root() {
    let Some(out) = attempt_project_in(
        "n13_shadows_environment_root",
        with_two_packages,
        |env, _, proj| {
            let env_lib = env.lean_path.last().unwrap().clone();
            let shadow = proj.join("shadow");
            let lib = proj.join(".lake/build/lib/lean");
            compile(
                env,
                &shadow,
                &shadow.join("Base.lean"),
                &lib.join("Base.olean"),
                &[],
            );
            compile(
                env,
                &shadow,
                &shadow.join("P.lean"),
                &lib.join("P.olean"),
                &[&lib, &env_lib],
            );
            std::fs::remove_dir_all(proj.join("env")).unwrap();
        },
    ) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    non_pass(
        &out.attestation,
        FAULT,
        "is a Lake build or package directory",
    );
}

/// SEC2-01 with nothing committed: Lake builds `Writer`, whose `#eval` writes `Fake` in parts and
/// a `P` that uses `Fake.bad` into the build's library. Where module kernels count, a module in
/// parts faults the run; where fresh kernels count, the module check refuses `Fake`, whose first
/// part says it is no module-system file; the export kernels read the module through Lean's own
/// import, which holds `Fake.bad`, and reject it.
#[test]
fn n14_parts_written_during_build() {
    let Some(out) = attempt_project("n14_parts_written_during_build", |_, _, _| {}) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    let (env, ..) = setup().unwrap();
    if replays_modules(&env) {
        non_pass(&out.attestation, FAULT, "a module in parts");
    } else if env.module_check_parts {
        // Where fresh kernels count, the module check reads the parts first and refuses a module
        // whose header disagrees with them (ADR 0048).
        non_pass(&out.attestation, FAIL, "a module's parts disagree");
    } else {
        non_pass(&out.attestation, FAIL, "kernel:");
    }
}

/// SEC2-02 with nothing committed: Lake builds `Writer`, whose `#eval` compiles a `Base` of the
/// project's own and a `P` against it and the environment's `Top`. A run module under a root of
/// the environment faults the run, on every toolchain.
#[test]
fn n15_root_written_during_build() {
    let Some(out) = attempt_project_in(
        "n15_root_written_during_build",
        with_two_packages,
        |env, _, proj| {
            let env_lib = env.lean_path.last().unwrap().display().to_string();
            let w = read(&proj.join("Writer.lean.in")).replace("@ENVLIB@", &env_lib);
            std::fs::write(proj.join("Writer.lean"), w).unwrap();
            std::fs::remove_file(proj.join("Writer.lean.in")).unwrap();
        },
    ) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    non_pass(
        &out.attestation,
        FAULT,
        "a library the environment provides",
    );
}

/// A project carries `comparator.json`: the challenge module states `Cmp.main` with `sorry` and the
/// solution module proves it under the same name. The run builds both modules, though neither is a
/// default target, compares the name, and records it in the attestation.
#[test]
fn a_projects_comparison_records_each_name() {
    let path = "projects/proof";
    let Some(out) = attempt_project_at(
        "a_projects_comparison_records_each_name",
        Some(path),
        &["comparator.json", "second.json"],
        |_, _| {},
        |env, _, repo| {
            let dir = repo.join(path);
            std::fs::create_dir_all(&dir).unwrap();
            for entry in std::fs::read_dir(repo).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_file() {
                    std::fs::rename(entry.path(), dir.join(entry.file_name())).unwrap();
                }
            }
            std::fs::copy(dir.join("comparator.json"), dir.join("second.json")).unwrap();
            std::fs::write(dir.join("lean-toolchain"), format!("{}\n", env.toolchain)).unwrap();
        },
    ) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    let a = &out.attestation;
    assert_eq!(a.claim.result, RunResult::Pass, "{}", a.claim.reason);
    assert!(
        matches!(&a.subject, qed_core::attestation::Subject::Project(p) if p.path.as_deref() == Some(path))
    );
    for step in a
        .steps
        .iter()
        .filter(|s| s.counts && s.kind == qed_core::run::StepKind::Kernel)
    {
        match step.outputs["input"].as_str() {
            Some("fresh") => assert_eq!(
                step.outputs["roots"],
                serde_json::json!(["QedRoot", "Challenge"])
            ),
            Some("module") => assert!(step.command.iter().any(|arg| arg == "Challenge")),
            Some("export") => {
                for (role, module) in [("challenge", "Challenge"), ("solution", "Solution")] {
                    let key = format!("{role}_exports");
                    let inputs = step.outputs[&key].as_array().unwrap();
                    assert_eq!(inputs.len(), 1);
                    assert_eq!(inputs[0]["module"], module);
                    for config in ["comparator.json", "second.json"] {
                        let evidence = a
                            .evidence
                            .exports
                            .iter()
                            .find(|e| e.role == format!("{role}:{config}"))
                            .unwrap();
                        assert_eq!(inputs[0]["export_sha256"], evidence.sha256);
                    }
                }
            }
            other => panic!("unrecognized kernel input {other:?}"),
        }
    }
    let c = &a.claim.comparisons;
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!(c[0].config, "comparator.json");
    assert_eq!(c[1].config, "second.json");
    assert_eq!(c[0].theorems, c[1].theorems);
    let listed = out
        .declarations
        .iter()
        .find(|d| d.hashes.name == "Cmp.main")
        .unwrap();
    assert_eq!(
        c[0].theorems[0].statement_sha256.as_ref(),
        Some(&listed.hashes.statement_sha256)
    );
    for role in ["challenge", "solution"] {
        assert_eq!(
            a.steps
                .iter()
                .filter(|s| s.name.starts_with(&format!("export:{role}:")))
                .count(),
            1
        );
    }
    assert_eq!(c[0].verdict, StepVerdict::Ok);
    assert_eq!(c[0].theorems[0].name, "Cmp.main");
    assert_eq!(c[0].theorems[0].verdict, StepVerdict::Ok);
    assert!(
        out.declarations.iter().all(|d| d.module != "Challenge"),
        "the challenge's sorry statements are never listed"
    );
    assert!(
        out.declarations
            .iter()
            .any(|d| d.hashes.name == "Cmp.extra")
    );
    assert!(out.declarations.iter().all(|d| {
        d.hashes.name != "Cmp.runtimeOnly" && d.hashes.name != "Cmp.InventoryChoice.ctorIdx._impl"
    }));
}

/// A harmless test kernel declines the challenge input alone. Structural acceptance of
/// the valid compiled module must never let that rejection through to a comparison.
#[test]
fn a_challenge_kernel_rejection_decides_the_project() {
    use qed_verify::env::KernelInput;
    for input in [KernelInput::Fresh, KernelInput::Module] {
        let Some(out) = attempt_project_in(
            "a_projects_comparison_records_each_name",
            |env, _| {
                env.module_check = Some(env.exporter.with_file_name("qed-modcheck"));
                let mut k = env.kernels[0].clone();
                k.name = "test-challenge-kernel".into();
                k.counts = true;
                k.input = input;
                k.shared_module_imports = input == KernelInput::Module;
                let placeholder = if input == KernelInput::Fresh {
                    "{root}"
                } else {
                    "{modules}"
                };
                k.argv = [
                    "/bin/sh",
                    "-c",
                    r#"for module do [ "$module" != Challenge ] || exit 1; done"#,
                    "test-kernel",
                    placeholder,
                ]
                .map(String::from)
                .to_vec();
                env.kernels = vec![k];
            },
            |_, _, _| {},
        ) else {
            eprintln!("QED_TEST_ENV not set; skipped");
            return;
        };
        let a = &out.attestation;
        non_pass(a, FAIL, "kernel:test-challenge-kernel");
        assert!(
            a.steps
                .iter()
                .any(|s| s.name == "check:challenge-modules" && s.verdict == StepVerdict::Ok)
        );
        assert!(a.steps.iter().any(
            |s| s.name == "kernel:test-challenge-kernel" && s.verdict == StepVerdict::Rejected
        ));
        assert_eq!(a.claim.comparisons[0].verdict, StepVerdict::Skipped);
    }
}

/// Both exported closures contain `Cmp.extra` as a dependency of their own declaration.
#[test]
fn a_comparison_must_name_a_theorem_of_the_challenge() {
    let Some(out) = attempt_project(
        "a_projects_comparison_records_each_name",
        |_, _, project| {
            let source = "import Main\ntheorem Cmp.main : 1 + 1 = 2 := Cmp.extra\n";
            for file in ["Challenge.lean", "Solution.lean"] {
                std::fs::write(project.join(file), source).unwrap();
            }
            let path = project.join("comparator.json");
            std::fs::write(&path, read(&path).replace("Cmp.main", "Cmp.extra")).unwrap();
        },
    ) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    non_pass(
        &out.attestation,
        FAULT,
        "challenge module does not declare Cmp.extra",
    );
    assert_eq!(
        out.attestation.claim.comparisons[0].theorems[0].verdict,
        StepVerdict::Fault
    );
}

/// The solution module declares `Cmp.main` with a weaker statement than the challenge's. The
/// project builds and its kernels accept everything, and the run still fails on the comparison.
#[test]
fn n16_comparison_weaker_statement() {
    let Some(out) = attempt_project("n16_comparison_weaker_statement", |_, _, _| {}) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    non_pass(&out.attestation, FAIL, "Cmp.main");
    let c = &out.attestation.claim.comparisons;
    assert_eq!(c[0].theorems[0].verdict, StepVerdict::Rejected, "{c:?}");
}

/// The candidate names the directory `proj`, which the repository holds as a link to a directory
/// outside the checkout. The run refuses the link before it reads or builds anything there.
#[test]
fn n17_project_directory_is_a_link() {
    let outside = readable_tempdir("qed-attack-outside-");
    let target = outside.path().to_path_buf();
    let Some(out) = attempt_project_at(
        "a_projects_comparison_records_each_name",
        Some("proj"),
        &[],
        |_, _| {},
        |env, _, repo| {
            copy_dir(repo, &target.join("copy"));
            std::fs::write(
                target.join("copy/lean-toolchain"),
                format!("{}\n", env.toolchain),
            )
            .unwrap();
            std::os::unix::fs::symlink(target.join("copy"), repo.join("proj")).unwrap();
        },
    ) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    non_pass(&out.attestation, FAULT, "is a link");
    assert!(
        !out.attestation
            .steps
            .iter()
            .any(|s| s.name == "build:project" && s.verdict == StepVerdict::Ok),
        "nothing was built through the link"
    );
}

/// What stops a module whose name list and constant list disagree: QED's module check, where
/// counted kernels read modules (`check:modules`, a rejection), and the exporter's own check of the
/// modules it imports elsewhere (a fault).
fn refused_by_the_module_check(out: &pipeline::RunOutput) {
    let a = &out.attestation;
    let checked = a.steps.iter().any(|s| s.name == "check:modules");
    non_pass(a, if checked { FAIL } else { FAULT }, "names and constants");
}

/// SEC3-01: nothing compiled is committed. Lake builds `Writer`, whose `#eval` swaps two constants
/// of `Fake` and keeps its name list. The module-replay kernels checked each constant under its own
/// name; every importer reads `Fake.b := ¬ Fake.b`, and `P.bad : False` passed on v4.33.1 at
/// b1165bc.
#[test]
fn n18_constants_swapped() {
    let Some(out) = attempt_project("n18_constants_swapped", |_, _, _| {}) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    refused_by_the_module_check(&out);
}

/// SEC3-02: `Fake.bad` declared twice in one module, a theorem with an unchecked proof of `False`
/// and then an axiom. The module-replay kernels kept the axiom, Lean's import the theorem, so
/// `Fake.bad` and `P.one_eq_two : 1 = 2` passed with no axiom on v4.33.1 at b1165bc.
#[test]
fn n19_name_twice() {
    let Some(out) = attempt_project("n19_name_twice", |_, _, _| {}) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    refused_by_the_module_check(&out);
}

/// A project whose modules compiled: a counted kernel rejected the theorem a module redeclares, so
/// the run fails on it.
fn refused_by_a_counted_kernel(out: &pipeline::RunOutput) {
    let a = &out.attestation;
    non_pass(a, FAIL, "kernel:");
    assert!(
        a.steps.iter().any(|s| s.name.starts_with("kernel:")
            && s.counts
            && s.verdict == StepVerdict::Rejected),
        "no counted kernel rejected it"
    );
}

/// stubbi/qed#176, as QedDupT and QedDupS in `deploy/lean/replay/fixtures`: `Dup` redeclares
/// `Dup.bad : False`, which its import `T2` proves with `sorry`, with a proof that does not check.
/// Lean's import keeps Dup's copy, so `P.one_eq_two : 1 = 2` rests on no axiom. Lean v4.33.1's
/// replay of `Dup` skips that theorem unchecked. Every counted kernel must check the copy that
/// importers load.
#[test]
fn n27_redeclared_theorem() {
    let Some(out) = attempt_project("n27_redeclared_theorem", |_, _, _| {}) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    refused_by_a_counted_kernel(&out);
}

/// stubbi/qed#176, as QedDupA in `deploy/lean/replay/fixtures`: `Dup` declares the theorem
/// `Ax.bad : False`, with a proof that does not check, where its import `A0` has `axiom Ax.bad :
/// False`. Lean's import keeps the theorem over the axiom, so `P.one_eq_two : 1 = 2` rests on no
/// axiom, and only a check of the theorem refuses it.
#[test]
fn n28_theorem_over_axiom() {
    let Some(out) = attempt_project("n28_theorem_over_axiom", |_, _, _| {}) else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    refused_by_a_counted_kernel(&out);
}

// The library replay (ADR 0048). A library image's own modules are checked once per image and
// kernel profile, root by root, with the checks a run's own modules get. Each case builds a small
// library, gives one module an attack's shape and replays the library: no root may pass with it.

/// The test environment with the library in `lib` as its own, in the profile a library image gets
/// (`Environment::library_profile`). `None`, and the case is skipped, without `QED_TEST_ENV` or
/// when its `qed-modcheck` cannot check a module's parts (`module_check_parts`).
fn library_env(lib: &Path) -> Option<Environment> {
    let path = std::env::var_os("QED_TEST_ENV")?;
    let core = Environment::load(Path::new(&path)).expect("load QED_TEST_ENV");
    if !core.module_check_parts {
        eprintln!("QED_TEST_ENV's qed-modcheck does not check parts; skipped");
        return None;
    }
    let mut env = core.clone();
    (env.kernel_profile, env.kernels) = core.library_profile().unwrap();
    env.id = "v4.33.1-library-test".into();
    env.lean_path = vec![lib.to_path_buf()];
    env.packages = BTreeMap::from([("library".to_string(), "0".repeat(40))]);
    env.images.insert(
        "environment".into(),
        format!("ghcr.io/stubbi/qed-env@sha256:{}", "0".repeat(64)),
    );
    Some(env)
}

/// Compile each `(path, source)` into `lib` in order, each against the ones before it. The path
/// has no extension; the module is named after it.
fn library_of(env: &Environment, lib: &Path, modules: &[(&str, &str)]) {
    let src = readable_tempdir("qed-library-src-");
    for (path, text) in modules {
        let file = src.path().join(format!("{path}.lean"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        let out = lib.join(format!("{path}.olean"));
        compile(env, src.path(), &file, &out, &[lib]);
    }
}

/// Run `tool` (under `fixtures/tools`) with Lean's interpreter.
fn lean_tool(env: &Environment, tool: &str, args: &[&str]) {
    let o = std::process::Command::new(env.lean())
        .arg("--run")
        .arg(fixtures().join("tools").join(tool))
        .args(args)
        .env(
            "PATH",
            format!("{}/bin:/usr/bin:/bin", env.toolchain_dir.display()),
        )
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// Build a library with `prepare`, then replay every root of it with at most `max` modules each.
fn replay_library(
    max: usize,
    prepare: impl FnOnce(&Environment, &Path),
) -> Option<Vec<pipeline::LibraryReplayRecord>> {
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let dir = readable_tempdir("qed-library-");
    let lib = dir.path().join("lib/lean");
    std::fs::create_dir_all(&lib).unwrap();
    let env = library_env(&lib)?;
    prepare(&env, &lib);
    let modules = qed_verify::library_replay::library_modules(&env).unwrap();
    let kernels = qed_verify::library_replay::ReplayKernels::of(&env, "test").unwrap();
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: "test".into(),
        export_sha256: String::new(),
        constants: BTreeMap::new(),
    };
    let sandbox = sandbox();
    let executor = LocalExecutor::new(sandbox);
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(blobs_dir.path());
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut records = Vec::new();
    for root in qed_verify::library_replay::split(&modules, max) {
        let work = readable_tempdir("qed-library-run-");
        let live = Live::default();
        let ctx = Context {
            env: &env,
            reference: &reference,
            reference_sha256: String::new(),
            executor: &executor,
            blobs: &blobs,
            observer: &live,
            work: work.path().to_path_buf(),
            run_id: "test".into(),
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
            analyzer: child_analysis(),
            modules: None,
        };
        let r = rt
            .block_on(pipeline::run_library_root(
                &ctx,
                &root,
                &kernels.sha256(),
                16 << 30,
            ))
            .unwrap();
        eprintln!("{}: {} {}", r.root, r.result.as_str(), r.reason);
        for s in &r.steps {
            eprintln!("  {} {} {}", s.name, s.verdict.as_str(), s.reason);
        }
        records.push(r);
    }
    Some(records)
}

/// The replay of `records` refuses the library: some root failed or faulted with `reason`.
fn library_refused(records: &[pipeline::LibraryReplayRecord], result: RunResult, reason: &str) {
    assert!(
        records
            .iter()
            .any(|r| r.result == result && r.reason.contains(reason)),
        "expected a {} root with {reason:?}: {:?}",
        result.as_str(),
        records
            .iter()
            .map(|r| (&r.root, r.result, &r.reason))
            .collect::<Vec<_>>()
    );
}

/// The root of `records` that holds `module` failed on the merits: the module check accepted every
/// module of it, and every counted kernel rejected the root with a kernel verdict.
fn rejected_by_every_counted_kernel(records: &[pipeline::LibraryReplayRecord], module: &str) {
    let r = records
        .iter()
        .find(|r| r.modules.iter().any(|m| m == module))
        .expect("a root holds the module");
    assert_eq!(r.result, RunResult::Fail, "{}: {}", r.root, r.reason);
    let check = r.steps.iter().find(|s| s.name == "check:modules").unwrap();
    assert_eq!(check.verdict, StepVerdict::Ok, "{}", check.reason);
    let kernels: Vec<_> = r
        .steps
        .iter()
        .filter(|s| s.name.starts_with("kernel:") && s.counts)
        .collect();
    assert!(!kernels.is_empty(), "no counted kernel ran");
    for s in kernels {
        assert_eq!(s.verdict, StepVerdict::Rejected, "{}: {}", s.name, s.reason);
        assert!(s.reason.contains("(kernel) "), "{}: {}", s.name, s.reason);
    }
}

const PLAIN: &str = "theorem Base.ok : True := trivial\n";
const SYSTEM: &str =
    "module\n\npublic theorem Sys.ok : True := trivial\ntheorem Sys.inner : True := trivial\n";
const USES: &str = "import Base\nimport Sys\ntheorem Use.ok : True := Base.ok\n";

/// A library of an ordinary module, a module of the module system (five parts), a module that
/// imports both, modules whose names need escapes, and an umbrella `Top` that declares nothing and
/// has more modules under it than a root holds: every root passes, with every counted kernel, and
/// `Top` is checked to declare nothing instead of being replayed with its modules.
#[test]
fn a_library_of_ordinary_and_module_system_modules_replays() {
    let Some(records) = replay_library(2, |env, lib| {
        library_of(
            env,
            lib,
            &[
                ("Base", PLAIN),
                ("Sys", SYSTEM),
                ("Use", USES),
                ("Top", "import Use\n"),
                ("Top/A", "import Top\ntheorem Top.a : True := Use.ok\n"),
                ("Top/B", "import Top.A\ntheorem Top.b : True := Top.a\n"),
                ("Top/C", "import Base\n"),
                // Names Lean reads back only with escapes, as Formal Conjectures has them.
                ("Lib/1", "import Base\ntheorem Lib.one : True := Base.ok\n"),
                (
                    "Lib/0805.3777/T",
                    "import Lib.«1»\ntheorem Lib.t : True := Lib.one\n",
                ),
            ],
        );
    }) else {
        return;
    };
    for r in &records {
        assert_eq!(r.result, RunResult::Pass, "{}: {}", r.root, r.reason);
    }
    let top = records
        .iter()
        .find(|r| r.declares_nothing.as_deref() == Some("Top"))
        .expect("Top is checked to declare nothing");
    assert_eq!(top.constants, Some(0));
    assert!(!top.steps.iter().any(|s| s.name.starts_with("kernel:")));
    let kernels: Vec<&str> = records
        .iter()
        .flat_map(|r| &r.steps)
        .filter(|s| s.name.starts_with("kernel:") && s.counts)
        .map(|s| s.verdict.as_str())
        .collect();
    assert!(
        !kernels.is_empty() && kernels.iter().all(|v| *v == "ok"),
        "{kernels:?}"
    );
}

/// A module whose name needs escapes is a kernel target of its own: the kernels and the module
/// check read `Lib.«1»` back as the module of `Lib/1.olean`.
#[test]
fn a_library_module_whose_name_needs_escapes_is_replayed_by_name() {
    let Some(records) = replay_library(1, |env, lib| {
        library_of(
            env,
            lib,
            &[
                ("Base", PLAIN),
                ("Lib/1", "import Base\ntheorem Lib.one : True := Base.ok\n"),
                (
                    "Lib/0805.3777/T",
                    "import Lib.«1»\ntheorem Lib.t : True := Lib.one\n",
                ),
            ],
        );
    }) else {
        return;
    };
    let roots: Vec<&str> = records.iter().map(|r| r.root.as_str()).collect();
    assert_eq!(roots, ["Base", "Lib.«0805.3777»", "Lib.«1»"]);
    for r in &records {
        assert_eq!(r.result, RunResult::Pass, "{}: {}", r.root, r.reason);
        assert!(
            r.steps
                .iter()
                .any(|s| s.name.starts_with("kernel:") && s.verdict == StepVerdict::Ok)
        );
    }
}

/// `Use` declares a theorem and has more modules under it than a root holds: QED cannot replay it
/// within a step, and says so (a fault, never a pass).
#[test]
fn a_module_with_too_many_modules_under_it_that_declares_something_faults() {
    let Some(records) = replay_library(2, |env, lib| {
        library_of(
            env,
            lib,
            &[
                ("Base", PLAIN),
                ("Use", "import Base\ntheorem Use.ok : True := Base.ok\n"),
                ("Use/A", "import Use\n"),
                ("Use/B", "import Use\n"),
                ("Use/C", "import Use\n"),
            ],
        );
    }) else {
        return;
    };
    library_refused(&records, RunResult::Fault, "Use declares 1 constants");
}

/// n12 inside a library: `Fake` in three `.olean` parts whose first part says it is no
/// module-system file and holds `Fake.bad : False` unchecked, with the IR parts beside it so that
/// every file a module of the module system has is there. Lean's import reads the first part, the
/// kernels the last; `qed-modcheck` refuses the module.
#[test]
fn l12_library_module_split_parts() {
    let Some(records) = replay_library(100, |env, lib| {
        library_of(env, lib, &[("Base", PLAIN), ("Sys", SYSTEM)]);
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("Fake.lean");
        std::fs::write(&src, "theorem Fake.ok : True := trivial\n").unwrap();
        let fake = tmp.path().join("Fake.olean");
        compile(env, tmp.path(), &src, &fake, &[]);
        let dst = lib.join("Fake");
        lean_tool(
            env,
            "SplitParts.lean",
            &[fake.to_str().unwrap(), "Fake", dst.to_str().unwrap()],
        );
        for ir in ["ir", "ir.sig"] {
            std::fs::copy(
                lib.join(format!("Sys.{ir}")),
                lib.join(format!("Fake.{ir}")),
            )
            .unwrap();
        }
    }) else {
        return;
    };
    library_refused(&records, RunResult::Fail, "a module's parts disagree");
}

/// A module of the module system whose private part imports `Base` and whose public parts import
/// nothing. Lean's import and lean4lean build the module's environment from its last part's
/// imports, `qed-leanchecker` from its first part's, so the counted kernels would check its
/// constants in environments no importer agrees on. Lean writes every part with one header; the
/// module check refuses parts whose imports differ.
#[test]
fn l12_library_parts_import_differently() {
    let Some(records) = replay_library(100, |env, lib| {
        library_of(env, lib, &[("Base", PLAIN), ("Sys", SYSTEM), ("Use", USES)]);
        let file = lib.join("Sys.olean");
        lean_tool(
            env,
            "ForgeModule.lean",
            &["private-imports", file.to_str().unwrap(), "Sys", "Base"],
        );
    }) else {
        return;
    };
    library_refused(&records, RunResult::Fail, "a module's parts disagree");
}

/// A module of the module system whose private part says it is not of the module system: the
/// module check refuses parts whose headers differ.
#[test]
fn l12_library_parts_disagree_on_the_module_system() {
    let Some(records) = replay_library(100, |env, lib| {
        library_of(env, lib, &[("Base", PLAIN), ("Sys", SYSTEM), ("Use", USES)]);
        let file = lib.join("Sys.olean");
        lean_tool(
            env,
            "ForgeModule.lean",
            &["private-not-module", file.to_str().unwrap(), "Sys"],
        );
    }) else {
        return;
    };
    library_refused(&records, RunResult::Fail, "a module's parts disagree");
}

/// n12 inside a library without the IR parts: a module with some parts but not all five faults
/// before any program reads it.
#[test]
fn l12_library_module_with_some_parts() {
    let Some(records) = replay_library(100, |env, lib| {
        library_of(env, lib, &[("Base", PLAIN)]);
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("Fake.lean");
        std::fs::write(&src, "theorem Fake.ok : True := trivial\n").unwrap();
        let fake = tmp.path().join("Fake.olean");
        compile(env, tmp.path(), &src, &fake, &[]);
        let dst = lib.join("Fake");
        lean_tool(
            env,
            "SplitParts.lean",
            &[fake.to_str().unwrap(), "Fake", dst.to_str().unwrap()],
        );
    }) else {
        return;
    };
    library_refused(&records, RunResult::Fault, "of the parts");
}

/// n18 inside a library: `Fake.a` and `Fake.b` swapped, the name list kept.
#[test]
fn l18_library_constants_swapped() {
    let Some(records) = replay_library(100, |env, lib| {
        library_of(
            env,
            lib,
            &[(
                "Fake",
                "def Fake.b : Prop := True\ndef Fake.a : Prop := ¬ Fake.b\n",
            )],
        );
        let file = lib.join("Fake.olean");
        lean_tool(
            env,
            "ForgeModule.lean",
            &["swap", file.to_str().unwrap(), "Fake", "Fake.a", "Fake.b"],
        );
    }) else {
        return;
    };
    library_refused(&records, RunResult::Fail, "names and constants");
}

/// n19 inside a library: `Fake.bad` declared twice, a theorem of `False` and then an axiom.
#[test]
fn l19_library_name_twice() {
    let Some(records) = replay_library(100, |env, lib| {
        library_of(env, lib, &[("Fake", "theorem Fake.ok : True := trivial\n")]);
        let file = lib.join("Fake.olean");
        lean_tool(
            env,
            "ForgeModule.lean",
            &["twice", file.to_str().unwrap(), "Fake", "Fake.bad"],
        );
    }) else {
        return;
    };
    library_refused(&records, RunResult::Fail, "names and constants");
}

/// l01 inside a library: `Fake`, a plain module, gains `Fake.bad : False := True.intro` in its names
/// and its constants alike, as a compromised build of the library could write it. Nothing about
/// the module's layout is wrong, so the module check accepts it; every counted kernel must reject
/// it on the merits, and the root fails.
#[test]
fn l01_library_module_adds_false() {
    let Some(records) = replay_library(100, |env, lib| {
        library_of(
            env,
            lib,
            &[
                ("Base", PLAIN),
                ("Fake", "import Base\ntheorem Fake.ok : True := Base.ok\n"),
                ("Use", "import Fake\ntheorem Use.ok : True := Fake.ok\n"),
            ],
        );
        let file = lib.join("Fake.olean");
        lean_tool(
            env,
            "ForgeModule.lean",
            &["add", file.to_str().unwrap(), "Fake", "Fake.bad"],
        );
    }) else {
        return;
    };
    rejected_by_every_counted_kernel(&records, "Fake");
}

/// l01 in a module of the module system: `Sys`'s `.olean` and `.olean.server` stay byte for byte as
/// Lean wrote them, and only `.olean.private`, the part the kernels replay, gains
/// `Sys.bad : False := True.intro`. An importer that elaborates against the public part never sees
/// it. The module check accepts the module; every counted kernel must reject it.
#[test]
fn l01_library_private_part_adds_false() {
    let Some(records) = replay_library(100, |env, lib| {
        library_of(env, lib, &[("Base", PLAIN), ("Sys", SYSTEM), ("Use", USES)]);
        let file = lib.join("Sys.olean");
        let public = std::fs::read(&file).unwrap();
        lean_tool(
            env,
            "ForgeModule.lean",
            &["add-private", file.to_str().unwrap(), "Sys", "Sys.bad"],
        );
        assert_eq!(std::fs::read(&file).unwrap(), public, "the public part");
    }) else {
        return;
    };
    rejected_by_every_counted_kernel(&records, "Sys");
}
