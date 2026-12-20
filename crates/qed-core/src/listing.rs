//! Whether a declaration is listed, and as what. Each declaration is judged on its own.
//!
//! - **verified**: every counting kernel of its toolchain accepted it, at least two independent
//!   kernels did (the toolchain's own checker and one of another family), and it rests only on
//!   `propext`, `Classical.choice` and `Quot.sound`;
//! - **conditional**: the same, except that it rests on other axioms, which are named. A kernel that
//!   declined it because of those axioms counts as declined, never as accepted;
//! - **open**: its own proof is `sorry`. Its value refers to `sorryAx` directly, its statement rests
//!   on no `sorryAx` (by the export's structure, not the printed text),
//!   and the kernels accepted the declaration as the listing rule requires. An open statement is
//!   a claim nobody has proved: shown as such, never counted as verified and never indexed;
//! - **incomplete**: it rests on `sorryAx` in any other way, such as through a lemma it uses that
//!   is open. Never listed;
//! - **unchecked**: fewer kernels accepted it than the rule needs, or its run took a library's
//!   compiled modules as given with no basis QED accepts for them, and so counts no kernel
//!   ([`library_without_basis`]). Never listed.
//!
//! A run in a library environment replays its own modules on top of the library's compiled
//! modules (ADR 0021). Its kernels count when the library is one QED takes as given
//! ([`library_given`], ADR 0058) or when the run names a sealed replay of it ([`names_library_replay`],
//! ADR 0048). Either way the rule above applies unchanged to the run's own declarations.
//!
//! The rule itself, over the kernels a run counted, is `qed_learn::listing`, re-exported here: the
//! course's check in the browser runs it too. This module reads which kernels a run counts.

pub use qed_learn::listing::*;

use crate::attestation::Attestation;
use crate::library_basis::{self, Basis};
use crate::run::{StepKind, StepVerdict};

/// The counting kernels that accepted a passing run, read from its steps. None, when the run took
/// a library's compiled modules as given with no basis QED accepts ([`library_without_basis`]),
/// or is a marked private research dependency trial that has not been qualified for public listing.
pub fn counted_kernels(a: &Attestation) -> Vec<CountedKernel> {
    counted(a, library_without_basis(a))
}

/// [`counted_kernels`] of a run already recorded, judged from the record it sealed: a run that
/// sealed its library as taken as given ([`library_sealed_as_given`]) keeps that basis after a
/// later change takes the image out of the table, so a run recorded as verified never reads back
/// as unchecked (ADR 0058, decision 5). Only for reading a recorded run back; the record path and
/// a new run are judged by [`counted_kernels`].
pub fn counted_kernels_as_recorded(a: &Attestation) -> Vec<CountedKernel> {
    counted(
        a,
        takes_library_modules(a) && !library_sealed_as_given(a) && !names_library_replay(a),
    )
}

fn counted(a: &Attestation, without_basis: bool) -> Vec<CountedKernel> {
    if a.research_dependency.is_some() || without_basis {
        return Vec::new();
    }
    a.steps
        .iter()
        .filter(|s| s.kind == StepKind::Kernel && s.counts && s.verdict == StepVerdict::Ok)
        .map(|s| CountedKernel {
            name: s.name.clone(),
            family: s
                .outputs
                .get("family")
                .and_then(|v| v.as_str())
                .unwrap_or(&s.name)
                .to_string(),
            own: s
                .outputs
                .get("own")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            standard_axioms_only: s
                .outputs
                .get("standard_axioms_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            parser: s
                .outputs
                .get("parser")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        })
        .collect()
}

/// Whether a counted kernel of a run in a library environment took the library's compiled modules
/// as given: its input is anything but `export` or `fresh`, which check the library declarations a
/// run uses in the run itself. Module replay (`input: module`) checks only the run's own modules
/// (ADR 0021).
pub fn takes_library_modules(a: &Attestation) -> bool {
    !a.environment.packages.is_empty()
        && a.steps.iter().any(|s| {
            s.kind == StepKind::Kernel
                && s.counts
                && !matches!(
                    s.outputs.get("input").and_then(|v| v.as_str()),
                    Some("export" | "fresh")
                )
        })
}

/// Whether the run names a replay of its own library image by its own counted module kernels
/// (ADR 0048): the replay set is well formed, its image is the run's library image, its kernel
/// profile is the run's, and every counted module kernel that accepted the run is a kernel of the
/// set with the same binary. The worker names a set only once the database holds its passing
/// records; `db::library_replay::set_holds` checks that again when the run is recorded.
pub fn names_library_replay(a: &Attestation) -> bool {
    let Some(r) = &a.library_replay else {
        return false;
    };
    r.valid()
        && a.environment.images.get("environment") == Some(&r.image)
        && a.environment.kernel_profile == r.kernel_profile
        && a.steps
            .iter()
            .filter(|s| {
                s.kind == StepKind::Kernel
                    && s.counts
                    && s.verdict == StepVerdict::Ok
                    && !matches!(
                        s.outputs.get("input").and_then(|v| v.as_str()),
                        Some("export" | "fresh")
                    )
            })
            .all(|s| {
                let binary = s.outputs.get("binary_sha256").and_then(|v| v.as_str());
                s.name
                    .strip_prefix("kernel:")
                    .and_then(|name| r.kernels.get(name))
                    .is_some_and(|sha| Some(sha.as_str()) == binary)
            })
}

/// Whether the run's library image is one QED takes as given (ADR 0058): the run's environment
/// record names the library it mounted as `given`, and the table of given images
/// ([`library_basis::GIVEN`]) names that environment and image. The record alone is not enough:
/// only the reviewed table decides what QED trusts.
pub fn library_given(a: &Attestation) -> bool {
    library_sealed_as_given(a)
        && a.environment
            .library
            .as_ref()
            .is_some_and(|l| library_basis::basis(&a.environment.id, &l.image) == Basis::Given)
}

/// Whether the run sealed a record of its library taken as given that is well formed and names
/// the image the run mounted. The worker seals one only when the table names the image
/// ([`library_basis::LibraryRecord::of`]), so the record says that QED took the image as given
/// when it ran the run. Whether QED still does is [`library_given`]'s answer.
pub fn library_sealed_as_given(a: &Attestation) -> bool {
    a.environment
        .library
        .as_ref()
        .is_some_and(|l| l.valid() && a.environment.images.get("environment") == Some(&l.image))
}

/// Whether the run's declarations count no kernel because the run took its library's compiled
/// modules as given ([`takes_library_modules`]) and the library has no basis QED accepts: QED
/// does not take the image as given ([`library_given`]), and the run names no replay of it
/// ([`names_library_replay`]). Such declarations are `unchecked` and never listed (ADR 0021).
pub fn library_without_basis(a: &Attestation) -> bool {
    takes_library_modules(a) && !library_given(a) && !names_library_replay(a)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn ax(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// A v4.33.1 run in the library environment QED takes as given: both counted kernels replayed
    /// the run's own modules (`input: module`) with `verdict` and `second`, on top of the image.
    fn given_run(verdict: StepVerdict, second: StepVerdict) -> Attestation {
        let image = crate::library_basis::tests::given_image();
        let mut a = crate::attestation::tests::sample();
        a.environment.id = "v4.33.1-fc-9097e2f9".into();
        a.environment.kernel_profile = "v4.33-module-replay+v4.36-advisory".into();
        a.environment.packages.insert(
            "mathlib".into(),
            "0df444a360eaa60ab8c11dca51a86af692955474".into(),
        );
        a.environment
            .images
            .insert("environment".into(), image.clone());
        a.environment.library =
            crate::library_basis::LibraryRecord::of("v4.33.1-fc-9097e2f9", Some(&image));
        let template = a.steps[0].clone();
        let kernel = |name: &str, family: &str, own: bool, verdict: StepVerdict| {
            let mut step = template.clone();
            step.name = format!("kernel:{name}");
            step.verdict = verdict;
            step.outputs = BTreeMap::from([
                ("input".to_string(), serde_json::json!("module")),
                ("family".to_string(), serde_json::json!(family)),
                ("own".to_string(), serde_json::json!(own)),
            ]);
            step
        };
        a.steps = vec![
            kernel("lean-4.33.1", "lean", true, verdict),
            kernel("lean4lean-4.33.1", "lean4lean", false, second),
        ];
        a.claim.result = crate::run::RunResult::of_steps(&a.steps);
        a.seal().unwrap()
    }

    /// A run in an environment whose library QED takes as given counts its kernels without a
    /// replay set, and is judged by the same rule as any run (ADR 0058).
    #[test]
    fn a_run_on_a_library_taken_as_given_lists_when_every_counted_kernel_accepts() {
        let a = given_run(StepVerdict::Ok, StepVerdict::Ok);
        assert!(a.library_replay.is_none(), "no replay set");
        assert!(takes_library_modules(&a));
        assert!(library_given(&a));
        assert!(!library_without_basis(&a));
        let counted = counted_kernels(&a);
        assert_eq!(counted.len(), 2);
        assert_eq!(judge(&ax(&["propext"]), &counted).status, "verified");
        assert_eq!(judge(&ax(&["Demo.big"]), &counted).status, "conditional");
        assert_eq!(judge(&ax(&["sorryAx"]), &counted).status, "incomplete");
    }

    /// The gate is the same: a counted kernel that rejects or faults fails the run, and a run
    /// that did not pass lists nothing. Its accepting kernel alone is not enough either.
    #[test]
    fn a_run_on_a_library_taken_as_given_does_not_list_when_a_kernel_rejects_or_faults() {
        for bad in [StepVerdict::Rejected, StepVerdict::Fault] {
            for (first, second) in [(bad, StepVerdict::Ok), (StepVerdict::Ok, bad)] {
                let a = given_run(first, second);
                assert_ne!(
                    a.claim.result,
                    crate::run::RunResult::Pass,
                    "{first:?} {second:?}"
                );
                let counted = counted_kernels(&a);
                assert_eq!(counted.len(), 1, "only the kernel that accepted");
                assert_eq!(judge(&[], &counted).status, "unchecked");
            }
        }
    }

    /// Only the table of given images decides: a record of another image, of another
    /// environment, or of an image the run did not mount counts nothing, and neither does a run
    /// without the record.
    #[test]
    fn a_library_is_given_only_as_the_table_names_it() {
        let good = given_run(StepVerdict::Ok, StepVerdict::Ok);
        let other = format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64));
        for change in 0..4 {
            let mut a = good.clone();
            match change {
                0 => a.environment.library = None,
                1 => a.environment.id = "v4.33.1-fc-00000000".into(),
                2 => {
                    a.environment
                        .images
                        .insert("environment".into(), other.clone());
                    if let Some(l) = a.environment.library.as_mut() {
                        l.image = other.clone();
                    }
                }
                _ => {
                    a.environment
                        .images
                        .insert("environment".into(), other.clone());
                }
            }
            assert!(!library_given(&a), "{:?}", a.environment);
            assert!(library_without_basis(&a));
            assert!(counted_kernels(&a).is_empty());
        }
    }

    /// Review of #343, round 3, L3: a run read back is judged from the record it sealed. Once a
    /// later change takes its image out of the table, a new run on that image counts no kernel,
    /// but the recorded run still counts both and stays verified. A record of another image than
    /// the run mounted, or none, is no basis either way.
    #[test]
    fn a_recorded_run_keeps_the_basis_it_sealed_after_its_image_leaves_the_table() {
        let good = given_run(StepVerdict::Ok, StepVerdict::Ok);
        assert_eq!(counted_kernels_as_recorded(&good), counted_kernels(&good));
        let gone = format!("ghcr.io/stubbi/qed-env@sha256:{}", "c".repeat(64));
        let mut a = good.clone();
        a.environment
            .images
            .insert("environment".into(), gone.clone());
        if let Some(l) = a.environment.library.as_mut() {
            l.image = gone.clone();
        }
        assert!(library_sealed_as_given(&a));
        assert!(!library_given(&a));
        assert!(counted_kernels(&a).is_empty(), "a new run counts nothing");
        let recorded = counted_kernels_as_recorded(&a);
        assert_eq!(recorded.len(), 2);
        assert_eq!(judge(&ax(&["propext"]), &recorded).status, "verified");

        let mut other = good.clone();
        other.environment.images.insert("environment".into(), gone);
        let mut none = good.clone();
        none.environment.library = None;
        for a in [other, none] {
            assert!(!library_sealed_as_given(&a));
            assert!(counted_kernels_as_recorded(&a).is_empty());
        }
    }

    /// An environment QED does not take as given is judged exactly as before: its run counts no
    /// kernel without a replay set (ADR 0021, ADR 0048).
    #[test]
    fn a_replayed_library_without_a_set_still_counts_no_kernel() {
        let mut a = given_run(StepVerdict::Ok, StepVerdict::Ok);
        let image = format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64));
        a.environment.images.insert("environment".into(), image);
        a.environment.library = None;
        let a = a.seal().unwrap();
        assert!(takes_library_modules(&a));
        assert!(!library_given(&a));
        assert!(library_without_basis(&a));
        assert!(counted_kernels(&a).is_empty());
    }
}
