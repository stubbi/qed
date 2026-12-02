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

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use qed_core::attestation::Attestation;
use qed_core::blob::LocalBlobStore;
use qed_core::run::{RunResult, StepVerdict};
use qed_verify::env::{Environment, Reference};
use qed_verify::local::Sandbox;
use qed_verify::pipeline::{self, Context, LocalExecutor, NoObserver};
use qed_verify::spec::{PairSpec, PairStyle, SUBMISSION, SourceFile};

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn setup() -> Option<(Environment, Reference, String, Sandbox)> {
    let path = std::env::var("QED_TEST_ENV").ok()?;
    let env = Environment::load(Path::new(&path)).ok()?;
    let (r, sha) = Reference::load(&env.reference).ok()?;
    let sandbox = if Sandbox::available() {
        Sandbox::Bwrap
    } else {
        Sandbox::None
    };
    Some((env, r, sha, sandbox))
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Run `proof` against `statement` (declaring `QED.Statement.main` in module `QedStatement`).
fn attempt(statement: &Path, proof: &Path, timeout: Option<u64>) -> Option<Attestation> {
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
    let executor = LocalExecutor::new(sandbox);
    let ctx = Context {
        env: &env,
        reference: &reference,
        reference_sha256,
        executor: &executor,
        blobs: &blobs,
        observer: &NoObserver,
        work: work.path().to_path_buf(),
        run_id: "test".into(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: 0,
        limits: Default::default(),
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let a = rt
        .block_on(pipeline::run_pair(&ctx, &spec))
        .unwrap()
        .attestation;
    assert!(a.check_seal(), "every attestation is sealed");
    eprintln!(
        "{}: {} — {}",
        spec.external_id,
        a.claim.result.as_str(),
        a.claim.reason
    );
    Some(a)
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
    "none of the expected theorem names"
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
    "export"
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
}
