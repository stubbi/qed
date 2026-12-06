//! Whether a declaration is listed, and as what. Each declaration is judged on its own.
//!
//! - **verified**: every counting kernel of its toolchain accepted it, at least two independent
//!   kernels did (the toolchain's own checker and one of another family), and it rests only on
//!   `propext`, `Classical.choice` and `Quot.sound`;
//! - **conditional**: the same, except that it rests on other axioms, which are named. A kernel that
//!   declined it because of those axioms counts as declined, never as accepted;
//! - **open**: its own proof is `sorry`. It refers to `sorryAx` directly, its statement does not,
//!   and the kernels accepted the declaration as the listing rule requires. An open statement is
//!   a claim nobody has proved: shown as such, never counted as verified and never indexed;
//! - **incomplete**: it rests on `sorryAx` in any other way, such as through a lemma it uses that
//!   is open. Never listed;
//! - **unchecked**: fewer kernels accepted it than the rule needs. Never listed.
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
}

/// The counting kernels that accepted a passing run, read from its steps.
pub fn counted_kernels(a: &Attestation) -> Vec<CountedKernel> {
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
        })
        .collect()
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
/// open statement. `uses` are the constants its type and value refer to directly; `type_text` is
/// its statement as Lean prints it.
pub fn judge_declaration(
    axioms: &[String],
    uses: &[String],
    type_text: &str,
    kernels: &[CountedKernel],
) -> Judgement {
    let mut j = judge(axioms, kernels);
    let own_sorry = uses.iter().any(|u| u == "sorryAx") && !mentions_sorry(type_text);
    if j.status == "incomplete" && own_sorry && enough(&j.kernels, kernels) {
        j.status = "open";
    }
    j
}

/// Whether a printed statement contains the word `sorry`, outside a longer name.
fn mentions_sorry(type_text: &str) -> bool {
    type_text
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.' || c == '\''))
        .any(|w| w == "sorry" || w.ends_with(".sorry"))
}

/// Whether the accepting kernels meet the listing rule: the toolchain's own checker and one of
/// another family.
fn enough(checks: &BTreeMap<String, KernelCheck>, kernels: &[CountedKernel]) -> bool {
    let accepted: Vec<&CountedKernel> = kernels
        .iter()
        .filter(|k| checks.get(&k.name) == Some(&KernelCheck::Accepted))
        .collect();
    accepted.iter().any(|k| k.own)
        && accepted.iter().any(|k| {
            !k.own
                && accepted
                    .iter()
                    .filter(|o| o.own)
                    .all(|o| o.family != k.family)
        })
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
    let own = accepted.iter().any(|k| k.own);
    let other_family = accepted.iter().any(|k| {
        !k.own
            && accepted
                .iter()
                .filter(|o| o.own)
                .all(|o| o.family != k.family)
    });
    let enough = own && other_family;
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
        let open = judge_declaration(
            &sorry,
            &ax(&["sorryAx", "Nat"]),
            "∀ (n : Nat), n = n",
            &six(),
        );
        assert_eq!(open.status, "open");
        assert!(!open.listed());
        // Resting on another declaration's sorry is not this statement's own gap.
        let through = judge_declaration(&sorry, &ax(&["Demo.open_lemma"]), "1 = 1", &six());
        assert_eq!(through.status, "incomplete");
        // A statement that itself contains sorry states nothing.
        let in_type = judge_declaration(&sorry, &ax(&["sorryAx"]), "sorry = 1", &six());
        assert_eq!(in_type.status, "incomplete");
        assert!(!mentions_sorry("not_sorry_lemma = 1 ∧ x.sorry_free"));
        // The kernel rule still holds.
        let own_only = vec![k("kernel:lean-default", "lean", true, false)];
        let few = judge_declaration(&sorry, &ax(&["sorryAx"]), "1 = 1", &own_only);
        assert_eq!(few.status, "incomplete");
        // Without sorry, nothing changes.
        assert_eq!(
            judge_declaration(&[], &[], "1 = 1", &six()).status,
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
}
