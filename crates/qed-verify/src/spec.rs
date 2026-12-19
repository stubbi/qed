//! What a run verifies: a pair (challenge and solution files) or a project at a commit.

use std::collections::BTreeSet;

use qed_source::Revision;
use serde::{Deserialize, Serialize};

pub use qed_core::attestation::Origin;

/// One Lean source file of a pair, with the module name it is compiled as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFile {
    pub module: String,
    /// Where it comes from in its repository, for the reader (`statements/x.lean`).
    pub path: String,
    pub text: String,
}

/// How the solution relates to the challenge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PairStyle {
    /// The challenge declares the target (a theorem with `sorry`, or a `def … : Prop`); the solution
    /// imports it and proves it, or its negation, under one of the candidate names.
    #[default]
    Statement,
    /// The challenge and the solution declare the same theorems (`theorem_names`); the solution
    /// proves them with the same statements, as `lake comparator` checks them.
    SameName,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairSpec {
    pub source: String,
    pub external_id: String,
    #[serde(default)]
    pub origin: Option<Origin>,
    /// Challenge modules in build order.
    pub challenge: Vec<SourceFile>,
    pub solution: SourceFile,
    pub target: String,
    pub target_module: String,
    #[serde(default)]
    pub candidates: Vec<String>,
    #[serde(default)]
    pub style: PairStyle,
    /// For `SameName`: the theorems both sides declare.
    #[serde(default)]
    pub theorem_names: Vec<String>,
}

impl PairSpec {
    /// Deterministic identity of the exact pair inputs to the verifier, independent of request
    /// IDs and provenance metadata. The challenge order and every source byte, module, path and
    /// comparison field are included. The rollout policy binds the environment separately.
    pub fn replay_input_sha256(&self) -> Result<String, qed_core::canonical::CanonicalError> {
        #[derive(Serialize)]
        struct Input<'a> {
            schema: &'static str,
            challenge: &'a [SourceFile],
            solution: &'a SourceFile,
            target: &'a str,
            target_module: &'a str,
            candidates: &'a [String],
            style: PairStyle,
            theorem_names: &'a [String],
        }
        qed_core::canonical::sha256_of_serializable(&Input {
            schema: "qed.pair-replay-input/v1",
            challenge: &self.challenge,
            solution: &self.solution,
            target: &self.target,
            target_module: &self.target_module,
            candidates: &self.candidates,
            style: self.style,
            theorem_names: &self.theorem_names,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSpec {
    pub source: String,
    pub external_id: String,
    /// A git URL (https), or for local runs a directory holding a git repository.
    pub repo: String,
    pub commit: String,
    /// The Lake project's directory inside the repository (`lean`, `projects/eth`), when it is not
    /// the root. Checked by [`project_path`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Comparator configurations to run, relative to the project's directory. Empty: the run uses
    /// `comparator.json` at the project's root when there is one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comparators: Vec<String>,
}

pub use qed_core::project::MAX_PROJECT_PATH;

/// A directory inside a repository, as a relative path QED can join to a checkout
/// ([`qed_core::project::project_directory`]). Links are checked against the checkout itself when
/// the run fetched it.
pub fn project_path(path: &str) -> anyhow::Result<String> {
    Ok(qed_core::project::project_directory(path)?)
}

/// A comparator configuration's path inside the project's directory: a [`project_path`] that
/// names a `.json` file.
pub fn config_path(path: &str) -> anyhow::Result<String> {
    let p = project_path(path)?;
    anyhow::ensure!(
        p.ends_with(".json"),
        "the comparator configuration {p:?} is not a .json file"
    );
    Ok(p)
}

/// A standalone Lean revision, with a pinned toolchain and optional source citation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSpec {
    pub revision: Revision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Spec {
    Pair(PairSpec),
    Project(ProjectSpec),
    Source(SourceSpec),
}

/// A module name that is safe as a path: dotted parts of letters, digits, `_` and `'`.
pub fn module_path(module: &str) -> anyhow::Result<String> {
    let parts: Vec<&str> = module.split('.').collect();
    anyhow::ensure!(
        !parts.is_empty()
            && parts.iter().all(|p| {
                !p.is_empty()
                    && p.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '\'')
                    && !p.starts_with(|c: char| c.is_ascii_digit())
            }),
        "module name {module:?} cannot be used as a file path"
    );
    Ok(format!("{}.lean", parts.join("/")))
}

/// The module the solution is always compiled as.
pub const SUBMISSION: &str = "QedSubmission";

/// Names a challenge module may not take: the solution's, or a root the environment provides
/// (`Environment::module_roots`).
pub fn check_challenge_module(module: &str, env_roots: &BTreeSet<String>) -> anyhow::Result<()> {
    module_path(module)?;
    let root = module.split('.').next().unwrap_or_default();
    anyhow::ensure!(
        root != SUBMISSION,
        "a challenge module may not be named {SUBMISSION}"
    );
    anyhow::ensure!(
        !env_roots.contains(root) && !crate::env::CORE_ROOTS.contains(&root),
        "challenge module {module} has the name of a library module and would take its place"
    );
    anyhow::ensure!(
        root != crate::env::ROOT_MODULE,
        "a challenge module may not be named {}",
        crate::env::ROOT_MODULE
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_fingerprint_binds_ordered_files_and_comparison_fields() {
        let p: PairSpec = serde_json::from_value(serde_json::json!({
            "source": "requests", "external_id": "one",
            "challenge": [
                {"module":"Statement","path":"Statement.lean","text":"theorem T : True := by trivial"},
                {"module":"Extra","path":"Extra.lean","text":"def a := 1"}
            ],
            "solution": {"module":"QedSubmission","path":"Proof.lean","text":"import Statement\ntheorem S : True := T"},
            "target": "T", "target_module": "Statement", "candidates": ["S"]
        })).unwrap();
        let digest = p.replay_input_sha256().unwrap();
        assert_eq!(
            digest,
            "c9f663ea1afa3c44ce93dbdef377c0c20c97bb8dc7a3dea2e7e9f3a32d73a9fd"
        );
        let changes: [fn(&mut PairSpec); 11] = [
            |p: &mut PairSpec| p.challenge.swap(0, 1),
            |p: &mut PairSpec| p.challenge[0].text.push(' '),
            |p: &mut PairSpec| p.challenge[0].module.push('A'),
            |p: &mut PairSpec| p.solution.path.push('A'),
            |p: &mut PairSpec| p.solution.text.push(' '),
            |p: &mut PairSpec| p.solution.module.push('A'),
            |p: &mut PairSpec| p.target.push('A'),
            |p: &mut PairSpec| p.target_module.push('A'),
            |p: &mut PairSpec| p.candidates.push("T".into()),
            |p: &mut PairSpec| p.style = PairStyle::SameName,
            |p: &mut PairSpec| p.theorem_names.push("T".into()),
        ];
        for change in changes {
            let mut different = p.clone();
            change(&mut different);
            assert_ne!(different.replay_input_sha256().unwrap(), digest);
        }
        let mut another_request = p.clone();
        another_request.external_id = "two".into();
        another_request.source = "other-source".into();
        assert_eq!(another_request.replay_input_sha256().unwrap(), digest);
    }

    #[test]
    fn module_names_become_safe_paths() {
        assert_eq!(
            module_path("Statements.S_x_1").unwrap(),
            "Statements/S_x_1.lean"
        );
        for bad in ["../x", "a/b", "", "A..B", "A.B C", "A.\u{0}", "1A", "A.«x»"] {
            assert!(module_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_project_directory_stays_inside_the_checkout() {
        for good in [
            "lean",
            "projects/eth",
            "3sum-apsp",
            "a.b/c_d",
            "Erdos-1007/v2",
        ] {
            assert_eq!(project_path(good).unwrap(), good);
        }
        let long = "a".repeat(MAX_PROJECT_PATH + 1);
        for bad in [
            "",
            "/etc",
            "../x",
            "a/../b",
            "a/./b",
            "..",
            ".",
            "a//b",
            "a/",
            ".lake",
            "a/.git",
            ".github/x",
            "a b",
            "a\\b",
            "a\0b",
            "é",
            "a:b",
            long.as_str(),
        ] {
            assert!(project_path(bad).is_err(), "{bad:?}");
        }
        assert!(config_path("ComparatorChallenges/Euler.json").is_ok());
        assert!(config_path("comparator.yaml").is_err());
        assert!(config_path("../comparator.json").is_err());
    }

    #[test]
    fn a_spec_without_a_directory_reads_and_writes_as_before() {
        let old = r#"{"kind":"project","source":"s","external_id":"e","repo":"https://github.com/o/r","commit":"c"}"#;
        let s: Spec = serde_json::from_str(old).unwrap();
        let Spec::Project(p) = &s else {
            panic!("{s:?}")
        };
        assert_eq!((p.path.as_deref(), p.comparators.len()), (None, 0));
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v, serde_json::from_str::<serde_json::Value>(old).unwrap());
    }

    #[test]
    fn challenge_modules_cannot_shadow_libraries() {
        let roots = BTreeSet::from(["Mathlib".to_string()]);
        assert!(check_challenge_module("Statements.S_x_1", &roots).is_ok());
        for bad in [
            "Init",
            "Mathlib.Tactic",
            "Lean.Elab",
            "QedSubmission",
            "QedSubmission.Extra",
            "QedRoot",
        ] {
            assert!(check_challenge_module(bad, &roots).is_err(), "{bad}");
        }
    }
}
