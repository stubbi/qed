//! Pairs for `analyze_child.rs` and `analyze_memory.rs`: shell scripts stand in for `lean`,
//! `qed-export` and two export kernels, as in `module_reuse.rs`, so a pair runs through the real
//! pipeline without Lean. Everything else is QED's own code: the steps, the analysis of the
//! exports, the files the export kernels check, keeping the exports, and the verdict.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use qed_core::attestation::Attestation;
use qed_core::blob::LocalBlobStore;
use qed_core::run::{RunResult, StepRecord};
use qed_verify::env::{Environment, KernelInput, KernelSpec, Reference};
use qed_verify::local::Sandbox;
use qed_verify::pipeline::{self, Analyzer, Context, LocalExecutor, NoObserver, RunOutput};
use qed_verify::spec::{PairSpec, PairStyle, SUBMISSION, SourceFile};

pub const META: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"fake","version":"4.33.1"}}}"#;

/// Expressions 0 to 4, of which 4 is `∀ p : Prop, p → p` with the names `p` (4) and `h` (5).
pub const IDENTITY_TYPE: &str = r#"{"ie":0,"sort":0}
{"ie":1,"bvar":0}
{"ie":2,"bvar":1}
{"ie":3,"forallE":{"name":5,"type":1,"body":2,"binderInfo":"default"}}
{"ie":4,"forallE":{"name":4,"type":0,"body":3,"binderInfo":"default"}}"#;

/// `fun p h => h`, expression 6, after [`IDENTITY_TYPE`].
pub const IDENTITY_PROOF: &str = r#"{"ie":5,"lam":{"name":5,"type":1,"body":1,"binderInfo":"default"}}
{"ie":6,"lam":{"name":4,"type":0,"body":5,"binderInfo":"default"}}"#;

/// The names 1 to 5: `QED`, a name under it, as name 3 `QED.<second>.<third>` or, without a third,
/// `QED.<second>`, then `p` and `h`.
pub fn names(second: &str, third: Option<&str>) -> String {
    let own = match third {
        Some(t) => format!(
            r#"{{"in":2,"str":{{"pre":1,"str":"{second}"}}}}
{{"in":3,"str":{{"pre":2,"str":"{t}"}}}}"#
        ),
        None => format!(
            r#"{{"in":2,"str":{{"pre":1,"str":"x"}}}}
{{"in":3,"str":{{"pre":1,"str":"{second}"}}}}"#
        ),
    };
    format!(
        r#"{{"in":1,"str":{{"pre":0,"str":"QED"}}}}
{own}
{{"in":4,"str":{{"pre":0,"str":"p"}}}}
{{"in":5,"str":{{"pre":0,"str":"h"}}}}"#
    )
}

/// The challenge: `QED.Statement.main : ∀ p : Prop, p → p`, stated as an axiom.
pub fn challenge() -> String {
    format!(
        "{META}\n{}\n{IDENTITY_TYPE}\n{}\n",
        names("Statement", Some("main")),
        r#"{"axiom":{"name":3,"levelParams":[],"type":4,"isUnsafe":false}}"#
    )
}

/// A solution whose theorem 3 (`QED.solution`, or `QED.Statement.main` when `same_name`) has the
/// type `ty` and the value `value`, after the extra lines `extra`.
pub fn solution(same_name: bool, extra: &str, ty: u32, value: u32) -> String {
    let names = if same_name {
        names("Statement", Some("main"))
    } else {
        names("solution", None)
    };
    format!(
        "{META}\n{names}\n{IDENTITY_TYPE}\n{IDENTITY_PROOF}\n{extra}{{\"thm\":{{\"name\":3,\"levelParams\":[],\"type\":{ty},\"value\":{value},\"all\":[3]}}}}\n"
    )
}

/// One pair: the exports the fake exporter prints, and what the spec asks.
pub struct Case {
    pub name: &'static str,
    pub challenge: String,
    pub solution: String,
    pub style: PairStyle,
    pub target: &'static str,
    pub theorem_names: Vec<String>,
    /// The largest export the run keeps in its blob store.
    pub keep_exports_up_to: u64,
    /// The toolchain's own constants, by name, as the reference table has them.
    pub reference: BTreeMap<String, String>,
    pub result: RunResult,
}

/// A toolchain of shell scripts that prints `case`'s exports, under `root`.
pub fn toolchain(root: &Path, case: &Case) -> (Environment, Reference) {
    let tc = root.join("tc");
    std::fs::create_dir_all(tc.join("bin")).unwrap();
    std::fs::create_dir_all(tc.join("lib/lean")).unwrap();
    std::fs::create_dir_all(root.join("tools")).unwrap();
    std::fs::write(root.join("ch.ndjson"), &case.challenge).unwrap();
    std::fs::write(root.join("sol.ndjson"), &case.solution).unwrap();
    std::fs::write(
        root.join("ch.jsonl"),
        r#"{"parts":["QED","Statement","main"],"module":"QedStatement","line":3,"doc":"Every proposition implies itself.","binders":[["p","default"],["h","default"]]}
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("sol.jsonl"),
        r#"{"parts":["QED","solution"],"module":"QedSubmission","line":2}
"#,
    )
    .unwrap();
    let script = |path: PathBuf, body: &str| {
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
    };
    // lean -R <root> -o <out> <src>
    script(
        tc.join("bin/lean"),
        "{ echo compiled; cat \"$5\"; } > \"$4\"",
    );
    let r = root.display();
    script(
        root.join("tools/qed-export"),
        &format!(
            r#"while [ "$#" -gt 0 ]; do
  case "$1" in
    --describe-out) describe="$2"; shift 2 ;;
    --also) shift 2 ;;
    *) last="$1"; shift ;;
  esac
done
if [ "$last" = {SUBMISSION} ]; then
  cat {r}/sol.jsonl > "$describe"; cat {r}/sol.ndjson
else
  cat {r}/ch.jsonl > "$describe"; cat {r}/ch.ndjson
fi"#
        ),
    );
    script(root.join("tools/kernel"), "test -f \"$1\"");
    let kernel = |name: &str, standard_axioms_only| KernelSpec {
        name: name.into(),
        input: KernelInput::Export,
        argv: vec![
            root.join("tools/kernel").display().to_string(),
            "{export}".into(),
        ],
        shared_module_imports: false,
        from: "fake".into(),
        version: "1".into(),
        counts: true,
        note: String::new(),
        toolchain_dir: None,
        standard_axioms_only,
        family: Some(name.into()),
        own: false,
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
        module_check: None,
        module_check_parts: false,
        reference: root.join("reference.json"),
        kernel_profile: "fake-export".into(),
        kernels: vec![kernel("all-axioms", false), kernel("standard-axioms", true)],
        comparator: None,
        images: BTreeMap::new(),
        // Each analysis child has this long; a debug build parses a large export slowly.
        step_timeout_secs: 1800,
    };
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: "fake".into(),
        export_sha256: String::new(),
        constants: case.reference.clone(),
    };
    (env, reference)
}

pub fn spec(case: &Case) -> PairSpec {
    PairSpec {
        source: "analyze-child".into(),
        external_id: case.name.into(),
        origin: None,
        challenge: vec![SourceFile {
            module: "QedStatement".into(),
            path: "Statement.lean".into(),
            text: "axiom QED.Statement.main : ∀ p : Prop, p → p\n".into(),
        }],
        solution: SourceFile {
            module: SUBMISSION.into(),
            path: "Proof.lean".into(),
            text: "import QedStatement\ntheorem QED.solution : ∀ p : Prop, p → p := fun _ h => h\n"
                .into(),
        },
        target: case.target.into(),
        target_module: "QedStatement".into(),
        candidates: vec!["QED.solution".into()],
        style: case.style,
        theorem_names: case.theorem_names.clone(),
    }
}

/// The analysis as the worker runs it: children of the `qed-verify` binary.
pub fn child(memory_bytes: u64) -> Analyzer {
    Analyzer::child(
        env!("CARGO_BIN_EXE_qed-verify").into(),
        memory_bytes,
        pipeline::analyze::DEFAULT_AT_ONCE,
    )
}

/// `case` through the whole pipeline, its exports parsed where `analyzer` parses them, in a work
/// directory of its own under `root`.
pub async fn run(
    root: &Path,
    env: &Environment,
    reference: &Reference,
    case: &Case,
    analyzer: &Analyzer,
) -> RunOutput {
    let work = tempfile::Builder::new()
        .prefix("work-")
        .tempdir_in(root)
        .unwrap();
    std::fs::set_permissions(
        work.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let blobs = LocalBlobStore::new(root.join("blobs"));
    let executor = LocalExecutor::new(Sandbox::None);
    let ctx = Context {
        env,
        reference,
        reference_sha256: String::new(),
        executor: &executor,
        blobs: &blobs,
        observer: &NoObserver,
        work: work.path().to_path_buf(),
        run_id: "analyze-child".into(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: case.keep_exports_up_to,
        limits: Default::default(),
        allow_shared_module_replay: false,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        library_replay: None,
        analyzer,
        modules: None,
    };
    pipeline::run_pair(&ctx, &spec(case)).await.unwrap()
}

pub fn step<'a>(a: &'a Attestation, name: &str) -> &'a StepRecord {
    a.steps
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no step {name}"))
}
