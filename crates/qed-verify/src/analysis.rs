//! What QED's own code concludes from exports: the pair check, the core check and the listing.
//!
//! Everything here reads parsed exports ([`crate::export::Export`]) and nothing else.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::env::Reference;
use crate::export::{Export, Kind, STANDARD_AXIOMS, hx};
use qed_core::witness::DeclarationHashes;

/// A finding that decides the analysis step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    /// A check looked at the submission and said no.
    Rejected(String),
    /// The analysis could not reach a verdict (the challenge itself is unusable, say).
    Fault(String),
}

/// Every public constant of `export` that the toolchain's `Init` also declares must be the
/// toolchain's own: the same kind, universe parameters, type and, for anything but a theorem, the
/// same value, inductive shape and recursor rules. A project cannot bring its own `Nat`, `Nat.add`,
/// `Eq` or `Quot.sound` (a `prelude` file, or an export rewritten on the way). Returns how many were
/// compared.
///
/// Two things are left out, both measured on Mathlib: private names (`_private.…`), because a module
/// that imports `Init` does not load `Init`'s private declarations and Lean names the auxiliary
/// declarations it generates on demand after the declaration they are for, so an importing module
/// can hold its own `_private.Init.Prelude.0.Nat.eq_or_lt_of_le.match_1_3`; and, for the same
/// reason, the declarations a public one reaches through such a private one: the comparison is of
/// each declaration's own content ([`Export::local_hash`]), not of everything it reaches. Kernels
/// check that what is reached is well typed; `docs/verification.md` says what this leaves open.
pub fn check_core(export: &Export, reference: &Reference) -> Result<u64, Finding> {
    let mut n = 0u64;
    for (i, c) in export.consts.iter().enumerate() {
        if c.name.starts_with("_private.") || c.name.contains("._private.") {
            continue;
        }
        if let Some(want) = reference.constants.get(&c.name) {
            n += 1;
            let got = hx(&export.local_hash(i));
            if &got != want {
                return Err(Finding::Rejected(format!(
                    "{} differs from the toolchain's own declaration of that name (a prelude or forged core declaration)",
                    c.name
                )));
            }
        }
    }
    Ok(n)
}

/// The result of the pair check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairVerdict {
    pub theorem: String,
    pub polarity: String,
    pub axioms: Vec<String>,
    pub type_sha256: String,
    pub statement_sha256: String,
    /// The target's statement hash, as the challenge export has it.
    pub target_statement_sha256: String,
    /// Whether `lake comparator` can judge this pair once the theorem is named as the target.
    pub comparator_applicable: bool,
}

/// Check a statement-style pair: the solution declares one of `candidates` as a theorem whose type
/// is the target's type (or its negation; for a `def … : Prop` target, the target itself or its
/// unfolding), every constant that type mentions is the challenge's own or the toolchain's own,
/// and its axioms are the standard three at most.
pub fn check_pair(
    challenge: &Export,
    solution: &Export,
    target: &str,
    candidates: &[String],
    reference: &Reference,
) -> Result<PairVerdict, Finding> {
    let Some(ti) = challenge.index_of(target) else {
        return Err(Finding::Fault(format!(
            "the challenge does not declare the target {target}"
        )));
    };
    let t = &challenge.consts[ti];
    let t_type = challenge.type_hash(t);
    // What a proof may state, and what a disproof may state.
    let mut proofs = Vec::new();
    match t.kind {
        Kind::Thm | Kind::Axiom => proofs.push(t_type),
        Kind::Def | Kind::Opaque => {
            // A hypothesis `def H : Prop := body`: prove `H`, or the body.
            if !is_prop_sort(challenge, t) {
                return Err(Finding::Fault(format!(
                    "the registered statement {target} is not a proposition, so nothing can prove it"
                )));
            }
            proofs.push(challenge.const_expr_hash(&t.name, &t.level_params));
            if let Some(v) = challenge.value_hash(t) {
                proofs.push(v);
            }
        }
        _ => {
            return Err(Finding::Fault(format!(
                "the registered statement {target} is a {}, not a proposition",
                t.kind.as_str()
            )));
        }
    }
    let disproofs: Vec<_> = proofs.iter().map(|p| challenge.not_of(*p)).collect();
    let declared: Vec<&String> = candidates
        .iter()
        .filter(|c| solution.index_of(c).is_some())
        .collect();
    let own: Vec<&String> = declared
        .iter()
        .copied()
        .filter(|c| challenge.index_of(c).is_none())
        .collect();
    if own.is_empty() {
        return Err(Finding::Rejected(match declared.first() {
            None => format!(
                "none of the expected theorem names ({}) is declared",
                candidates.join(", ")
            ),
            Some(c) => format!("{c} is declared by the challenge, not by the submission"),
        }));
    }
    // The first candidate that states the target; otherwise the first one, to report on.
    let mut pick = None;
    for c in &own {
        let Some(ci) = solution.index_of(c) else {
            continue;
        };
        let ty = solution.type_hash(&solution.consts[ci]);
        if proofs.contains(&ty) || disproofs.contains(&ty) {
            pick = Some(ci);
            break;
        }
    }
    let Some(ci) = pick.or_else(|| solution.index_of(own[0])) else {
        return Err(Finding::Fault(format!(
            "{} is listed but not in the export",
            own[0]
        )));
    };
    let c = &solution.consts[ci];
    if c.kind != Kind::Thm {
        return Err(Finding::Rejected(format!(
            "the submitted constant {} is declared as {}; only a theorem is accepted",
            c.name,
            c.kind.as_str()
        )));
    }
    let ty = solution.type_hash(c);
    let polarity = if proofs.contains(&ty) {
        "proof"
    } else if disproofs.contains(&ty) {
        "disproof"
    } else {
        return Err(Finding::Rejected(format!(
            "statement mismatch: {} does not state {target} (nor its negation)",
            c.name
        )));
    };
    if c.level_params != t.level_params {
        return Err(Finding::Rejected(format!(
            "statement mismatch: {} has universe parameters {:?}, the target {:?}",
            c.name, c.level_params, t.level_params
        )));
    }
    // Every constant the theorem's statement mentions must mean what it means in the challenge, or
    // be the toolchain's own (`Not`, for a disproof).
    for r in solution.uses_in_type(ci) {
        let got = hx(&solution.closure_hash(r));
        let name = &solution.consts[r].name;
        let want = match challenge.index_of(name) {
            Some(j) => hx(&challenge.closure_hash(j)),
            None => match reference.constants.get(name) {
                // A constant the challenge does not mention (`Not`, for a disproof): the core check
                // already found it to be the toolchain's own.
                Some(_) => got.clone(),
                None => {
                    return Err(Finding::Rejected(format!(
                        "statement mismatch: {} mentions {name}, which the challenge does not have",
                        c.name
                    )));
                }
            },
        };
        if got != want {
            return Err(Finding::Rejected(format!(
                "statement mismatch: {name} means something else in the submission than in the challenge"
            )));
        }
    }
    let axioms = solution.axioms(ci);
    let extra: Vec<&String> = axioms
        .iter()
        .filter(|a| !STANDARD_AXIOMS.contains(&a.as_str()))
        .collect();
    if !extra.is_empty() {
        return Err(Finding::Rejected(format!(
            "axioms outside the permitted set: {}",
            extra
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let comparator_applicable = polarity == "proof" && t.kind == Kind::Thm && proofs[0] == ty;
    Ok(PairVerdict {
        theorem: c.name.clone(),
        polarity: polarity.into(),
        axioms,
        type_sha256: hx(&ty),
        statement_sha256: hx(&solution.statement_hash(ci)),
        target_statement_sha256: hx(&challenge.statement_hash(ti)),
        comparator_applicable,
    })
}

/// A same-name pair: each of `names` is a theorem of the solution with the challenge's statement.
pub fn check_same_name(
    challenge: &Export,
    solution: &Export,
    names: &[String],
    reference: &Reference,
) -> Result<Vec<PairVerdict>, Finding> {
    let mut out = Vec::new();
    for n in names {
        out.push(
            check_pair(challenge, solution, n, std::slice::from_ref(n), reference).or_else(
                |e| match e {
                    // In this style the theorem has the challenge's name, so "declared by the challenge" is expected.
                    Finding::Rejected(m) if m.contains("declared by the challenge") => {
                        same_name_one(challenge, solution, n, reference)
                    }
                    other => Err(other),
                },
            )?,
        );
    }
    Ok(out)
}

fn same_name_one(
    challenge: &Export,
    solution: &Export,
    name: &str,
    reference: &Reference,
) -> Result<PairVerdict, Finding> {
    let ti = challenge
        .index_of(name)
        .ok_or_else(|| Finding::Fault(format!("the challenge does not declare {name}")))?;
    let ci = solution
        .index_of(name)
        .ok_or_else(|| Finding::Rejected(format!("the solution does not declare {name}")))?;
    let (t, c) = (&challenge.consts[ti], &solution.consts[ci]);
    if c.kind != Kind::Thm {
        return Err(Finding::Rejected(format!(
            "{name} is declared as {}; only a theorem is accepted",
            c.kind.as_str()
        )));
    }
    if challenge.statement_hash(ti) != solution.statement_hash(ci)
        || t.level_params != c.level_params
    {
        return Err(Finding::Rejected(format!(
            "statement mismatch: {name} states something else than in the challenge"
        )));
    }
    let _ = reference;
    let axioms = solution.axioms(ci);
    let extra: Vec<&String> = axioms
        .iter()
        .filter(|a| !STANDARD_AXIOMS.contains(&a.as_str()))
        .collect();
    if !extra.is_empty() {
        return Err(Finding::Rejected(format!(
            "axioms outside the permitted set: {}",
            extra
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    Ok(PairVerdict {
        theorem: name.into(),
        polarity: "proof".into(),
        axioms,
        type_sha256: hx(&solution.type_hash(c)),
        statement_sha256: hx(&solution.statement_hash(ci)),
        target_statement_sha256: hx(&challenge.statement_hash(ti)),
        comparator_applicable: true,
    })
}

fn is_prop_sort(e: &Export, c: &crate::export::Const) -> bool {
    // `Sort 0`, hashed as the parser hashes it.
    use sha2::{Digest, Sha256};
    let zero: [u8; 32] = Sha256::digest([0x10u8]).into();
    let mut s = Sha256::new();
    s.update([0x21u8]);
    s.update(zero);
    let prop: [u8; 32] = s.finalize().into();
    e.type_hash(c) == prop
}

/// Display data a project's export step wrote beside the export (`qed-export --describe`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Described {
    pub name: String,
    #[serde(default)]
    pub module: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub instance: bool,
    #[serde(default)]
    pub line: u64,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default, rename = "type")]
    pub type_text: String,
}

/// One declaration QED lists from a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub hashes: DeclarationHashes,
    pub value_sha256: Option<String>,
    pub module: String,
    pub line: u64,
    pub type_text: String,
    pub doc: Option<String>,
    pub uses: Vec<String>,
}

/// Names Lean generates for its own bookkeeping, which are checked but not listed.
pub fn is_auxiliary(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name);
    name.split('.')
        .any(|p| p.starts_with('_') || p.starts_with('«'))
        || last.starts_with("eq_")
        || last.starts_with("match_")
        || last.starts_with("proof_")
        || matches!(
            last,
            "rec"
                | "recOn"
                | "casesOn"
                | "below"
                | "brecOn"
                | "binductionOn"
                | "ibelow"
                | "noConfusion"
                | "noConfusionType"
                | "injEq"
                | "inj"
                | "sizeOf_spec"
                | "eq_def"
                | "eq_unfold"
                | "ind"
                | "mk"
        )
}

/// The declarations a project run lists: those of the project's own modules (from the describe
/// sidecar, matched by name to the export), without Lean's auxiliary ones.
pub fn list(export: &Export, described: &[Described]) -> Vec<Listed> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for d in described {
        if is_auxiliary(&d.name) || !seen.insert(d.name.clone()) {
            continue;
        }
        let Some(i) = export.index_of(&d.name) else {
            continue;
        };
        let c = &export.consts[i];
        let kind = if d.instance && c.kind == Kind::Def {
            "instance"
        } else {
            c.kind.as_str()
        };
        out.push(Listed {
            hashes: DeclarationHashes {
                name: c.name.clone(),
                kind: kind.to_string(),
                type_sha256: hx(&export.type_hash(c)),
                statement_sha256: hx(&export.statement_hash(i)),
                axioms: export.axioms(i),
            },
            value_sha256: export.value_hash(c).map(|h| hx(&h)),
            module: d.module.clone(),
            line: d.line,
            type_text: d.type_text.clone(),
            doc: d.doc.clone(),
            uses: export.uses(i),
        });
    }
    out.sort_by(|a, b| a.hashes.name.cmp(&b.hashes.name));
    out
}

/// Status of a listed theorem from its axioms.
pub fn status_of(axioms: &[String]) -> &'static str {
    if axioms.iter().any(|a| a == "sorryAx") {
        "incomplete"
    } else if axioms.iter().all(|a| STANDARD_AXIOMS.contains(&a.as_str())) {
        "verified"
    } else {
        "conditional"
    }
}

/// Counts by status, for a project's summary.
pub fn summary(listed: &[Listed]) -> BTreeMap<String, u64> {
    let mut m = BTreeMap::new();
    for l in listed {
        if l.hashes.kind == "theorem" {
            *m.entry(status_of(&l.hashes.axioms).to_string())
                .or_insert(0) += 1;
        }
        *m.entry(format!("kind:{}", l.hashes.kind)).or_insert(0) += 1;
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auxiliary_names() {
        for aux in [
            "Foo.match_1",
            "_private.A.0.x",
            "Foo.eq_1",
            "Nat.rec",
            "T.casesOn",
            "f._proof_1",
            "S.mk.injEq",
        ] {
            assert!(is_auxiliary(aux), "{aux}");
        }
        for real in ["Nat.add_comm", "Cat.solution", "Foo.matches"] {
            assert!(!is_auxiliary(real), "{real}");
        }
    }

    #[test]
    fn statuses() {
        assert_eq!(status_of(&["propext".into()]), "verified");
        assert_eq!(status_of(&["Foo.hyp".into()]), "conditional");
        assert_eq!(
            status_of(&["sorryAx".into(), "propext".into()]),
            "incomplete"
        );
    }
}
