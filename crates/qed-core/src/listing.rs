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
//!   compiled modules as given without naming a passing replay of them, and so counts no kernel
//!   ([`took_library_as_given`]). Never listed.
//!
//! Only a passing run is judged; a run that did not pass lists nothing.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::attestation::Attestation;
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
    /// The parser the kernel read a submitted export with, when it read one (ADR 0056,
    /// decision 5, rule 2). Two kernels that read with one parser count as one family.
    pub parser: Option<String>,
}

impl CountedKernel {
    /// Whether this kernel counts as independent of `own`: of another family, and, when both
    /// read a submitted export, with another parser.
    fn independent_of(&self, own: &CountedKernel) -> bool {
        self.family != own.family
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

/// Whether a counted kernel step read a submitted export, which its outputs say by naming the
/// registry module it checked (`registry_module_sha256`, as `registry_entries::RunFacts` reads
/// it), and names no parser. Such a step counts no kernel: rule 2 of ADR 0056, decision 5, needs
/// the parser to tell two kernels behind one parser apart, and must not fall back to the family.
fn read_an_export_without_a_parser(s: &crate::run::StepRecord) -> bool {
    s.outputs.contains_key("registry_module_sha256")
        && s.outputs
            .get("parser")
            .and_then(|v| v.as_str())
            .is_none_or(str::is_empty)
}

/// The counting kernels that accepted a passing run, read from its steps. None, when the run took
/// a library's compiled modules as given and names no replay of them ([`took_library_as_given`]),
/// or is a marked private research dependency trial that has not been qualified for public listing.
/// A step that read a submitted export without naming its parser is left out.
pub fn counted_kernels(a: &Attestation) -> Vec<CountedKernel> {
    if a.research_dependency.is_some() || took_library_as_given(a) {
        return Vec::new();
    }
    a.steps
        .iter()
        .filter(|s| s.kind == StepKind::Kernel && s.counts && s.verdict == StepVerdict::Ok)
        .filter(|s| !read_an_export_without_a_parser(s))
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

/// Whether the run's declarations count no kernel because the run took its library's compiled
/// modules as given and names no replay of them ([`takes_library_modules`],
/// [`names_library_replay`]). Such declarations are `unchecked` and never listed (ADR 0021).
pub fn took_library_as_given(a: &Attestation) -> bool {
    takes_library_modules(a) && !names_library_replay(a)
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
            parser: None,
        }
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

    #[test]
    fn a_kernel_that_read_an_export_counts_only_with_its_parser() {
        let mut a = crate::attestation::tests::sample();
        let step = a.steps[0].clone();
        let kernel = |name: &str, family: &str, own: bool, parser: Option<&str>| {
            let mut s = step.clone();
            s.name = name.into();
            s.outputs = BTreeMap::from([
                ("family".to_string(), serde_json::json!(family)),
                ("own".to_string(), serde_json::json!(own)),
                (
                    "registry_module_sha256".to_string(),
                    serde_json::json!("ab".repeat(32)),
                ),
            ]);
            if let Some(p) = parser {
                s.outputs.insert("parser".to_string(), serde_json::json!(p));
            }
            s
        };
        a.steps = vec![
            kernel("kernel:lean-4.33.1", "lean", true, Some("lean-parser")),
            kernel(
                "kernel:lean4lean-4.33.1",
                "lean4lean",
                false,
                Some("l4l-parser"),
            ),
        ];
        assert_eq!(judge(&[], &counted_kernels(&a)).status, "verified");
        // The second names no parser: it could share the first one's, so it counts nothing.
        a.steps[1] = kernel("kernel:lean4lean-4.33.1", "lean4lean", false, None);
        assert_eq!(counted_kernels(&a).len(), 1);
        assert_eq!(judge(&[], &counted_kernels(&a)).status, "unchecked");
        a.steps[1] = kernel("kernel:lean4lean-4.33.1", "lean4lean", false, Some(""));
        assert_eq!(judge(&[], &counted_kernels(&a)).status, "unchecked");
    }
}
