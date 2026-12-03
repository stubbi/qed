//! What a run verifies: a pair (challenge and solution files) or a project at a commit.

use std::collections::BTreeSet;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSpec {
    pub source: String,
    pub external_id: String,
    /// A git URL (https), or for local runs a directory holding a git repository.
    pub repo: String,
    pub commit: String,
    /// Commits the fetch step asks whether `commit` descends from (`git merge-base --is-ancestor`):
    /// the worker passes the commits the project's listed theorems rest on. The answer is in the
    /// step's outputs (`descends_from`) and decides renames, never a verdict. Full hashes only; at
    /// most [`MAX_ANCESTRY`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ancestry: Vec<String>,
}

/// The most commits a run asks about ancestry.
pub const MAX_ANCESTRY: usize = 64;

impl ProjectSpec {
    /// The commits to ask about: full hashes (40 or 64 hexadecimal digits) other than `commit`, at
    /// most [`MAX_ANCESTRY`], in order and without repeats. Anything else is left out, so nothing
    /// reaches git that could read as an option.
    pub fn ancestry_to_check(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for c in &self.ancestry {
            let c = c.trim().to_ascii_lowercase();
            let full = (c.len() == 40 || c.len() == 64) && c.chars().all(|x| x.is_ascii_hexdigit());
            if full && c != self.commit.to_ascii_lowercase() && !out.contains(&c) {
                out.push(c);
            }
            if out.len() == MAX_ANCESTRY {
                break;
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Spec {
    Pair(PairSpec),
    Project(ProjectSpec),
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn challenge_modules_cannot_shadow_libraries() {
        let roots = BTreeSet::from(["Mathlib".to_string()]);
        assert!(check_challenge_module("Statements.S_x_1", &roots).is_ok());
        for bad in [
            "Init",
            "Mathlib.Tactic",
            "Lean.Elab",
            "QedSubmission",
            "QedSubmission.Extra",
        ] {
            assert!(check_challenge_module(bad, &roots).is_err(), "{bad}");
        }
    }
}

#[cfg(test)]
mod ancestry_tests {
    use super::*;

    #[test]
    fn only_full_hashes_are_asked_about() {
        let spec = ProjectSpec {
            source: "s".into(),
            external_id: "e".into(),
            repo: "r".into(),
            commit: "a".repeat(40),
            ancestry: vec![
                "B".repeat(40),
                "--upload-pack=x".into(),
                "a".repeat(40),
                "c".repeat(39),
                "d".repeat(64),
                "b".repeat(40),
                "e".repeat(40) + " ",
            ],
        };
        assert_eq!(
            spec.ancestry_to_check(),
            vec!["b".repeat(40), "d".repeat(64), "e".repeat(40)]
        );
        let many = ProjectSpec {
            ancestry: (0..200).map(|i| format!("{i:040x}")).collect(),
            ..spec
        };
        assert_eq!(many.ancestry_to_check().len(), MAX_ANCESTRY);
    }
}
