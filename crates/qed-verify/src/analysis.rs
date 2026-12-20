//! What QED's own code concludes from exports: the pair check, the core check and the listing.
//!
//! Everything here reads parsed exports ([`crate::export::Export`]) and nothing else.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::env::Reference;
use crate::export::{Export, Kind, STANDARD_AXIOMS, hx, plain_name};
use qed_core::learn_rules::{MAX_GRAPH_NAMES, ModuleGraph};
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
    /// The theorem's universe parameters and the target's they were read as, when the two differ
    /// (ADR 0049). The comparator's copy of the theorem takes the target's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub universe_renaming: Option<UniverseRenaming>,
}

/// Universe parameters read as others, position by position (ADR 0049).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniverseRenaming {
    /// The theorem's own, as its declaration lists them.
    pub own: Vec<String>,
    /// The target's.
    pub read_as: Vec<String>,
}

/// A target must be in the checked part of the challenge export.
fn checked_challenge_index(challenge: &Export, target: &str) -> Result<usize, Finding> {
    let ti = challenge.index_of(target).ok_or_else(|| {
        Finding::Fault(format!(
            "the challenge does not declare the target {target}"
        ))
    })?;
    if challenge.is_unchecked(ti) {
        return Err(Finding::Fault(format!(
            "the challenge target {target} is not checked by the kernels"
        )));
    }
    Ok(ti)
}

/// Check a statement-style pair: the solution declares one of `candidates` as a theorem whose type
/// is the target's type (or its negation; for a `def … : Prop` target, the target itself or its
/// unfolding), every constant that type mentions is the challenge's own or the toolchain's own,
/// and its axioms are the standard three at most. The theorem's universe parameters are renamed to
/// the target's, in order, before its type is compared (ADR 0049).
pub fn check_pair(
    challenge: &Export,
    solution: &Export,
    target: &str,
    candidates: &[String],
    reference: &Reference,
) -> Result<PairVerdict, Finding> {
    let ti = checked_challenge_index(challenge, target)?;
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
        if let Some(ty) = solution.type_hash_as(ci, &t.level_params)
            && (proofs.contains(&ty) || disproofs.contains(&ty))
        {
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
    if c.level_params.len() != t.level_params.len() {
        return Err(Finding::Rejected(format!(
            "statement mismatch: {} has universe parameters {:?}, the target {:?}",
            c.name, c.level_params, t.level_params
        )));
    }
    let renamed = c.level_params != t.level_params;
    if renamed
        && !c
            .level_params
            .iter()
            .chain(&t.level_params)
            .all(|n| plain_name(n))
    {
        return Err(Finding::Rejected(format!(
            "statement mismatch: {} has universe parameters {:?}, the target {:?}; QED reads universe parameters as the target's only when each is one plain name",
            c.name, c.level_params, t.level_params
        )));
    }
    // The type in the target's universe names: what the pair records as its statement.
    let ty = solution.type_hash_as(ci, &t.level_params);
    let polarity = match ty {
        Some(ty) if proofs.contains(&ty) => "proof",
        Some(ty) if disproofs.contains(&ty) => "disproof",
        _ => {
            let read_as = if renamed {
                format!(
                    ", its universe parameters {:?} read as the target's {:?}",
                    c.level_params, t.level_params
                )
            } else {
                String::new()
            };
            return Err(Finding::Rejected(format!(
                "statement mismatch: {} does not state {target} (nor its negation){read_as}",
                c.name
            )));
        }
    };
    let (ty, statement) = match (ty, solution.statement_hash_as(ci, &t.level_params)) {
        (Some(ty), Some(statement)) => (ty, statement),
        _ => {
            return Err(Finding::Fault(format!(
                "{} states {target}, but its statement hash could not be computed",
                c.name
            )));
        }
    };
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
        statement_sha256: hx(&statement),
        target_statement_sha256: hx(&challenge.statement_hash(ti)),
        comparator_applicable,
        universe_renaming: renamed.then(|| UniverseRenaming {
            own: c.level_params.clone(),
            read_as: t.level_params.clone(),
        }),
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

/// A comparator configuration of a project, name by name: each of `names` checked as
/// [`check_same_name`] checks it, so that the run can record which names matched and why the others
/// did not. The core check of both exports comes first; a forged core rejects every name.
pub fn compare_names(
    challenge: &Export,
    solution: &Export,
    names: &[String],
    reference: &Reference,
    challenge_names: &std::collections::BTreeSet<String>,
    solution_names: &std::collections::BTreeSet<String>,
) -> Vec<(String, Result<PairVerdict, Finding>)> {
    let core = check_core(challenge, reference).and_then(|_| check_core(solution, reference));
    names
        .iter()
        .map(|n| {
            let r = match &core {
                Err(Finding::Rejected(m)) => Err(Finding::Rejected(m.clone())),
                Err(Finding::Fault(m)) => Err(Finding::Fault(m.clone())),
                Ok(_) if !challenge_names.contains(n) => Err(Finding::Fault(format!(
                    "the challenge module does not declare {n}"
                ))),
                Ok(_) if !solution_names.contains(n) => Err(Finding::Rejected(format!(
                    "the solution module does not declare {n}"
                ))),
                Ok(_) => check_same_name(challenge, solution, std::slice::from_ref(n), reference)
                    .and_then(|mut v| {
                        v.pop()
                            .ok_or_else(|| Finding::Fault(format!("no verdict for {n}")))
                    }),
            };
            (n.clone(), r)
        })
        .collect()
}

fn same_name_one(
    challenge: &Export,
    solution: &Export,
    name: &str,
    reference: &Reference,
) -> Result<PairVerdict, Finding> {
    let ti = checked_challenge_index(challenge, name)?;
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
        universe_renaming: None,
    })
}

pub(crate) fn is_prop_sort(e: &Export, c: &crate::export::Const) -> bool {
    // `Sort 0`, hashed as the parser hashes it.
    use sha2::{Digest, Sha256};
    let zero: [u8; 32] = Sha256::digest([0x10u8]).into();
    let mut s = Sha256::new();
    s.update([0x21u8]);
    s.update(zero);
    let prop: [u8; 32] = s.finalize().into();
    e.type_hash(c) == prop
}

/// What the export step wrote beside the export for one own declaration
/// (`qed-export --describe-out`): its name's parts, its module, its position, its docstring and the
/// binders of its type. The export step runs no code the modules registered; QED still treats these
/// lines as data: a name must be a constant of the export, and the statement text comes from the
/// export ([`crate::pretty`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Described {
    #[serde(default, deserialize_with = "bounded_parts")]
    pub parts: Vec<serde_json::Value>,
    #[serde(default)]
    pub module: String,
    #[serde(default)]
    pub line: u64,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default, deserialize_with = "bounded_binders")]
    pub binders: Option<Vec<(String, String)>>,
}

/// A name's parts, refused past [`MAX_NAME_PARTS`] before more are read.
fn bounded_parts<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<serde_json::Value>, D::Error> {
    struct Parts;
    impl<'de> serde::de::Visitor<'de> for Parts {
        type Value = Vec<serde_json::Value>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(f, "a list of name parts")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut s: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(v) = s.next_element::<serde_json::Value>()? {
                if out.len() == MAX_NAME_PARTS {
                    return Err(serde::de::Error::custom(format!(
                        "a name with more than {MAX_NAME_PARTS} parts"
                    )));
                }
                out.push(v);
            }
            Ok(out)
        }
    }
    d.deserialize_seq(Parts)
}

/// A type's binders, each name cut to [`MAX_BINDER_NAME`] characters as it is read; past
/// [`MAX_BINDERS`] the rest are skipped unread and the type keeps none.
fn bounded_binders<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Vec<(String, String)>>, D::Error> {
    struct Binders;
    impl<'de> serde::de::Visitor<'de> for Binders {
        type Value = Option<Vec<(String, String)>>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(f, "a list of binders or null")
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_seq(self)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut s: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some((mut name, kind)) = s.next_element::<(String, String)>()? {
                if out.len() == MAX_BINDERS {
                    while s.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    return Ok(None);
                }
                if let Some((i, _)) = name.char_indices().nth(MAX_BINDER_NAME) {
                    name.truncate(i);
                    name.shrink_to_fit();
                }
                out.push((name, kind));
            }
            Ok(Some(out))
        }
    }
    d.deserialize_option(Binders)
}

/// Longest line of a describe file QED reads.
const MAX_DESCRIBE_LINE: usize = 8 << 20;
/// Largest describe file QED reads.
const MAX_DESCRIBE_BYTES: u64 = 64 << 20;
/// Most parts a declaration's name may have.
const MAX_NAME_PARTS: usize = 256;
/// Longest binder name QED keeps, in characters.
const MAX_BINDER_NAME: usize = 256;
/// Longest docstring QED keeps; a longer one is cut at a character boundary and marked.
pub const MAX_DOC_BYTES: usize = 16 << 10;
/// Most binders QED takes for one type.
const MAX_BINDERS: usize = 4096;

impl Described {
    /// The declaration's name as the export parser writes it, from its parts.
    pub fn name(&self) -> Option<String> {
        crate::export::name_from_parts(&self.parts)
    }

    /// The type's own binders, when the exporter wrote them all and they read as binders.
    pub fn own_binders(&self) -> Option<Vec<crate::pretty::Binder>> {
        let b = self.binders.as_ref()?;
        if b.len() > MAX_BINDERS {
            return None;
        }
        b.iter()
            .map(|(n, k)| {
                Some(crate::pretty::Binder {
                    name: n.chars().take(MAX_BINDER_NAME).collect(),
                    kind: crate::pretty::binder_kind(k)?,
                })
            })
            .collect()
    }
}

/// Read a describe file the export step wrote: line by line, each line bounded, every docstring
/// cut to [`MAX_DOC_BYTES`], without following a link. A line that does not parse is an error: the
/// file says which declarations the run lists, so it is read whole or not at all.
pub fn read_described(path: &std::path::Path) -> Result<Vec<Described>, String> {
    read_described_within(path, MAX_DESCRIBE_BYTES)
}

/// [`read_described`] for a file of at most `max_bytes`. What it keeps of each line is bounded too:
/// a docstring is cut, binder names are cut, and a type with more binders than QED takes keeps none.
fn read_described_within(path: &std::path::Path, max_bytes: u64) -> Result<Vec<Described>, String> {
    use std::io::{BufRead, Read};
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("the declaration list is missing or is a link: {e}"))?;
    if !f.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("the declaration list is not a regular file".into());
    }
    let mut r = std::io::BufReader::with_capacity(1 << 20, f);
    let mut out = Vec::new();
    let mut buf = Vec::new();
    let mut line = 0u64;
    let mut total = 0u64;
    loop {
        buf.clear();
        let n = std::io::Read::by_ref(&mut r)
            .take(MAX_DESCRIBE_LINE as u64 + 1)
            .read_until(b'\n', &mut buf)
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        line += 1;
        total += n as u64;
        if total > max_bytes {
            return Err(format!(
                "the declaration list is larger than {} MiB",
                max_bytes >> 20
            ));
        }
        if n > MAX_DESCRIBE_LINE {
            return Err(format!(
                "line {line} of the declaration list is longer than {MAX_DESCRIBE_LINE} bytes"
            ));
        }
        if buf.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        let mut d: Described = serde_json::from_slice(&buf)
            .map_err(|e| format!("line {line} of the declaration list does not parse: {e}"))?;
        if let Some(doc) = d.doc.as_mut() {
            cut_doc(doc);
        }
        out.push(d);
    }
    Ok(out)
}

/// Cut a docstring to [`MAX_DOC_BYTES`] at a character boundary, and say so.
pub fn cut_doc(doc: &mut String) {
    if doc.len() <= MAX_DOC_BYTES {
        return;
    }
    let mut end = MAX_DOC_BYTES;
    while !doc.is_char_boundary(end) {
        end -= 1;
    }
    doc.truncate(end);
    doc.push_str("\n\n[QED shows the first 16 KiB of this docstring.]");
    doc.shrink_to_fit();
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
    /// Its statement rests on `sorryAx`, through its type or a constant the type mentions.
    #[serde(default)]
    pub sorry_in_statement: bool,
    /// Its own proof mentions `sorryAx`.
    #[serde(default)]
    pub sorry_in_proof: bool,
    /// For a course draft: the constant's closure hash ([`Export::closure_hash`]), which
    /// follows every constant it refers to, the run's unlisted ones included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closure_sha256: Option<String>,
}

/// What the constants of the run's own `modules` refer to: each with the constants its type and
/// value name directly, sorted. The run's own constants are those of the describe lines, which
/// the export step writes for every constant a module adds, auxiliary and private ones included.
/// Past [`MAX_GRAPH_NAMES`] names in all, the graph is cut: empty, and marked so.
pub fn module_graph(export: &Export, described: &[Described], modules: &[String]) -> ModuleGraph {
    let mut refs = std::collections::BTreeMap::new();
    let mut names = 0usize;
    for d in described {
        if !modules.contains(&d.module.replace(['«', '»'], "")) {
            continue;
        }
        let Some(i) = d.name().and_then(|n| export.index_of(&n)) else {
            continue;
        };
        let mut to: Vec<String> = export
            .refs(i)
            .map(|r| export.consts[r].name.clone())
            .collect();
        to.sort();
        to.dedup();
        names += 1 + to.len();
        if names > MAX_GRAPH_NAMES {
            return ModuleGraph {
                refs: Default::default(),
                cut: true,
            };
        }
        refs.insert(export.consts[i].name.clone(), to);
    }
    ModuleGraph { refs, cut: false }
}

/// Names Lean generates for its own bookkeeping, which are checked but not listed
/// ([`qed_core::listing::auxiliary`], shared with the course's checks, which must know which
/// constants QED does not list).
pub fn is_auxiliary(name: &str, kind: Kind) -> bool {
    qed_core::listing::auxiliary(name, kind.as_str())
}

/// The declarations a project run lists: the own declarations the export step named (its describe
/// lines), each found in the export by name, without Lean's auxiliary ones. Kinds, hashes and axioms
/// come from the export, the statement text from [`crate::pretty`]. A named declaration the export
/// does not contain, or one placed in a module the run did not build, is an error: the two files
/// come from one process, which describes only those modules. Declarations of `packages` (the
/// modules of the packages the run fetched and built) are not listed; with the own ones they are
/// the constants the run declared, which the statement text never hides behind notation.
/// With `course`, each listed declaration also records [`Listed::closure_sha256`].
pub fn list(
    export: &Export,
    described: &[Described],
    modules: &[String],
    packages: &[String],
    course: bool,
) -> Result<Vec<Listed>, String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let run = run_names(described);
    for d in described {
        let Some(name) = d.name() else {
            return Err("the declaration list names a declaration without a name".into());
        };
        let Some(i) = export.index_of(&name) else {
            return Err(format!(
                "the declaration list names {name}, which the export does not contain"
            ));
        };
        // Lean escapes a module part such as `fun` as `«fun»`; QED's module names are unescaped.
        let module = d.module.replace(['«', '»'], "");
        if packages.contains(&module) {
            continue;
        }
        if !modules.contains(&module) {
            return Err(format!(
                "the declaration list puts {name} in module {}, which this run did not build",
                d.module
            ));
        }
        let c = &export.consts[i];
        // No kernel checks an unsafe or partial declaration (`Export::unchecked`), so none is
        // listed. A `partial def` is listed by its safe opaque constant; its twin is left out.
        if export.is_unchecked(i) || is_auxiliary(&name, c.kind) || !seen.insert(name) {
            continue;
        }
        let binders = d.own_binders();
        out.push(Listed {
            hashes: DeclarationHashes {
                name: c.name.clone(),
                kind: c.kind.as_str().to_string(),
                type_sha256: hx(&export.type_hash(c)),
                statement_sha256: hx(&export.statement_hash(i)),
                axioms: export.axioms(i),
            },
            value_sha256: export.value_hash(c).map(|h| hx(&h)),
            module: d.module.clone(),
            line: d.line,
            type_text: crate::pretty::type_text(export, i, binders.as_deref(), &run),
            doc: d.doc.clone(),
            uses: export.uses(i),
            sorry_in_statement: export.statement_rests_on_sorry(i),
            sorry_in_proof: export.proof_mentions_sorry(i),
            closure_sha256: course.then(|| hx(&export.closure_hash(i))),
        });
    }
    out.sort_by(|a, b| a.hashes.name.cmp(&b.hashes.name));
    Ok(out)
}

/// The names of the declarations the describe lines name: the constants the run declared.
pub fn run_names(described: &[Described]) -> std::collections::HashSet<String> {
    described.iter().filter_map(|d| d.name()).collect()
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

    const TINY: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.33.1"}}}
{"in":1,"str":{"pre":0,"str":"P"}}
{"in":2,"str":{"pre":0,"str":"p"}}
{"in":3,"str":{"pre":0,"str":"t"}}
{"il":1,"succ":0}
{"ie":0,"sort":0}
{"axiom":{"name":1,"levelParams":[],"type":0,"isUnsafe":false}}
{"ie":1,"const":{"name":1,"us":[]}}
{"axiom":{"name":2,"levelParams":[],"type":1,"isUnsafe":false}}
{"ie":2,"const":{"name":2,"us":[]}}
{"thm":{"name":3,"levelParams":[],"type":1,"value":2,"all":[3]}}
"#;

    #[test]
    fn unchecked_inventory_is_ineligible_as_a_target() {
        let mut export = Export::parse(TINY.as_bytes(), crate::export::Limits::default()).unwrap();
        let i = export.index_of("P").unwrap();
        assert_eq!(checked_challenge_index(&export, "P"), Ok(i));
        export.consts[i].is_unsafe = true;
        assert!(matches!(
            checked_challenge_index(&export, "P"),
            Err(Finding::Fault(m)) if m.contains("not checked by the kernels")
        ));
    }

    /// A project lists only declarations of the modules the run built, whatever the describe
    /// lines say: a constant of a dependency or of `Init` is never listed as the project's.
    #[test]
    fn a_listed_declaration_is_in_a_module_the_run_built() {
        let e = Export::parse(TINY.as_bytes(), crate::export::Limits::default()).unwrap();
        let d = vec![Described {
            parts: vec![serde_json::json!("t")],
            module: "Proj.Sub".into(),
            ..Default::default()
        }];
        let own = ["Proj".to_string(), "Proj.Sub".to_string()];
        let l = list(&e, &d, &own, &[], false).unwrap();
        assert_eq!(
            (l[0].hashes.name.as_str(), l[0].module.as_str()),
            ("t", "Proj.Sub")
        );
        let err = list(&e, &d, &own[..1], &[], false).unwrap_err();
        assert!(err.contains("t") && err.contains("Proj.Sub"), "{err}");
        let escaped = vec![Described {
            module: "Proj.«fun»".into(),
            ..d[0].clone()
        }];
        assert!(list(&e, &escaped, &["Proj.fun".to_string()], &[], false).is_ok());
    }

    /// `axiom P : Prop` and `t : ∀ (x : Prop), x → x`, declared in the challenge as an axiom (a
    /// statement to prove) and in the solution as a theorem with the proof `body`.
    fn identity_export(solution: bool, body: &str, ty: &str) -> Export {
        let t = if solution {
            format!(
                r#"{{"thm":{{"name":3,"levelParams":[],"type":{ty},"value":{body},"all":[3]}}}}"#
            )
        } else {
            format!(r#"{{"axiom":{{"name":3,"levelParams":[],"type":{ty},"isUnsafe":false}}}}"#)
        };
        let text = format!(
            r#"{{"meta":{{"exporter":{{"name":"lean4export","version":"3.1.0"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"x","version":"4.36.0"}}}}}}
{{"in":1,"str":{{"pre":0,"str":"x"}}}}
{{"in":2,"str":{{"pre":0,"str":"h"}}}}
{{"in":3,"str":{{"pre":0,"str":"t"}}}}
{{"ie":0,"sort":0}}
{{"ie":1,"bvar":0}}
{{"ie":2,"bvar":1}}
{{"ie":3,"forallE":{{"name":2,"type":1,"body":2,"binderInfo":"default"}}}}
{{"ie":4,"forallE":{{"name":1,"type":0,"body":3,"binderInfo":"default"}}}}
{{"ie":5,"lam":{{"name":2,"type":1,"body":1,"binderInfo":"default"}}}}
{{"ie":6,"lam":{{"name":1,"type":0,"body":5,"binderInfo":"default"}}}}
{{"ie":7,"forallE":{{"name":2,"type":1,"body":1,"binderInfo":"default"}}}}
{t}
"#
        );
        Export::parse(text.as_bytes(), crate::export::Limits::default()).unwrap()
    }

    /// An export written line by line, handing out the indices of names, levels and expressions.
    struct Lines {
        text: String,
        /// Each name by its prefix's index and its last part.
        names: Vec<(usize, String)>,
        /// Each level parameter by its name's index; index 0 is the level zero.
        levels: Vec<usize>,
        exprs: usize,
    }

    impl Lines {
        fn new() -> Lines {
            Lines {
                text: r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.33.1"}}}"#.to_string() + "\n",
                names: vec![(0, String::new())],
                levels: vec![0],
                exprs: 0,
            }
        }

        fn line(&mut self, l: &str) {
            self.text.push_str(l);
            self.text.push('\n');
        }

        /// The name of one part `s`.
        fn name(&mut self, s: &str) -> usize {
            self.name_in(0, s)
        }

        /// The name with the prefix `pre` (a name's index) and the last part `s`.
        fn name_in(&mut self, pre: usize, s: &str) -> usize {
            if let Some(i) = self.names.iter().position(|n| n.0 == pre && n.1 == s) {
                return i;
            }
            self.names.push((pre, s.into()));
            let i = self.names.len() - 1;
            self.line(&format!(
                r#"{{"in":{i},"str":{{"pre":{pre},"str":"{s}"}}}}"#
            ));
            i
        }

        /// `0`, or the level parameter `s`.
        fn level(&mut self, s: &str) -> usize {
            if s == "0" {
                return 0;
            }
            let n = self.name(s);
            self.level_of(n)
        }

        /// The level parameter named by the name of index `n`.
        fn level_of(&mut self, n: usize) -> usize {
            if let Some(i) = self.levels.iter().skip(1).position(|&l| l == n) {
                return i + 1;
            }
            self.levels.push(n);
            let i = self.levels.len() - 1;
            self.line(&format!(r#"{{"il":{i},"param":{n}}}"#));
            i
        }

        fn expr(&mut self, body: &str) -> usize {
            let i = self.exprs;
            self.exprs += 1;
            self.line(&format!(r#"{{"ie":{i},{body}}}"#));
            i
        }

        fn forall(&mut self, name: &str, ty: usize, body: usize) -> usize {
            let n = self.name(name);
            self.expr(&format!(
                r#""forallE":{{"name":{n},"type":{ty},"body":{body},"binderInfo":"default"}}"#
            ))
        }

        fn constant(&mut self, name: &str, levels: &[&str]) -> usize {
            let n = self.name(name);
            let us: Vec<String> = levels.iter().map(|l| self.level(l).to_string()).collect();
            self.expr(&format!(
                r#""const":{{"name":{n},"us":[{}]}}"#,
                us.join(",")
            ))
        }

        /// A declaration's `levelParams`.
        fn params(&mut self, ps: &[&str]) -> String {
            let v: Vec<String> = ps.iter().map(|p| self.name(p).to_string()).collect();
            format!("[{}]", v.join(","))
        }

        fn parse(self) -> Export {
            Export::parse(self.text.as_bytes(), crate::export::Limits::default()).unwrap()
        }
    }

    #[derive(Clone, Copy)]
    enum Form {
        Theorem,
        /// A theorem of the negation.
        Disproof,
    }

    /// The definitions `K.{w} : Sort w` and `Not : Prop → Prop`, and `name.{params}` of type
    /// `∀ (α : Sort a) (β : Sort b) (x : α), K.{b}`, where `a` and `b` are level parameters or `0`.
    fn universe_export(form: Form, name: &str, params: &[&str], a: &str, b: &str) -> Export {
        universe_export_with(form, name, |x| {
            let params = params.iter().map(|p| x.name(p)).collect();
            let level = |x: &mut Lines, l: &str| (l != "0").then(|| x.name(l));
            let (a, b) = (level(x, a), level(x, b));
            (params, a, b)
        })
    }

    /// [`universe_export`], with names that `names` writes: the theorem's parameters and the
    /// parameters of `a` and `b` (`None` for `0`), as name indices.
    fn universe_export_with(
        form: Form,
        name: &str,
        names: impl FnOnce(&mut Lines) -> (Vec<usize>, Option<usize>, Option<usize>),
    ) -> Export {
        let mut x = Lines::new();
        let w = x.level("w");
        let sort_w = x.expr(&format!(r#""sort":{w}"#));
        let (k, wp) = (x.name("K"), x.params(&["w"]));
        x.line(&format!(
            r#"{{"def":{{"name":{k},"levelParams":{wp},"type":{sort_w},"value":{sort_w},"hints":"opaque","safety":"safe","all":[{k}]}}}}"#
        ));
        let prop = x.expr(r#""sort":0"#);
        let prop_to_prop = x.forall("p", prop, prop);
        let not = x.name("Not");
        x.line(&format!(
            r#"{{"def":{{"name":{not},"levelParams":[],"type":{prop_to_prop},"value":{prop_to_prop},"hints":"opaque","safety":"safe","all":[{not}]}}}}"#
        ));
        let (params, a, b) = names(&mut x);
        let la = a.map_or(0, |n| x.level_of(n));
        let lb = b.map_or(0, |n| x.level_of(n));
        let sort_a = x.expr(&format!(r#""sort":{la}"#));
        let sort_b = x.expr(&format!(r#""sort":{lb}"#));
        let alpha = x.expr(r#""bvar":1"#);
        let k = x.name("K");
        let k_b = x.expr(&format!(r#""const":{{"name":{k},"us":[{lb}]}}"#));
        let body = x.forall("x", alpha, k_b);
        let body = x.forall("β", sort_b, body);
        let ty = x.forall("α", sort_a, body);
        let not_c = x.constant("Not", &[]);
        let negation = x.expr(&format!(r#""app":{{"fn":{not_c},"arg":{ty}}}"#));
        let n = x.name(name);
        let ps: Vec<String> = params.iter().map(|p| p.to_string()).collect();
        let ps = format!("[{}]", ps.join(","));
        x.line(&match form {
            Form::Theorem => format!(
                r#"{{"thm":{{"name":{n},"levelParams":{ps},"type":{ty},"value":{alpha},"all":[{n}]}}}}"#
            ),
            Form::Disproof => format!(
                r#"{{"thm":{{"name":{n},"levelParams":{ps},"type":{negation},"value":{alpha},"all":[{n}]}}}}"#
            ),
        });
        x.parse()
    }

    fn no_reference() -> Reference {
        Reference {
            toolchain: "t".into(),
            lean_githash: "x".into(),
            export_sha256: String::new(),
            constants: BTreeMap::new(),
        }
    }

    /// `theorem s : type_of% @t` names `t`'s universe parameters `u_1`, `u_2`, … in the order its
    /// type first uses them (ADR 0049). Renamed in order, it states `t`, and the run records `t`'s
    /// statement.
    #[test]
    fn a_statement_matches_up_to_renaming_its_universe_parameters_in_order() {
        let reference = no_reference();
        let challenge = universe_export(Form::Theorem, "t", &["u", "v"], "u", "v");
        let t = challenge.index_of("t").unwrap();
        let check = |s: &Export| check_pair(&challenge, s, "t", &["s".into()], &reference);
        let own = check(&universe_export(Form::Theorem, "s", &["u", "v"], "u", "v")).unwrap();
        let renamed = check(&universe_export(
            Form::Theorem,
            "s",
            &["u_1", "u_2"],
            "u_1",
            "u_2",
        ))
        .unwrap();
        let read_as = |own: &[&str]| {
            Some(UniverseRenaming {
                own: own.iter().map(|s| s.to_string()).collect(),
                read_as: vec!["u".into(), "v".into()],
            })
        };
        assert_eq!(own.universe_renaming, None);
        assert_eq!(renamed.universe_renaming, read_as(&["u_1", "u_2"]));
        let as_own = |v: &PairVerdict| PairVerdict {
            universe_renaming: None,
            ..v.clone()
        };
        assert_eq!(as_own(&renamed), own);
        assert_eq!(renamed.polarity, "proof");
        assert!(renamed.comparator_applicable);
        assert_eq!(
            renamed.type_sha256,
            hx(&challenge.type_hash(&challenge.consts[t]))
        );
        assert_eq!(renamed.statement_sha256, renamed.target_statement_sha256);
        // The renaming is simultaneous: `v, u` for `u, v`, used as `t` uses them.
        let crossed = check(&universe_export(Form::Theorem, "s", &["v", "u"], "v", "u")).unwrap();
        assert_eq!(crossed.universe_renaming, read_as(&["v", "u"]));
        assert_eq!(as_own(&crossed), own);
        let disproof = check(&universe_export(
            Form::Disproof,
            "s",
            &["u_1", "u_2"],
            "u_1",
            "u_2",
        ))
        .unwrap();
        assert_eq!(disproof.polarity, "disproof");
        assert!(!disproof.comparator_applicable);
        assert_eq!(
            disproof.type_sha256,
            hx(&challenge.not_of(challenge.type_hash(&challenge.consts[t])))
        );
    }

    /// What renaming in order does not admit (ADR 0049, decision 2): each of these is rejected.
    #[test]
    fn universe_parameters_in_another_order_or_number_are_a_mismatch() {
        let reference = no_reference();
        let challenge = universe_export(Form::Theorem, "t", &["u", "v"], "u", "v");
        for (case, params, a, b) in [
            (
                "the same names, used in the other order",
                &["u", "v"][..],
                "v",
                "u",
            ),
            (
                "new names, used in the other order",
                &["u_1", "u_2"],
                "u_2",
                "u_1",
            ),
            ("an extra parameter", &["u_1", "u_2", "u_3"], "u_1", "u_2"),
            ("one parameter for two", &["u_1"], "u_1", "u_1"),
            ("fixed universes", &[], "0", "0"),
            ("one fixed universe", &["u_1"], "u_1", "0"),
            ("a parameter named twice", &["u_1", "u_1"], "u_1", "u_1"),
            ("the target's names, undeclared", &["a", "b"], "u", "v"),
            ("one of them undeclared", &["u_1", "u_2"], "u_1", "v"),
        ] {
            let solution = universe_export(Form::Theorem, "s", params, a, b);
            let r = check_pair(&challenge, &solution, "t", &["s".into()], &reference);
            assert!(
                matches!(&r, Err(Finding::Rejected(m)) if m.starts_with("statement mismatch")),
                "{case}: {r:?}"
            );
        }
    }

    /// Universe parameters are read as the target's only when every name on both sides is one plain
    /// part (ADR 0049). QED spells the two-part name `x.b` and the one-part name `«x.b»` apart, and
    /// the comparator's copy spells both `x.b`. QED spells the two-part `«1a».«2b»` and the
    /// one-part `1a».«2b` alike, so a type could name an undeclared parameter that looks declared.
    #[test]
    fn only_plain_universe_names_are_read_as_the_targets() {
        let reference = no_reference();
        let challenge = universe_export(Form::Theorem, "t", &["u", "v"], "u", "v");
        let alike = universe_export_with(Form::Theorem, "s", |x| {
            let pre = x.name("x");
            let (two, one) = (x.name_in(pre, "b"), x.name("x.b"));
            (vec![two, one], Some(two), Some(one))
        });
        let lookalike = universe_export_with(Form::Theorem, "s", |x| {
            let pre = x.name("1a");
            let (two, one, v) = (x.name_in(pre, "2b"), x.name("1a».«2b"), x.name("v"));
            (vec![two, v], Some(one), Some(v))
        });
        for (solution, names) in [(&alike, ["x.b", "«x.b»"]), (&lookalike, ["«1a».«2b»", "v"])]
        {
            let i = solution.index_of("s").unwrap();
            assert_eq!(solution.consts[i].level_params, names);
            let r = check_pair(&challenge, solution, "t", &["s".into()], &reference);
            assert!(
                matches!(&r, Err(Finding::Rejected(m)) if m.starts_with("statement mismatch") && m.contains("plain")),
                "{names:?}: {r:?}"
            );
        }
        // A name kept as the target's own is no renaming, and need not be plain.
        let unusual = |name: &str| universe_export(Form::Theorem, name, &["x.b", "v"], "x.b", "v");
        let kept = check_pair(&unusual("t"), &unusual("s"), "t", &["s".into()], &reference);
        assert!(
            matches!(&kept, Ok(v) if v.universe_renaming.is_none()),
            "{kept:?}"
        );
    }

    /// A hypothesis `def H.{u} : Prop`, stated as `H.{u_1}`, is the same claim; `H.{0}` is not.
    #[test]
    fn a_prop_definition_matches_up_to_renaming_its_universe_parameters() {
        let def_export = |solution: Option<(&[&str], &str)>| {
            let mut x = Lines::new();
            let w = x.level("w");
            let sort_w = x.expr(&format!(r#""sort":{w}"#));
            let (k, wp) = (x.name("K"), x.params(&["w"]));
            x.line(&format!(
                r#"{{"def":{{"name":{k},"levelParams":{wp},"type":{sort_w},"value":{sort_w},"hints":"opaque","safety":"safe","all":[{k}]}}}}"#
            ));
            let prop = x.expr(r#""sort":0"#);
            let u = x.level("u");
            let sort_u = x.expr(&format!(r#""sort":{u}"#));
            let k_u = x.constant("K", &["u"]);
            let value = x.forall("α", sort_u, k_u);
            let (h, up) = (x.name("H"), x.params(&["u"]));
            x.line(&format!(
                r#"{{"def":{{"name":{h},"levelParams":{up},"type":{prop},"value":{value},"hints":"opaque","safety":"safe","all":[{h}]}}}}"#
            ));
            if let Some((params, level)) = solution {
                let h_l = x.constant("H", &[level]);
                let (s, ps) = (x.name("s"), x.params(params));
                x.line(&format!(
                    r#"{{"thm":{{"name":{s},"levelParams":{ps},"type":{h_l},"value":{prop},"all":[{s}]}}}}"#
                ));
            }
            x.parse()
        };
        let reference = no_reference();
        let challenge = def_export(None);
        let check = |params: &[&str], level: &str| {
            let solution = def_export(Some((params, level)));
            check_pair(&challenge, &solution, "H", &["s".into()], &reference)
        };
        let own = check(&["u"], "u").unwrap();
        let renamed = check(&["u_1"], "u_1").unwrap();
        assert_eq!(
            renamed.universe_renaming,
            Some(UniverseRenaming {
                own: vec!["u_1".into()],
                read_as: vec!["u".into()],
            })
        );
        assert_eq!(
            PairVerdict {
                universe_renaming: None,
                ..renamed
            },
            own
        );
        for (params, level) in [(&[][..], "0"), (&["u_1", "u_2"][..], "u_1")] {
            assert!(
                matches!(check(params, level), Err(Finding::Rejected(m)) if m.starts_with("statement mismatch")),
                "{params:?} {level}"
            );
        }
    }

    /// A project's comparison is judged name by name: a matching theorem, a theorem with another
    /// statement, and a name the solution lacks each get their own verdict.
    #[test]
    fn a_comparison_records_every_name() {
        let reference = Reference {
            toolchain: "t".into(),
            lean_githash: "x".into(),
            export_sha256: String::new(),
            constants: BTreeMap::new(),
        };
        // ∀ (x : Prop), x → x, proved by fun x h => h.
        let challenge = identity_export(false, "6", "4");
        let solution = identity_export(true, "6", "4");
        let names = vec!["t".to_string(), "missing".to_string()];
        let owned = std::collections::BTreeSet::from(["t".to_string()]);
        let imported = compare_names(
            &challenge,
            &solution,
            &names[..1],
            &reference,
            &owned,
            &Default::default(),
        );
        assert!(
            matches!(&imported[0].1, Err(Finding::Rejected(m)) if m.contains("module does not declare t"))
        );
        let imported_challenge = compare_names(
            &challenge,
            &solution,
            &names[..1],
            &reference,
            &Default::default(),
            &owned,
        );
        assert!(
            matches!(&imported_challenge[0].1, Err(Finding::Fault(m)) if m.contains("challenge module does not declare t"))
        );
        let r = compare_names(&challenge, &solution, &names, &reference, &owned, &owned);
        assert_eq!(r.len(), 2);
        let ok = r[0].1.as_ref().expect("t matches");
        assert_eq!(ok.theorem, "t");
        assert!(ok.axioms.is_empty());
        assert!(
            matches!(&r[1].1, Err(Finding::Fault(m)) if m.contains("missing")),
            "{:?}",
            r[1]
        );
        // The solution states ∀ (x : Prop), x → (x → x)... rather: a different binder body.
        let other = identity_export(true, "6", "7");
        let r = compare_names(&challenge, &other, &names[..1], &reference, &owned, &owned);
        assert!(
            matches!(&r[0].1, Err(Finding::Rejected(_))),
            "a different statement is rejected: {:?}",
            r[0].1
        );
    }

    #[test]
    fn auxiliary_names() {
        for aux in [
            "Foo.match_1",
            "Foo.match_12",
            "Foo.proof_1",
            "Foo.proof_123",
            "_private.A.0.x",
            "Foo.eq_1",
            "Foo.eq_123",
            "Foo.eq_def",
            "Foo.eq_unfold",
            "Nat.rec",
            "T.casesOn",
            "f._proof_1",
            "S.mk.injEq",
            "Foo.«_aux_Foo___macroRules_term_+_1»",
        ] {
            assert!(is_auxiliary(aux, Kind::Thm), "{aux}");
        }
        assert!(is_auxiliary("Foo.«term_+_»", Kind::Def));
        for real in [
            "Nat.add_comm",
            "Cat.solution",
            "Foo.matches",
            "Edge.«théorème de l'addition»",
        ] {
            assert!(!is_auxiliary(real, Kind::Thm), "{real}");
        }
        assert!(!is_auxiliary(
            "Edge.native._native.native_decide.ax_1_1",
            Kind::Axiom
        ));
    }

    #[test]
    fn auxiliary_prefixes_preserve_authored_names() {
        for name in [
            "eq_comm",
            "eq_self_iff_true",
            "eq_of_sub_eq_zero",
            "Nat.eq_zero_of_le_zero",
            "Set.eq_empty_iff_forall_not_mem",
            "Foo.match_left",
            "Foo.proof_irrel",
            "Foo.eq_",
            "Foo.match_",
            "Foo.proof_",
            "Foo.eq_1_more",
            "Foo.match_1x",
            "Foo.proof_2a",
            "Foo.eq_١",
            "Foo.match_１",
            "Foo.proof_²",
        ] {
            assert!(!is_auxiliary(name, Kind::Thm), "{name}");
        }
        for name in ["Foo.eq_1", "Foo.match_12", "Foo.proof_123"] {
            assert!(!is_auxiliary(name, Kind::Axiom), "{name}");
        }
    }

    /// `instance (priority := low) Foo.mk : P := Nat.add_comm` and `theorem t : P := Foo.mk` in
    /// module Main; `Nat.add_comm` (here an axiom) and `P` come from elsewhere. `Foo.mk` is
    /// auxiliary by its name and not listed.
    const HIDDEN_HELPER: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.36.0"}}}
{"in":1,"str":{"pre":0,"str":"Nat"}}
{"in":2,"str":{"pre":1,"str":"add_comm"}}
{"in":3,"str":{"pre":0,"str":"Foo"}}
{"in":4,"str":{"pre":3,"str":"mk"}}
{"in":5,"str":{"pre":0,"str":"t"}}
{"in":6,"str":{"pre":0,"str":"P"}}
{"ie":0,"sort":0}
{"axiom":{"name":6,"levelParams":[],"type":0,"isUnsafe":false}}
{"ie":1,"const":{"name":6,"us":[]}}
{"axiom":{"name":2,"levelParams":[],"type":1,"isUnsafe":false}}
{"ie":2,"const":{"name":2,"us":[]}}
{"def":{"name":4,"levelParams":[],"type":1,"value":2,"hints":"opaque","safety":"safe","all":[4]}}
{"ie":3,"const":{"name":4,"us":[]}}
{"thm":{"name":5,"levelParams":[],"type":1,"value":3,"all":[5]}}
"#;

    fn described_in(module: &str, names: &[&[&str]]) -> Vec<Described> {
        names
            .iter()
            .map(|parts| Described {
                parts: parts.iter().map(|p| serde_json::json!(p)).collect(),
                module: module.into(),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn the_module_graph_follows_unlisted_constants_of_the_run() {
        let export =
            Export::parse(HIDDEN_HELPER.as_bytes(), crate::export::Limits::default()).unwrap();
        let described = described_in("Main", &[&["Foo", "mk"], &["t"]]);
        let listed = list(&export, &described, &["Main".into()], &[], true).unwrap();
        let names: Vec<_> = listed.iter().map(|d| d.hashes.name.as_str()).collect();
        assert_eq!(names, ["t"], "Foo.mk is not listed");
        assert_eq!(listed[0].uses, ["Foo.mk", "P"]);
        let t = export.index_of("t").unwrap();
        assert_eq!(
            listed[0].closure_sha256.as_deref(),
            Some(hx(&export.closure_hash(t)).as_str())
        );
        let graph = module_graph(&export, &described, &["Main".into()]);
        assert!(!graph.cut);
        assert_eq!(graph.refs.keys().collect::<Vec<_>>(), ["Foo.mk", "t"]);
        assert_eq!(graph.refs["Foo.mk"], ["Nat.add_comm", "P"]);
        let reached: Vec<_> = graph.reach("t").unwrap().into_iter().collect();
        assert_eq!(reached, ["Foo.mk", "Nat.add_comm", "P"]);
        // Constants of other modules are not in it, and other runs record no closure hash.
        assert!(
            module_graph(&export, &described, &["Other".into()])
                .refs
                .is_empty()
        );
        let listed = list(&export, &described, &["Main".into()], &[], false).unwrap();
        assert_eq!(listed[0].closure_sha256, None);
    }

    /// An export of `n` chained definitions `a{k} : Nat := a{k-1} + 1`, each naming seven
    /// constants as Lean's elaboration of `+ 1` does.
    fn chain(n: usize) -> (String, Vec<Described>) {
        let base = [
            "Nat",
            "HAdd.hAdd",
            "instHAdd",
            "instAddNat",
            "OfNat.ofNat",
            "instOfNatNat",
        ];
        let mut out = String::from(
            r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.36.0"}}}"#,
        );
        out.push('\n');
        out.push_str("{\"ie\":0,\"sort\":0}\n");
        let (mut name, mut expr) = (0usize, 0usize);
        fn constant(
            out: &mut String,
            name: &mut usize,
            expr: &mut usize,
            text: &str,
        ) -> (usize, usize) {
            *name += 1;
            out.push_str(&format!(
                "{{\"in\":{name},\"str\":{{\"pre\":0,\"str\":\"{text}\"}}}}\n"
            ));
            *expr += 1;
            out.push_str(&format!(
                "{{\"ie\":{expr},\"const\":{{\"name\":{name},\"us\":[]}}}}\n"
            ));
            (*name, *expr)
        }
        let mut base_exprs = Vec::new();
        for b in base {
            let (nm, e) = constant(&mut out, &mut name, &mut expr, b);
            out.push_str(&format!(
                "{{\"axiom\":{{\"name\":{nm},\"levelParams\":[],\"type\":0,\"isUnsafe\":false}}}}\n"
            ));
            base_exprs.push(e);
        }
        let mut previous = base_exprs[0];
        let mut described = Vec::new();
        for k in 0..n {
            let mut value = base_exprs[1];
            for arg in base_exprs[2..]
                .iter()
                .copied()
                .chain([previous, base_exprs[0]])
            {
                expr += 1;
                out.push_str(&format!(
                    "{{\"ie\":{expr},\"app\":{{\"fn\":{value},\"arg\":{arg}}}}}\n"
                ));
                value = expr;
            }
            let text = format!("a{k}");
            let (nm, e) = constant(&mut out, &mut name, &mut expr, &text);
            out.push_str(&format!(
                "{{\"def\":{{\"name\":{nm},\"levelParams\":[],\"type\":{},\"value\":{value},\"hints\":\"opaque\",\"safety\":\"safe\",\"all\":[{nm}]}}}}\n",
                base_exprs[0]
            ));
            previous = e;
            described.push(Described {
                parts: vec![serde_json::json!(text)],
                module: "Main".into(),
                ..Default::default()
            });
        }
        (out, described)
    }

    // A 64 kB region holds about 2,200 lines `def a1234 : Nat := a1233 + 1`. The graph stays
    // linear in them, where a closure per declaration would hold some 2.4 million names.
    #[test]
    fn the_module_graph_of_a_long_chain_is_linear() {
        let n = 2_200;
        let (text, described) = chain(n);
        let export = Export::parse(text.as_bytes(), crate::export::Limits::default()).unwrap();
        let graph = module_graph(&export, &described, &["Main".into()]);
        assert!(!graph.cut);
        let names: usize = graph.refs.values().map(|r| 1 + r.len()).sum();
        let bytes = serde_json::to_vec(&graph).unwrap().len();
        eprintln!("{n} chained definitions: {names} names, {bytes} bytes of JSON");
        assert_eq!(names, n * 8 - 1);
        assert!(bytes < 400_000, "{bytes}");
        assert!(graph.reach(&format!("a{}", n - 1)).unwrap().contains("a0"));
    }

    #[test]
    fn listing_preserves_theorems_with_auxiliary_prefixes() {
        for (name, listed) in [
            ("eq_comm", true),
            ("eq_self_iff_true", true),
            ("eq_of_sub_eq_zero", true),
            ("match_left", true),
            ("proof_irrel", true),
            ("eq_1", false),
            ("match_12", false),
            ("proof_123", false),
        ] {
            let text = TINY.replace(r#""str":"t""#, &format!(r#""str":"{name}""#));
            let export = Export::parse(text.as_bytes(), crate::export::Limits::default()).unwrap();
            let described = [Described {
                parts: vec![serde_json::json!(name)],
                module: "Proj".into(),
                ..Default::default()
            }];
            let actual = list(&export, &described, &["Proj".into()], &[], false).unwrap();
            let names: Vec<_> = actual.iter().map(|d| d.hashes.name.as_str()).collect();
            let expected = if listed { vec![name] } else { vec![] };
            assert_eq!(names, expected, "{name}");
        }
    }

    #[test]
    fn long_docstrings_are_cut_at_a_character() {
        let mut d = "é".repeat(MAX_DOC_BYTES);
        cut_doc(&mut d);
        assert!(d.len() < MAX_DOC_BYTES + 64);
        assert!(d.ends_with("[QED shows the first 16 KiB of this docstring.]"));
        let mut short = "short".to_string();
        cut_doc(&mut short);
        assert_eq!(short, "short");
    }

    #[test]
    fn a_describe_file_is_read_with_bounds() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("d.jsonl");
        let big = "x".repeat(MAX_DOC_BYTES * 4);
        std::fs::write(
            &p,
            format!(
                "{{\"parts\":[\"A\",\"b\"],\"module\":\"A\",\"line\":3,\"doc\":\"{big}\",\"binders\":[[\"n\",\"default\"]]}}\n\n{{\"parts\":[\"Edge\",\"théorème de l'addition\",1]}}\n"
            ),
        )
        .unwrap();
        let d = read_described(&p).unwrap();
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].name().as_deref(), Some("A.b"));
        assert!(d[0].doc.as_ref().unwrap().len() < MAX_DOC_BYTES + 64);
        assert_eq!(
            d[0].own_binders().unwrap(),
            vec![crate::pretty::Binder {
                name: "n".into(),
                kind: 0
            }]
        );
        assert_eq!(
            d[1].name().as_deref(),
            Some("Edge.«théorème de l'addition».1")
        );
        // What the worker keeps of a line is bounded, whatever the line holds.
        let many = vec![r#"["a","default"]"#; MAX_BINDERS + 1].join(",");
        let long = "n".repeat(10_000);
        let deep = vec!["1"; MAX_NAME_PARTS + 1].join(",");
        std::fs::write(
            &p,
            format!(
                "{{\"parts\":[\"A\"],\"binders\":[{many}]}}\n{{\"parts\":[\"B\"],\"binders\":[[\"{long}\",\"default\"]]}}\n"
            ),
        )
        .unwrap();
        let d = read_described(&p).unwrap();
        assert_eq!(d[0].binders, None);
        assert_eq!(d[1].own_binders().unwrap()[0].name.chars().count(), 256);
        assert!(d[1].binders.as_ref().unwrap()[0].0.len() <= 256 * 4);
        std::fs::write(&p, format!("{{\"parts\":[{deep}]}}\n")).unwrap();
        assert!(read_described(&p).unwrap_err().contains("parts"));
        std::fs::write(&p, "{\"parts\":[\"A\"]}\n".repeat(100)).unwrap();
        assert_eq!(read_described_within(&p, 2000).unwrap().len(), 100);
        assert!(
            read_described_within(&p, 1000)
                .unwrap_err()
                .contains("larger")
        );
        std::fs::write(&p, "not json\n").unwrap();
        assert!(read_described(&p).is_err());
        std::fs::write(&p, "x".repeat(MAX_DESCRIBE_LINE + 2)).unwrap();
        assert!(read_described(&p).unwrap_err().contains("longer"));
        let link = t.path().join("link.jsonl");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert!(read_described(&link).is_err());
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
