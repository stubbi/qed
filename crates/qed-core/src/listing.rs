//! Whether a declaration is listed, and as what. Each declaration is judged on its own.
//!
//! - **verified**: every counting kernel of its toolchain accepted it, at least two independent
//!   kernels did (the toolchain's own checker and one of another family, and two of different
//!   families that read the run with different code), and it rests only on `propext`,
//!   `Classical.choice` and `Quot.sound`;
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
//! Only a passing run is judged; a run that did not pass lists nothing.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::attestation::Attestation;
use crate::library_basis::{self, Basis};
use crate::run::{StepKind, StepVerdict};

pub const STANDARD_AXIOMS: [&str; 3] = ["propext", "Classical.choice", "Quot.sound"];

/// What one kernel did with one declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelCheck {
    Accepted,
    /// The kernel does not check declarations that rest on axioms other than the standard three,
    /// and left this one out.
    Declined,
}

/// A counting kernel step of a passing run, as the attestation records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountedKernel {
    /// The step name, `kernel:<name>`.
    pub name: String,
    /// Kernels of one family share an implementation (Lean's checker and its paranoid mode).
    pub family: String,
    /// The toolchain's own checker.
    pub own: bool,
    pub standard_axioms_only: bool,
    /// The code that reads the kernel's input, such as the export parser it uses. Kernels that
    /// share a reader can be misled by one bug in it, so the rule needs two families that read
    /// with different code. A step that records none reads as its family's own: so are every run
    /// recorded before readers were, and the profiles whose environment files name none
    /// (v4.33.1, whose counted kernels load compiled modules through Lean's own import, and
    /// v4.36.0).
    pub reader: String,
    /// The parser the kernel read a submitted export with, when it read one (ADR 0056,
    /// decision 5, rule 2). Two kernels that read with one parser count as one family.
    pub parser: Option<String>,
}

impl CountedKernel {
    /// The counted kernel of the step `name`, from the identity its outputs record.
    pub fn from_outputs(name: &str, outputs: &BTreeMap<String, serde_json::Value>) -> Self {
        let text = |key: &str| outputs.get(key).and_then(|v| v.as_str());
        let flag = |key: &str| outputs.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
        let family = text("family").unwrap_or(name).to_string();
        CountedKernel {
            name: name.to_string(),
            reader: text("reader").map_or_else(|| family.clone(), str::to_string),
            parser: text("parser").map(str::to_string),
            family,
            own: flag("own"),
            standard_axioms_only: flag("standard_axioms_only"),
        }
    }

    /// Whether this kernel counts as independent of `own`: of another family, and, when both
    /// read a submitted export, with another parser.
    fn independent_of(&self, own: &CountedKernel) -> bool {
        self.family != own.family
            && self.reader != own.reader
            && !matches!((&self.parser, &own.parser), (Some(a), Some(b)) if a == b)
    }
}

/// The listing rule over the kernels that accepted: the toolchain's own checker, and one that is
/// not and is independent of every own checker that accepted.
fn own_and_independent(accepted: &[&CountedKernel]) -> bool {
    accepted.iter().any(|k| k.own)
        && accepted.iter().any(|k| {
            !k.own
                && accepted
                    .iter()
                    .filter(|o| o.own)
                    .all(|o| k.independent_of(o))
        })
}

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
        .map(|s| CountedKernel::from_outputs(&s.name, &s.outputs))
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

/// The judgement on one declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judgement {
    pub status: &'static str,
    pub kernels: BTreeMap<String, KernelCheck>,
}

impl Judgement {
    pub fn listed(&self) -> bool {
        matches!(self.status, "verified" | "conditional")
    }
}

/// Judge a declaration of a run: as [`judge`], except that one whose own proof is `sorry` is an
/// open statement. Both facts come from the export's structure: `sorry_in_statement`, that its type
/// mentions `sorryAx` or a constant resting on it (arguments Lean prints hidden included), and
/// `sorry_in_proof`, that its value mentions `sorryAx` itself. A statement with a hole states
/// nothing and stays incomplete.
pub fn judge_declaration(
    axioms: &[String],
    sorry_in_statement: bool,
    sorry_in_proof: bool,
    kernels: &[CountedKernel],
) -> Judgement {
    let mut j = judge(axioms, kernels);
    if j.status == "incomplete"
        && sorry_in_proof
        && !sorry_in_statement
        && enough(&j.kernels, kernels)
    {
        j.status = "open";
    }
    j
}

/// The last name parts Lean gives its own generated constants. A declaration whose last part is
/// one of these, or of the form `eq_N`, `match_N` or `proof_N`, is not listed ([`auxiliary`]).
pub const AUXILIARY_LAST: &[&str] = &[
    "rec",
    "recOn",
    "casesOn",
    "below",
    "brecOn",
    "binductionOn",
    "ibelow",
    "noConfusion",
    "noConfusionType",
    "injEq",
    "inj",
    "sizeOf_spec",
    "eq_def",
    "eq_unfold",
    "ind",
    "mk",
];
pub const AUXILIARY_NUMBERED: &[&str] = &["eq_", "match_", "proof_"];

/// Names Lean generates for its own bookkeeping, which are checked but not listed. `kind` is the
/// export's kind (`theorem`, `axiom`, ...). A part quoted with « » is Lean's own (`«term_+_»`,
/// `«_aux…»`) unless it names a theorem: a person may call a theorem `«théorème de l'addition»`.
/// The verifier lists declarations by this rule; the course's checks use it to know which
/// constants of a file QED cannot see into.
pub fn auxiliary(name: &str, kind: &str) -> bool {
    // An axiom is a premise of every theorem that uses it, so the page shows its statement, even
    // one Lean made (`native_decide`'s `…._native.native_decide.ax_1_1`).
    if kind == "axiom" {
        return false;
    }
    let theorem = kind == "theorem";
    name.split('.')
        .any(|p| p.starts_with('_') || p.starts_with("«_") || (p.starts_with('«') && !theorem))
        || auxiliary_last(name.rsplit('.').next().unwrap_or(name))
}

/// Whether a last name part is one Lean gives its generated constants.
fn auxiliary_last(last: &str) -> bool {
    AUXILIARY_NUMBERED.iter().any(|prefix| {
        last.strip_prefix(prefix)
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
    }) || AUXILIARY_LAST.contains(&last)
}

/// Whether the accepting kernels meet the listing rule: the toolchain's own checker and one of
/// another family. Kernels that read a submitted export with one parser are one family
/// (ADR 0056, decision 5, rule 2).
pub fn enough(checks: &BTreeMap<String, KernelCheck>, kernels: &[CountedKernel]) -> bool {
    let accepted: Vec<&CountedKernel> = kernels
        .iter()
        .filter(|k| checks.get(&k.name) == Some(&KernelCheck::Accepted))
        .collect();
    own_and_independent(&accepted)
}

/// Judge a declaration that rests on `axioms`, from a passing run whose counting kernels are
/// `kernels`.
pub fn judge(axioms: &[String], kernels: &[CountedKernel]) -> Judgement {
    let standard = axioms.iter().all(|a| STANDARD_AXIOMS.contains(&a.as_str()));
    let kernels_map: BTreeMap<String, KernelCheck> = kernels
        .iter()
        .map(|k| {
            let check = if k.standard_axioms_only && !standard {
                KernelCheck::Declined
            } else {
                KernelCheck::Accepted
            };
            (k.name.clone(), check)
        })
        .collect();
    let accepted: Vec<&CountedKernel> = kernels
        .iter()
        .filter(|k| kernels_map.get(&k.name) == Some(&KernelCheck::Accepted))
        .collect();
    let enough = own_and_independent(&accepted);
    // A kernel declines only declarations with other axioms, so a standard one was accepted by all.
    let status = if axioms.iter().any(|a| a == "sorryAx") {
        "incomplete"
    } else if !enough {
        "unchecked"
    } else if standard {
        "verified"
    } else {
        "conditional"
    };
    Judgement {
        status,
        kernels: kernels_map,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(name: &str, family: &str, own: bool, std_only: bool) -> CountedKernel {
        CountedKernel {
            name: name.into(),
            family: family.into(),
            own,
            standard_axioms_only: std_only,
            reader: family.into(),
            parser: None,
        }
    }

    fn read(mut k: CountedKernel, reader: &str) -> CountedKernel {
        k.reader = reader.into();
        k
    }

    fn six() -> Vec<CountedKernel> {
        vec![
            k("kernel:lean-default", "lean", true, false),
            k("kernel:lean-paranoid", "lean", true, false),
            k("kernel:nanoda", "nanoda", false, false),
            k("kernel:lean4lean", "lean4lean", false, false),
            k("kernel:con-leche", "con", false, true),
            k("kernel:con-ron", "con", false, true),
        ]
    }

    fn ax(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_proof_that_is_sorry_is_an_open_statement() {
        let sorry = ax(&["sorryAx"]);
        let open = judge_declaration(&sorry, false, true, &six());
        assert_eq!(open.status, "open");
        assert!(!open.listed());
        // Resting on another declaration's sorry is not this statement's own gap.
        assert_eq!(
            judge_declaration(&sorry, false, false, &six()).status,
            "incomplete"
        );
        // A statement with a hole states nothing, whatever the proof is.
        assert_eq!(
            judge_declaration(&sorry, true, true, &six()).status,
            "incomplete"
        );
        assert_eq!(
            judge_declaration(&sorry, true, false, &six()).status,
            "incomplete"
        );
        // The kernel rule still holds.
        let own_only = vec![k("kernel:lean-default", "lean", true, false)];
        assert_eq!(
            judge_declaration(&sorry, false, true, &own_only).status,
            "incomplete"
        );
        // Without sorry, nothing changes.
        assert_eq!(
            judge_declaration(&[], false, false, &six()).status,
            "verified"
        );
    }

    #[test]
    fn standard_axioms_and_every_kernel_is_verified() {
        let j = judge(&ax(&["propext", "Quot.sound"]), &six());
        assert_eq!(j.status, "verified");
        assert!(j.kernels.values().all(|c| *c == KernelCheck::Accepted));
        assert!(j.listed());
    }

    #[test]
    fn other_axioms_are_conditional_and_the_declining_kernels_say_so() {
        let j = judge(&ax(&["Demo.big", "propext"]), &six());
        assert_eq!(j.status, "conditional");
        assert_eq!(j.kernels["kernel:con-leche"], KernelCheck::Declined);
        assert_eq!(j.kernels["kernel:nanoda"], KernelCheck::Accepted);
        // native_decide's axiom is an axiom like any other
        assert_eq!(
            judge(&ax(&["Lean.ofReduceBool"]), &six()).status,
            "conditional"
        );
    }

    #[test]
    fn sorry_is_never_listed() {
        let j = judge(&ax(&["sorryAx"]), &six());
        assert_eq!(j.status, "incomplete");
        assert!(!j.listed());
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

    #[test]
    fn two_independent_kernels_with_the_toolchains_own_are_needed() {
        let own_only = vec![
            k("kernel:lean-default", "lean", true, false),
            k("kernel:lean-paranoid", "lean", true, false),
        ];
        assert_eq!(
            judge(&[], &own_only).status,
            "unchecked",
            "one family is not two"
        );
        let no_own = vec![
            k("kernel:nanoda", "nanoda", false, false),
            k("kernel:lean4lean", "lean4lean", false, false),
        ];
        assert_eq!(
            judge(&[], &no_own).status,
            "unchecked",
            "the toolchain's own checker is required"
        );
        let v433 = vec![
            k("kernel:lean-4.33.1", "lean", true, false),
            k("kernel:lean4lean-4.33.1", "lean4lean", false, false),
        ];
        assert_eq!(judge(&ax(&["propext"]), &v433).status, "verified");
        // The other family declined: the own checker alone is not enough.
        let declined = vec![
            k("kernel:lean-default", "lean", true, false),
            k("kernel:con-leche", "con", false, true),
        ];
        assert_eq!(judge(&ax(&["Demo.big"]), &declined).status, "unchecked");
    }

    /// The counted kernels of v4.35.0: Lean's checker and QED's lean4lean read the export with
    /// lean4export's parser, and the con kernels decline other axioms.
    fn v435() -> Vec<CountedKernel> {
        vec![
            read(k("kernel:lean-default", "lean", true, false), "lean4export"),
            read(
                k("kernel:lean-paranoid", "lean", true, false),
                "lean4export",
            ),
            read(
                k("kernel:lean4lean", "lean4lean", false, false),
                "lean4export",
            ),
            read(k("kernel:con-leche", "con", false, true), "con-leche"),
            read(k("kernel:con-ron", "con", false, true), "con-ron"),
        ]
    }

    #[test]
    fn two_families_that_share_a_reader_do_not_list_alone() {
        assert_eq!(judge(&ax(&["propext"]), &v435()).status, "verified");
        // Other axioms leave the two families that read with one parser.
        assert_eq!(judge(&ax(&["Demo.big"]), &v435()).status, "unchecked");
        assert!(!enough(
            &judge(&ax(&["Demo.big"]), &v435()).kernels,
            &v435()
        ));
        // A family with a reader of its own lists it.
        let mut second = v435();
        second.push(read(k("kernel:nanoda", "nanoda", false, false), "nanoda"));
        assert_eq!(judge(&ax(&["Demo.big"]), &second).status, "conditional");
        let shared = vec![
            read(k("kernel:lean-default", "lean", true, false), "lean4export"),
            read(
                k("kernel:lean4lean", "lean4lean", false, false),
                "lean4export",
            ),
        ];
        assert_eq!(judge(&[], &shared).status, "unchecked");
    }

    /// Runs that record no reader, every run before readers were recorded and every run of
    /// v4.33.1 and v4.36.0, are judged as before: each family reads as its own.
    #[test]
    fn a_step_without_a_reader_reads_as_its_family() {
        let outputs = |family: &str, own: bool| {
            BTreeMap::from([
                ("family".to_string(), serde_json::json!(family)),
                ("own".to_string(), serde_json::json!(own)),
                ("standard_axioms_only".to_string(), serde_json::json!(false)),
            ])
        };
        let v433 = vec![
            CountedKernel::from_outputs("kernel:lean-4.33.1", &outputs("lean", true)),
            CountedKernel::from_outputs("kernel:lean4lean-4.33.1", &outputs("lean4lean", false)),
        ];
        assert_eq!(v433[0].reader, "lean");
        assert_eq!(v433[1].reader, "lean4lean");
        assert_eq!(judge(&ax(&["propext"]), &v433).status, "verified");
        assert_eq!(judge(&ax(&["Demo.big"]), &v433).status, "conditional");
        let mut named = outputs("lean4lean", false);
        named.insert("reader".into(), serde_json::json!("lean4export"));
        assert_eq!(
            CountedKernel::from_outputs("kernel:lean4lean", &named).reader,
            "lean4export"
        );
        // No family recorded: the step's name is both.
        let bare = CountedKernel::from_outputs("kernel:x", &BTreeMap::new());
        assert_eq!(
            (bare.family.as_str(), bare.reader.as_str()),
            ("kernel:x", "kernel:x")
        );
    }

    fn reading(mut kernel: CountedKernel, parser: &str) -> CountedKernel {
        kernel.parser = Some(parser.into());
        kernel
    }

    #[test]
    fn kernels_that_read_an_export_with_one_parser_are_one_family() {
        let lean =
            "stubbi/qed:deploy/lean/export-input/leanchecker/QedLeancheckerForm.lean@sha256:aa";
        let l4l = "stubbi/qed:deploy/lean/export-input/lean4lean/QedLean4leanForm.lean@sha256:bb";
        let own_parsers = vec![
            reading(k("kernel:lean-4.33.1", "lean", true, false), lean),
            reading(k("kernel:lean4lean-4.33.1", "lean4lean", false, false), l4l),
        ];
        assert_eq!(judge(&[], &own_parsers).status, "verified");
        let one_parser = vec![
            reading(k("kernel:lean-4.33.1", "lean", true, false), lean),
            reading(
                k("kernel:lean4lean-4.33.1", "lean4lean", false, false),
                lean,
            ),
        ];
        assert_eq!(
            judge(&[], &one_parser).status,
            "unchecked",
            "two kernels behind one parser are one family"
        );
        let checks: BTreeMap<String, KernelCheck> = one_parser
            .iter()
            .map(|k| (k.name.clone(), KernelCheck::Accepted))
            .collect();
        assert!(!enough(&checks, &one_parser));
        let checks: BTreeMap<String, KernelCheck> = own_parsers
            .iter()
            .map(|k| (k.name.clone(), KernelCheck::Accepted))
            .collect();
        assert!(enough(&checks, &own_parsers));
        // A kernel that compiled from source names no parser and is judged by its family alone.
        let mixed = vec![
            reading(k("kernel:lean-4.33.1", "lean", true, false), lean),
            k("kernel:lean4lean-4.33.1", "lean4lean", false, false),
        ];
        assert_eq!(judge(&[], &mixed).status, "verified");
    }
}
