//! The replay of a library image's own modules (ADR 0048): what a run in a library environment
//! names so that its declarations are judged with its counted kernels.
//!
//! A library image is replayed root by root. Each root's record (`qed.library-replay/v2`, written
//! by `qed_verify::pipeline::run_library_root`) says which modules it covered and what every step
//! did. Once passing records cover every module of the image and no record failed, the worker seals
//! a replay set (`qed.library-replay-set/v1`) that lists them. A run's attestation names that set
//! ([`LibraryReplayRef`]), and `crate::listing` counts the run's kernels only when the set was
//! replayed by the same kernel binaries on the same image.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::canonical::{self, CanonicalError};

/// The record of one root. Version 2 adds the attempt and the interruptions before it.
pub const RECORD_SCHEMA: &str = "qed.library-replay/v2";
/// The sealed list of passing roots that covers a whole image.
pub const SET_SCHEMA: &str = "qed.library-replay-set/v1";
/// What binds a replay to the programs that checked it (`qed_verify::library_replay`).
pub const KERNELS_SCHEMA: &str = "qed.library-replay-kernels/v1";

/// One passing root of a set: its name, the SHA-256 of the modules it covered, and the SHA-256 of
/// its record.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRecord {
    pub root: String,
    pub modules_sha256: String,
    pub record_sha256: String,
}

/// Passing roots that together cover every module of one library image, replayed by one kernel
/// profile. Immutable: a later set for the same image and kernels is a new record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryReplaySet {
    pub schema: String,
    pub environment: String,
    /// The library image with its digest, as `environment.images["environment"]` names it.
    pub image: String,
    pub kernel_profile: String,
    pub kernels_sha256: String,
    /// Each counted module kernel's name with the SHA-256 of its binary.
    pub kernels: BTreeMap<String, String>,
    /// Every module of the image: how many, and the SHA-256 of their sorted names.
    pub modules: u64,
    pub modules_sha256: String,
    /// Sorted by root.
    pub records: Vec<SetRecord>,
}

impl LibraryReplaySet {
    pub fn sha256(&self) -> Result<String, CanonicalError> {
        canonical::sha256_of_serializable(self)
    }

    /// What a run's attestation says of this set.
    pub fn reference(&self) -> Result<LibraryReplayRef, CanonicalError> {
        Ok(LibraryReplayRef {
            schema: SET_SCHEMA.into(),
            set_sha256: self.sha256()?,
            image: self.image.clone(),
            kernel_profile: self.kernel_profile.clone(),
            kernels_sha256: self.kernels_sha256.clone(),
            kernels: self.kernels.clone(),
            modules: self.modules,
            modules_sha256: self.modules_sha256.clone(),
        })
    }
}

/// The replay set a run rests on, in its attestation: the run took the library's compiled modules
/// from an image whose every module the same counted kernels replayed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryReplayRef {
    pub schema: String,
    /// SHA-256 of the set's canonical JSON, under which the blob store keeps it.
    pub set_sha256: String,
    pub image: String,
    pub kernel_profile: String,
    pub kernels_sha256: String,
    pub kernels: BTreeMap<String, String>,
    pub modules: u64,
    pub modules_sha256: String,
}

impl LibraryReplayRef {
    /// Well formed: the schema, lowercase SHA-256 digests, an image pinned by digest, at least one
    /// kernel, at least one module.
    pub fn valid(&self) -> bool {
        self.schema == SET_SCHEMA
            && is_sha256(&self.set_sha256)
            && is_sha256(&self.kernels_sha256)
            && is_sha256(&self.modules_sha256)
            && image_sha256(&self.image).is_some()
            && !self.kernel_profile.is_empty()
            && !self.kernels.is_empty()
            && self
                .kernels
                .iter()
                .all(|(name, sha)| !name.is_empty() && is_sha256(sha))
            && self.modules > 0
    }
}

/// The SHA-256 digest of an image reference pinned by digest (`name@sha256:<hex>`).
pub fn image_sha256(image: &str) -> Option<&str> {
    let (name, digest) = image.split_once("@sha256:")?;
    (!name.is_empty() && is_sha256(digest)).then_some(digest)
}

/// Lowercase hexadecimal SHA-256.
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// SHA-256 of the canonical JSON array of module names, sorted and without repeats: the identity
/// of a set of modules.
pub fn modules_sha256(modules: &[String]) -> String {
    let mut sorted: Vec<&str> = modules.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    canonical::sha256_of_serializable(&sorted).expect("a list of strings serializes")
}

/// What a root's row says of it, for [`cover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootOutcome {
    pub root: String,
    pub modules_sha256: String,
    pub modules: Vec<String>,
    /// `running`, `waiting`, `pass`, `fail` or `fault`.
    pub state: String,
    pub record_sha256: Option<String>,
}

/// The passing roots that cover every one of `modules`, sorted, or `None` when some module has no
/// passing root or any root failed. A failed root is a counted kernel or check that rejected a
/// module of the image: no run in it lists, whatever else passed.
pub fn cover(outcomes: &[RootOutcome], modules: &[String]) -> Option<Vec<SetRecord>> {
    if outcomes.iter().any(|o| o.state == "fail") {
        return None;
    }
    let passed: Vec<&RootOutcome> = outcomes.iter().filter(|o| o.state == "pass").collect();
    let covered: std::collections::BTreeSet<&str> = passed
        .iter()
        .flat_map(|o| o.modules.iter().map(String::as_str))
        .collect();
    if modules.is_empty() || !modules.iter().all(|m| covered.contains(m.as_str())) {
        return None;
    }
    let mut records: Vec<SetRecord> = passed
        .iter()
        .map(|o| {
            Some(SetRecord {
                root: o.root.clone(),
                modules_sha256: o.modules_sha256.clone(),
                record_sha256: o.record_sha256.clone()?,
            })
        })
        .collect::<Option<_>>()?;
    records.sort();
    Some(records)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn outcome(root: &str, modules: &[&str], state: &str) -> RootOutcome {
        let modules: Vec<String> = modules.iter().map(|m| m.to_string()).collect();
        RootOutcome {
            root: root.into(),
            modules_sha256: modules_sha256(&modules),
            modules,
            state: state.into(),
            record_sha256: matches!(state, "pass" | "fail" | "fault").then(|| "e".repeat(64)),
        }
    }

    #[test]
    fn a_set_needs_every_module_passed_and_no_failure() {
        let all: Vec<String> = ["A", "B", "C"].iter().map(|m| m.to_string()).collect();
        let ab = outcome("A..B", &["A", "B"], "pass");
        let c = outcome("C", &["C"], "pass");
        let covered = cover(&[c.clone(), ab.clone()], &all).unwrap();
        assert_eq!(
            covered.iter().map(|r| r.root.as_str()).collect::<Vec<_>>(),
            ["A..B", "C"]
        );
        for missing in ["running", "waiting", "fault"] {
            let c = outcome("C", &["C"], missing);
            assert!(cover(&[ab.clone(), c], &all).is_none(), "{missing}");
        }
        // Another split of the same modules may cover what a fault left out.
        let c_alone = outcome("=C", &["C"], "pass");
        assert!(cover(&[ab.clone(), outcome("C", &["C"], "fault"), c_alone], &all).is_some());
        // One rejection anywhere blocks the set.
        let failed = outcome("Z", &["Z"], "fail");
        assert!(cover(&[ab.clone(), c.clone(), failed], &all).is_none());
        assert!(cover(&[ab, c], &[]).is_none());
    }

    pub fn set() -> LibraryReplaySet {
        LibraryReplaySet {
            schema: SET_SCHEMA.into(),
            environment: "v4.33.1-fc-9097e2f9".into(),
            image: format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64)),
            kernel_profile: "v4.33-module-replay+v4.36-advisory".into(),
            kernels_sha256: "b".repeat(64),
            kernels: BTreeMap::from([
                ("lean-4.33.1".to_string(), "c".repeat(64)),
                ("lean4lean-4.33.1".to_string(), "d".repeat(64)),
            ]),
            modules: 2,
            modules_sha256: modules_sha256(&["B".into(), "A".into()]),
            records: vec![SetRecord {
                root: "A..B".into(),
                modules_sha256: modules_sha256(&["A".into(), "B".into()]),
                record_sha256: "e".repeat(64),
            }],
        }
    }

    #[test]
    fn a_set_names_itself_by_its_digest() {
        let s = set();
        let r = s.reference().unwrap();
        assert!(r.valid());
        assert_eq!(r.set_sha256, s.sha256().unwrap());
        let mut other = s.clone();
        other.records[0].record_sha256 = "f".repeat(64);
        assert_ne!(other.sha256().unwrap(), r.set_sha256);
    }

    #[test]
    fn a_reference_must_pin_everything_it_names() {
        let good = set().reference().unwrap();
        let broken: [fn(&mut LibraryReplayRef); 7] = [
            |r| r.schema = "qed.library-replay-set/v0".into(),
            |r| r.set_sha256 = "A".repeat(64),
            |r| r.image = "ghcr.io/stubbi/qed-env:latest".into(),
            |r| r.kernels.clear(),
            |r| {
                r.kernels.insert("lean".into(), "missing".into());
            },
            |r| r.modules = 0,
            |r| r.kernel_profile.clear(),
        ];
        for b in broken {
            let mut r = good.clone();
            b(&mut r);
            assert!(!r.valid(), "{r:?}");
        }
    }

    #[test]
    fn modules_are_named_as_a_sorted_set() {
        let a = modules_sha256(&["Mathlib.B".into(), "Mathlib.A".into(), "Mathlib.A".into()]);
        assert_eq!(a, modules_sha256(&["Mathlib.A".into(), "Mathlib.B".into()]));
        assert_ne!(a, modules_sha256(&["Mathlib.A".into()]));
    }
}
