//! Module records: compiled Lean modules that a QED run built and every counted kernel of that
//! run replayed, found by a key over what went into the build (ADR 0023).
//!
//! Everything here is a function of a sealed attestation or of the build's inputs, so anyone can
//! recompute a key or check a record from the attestation alone.

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::attestation::{Attestation, Subject};
use crate::canonical;
use crate::listing;
use crate::run::{StepKind, StepRecord, StepVerdict};

/// The schema of the key's canonical JSON. A change to how a build step compiles a module (its
/// command, its search path) is a new schema, so that no record of the old build is found.
pub const KEY_SCHEMA: &str = "qed.module-key/v1";

/// The largest compiled module QED records. A challenge module of the measured batch compiled to
/// well under 1 MiB; the limit keeps a download and a blob read small.
pub const MAX_COMPILED_BYTES: u64 = 64 << 20;

/// The most modules a key may name as imports: a pair has at most 16 challenge modules (ADR 0017).
pub const MAX_IMPORTS: usize = 64;

/// The longest module name and environment id a key takes.
pub const MAX_NAME_BYTES: usize = 512;

/// The prefix of a challenge module's build step: `build:challenge:<module>`.
pub const BUILD_STEP_PREFIX: &str = "build:challenge:";

/// Outputs of a build step that reused a module instead of building it.
pub const REUSED_FROM: &str = "reused_from";
pub const REUSED_VERIFICATION: &str = "reused_verification";
/// Output of a build step: the module's key.
pub const MODULE_KEY: &str = "module_key";
/// Output of a build step whose compiler wrote files besides the one module the run seals.
pub const UNSEALED_PARTS: &str = "unsealed_parts";
/// Output of a build step that ran because a record could not be used, with the reason.
pub const REUSE_REFUSED: &str = "reuse_refused";

/// What a compiled module depends on, and so what finds it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyInputs {
    /// The environment id: the toolchain, its libraries and their revisions.
    pub environment: String,
    /// The environment's library image, by digest (`images.environment` in the attestation), or
    /// empty when the environment has none. Its compiled modules are what an import of the library
    /// reads, and the environment id names only the library's revisions.
    #[serde(default)]
    pub environment_image: String,
    /// SHA-256 of the `lean` binary that compiled it, as the attestation's tool `lean` names it.
    pub lean_sha256: String,
    /// The Lean module name, such as `Statements.S_1`.
    pub module: String,
    /// SHA-256 of the module's source file.
    pub source_sha256: String,
    /// The compiled SHA-256 of each module the run sealed before this one, in build order: what
    /// the build could import from the run.
    pub imports: Vec<String>,
}

/// Whether `s` is a SHA-256 as QED writes it: 64 lowercase hexadecimal digits.
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl KeyInputs {
    /// The key: the SHA-256 of the RFC 8785 canonical JSON of the schema and the six inputs.
    pub fn key(&self) -> String {
        let v = json!({
            "schema": KEY_SCHEMA,
            "environment": self.environment,
            "environment_image": self.environment_image,
            "lean_sha256": self.lean_sha256,
            "module": self.module,
            "source_sha256": self.source_sha256,
            "imports": self.imports,
        });
        // Strings and arrays of strings only: canonical JSON refuses nothing here.
        canonical::sha256_of(&v).unwrap_or_default()
    }

    /// Why these inputs cannot name a module, for a person or an agent; `None` when they can.
    pub fn problem(&self) -> Option<String> {
        if self.environment.is_empty() || self.environment.len() > MAX_NAME_BYTES {
            return Some(format!(
                "environment must be an environment id of 1 to {MAX_NAME_BYTES} bytes"
            ));
        }
        if self.environment_image.len() > MAX_NAME_BYTES {
            return Some(format!(
                "environment_image must be an image reference of at most {MAX_NAME_BYTES} bytes"
            ));
        }
        if self.module.is_empty()
            || self.module.len() > MAX_NAME_BYTES
            || !self.module.split('.').all(|p| {
                !p.is_empty()
                    && p.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '\'')
            })
        {
            return Some(
                "module must be a Lean module name of ASCII letters, digits, _ and ', such as Statements.S_1"
                    .into(),
            );
        }
        if !is_sha256(&self.lean_sha256) {
            return Some("lean_sha256 must be 64 lowercase hexadecimal digits".into());
        }
        if !is_sha256(&self.source_sha256) {
            return Some("source_sha256 must be 64 lowercase hexadecimal digits".into());
        }
        if self.imports.len() > MAX_IMPORTS {
            return Some(format!("imports may name at most {MAX_IMPORTS} modules"));
        }
        if !self.imports.iter().all(|i| is_sha256(i)) {
            return Some(
                "each import must be a compiled module's SHA-256, 64 lowercase hexadecimal digits"
                    .into(),
            );
        }
        None
    }
}

/// A challenge module as a pair's attestation records its build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltModule {
    /// The step's position in the run.
    pub idx: u32,
    /// `build:challenge:<module>`.
    pub step: String,
    pub inputs: KeyInputs,
    pub key: String,
    pub compiled_sha256: String,
    /// The attestation of the earlier run that built it, when this run reused it.
    pub reused_from: Option<String>,
    /// The compiler wrote files besides the module the run sealed.
    pub unsealed_parts: bool,
    /// The build ran where it could read nothing of the run but its own source and the modules
    /// sealed before it ([`JOB_SANDBOX_PREFIX`]).
    pub isolated: bool,
}

fn output_str<'a>(s: &'a StepRecord, k: &str) -> Option<&'a str> {
    s.outputs.get(k).and_then(|v| v.as_str())
}

/// The SHA-256 of the `lean` binary an attestation names.
pub fn lean_sha256(a: &Attestation) -> Option<&str> {
    a.environment
        .tools
        .iter()
        .find(|t| t.name == "lean")
        .map(|t| t.sha256.as_str())
        .filter(|s| is_sha256(s))
}

/// The library image an attestation's environment names, or "" when it has none.
pub fn environment_image(a: &Attestation) -> &str {
    a.environment
        .images
        .get(ENVIRONMENT_IMAGE)
        .map(String::as_str)
        .unwrap_or("")
}

/// The role of an environment's library image in `images`.
pub const ENVIRONMENT_IMAGE: &str = "environment";

/// The sandbox of a step the Kubernetes executor ran: a Job that mounts the step's own paths and
/// nothing else of the run. A local sandbox (`bwrap`, `none`) shows a build the whole run, so its
/// modules are never recorded.
pub const JOB_SANDBOX_PREFIX: &str = "job:";

/// The sandbox of a step a batch pod ran (ADR 0046): a Job shared by several members of one
/// account's pair group, each member in a sandbox of its own. A build there reads only its own
/// paths, but another member of the pod runs before its outputs are copied back, so a member that
/// got out of its own sandbox could change them. Its modules are never recorded for reuse, which
/// would reach every account's runs of that source (ADR 0023).
pub const BATCH_SANDBOX_PREFIX: &str = "batch:";

/// The challenge modules a pair's run sealed, in build order, each with its key. The list ends at
/// the first module that was not sealed: a later module's key needs every earlier one's.
pub fn challenge_modules(a: &Attestation) -> Vec<BuiltModule> {
    let Subject::Pair(p) = &a.subject else {
        return vec![];
    };
    let Some(lean) = lean_sha256(a) else {
        return vec![];
    };
    let mut out: Vec<BuiltModule> = Vec::new();
    for input in p.inputs.iter().filter(|i| i.role == "challenge") {
        let name = format!("{BUILD_STEP_PREFIX}{}", input.module);
        let Some(s) = a.steps.iter().find(|s| s.name == name) else {
            break;
        };
        let Some(compiled) = output_str(s, "olean_sha256").filter(|c| is_sha256(c)) else {
            break;
        };
        if s.verdict != StepVerdict::Ok || s.kind != StepKind::Build {
            break;
        }
        let inputs = KeyInputs {
            environment: a.environment.id.clone(),
            environment_image: environment_image(a).to_string(),
            lean_sha256: lean.to_string(),
            module: input.module.clone(),
            source_sha256: input.sha256.clone(),
            imports: out.iter().map(|m| m.compiled_sha256.clone()).collect(),
        };
        out.push(BuiltModule {
            idx: s.idx,
            step: name,
            key: inputs.key(),
            inputs,
            compiled_sha256: compiled.to_string(),
            reused_from: output_str(s, REUSED_FROM).map(String::from),
            unsealed_parts: s.outputs.contains_key(UNSEALED_PARTS),
            isolated: s.sandbox.starts_with(JOB_SANDBOX_PREFIX),
        });
    }
    out
}

/// Whether every counted kernel of the run accepted its modules: each counted kernel step is `ok`
/// and replayed the run's compiled modules (`input` `module` or `fresh`), and `check:modules`
/// passed. An export kernel checks only what the solution's export reaches, never a whole module.
pub fn kernels_accepted_modules(a: &Attestation) -> bool {
    let counted: Vec<&StepRecord> = a
        .steps
        .iter()
        .filter(|s| s.kind == StepKind::Kernel && s.counts)
        .collect();
    let checked = a
        .steps
        .iter()
        .any(|s| s.name == "check:modules" && s.verdict == StepVerdict::Ok);
    checked
        && !counted.is_empty()
        && counted.iter().all(|s| {
            s.verdict == StepVerdict::Ok
                && matches!(output_str(s, "input"), Some("module" | "fresh"))
        })
}

/// The modules QED records from a run: those it built itself, as Kubernetes Jobs, with nothing
/// left unsealed, in an ordinary run of QED's own whose counted kernels all accepted them.
/// Private research dependency trials use a separate identity and record no v1 modules.
pub fn recordable(a: &Attestation) -> Vec<BuiltModule> {
    if a.research_dependency.is_some()
        || (a.claim.result != crate::run::RunResult::Pass
            && a.steps
                .iter()
                .any(|step| step.name == crate::attestation::DEPENDENCY_BASE_CAPTURE_STEP))
        || a.run.runner != "qed"
        || !a.check_seal()
        || !kernels_accepted_modules(a)
    {
        return vec![];
    }
    challenge_modules(a)
        .into_iter()
        .filter(|m| m.reused_from.is_none() && !m.unsealed_parts && m.isolated)
        .collect()
}

/// What a record says of the kernels, and nothing more: `kernels_accepted` when the kernels that
/// accepted the run's modules meet the listing rule's kernel count (the toolchain's own checker and
/// one of another family, with no library taken as given), else `unchecked`. A module may still
/// declare axioms or contain `sorry`: this is no theorem status.
pub fn status(a: &Attestation) -> &'static str {
    match listing::judge(&[], &listing::counted_kernels(a)).status {
        "verified" => KERNELS_ACCEPTED,
        _ => "unchecked",
    }
}

/// The status of a record whose kernels met the listing rule's kernel count.
pub const KERNELS_ACCEPTED: &str = "kernels_accepted";

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::attestation::{
        Claim, DeclarationsDigest, EnvironmentRecord, Evidence, InputFile, PairSubject, RunInfo,
        SCHEMA, Tool,
    };
    use crate::run::RunResult;

    const LEAN: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const SRC_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SRC_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const OLEAN_A: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const OLEAN_B: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

    fn inputs() -> KeyInputs {
        KeyInputs {
            environment: "v4.33.1-fc-9097e2f9".into(),
            environment_image: String::new(),
            lean_sha256: LEAN.into(),
            module: "Statements.A".into(),
            source_sha256: SRC_A.into(),
            imports: vec![],
        }
    }

    /// The key is the SHA-256 of exactly this text: keys sorted, no whitespace (RFC 8785). Anyone
    /// can compute it with `printf '%s' … | sha256sum`.
    #[test]
    fn the_key_is_the_sha256_of_the_canonical_inputs() {
        let i = KeyInputs {
            imports: vec![OLEAN_A.into()],
            ..inputs()
        };
        let text = format!(
            r#"{{"environment":"v4.33.1-fc-9097e2f9","environment_image":"","imports":["{OLEAN_A}"],"lean_sha256":"{LEAN}","module":"Statements.A","schema":"qed.module-key/v1","source_sha256":"{SRC_A}"}}"#
        );
        assert_eq!(i.key(), crate::sha256_hex(text.as_bytes()));
        assert!(is_sha256(&i.key()));
    }

    #[test]
    fn every_input_changes_the_key() {
        let base = inputs();
        let k = base.key();
        assert_eq!(k, inputs().key(), "the key is deterministic");
        let changed = [
            KeyInputs {
                environment: "v4.33.1-core".into(),
                ..inputs()
            },
            KeyInputs {
                environment_image: "ghcr.io/stubbi/qed-env@sha256:1".into(),
                ..inputs()
            },
            KeyInputs {
                lean_sha256: OLEAN_B.into(),
                ..inputs()
            },
            KeyInputs {
                module: "Statements.B".into(),
                ..inputs()
            },
            KeyInputs {
                source_sha256: SRC_B.into(),
                ..inputs()
            },
            KeyInputs {
                imports: vec![OLEAN_A.into()],
                ..inputs()
            },
        ];
        for c in &changed {
            assert_ne!(c.key(), k, "{c:?}");
        }
        let ab = KeyInputs {
            imports: vec![OLEAN_A.into(), OLEAN_B.into()],
            ..inputs()
        };
        let ba = KeyInputs {
            imports: vec![OLEAN_B.into(), OLEAN_A.into()],
            ..inputs()
        };
        assert_ne!(ab.key(), ba.key(), "the order of imports is build order");
    }

    #[test]
    fn inputs_that_cannot_name_a_module_are_refused() {
        assert_eq!(inputs().problem(), None);
        for (bad, says) in [
            (
                KeyInputs {
                    source_sha256: SRC_A.to_uppercase(),
                    ..inputs()
                },
                "source_sha256",
            ),
            (
                KeyInputs {
                    lean_sha256: "abc".into(),
                    ..inputs()
                },
                "lean_sha256",
            ),
            (
                KeyInputs {
                    module: "../etc".into(),
                    ..inputs()
                },
                "module",
            ),
            (
                KeyInputs {
                    imports: vec!["x".into()],
                    ..inputs()
                },
                "import",
            ),
            (
                KeyInputs {
                    imports: vec![OLEAN_A.into(); MAX_IMPORTS + 1],
                    ..inputs()
                },
                "at most",
            ),
            (
                KeyInputs {
                    environment: String::new(),
                    ..inputs()
                },
                "environment",
            ),
        ] {
            let p = bad.problem().expect("refused");
            assert!(p.contains(says), "{p}");
        }
    }

    fn step(idx: u32, name: &str, kind: StepKind, outputs: serde_json::Value) -> StepRecord {
        StepRecord {
            idx,
            name: name.into(),
            kind,
            command: vec![],
            image: "local:x".into(),
            sandbox: "job:gvisor-qed".into(),
            started_at: "2026-12-07T00:00:00Z".into(),
            finished_at: "2026-12-07T00:00:01Z".into(),
            wall_ms: 1,
            cpu_ms: 1,
            peak_memory_bytes: 1,
            exit_code: Some(0),
            signal: None,
            verdict: StepVerdict::Ok,
            counts: true,
            reason: String::new(),
            log: None,
            outputs: serde_json::from_value(outputs).unwrap(),
        }
    }

    fn kernel(idx: u32, name: &str, input: &str, own: bool, family: &str) -> StepRecord {
        step(
            idx,
            name,
            StepKind::Kernel,
            json!({"input": input, "own": own, "family": family}),
        )
    }

    /// A pair's attestation: two challenge modules, the second built after the first, two counted
    /// module kernels.
    fn pair(steps: Vec<StepRecord>) -> Attestation {
        let input = |module: &str, sha: &str, role: &str| InputFile {
            role: role.into(),
            module: module.into(),
            path: format!("{module}.lean"),
            sha256: sha.into(),
            bytes: 10,
        };
        let result = RunResult::of_steps(&steps);
        Attestation {
            schema: SCHEMA.into(),
            research_dependency: None,
            library_replay: None,
            subject: Subject::Pair(PairSubject {
                source: "s".into(),
                external_id: "e".into(),
                origin: None,
                inputs: vec![
                    input("Statements.A", SRC_A, "challenge"),
                    input("Statements.B", SRC_B, "challenge"),
                    input("QedSubmission", SRC_B, "solution"),
                ],
                target: "Statements.B.main".into(),
                target_module: "Statements.B".into(),
                candidates: vec![],
            }),
            environment: EnvironmentRecord {
                id: "v4.33.1-core".into(),
                toolchain: "leanprover/lean4:v4.33.1".into(),
                lean_githash: String::new(),
                packages: BTreeMap::new(),
                images: BTreeMap::new(),
                tools: vec![Tool {
                    name: "lean".into(),
                    version: "v4.33.1".into(),
                    sha256: LEAN.into(),
                    from: "leanprover/lean4:v4.33.1".into(),
                }],
                verifier: "qed-verify test".into(),
                verifier_sha256: String::new(),
                kernel_profile: "test".into(),
                library: None,
            },
            evidence: Evidence {
                exports: vec![],
                declarations: DeclarationsDigest {
                    count: 0,
                    sha256: String::new(),
                },
                reference_constants: 0,
                reference_sha256: String::new(),
            },
            claim: Claim {
                result,
                reason: String::new(),
                polarity: None,
                theorem: None,
                target: None,
                axioms: vec![],
                conditional: false,
                kernels: BTreeMap::new(),
                comparisons: vec![],
            },
            steps,
            run: RunInfo {
                runner: "qed".into(),
                operated_by: "qed".into(),
                run_id: "r".into(),
                started_at: "2026-12-07T00:00:00Z".into(),
                finished_at: "2026-12-07T00:01:00Z".into(),
                host: "h".into(),
                limits: BTreeMap::new(),
            },
            export_check: None,
            attestation_sha256: String::new(),
        }
        .seal()
        .unwrap()
    }

    fn steps(b_outputs: serde_json::Value) -> Vec<StepRecord> {
        vec![
            step(0, "fetch:inputs", StepKind::Fetch, json!({})),
            step(
                1,
                "build:challenge:Statements.A",
                StepKind::Build,
                json!({"olean_sha256": OLEAN_A}),
            ),
            step(
                2,
                "build:challenge:Statements.B",
                StepKind::Build,
                b_outputs,
            ),
            step(3, "check:modules", StepKind::Analyze, json!({})),
            kernel(4, "kernel:lean", "module", true, "lean"),
            kernel(5, "kernel:lean4lean", "module", false, "lean4lean"),
        ]
    }

    #[test]
    fn each_module_is_keyed_by_the_modules_sealed_before_it() {
        let a = pair(steps(json!({"olean_sha256": OLEAN_B})));
        let m = challenge_modules(&a);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].inputs.imports, Vec::<String>::new());
        assert_eq!(m[1].inputs.imports, vec![OLEAN_A.to_string()]);
        assert_eq!(m[1].inputs.source_sha256, SRC_B);
        assert_eq!(m[1].inputs.lean_sha256, LEAN);
        assert_eq!(m[1].key, m[1].inputs.key());
        assert_eq!(recordable(&a).len(), 2);
        assert_eq!(status(&a), KERNELS_ACCEPTED);
    }

    #[test]
    fn research_dependency_trial_cannot_list_or_supply_v1_modules_even_in_core() {
        let ordinary = pair(steps(json!({"olean_sha256": OLEAN_B})));
        assert!(ordinary.environment.packages.is_empty());
        assert_eq!(status(&ordinary), KERNELS_ACCEPTED);
        assert_eq!(recordable(&ordinary).len(), 2);
        let mut raw = serde_json::to_value(ordinary).unwrap();
        raw["research_dependency"] = json!({
            "schema": "qed.research-dependency/v1",
            "bundle_sha256": "a".repeat(64),
            "check_report_sha256": "b".repeat(64),
        });
        let marked: Attestation = serde_json::from_value(raw).unwrap();
        let marked = marked.seal().unwrap();
        let kernels = listing::counted_kernels(&marked);
        assert!(kernels.is_empty());
        assert_eq!(listing::judge(&[], &kernels).status, "unchecked");
        assert!(!listing::judge_declaration(&[], false, false, &kernels).listed());
        assert_eq!(status(&marked), "unchecked");
        assert!(recordable(&marked).is_empty());
    }

    #[test]
    fn a_module_this_run_reused_or_did_not_seal_whole_is_not_recorded_again() {
        let reused = pair(steps(
            json!({"olean_sha256": OLEAN_B, REUSED_FROM: SRC_A, REUSED_VERIFICATION: "v"}),
        ));
        let r = recordable(&reused);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].inputs.module, "Statements.A");
        assert_eq!(
            challenge_modules(&reused)[1].reused_from.as_deref(),
            Some(SRC_A)
        );
        let parts = pair(steps(
            json!({"olean_sha256": OLEAN_B, UNSEALED_PARTS: ["out.olean.server"]}),
        ));
        assert_eq!(recordable(&parts).len(), 1);
    }

    #[test]
    fn nothing_is_recorded_unless_every_counted_kernel_replayed_the_modules() {
        let ok = || steps(json!({"olean_sha256": OLEAN_B}));
        let mut rejected = ok();
        rejected[5].verdict = StepVerdict::Rejected;
        let mut export = ok();
        export[5].outputs.insert("input".into(), json!("export"));
        let mut no_check = ok();
        no_check.remove(3);
        let mut skipped = ok();
        skipped[4].verdict = StepVerdict::Skipped;
        let mut advisory_rejected = ok();
        advisory_rejected.push({
            let mut k = kernel(6, "kernel:advisory", "export", false, "x");
            k.counts = false;
            k.verdict = StepVerdict::Rejected;
            k
        });
        for (why, s) in [
            ("a counted kernel rejected", rejected),
            ("a counted kernel read an export", export),
            ("no module check", no_check),
            ("a counted kernel was skipped", skipped),
        ] {
            assert!(recordable(&pair(s)).is_empty(), "{why}");
        }
        assert_eq!(
            recordable(&pair(advisory_rejected)).len(),
            2,
            "an advisory kernel does not decide"
        );
        let mut witness = pair(ok());
        witness.run.runner = "witness-key".into();
        let witness = Attestation {
            attestation_sha256: String::new(),
            ..witness
        }
        .seal()
        .unwrap();
        assert!(recordable(&witness).is_empty(), "only QED's own runs");
        let mut broken = pair(ok());
        broken.steps[1]
            .outputs
            .insert("olean_sha256".into(), json!(OLEAN_B));
        assert!(recordable(&broken).is_empty(), "the seal must hold");
    }

    /// A local sandbox shows a build the whole run, so nothing built there is recorded; the key
    /// names the library image.
    #[test]
    fn only_modules_built_as_jobs_are_recorded() {
        let mut s = steps(json!({"olean_sha256": OLEAN_B}));
        s[2].sandbox = "bwrap".into();
        let a = pair(s);
        let r = recordable(&a);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].inputs.module, "Statements.A");
        let mut b = pair(steps(json!({"olean_sha256": OLEAN_B})));
        b.environment.images.insert(
            ENVIRONMENT_IMAGE.into(),
            "ghcr.io/stubbi/qed-env@sha256:1".into(),
        );
        let b = Attestation {
            attestation_sha256: String::new(),
            ..b
        }
        .seal()
        .unwrap();
        assert_eq!(
            challenge_modules(&b)[0].inputs.environment_image,
            "ghcr.io/stubbi/qed-env@sha256:1"
        );
        assert_ne!(challenge_modules(&b)[0].key, challenge_modules(&a)[0].key);
    }

    /// Review of #281, round 1 (M2): a module built in a batch pod is never recorded for reuse.
    #[test]
    fn modules_built_in_a_batch_pod_are_not_recorded() {
        let mut s = steps(json!({"olean_sha256": OLEAN_B}));
        s[2].sandbox = format!("{BATCH_SANDBOX_PREFIX}gvisor-qed+bwrap-userns");
        assert!(!s[2].sandbox.starts_with(JOB_SANDBOX_PREFIX));
        let a = pair(s);
        let r = recordable(&a);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].inputs.module, "Statements.A");
        assert!(!challenge_modules(&a)[1].isolated);
    }

    #[test]
    fn the_list_ends_at_the_first_module_that_was_not_sealed() {
        let mut s = steps(json!({"olean_sha256": OLEAN_B}));
        s[1].verdict = StepVerdict::Fault;
        s[1].outputs.clear();
        let a = pair(s);
        assert!(challenge_modules(&a).is_empty());
    }

    #[test]
    fn a_library_taken_as_given_makes_the_record_unchecked() {
        let mut a = pair(steps(json!({"olean_sha256": OLEAN_B})));
        a.environment
            .packages
            .insert("mathlib".into(), "0df444a3".into());
        let a = Attestation {
            attestation_sha256: String::new(),
            ..a
        }
        .seal()
        .unwrap();
        assert_eq!(recordable(&a).len(), 2);
        assert_eq!(status(&a), "unchecked");
    }
}
