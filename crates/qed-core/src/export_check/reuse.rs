//! Reuse of earlier results by a check (ADR 0056, decision 6): a repeated check's key in #325's
//! table, the normalized spec of the run kind `export` ([`spec`]), and when the registry entries a
//! known-declarations run reuses answer every new declaration ([`known_covers`]).
//!
//! The key holds everything a verdict rests on: the canonical export, what the request asks, the
//! library modules and the image they come from, the verifier and each counted kernel by the
//! SHA-256 of its binary. #325's prefix adds the environment's descriptor and the policies; for
//! this kind the caller adds the library name table's SHA-256 to it. A fault answers nothing: only
//! a pass or a fail is recorded for later requests ([`may_record`]).

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::{Request, Subject, Target, Visibility};
use crate::attestation::ReusedEntry;
use crate::canonical::{self, CanonicalError};
use crate::run::RunResult;

/// The schema of the normalized spec.
pub const SPEC_SCHEMA: &str = "qed.export-check-spec/v2";

/// Whether a request may take an answer from the table: only a private one that did not ask for a
/// fresh run. A request whose result would be public never does, as in #325.
pub fn may_take(request: &Request) -> bool {
    request.visibility == Visibility::Private && !request.fresh
}

/// Whether a sealed run of `request` may answer later requests: a private one, fresh or not.
pub fn may_answer(request: &Request) -> bool {
    request.visibility == Visibility::Private
}

/// Whether a sealed run with `result` is recorded for later requests: a verdict is, a fault is not,
/// since a fault says nothing about the submission and the next request should run again.
pub fn may_record(result: RunResult) -> bool {
    matches!(result, RunResult::Pass | RunResult::Fail)
}

/// What a check's verdict rests on besides the request: the library and the checkers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Basis<'a> {
    /// The library modules the header imports, by name.
    pub library_modules: &'a [String],
    /// The library image by digest, as the mounted environment names it.
    pub image: &'a str,
    /// `qed-verify <version>` and the SHA-256 of its binary.
    pub verifier: &'a str,
    pub verifier_sha256: &'a str,
    /// Each counted kernel: its name and the SHA-256 of its binary.
    pub kernels: &'a [(String, String)],
}

/// The normalized spec of `request` once QED's reader wrote its canonical export
/// (`canonical_sha256`) and resolved a pair's target (`target_sha256`: the library constant's
/// `closure_sha256` or the statement entry's `entry_sha256`), on `basis`. The same export with
/// other expected names, another target, another namespace, another visibility, other library
/// modules, another image, another verifier or other counted kernels has another spec.
pub fn spec(
    request: &Request,
    canonical_sha256: &str,
    target_sha256: Option<&str>,
    basis: &Basis<'_>,
) -> Value {
    let mut imports: Vec<&str> = request.imports.iter().map(|i| i.hash.as_str()).collect();
    imports.sort_unstable();
    imports.dedup();
    let mut library: Vec<&str> = basis.library_modules.iter().map(String::as_str).collect();
    library.sort_unstable();
    library.dedup();
    let kernels: BTreeSet<(&str, &str)> = basis
        .kernels
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    let kernels: Vec<Value> = kernels
        .into_iter()
        .map(|(name, sha256)| json!({"name": name, "binary_sha256": sha256}))
        .collect();
    let asks = match &request.subject {
        Subject::Pair {
            target,
            expected,
            style,
        } => {
            let target = match target {
                Target::Library { name } => {
                    json!({"kind": "library", "name": name, "closure_sha256": target_sha256})
                }
                Target::Statement { entry_sha256 } => {
                    json!({"kind": "statement", "entry_sha256": entry_sha256})
                }
            };
            json!({"kind": "pair", "target": target, "expected": expected, "style": style})
        }
        Subject::Challenge { statements } => {
            json!({"kind": "challenge", "statements": statements})
        }
        Subject::Module => json!({"kind": "module"}),
    };
    json!({
        "schema": SPEC_SCHEMA,
        "kind": super::RUN_KIND,
        "environment": request.environment,
        "canonical_export_sha256": canonical_sha256,
        "module": request.module,
        "imports": imports,
        "library_modules": library,
        "image": basis.image,
        "verifier": basis.verifier,
        "verifier_sha256": basis.verifier_sha256,
        "kernels": kernels,
        "asks": asks,
        "namespace": request.namespace,
        "visibility": request.visibility.as_str(),
    })
}

/// The SHA-256 of the canonical JSON of [`spec`].
pub fn spec_sha256(
    request: &Request,
    canonical_sha256: &str,
    target_sha256: Option<&str>,
    basis: &Basis<'_>,
) -> Result<String, CanonicalError> {
    canonical::sha256_of(&spec(request, canonical_sha256, target_sha256, basis))
}

/// Whether the registry entries `entries` answer a submission whose new declarations have the
/// `entry_sha256` values `declared`, under the environment's counted kernels `expected` (name and
/// binary SHA-256 of each). Each declared entry must have an entry of its own, every entry must be
/// a declared one, and each entry must have been accepted by exactly the counted kernels, each by
/// the binary that runs now. Kernel results are never merged across entries: an entry that one
/// kernel accepted and another that only the other kernel accepted answer nothing.
pub fn known_covers(declared: &[&str], entries: &[ReusedEntry], expected: &[(&str, &str)]) -> bool {
    if declared.is_empty() || expected.is_empty() {
        return false;
    }
    let want: BTreeSet<(&str, &str)> = expected.iter().copied().collect();
    if want.len() != expected.len() {
        return false;
    }
    let declared: BTreeSet<&str> = declared.iter().copied().collect();
    if entries
        .iter()
        .any(|e| !declared.contains(e.entry_sha256.as_str()))
    {
        return false;
    }
    declared.iter().all(|d| {
        let of: Vec<&ReusedEntry> = entries.iter().filter(|e| e.entry_sha256 == *d).collect();
        !of.is_empty()
            && of.iter().all(|e| {
                let got: BTreeSet<(&str, &str)> = e
                    .kernels
                    .iter()
                    .map(|k| (k.kernel.as_str(), k.binary_sha256.as_str()))
                    .collect();
                got.len() == e.kernels.len() && got == want
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attestation::ReusedKernel;
    use crate::export_check::tests::sample_request;
    use crate::export_check::{Import, KernelTime, Via};

    const CANONICAL: &str = "c0ffee";

    fn kernels() -> Vec<(String, String)> {
        vec![
            ("lean4checker".into(), "11".repeat(32)),
            ("nanoda".into(), "22".repeat(32)),
        ]
    }

    fn with<R>(f: impl FnOnce(&Basis<'_>) -> R) -> R {
        let modules = vec!["Mathlib.Logic.Basic".to_string(), "Init".to_string()];
        let kernels = kernels();
        f(&Basis {
            library_modules: &modules,
            image: "ghcr.io/stubbi/qed-env@sha256:aa",
            verifier: "qed-verify 1",
            verifier_sha256: "33",
            kernels: &kernels,
        })
    }

    fn key(r: &Request) -> String {
        with(|b| spec_sha256(r, CANONICAL, Some("aa"), b).unwrap())
    }

    #[test]
    fn only_a_private_request_that_is_not_fresh_takes_an_answer() {
        let mut r = sample_request();
        assert!(may_take(&r) && may_answer(&r));
        r.fresh = true;
        assert!(!may_take(&r));
        assert!(
            may_answer(&r),
            "a fresh private run still answers later requests"
        );
        r.fresh = false;
        r.visibility = Visibility::Public;
        assert!(!may_take(&r) && !may_answer(&r));
    }

    #[test]
    fn only_a_verdict_is_recorded_for_later_requests() {
        assert!(may_record(RunResult::Pass));
        assert!(may_record(RunResult::Fail));
        assert!(!may_record(RunResult::Fault));
    }

    #[test]
    fn what_the_request_asks_is_in_the_key_and_how_it_came_is_not() {
        let base = sample_request();
        let k = key(&base);
        // How it came and how long its kernels may run change no verdict.
        let mut same = base.clone();
        same.via = Via::Batch;
        same.kernel_time = KernelTime::Batch;
        same.fresh = true;
        same.export.sha256 = "ff".repeat(32);
        same.export.bytes += 1;
        assert_eq!(key(&same), k);
        // Imports are a set of hashes; the order a header lists them in is not.
        let mut a = base.clone();
        a.imports = vec![
            Import {
                module: "A".into(),
                hash: "01".into(),
            },
            Import {
                module: "B".into(),
                hash: "02".into(),
            },
        ];
        let mut b = a.clone();
        b.imports.reverse();
        assert_eq!(key(&a), key(&b));
        assert_ne!(key(&a), k);
        // Everything a verdict or a binding rests on misses.
        let mut changes: Vec<Request> = Vec::new();
        let mut r = base.clone();
        r.environment = "v4.36.0-core".into();
        changes.push(r);
        let mut r = base.clone();
        r.module = "Other".into();
        changes.push(r);
        let mut r = base.clone();
        r.namespace = "lefttosolve/pr-2".into();
        changes.push(r);
        let mut r = base.clone();
        r.visibility = Visibility::Public;
        changes.push(r);
        let mut r = base.clone();
        if let Subject::Pair { expected, .. } = &mut r.subject {
            expected.reverse();
        }
        changes.push(r);
        let mut r = base.clone();
        if let Subject::Pair { style, .. } = &mut r.subject {
            *style = "other".into();
        }
        changes.push(r);
        let mut r = base.clone();
        r.subject = Subject::Module;
        changes.push(r);
        for (i, c) in changes.iter().enumerate() {
            assert_ne!(key(c), k, "change {i} kept the key");
        }
        with(|b| {
            assert_ne!(spec_sha256(&base, "other", Some("aa"), b).unwrap(), k);
            assert_ne!(spec_sha256(&base, CANONICAL, Some("bb"), b).unwrap(), k);
        });
    }

    #[test]
    fn the_library_the_verifier_and_each_kernel_binary_are_in_the_key() {
        let r = sample_request();
        let k = key(&r);
        let modules = vec!["Mathlib.Logic.Basic".to_string(), "Init".to_string()];
        let kernels = kernels();
        let base = Basis {
            library_modules: &modules,
            image: "ghcr.io/stubbi/qed-env@sha256:aa",
            verifier: "qed-verify 1",
            verifier_sha256: "33",
            kernels: &kernels,
        };
        assert_eq!(spec_sha256(&r, CANONICAL, Some("aa"), &base).unwrap(), k);
        // The order of modules and kernels is not in the key.
        let reordered_modules = vec!["Init".to_string(), "Mathlib.Logic.Basic".to_string()];
        let mut reordered_kernels = kernels.clone();
        reordered_kernels.reverse();
        let same = Basis {
            library_modules: &reordered_modules,
            kernels: &reordered_kernels,
            ..base.clone()
        };
        assert_eq!(spec_sha256(&r, CANONICAL, Some("aa"), &same).unwrap(), k);
        let other_modules = vec!["Init".to_string()];
        let mut other_binary = kernels.clone();
        other_binary[1].1 = "44".repeat(32);
        let fewer = kernels[..1].to_vec();
        let changes = [
            Basis {
                library_modules: &other_modules,
                ..base.clone()
            },
            Basis {
                image: "ghcr.io/stubbi/qed-env@sha256:bb",
                ..base.clone()
            },
            Basis {
                verifier: "qed-verify 2",
                ..base.clone()
            },
            Basis {
                verifier_sha256: "34",
                ..base.clone()
            },
            Basis {
                kernels: &other_binary,
                ..base.clone()
            },
            Basis {
                kernels: &fewer,
                ..base.clone()
            },
        ];
        for (i, b) in changes.iter().enumerate() {
            assert_ne!(
                spec_sha256(&r, CANONICAL, Some("aa"), b).unwrap(),
                k,
                "change {i} kept the key"
            );
        }
    }

    fn entry(sha: &str, kernels: &[(&str, &str)]) -> ReusedEntry {
        ReusedEntry {
            entry_sha256: sha.into(),
            verification: format!("run-{sha}"),
            kernels: kernels
                .iter()
                .map(|(k, b)| ReusedKernel {
                    kernel: (*k).into(),
                    binary_sha256: (*b).into(),
                    kernel_build_sha256: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn known_entries_answer_only_when_each_has_every_counted_kernel_by_its_binary() {
        let both = [("lean4checker", "11"), ("nanoda", "22")];
        let declared = ["e1", "e2"];
        assert!(known_covers(
            &declared,
            &[entry("e1", &both), entry("e2", &both)],
            &both
        ));
        // A declaration without an entry.
        assert!(!known_covers(&declared, &[entry("e1", &both)], &both));
        // An entry of no declared declaration.
        assert!(!known_covers(
            &declared,
            &[entry("e1", &both), entry("e2", &both), entry("e3", &both)],
            &both
        ));
        // Kernels merged across entries: e1 by one kernel, e2 by the other.
        assert!(!known_covers(
            &declared,
            &[
                entry("e1", &[("lean4checker", "11")]),
                entry("e2", &[("nanoda", "22")])
            ],
            &both
        ));
        // Two records of one entry that each lack a kernel do not add up either.
        assert!(!known_covers(
            &["e1"],
            &[
                entry("e1", &[("lean4checker", "11")]),
                entry("e1", &[("nanoda", "22")])
            ],
            &both
        ));
        // A kernel whose binary is not the one that runs now.
        assert!(!known_covers(
            &declared,
            &[
                entry("e1", &both),
                entry("e2", &[("lean4checker", "11"), ("nanoda", "99")])
            ],
            &both
        ));
        // A kernel the environment does not count, or one listed twice.
        assert!(!known_covers(
            &["e1"],
            &[entry(
                "e1",
                &[("lean4checker", "11"), ("nanoda", "22"), ("x", "33")]
            )],
            &both
        ));
        assert!(!known_covers(
            &["e1"],
            &[entry(
                "e1",
                &[("lean4checker", "11"), ("nanoda", "22"), ("nanoda", "22")]
            )],
            &both
        ));
        // Nothing declared, or no counted kernel: never an answer.
        assert!(!known_covers(&[], &[], &both));
        assert!(!known_covers(&["e1"], &[entry("e1", &[])], &[]));
    }
}
