//! What QED must find in a course task's checked file before the task counts as solved.
//!
//! The course definition (`web/courses/*.json`, read by `qed-web`) states these requirements
//! per task. They live in the domain crate, beside the verification records they are judged
//! against, so every service reads one definition. Nothing here judges what a statement means:
//! where a task asks for the learner's own statement, Lean must prove it equivalent to the
//! course's ([`Equivalent`]).

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::listing::{self, CountedKernel};

/// The checks a Lean task adds to "every theorem of the file verified".
///
/// Every field defaults to "no requirement", so a plain proof task states none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Requirements {
    /// The build must report no warnings.
    pub clean: bool,
    /// Constants no declaration of the file may use, directly or through another declaration of
    /// the file.
    pub forbid: Vec<String>,
    /// The build must fail, and its first error must be this text. The learner's lines may then
    /// hold at most `max_declarations` declarations, so the error is the smallest example.
    pub error: Option<String>,
    pub max_declarations: Option<u32>,
    /// The learner's own statement must be provably the same as the course's.
    pub equivalent: Option<Equivalent>,
    /// `sorry` is allowed: the task asks for a plan, not a proof.
    pub sorry: bool,
    /// Lines the region must still hold, as the starter gave them.
    pub contains: Vec<String>,
    /// The ID of a task whose solved file's theorems must all be present with the same types: the
    /// project built on the learner's own plan.
    pub plan_of: Option<String>,
    /// The fewest theorems the file must declare.
    pub min_theorems: u32,
    /// Constants of the reference file the learner's region defines, such as the definition a
    /// program task asks for. Every other constant of the reference that an expected
    /// declaration depends on must be the same in the learner's file, value included.
    pub varies: Vec<String>,
}

impl Requirements {
    /// Whether the task asks for nothing beyond a verified file.
    pub fn is_empty(&self) -> bool {
        *self == Requirements::default()
    }

    /// Whether the requirements alone ask for something of the learner, without expected
    /// names: an error, an equivalence, a plan to keep or theorems to write. `clean`, `forbid`,
    /// `sorry`, `contains` and `varies` only restrict what else a file does.
    pub fn judges_alone(&self) -> bool {
        self.error.is_some()
            || self.equivalent.is_some()
            || self.plan_of.is_some()
            || self.min_theorems > 0
    }
}

/// A learner's statement that Lean must prove equivalent to the course's.
///
/// The checked file ends with `theorem qed_same : {statement} ↔ type_of% @{theorem} := by
/// {tactic}`. `type_of%` binds the equivalence to the exact type of the learner's theorem, so no
/// other declaration can stand in for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Equivalent {
    /// The name of the learner's theorem.
    pub theorem: String,
    /// The course's proposition.
    pub statement: String,
    /// The fixed proof of `statement ↔ type_of% @theorem`.
    pub tactic: String,
}

/// Whether the build of the checked file succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Built {
    Pass,
    Fail,
}

/// A declaration of the checked file as the verification recorded it from the kernel-checked
/// export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decl {
    pub name: String,
    pub kind: String,
    pub type_sha256: String,
    /// The hash of its value as an expression: it names constants without following them.
    pub value_sha256: Option<String>,
    /// What it states, in its environment: its type with the closure hashes of the constants
    /// the type mentions, values of definitions included (`qed-verify`, `export.rs`).
    pub statement_sha256: String,
    pub axioms: Vec<String>,
    /// The constants its type and value refer to.
    pub uses: Vec<String>,
    /// Every constant it reaches through the constants the file's module adds, auxiliary and
    /// unlisted ones included (`qed-verify`, `Listed::module_uses`). None for verifications from
    /// before QED recorded it.
    pub module_uses: Option<Vec<String>>,
    /// The line of the file it starts on, when recorded.
    pub line: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

/// A message of Lean's build log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub severity: Severity,
    /// Line of the file, counted from 1.
    pub line: u32,
    /// Column, counted from 0, as Lean prints it.
    pub column: u32,
    pub text: String,
}

/// What QED recorded of a learner's checked file.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub result: Built,
    pub declarations: Vec<Decl>,
    /// The counting kernels that accepted the run ([`listing::counted_kernels`]).
    pub kernels: Vec<CountedKernel>,
    /// The build log's messages, in the order Lean printed them.
    pub messages: Vec<Message>,
    /// Whether `messages` come from the whole build log. A cut or missing log proves nothing
    /// about warnings.
    pub log_complete: bool,
    /// The lines of the file the learner wrote.
    pub region_lines: Range<u32>,
    /// The learner's text, as it stands in the file.
    pub region: String,
}

/// The outcome of a check: one of the codes below, and what the page says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub code: &'static str,
    pub detail: Option<String>,
}

/// Every outcome code [`evaluate`] gives. Only `solved` counts.
pub const CODES: &[&str] = &[
    "solved",
    "failed",
    "changed",
    "missing",
    "sorry",
    "axioms",
    "warnings",
    "forbidden",
    "other_error",
    "not_minimal",
    "not_equivalent",
    "plan_changed",
    "fault",
];

/// Judge a learner's file against a task's requirements, in a fixed order: what the region may
/// not hold, an expected error, a failed build, the expected names, `forbid`, `clean`,
/// `equivalent`, `plan_of`, `contains`, `min_theorems`, then the judgement of every declaration.
///
/// `expect` names the declarations the task fixes; `reference` is what the verification of the
/// task's reference file recorded; `plan` the theorems of the learner's solved plan, when the
/// task builds on one. Every fact used is from the kernel-checked export (names, hashes, axioms,
/// uses), from Lean's build log, or from the learner's text, which is only ever read to refuse.
pub fn evaluate(
    req: &Requirements,
    expect: &[String],
    reference: &[Decl],
    rec: &Recorded,
    plan: Option<&[Decl]>,
) -> Outcome {
    if let Some(o) = refused_text(req, &rec.region) {
        return o;
    }
    if let Some(want) = &req.error {
        return expected_error(want, req.max_declarations.unwrap_or(0), rec);
    }
    if rec.result == Built::Fail {
        let first = rec.messages.iter().find(|m| m.severity == Severity::Error);
        // The fixed proof of the equivalence comes after everything the learner wrote.
        if req.equivalent.is_some() && first.is_some_and(|m| m.line >= rec.region_lines.end) {
            return not_equivalent();
        }
        let mine = rec
            .messages
            .iter()
            .find(|m| m.severity == Severity::Error && rec.region_lines.contains(&m.line));
        return match mine.or(first) {
            Some(m) => outcome("failed", quote(m, &rec.region_lines)),
            None => outcome(
                "failed",
                "Lean could not build the file. Open it in the Lean playground to see the message."
                    .into(),
            ),
        };
    }
    let own: BTreeMap<&str, &Decl> = rec
        .declarations
        .iter()
        .map(|d| (d.name.as_str(), d))
        .collect();
    if let Some(o) = fixed(expect, reference, &req.varies, &own) {
        return o;
    }
    if !req.forbid.is_empty()
        && let Some(o) = forbidden(&req.forbid, &own)
    {
        return o;
    }
    if req.clean
        && let Some(o) = unclean(rec)
    {
        return o;
    }
    if let Some(eq) = &req.equivalent {
        let Some(mine) = own.get(eq.theorem.trim()) else {
            return outcome(
                "missing",
                format!(
                    "The file built, but it has no theorem called {}. Name your statement so.",
                    eq.theorem.trim()
                ),
            );
        };
        // A theorem stated through the course's own proposition is equivalent to it by
        // `Iff.rfl`, and says nothing of the learner's.
        if let Some(o) = self_reference(mine, &own) {
            return o;
        }
        let want = iff_type_sha256(STATEMENT, &mine.type_sha256);
        let same = own.get(SAME).is_some_and(|d| {
            Some(&d.type_sha256) == want.as_ref() && d.axioms.iter().all(|a| standard(a))
        });
        if !same {
            return not_equivalent();
        }
    }
    if let Some(task) = &req.plan_of {
        let Some(plan) = plan else {
            return outcome(
                "plan_changed",
                format!(
                    "QED has no solved plan of yours for task {task}. Solve that task first: this \
                     one builds on it."
                ),
            );
        };
        for p in plan {
            match own.get(p.name.as_str()) {
                None => {
                    return outcome(
                        "plan_changed",
                        format!(
                            "Your plan has the theorem {}, and this file does not. Keep every \
                             theorem of your plan.",
                            p.name
                        ),
                    );
                }
                // The statement hash covers the definitions the statement mentions, values
                // included, so a definition changed under a kept name is caught.
                Some(d)
                    if p.statement_sha256.is_empty()
                        || d.statement_sha256 != p.statement_sha256 =>
                {
                    return outcome(
                        "plan_changed",
                        format!(
                            "{} states something else here than in your plan, or rests on \
                             definitions that changed. Prove the statements you planned.",
                            p.name
                        ),
                    );
                }
                Some(_) => {}
            }
        }
    }
    for line in &req.contains {
        if !rec.region.lines().any(|l| l.trim() == line.trim()) {
            return outcome(
                "changed",
                format!(
                    "Your code no longer has the line `{}`. Put it back as the task gave it.",
                    line.trim()
                ),
            );
        }
    }
    if req.min_theorems > 0 {
        let n = rec
            .declarations
            .iter()
            .filter(|d| d.kind == "theorem")
            .filter(|d| d.line.is_some_and(|l| rec.region_lines.contains(&l)))
            .count();
        if n < req.min_theorems as usize {
            return outcome(
                "missing",
                format!(
                    "Your code declares {n} theorems. The task asks for at least {}.",
                    req.min_theorems
                ),
            );
        }
    }
    judge_all(req.sorry, rec)
}

/// The expected declarations. Each must exist under exactly its name with the reference's
/// exported type. A type hash names the constants it mentions without following them, so a
/// region that declares a fixed definition first (and then `#exit`, or a namespace that moves
/// the course's copy away) would keep the type. So the constants an expected declaration
/// depends on are compared too:
///
/// - with nothing in `varies`, its `statement_sha256` must equal the reference's. It covers the
///   closure of the constants its type mentions, values of definitions included.
/// - every constant of the reference reached from it through `uses`, except those that vary,
///   must be the reference's ([`same`]). With nothing in `varies` this walk starts only from an
///   expected declaration that is not a theorem: a theorem's statement hash covers what it
///   states, and its proof may be the learner's.
fn fixed(
    expect: &[String],
    reference: &[Decl],
    varies: &[String],
    own: &BTreeMap<&str, &Decl>,
) -> Option<Outcome> {
    let fixed: BTreeMap<&str, &Decl> = reference.iter().map(|d| (d.name.as_str(), d)).collect();
    let varies_name = |n: &str| varies.iter().any(|v| v == n);
    let changed = |name: &str, why: String| {
        Some(outcome(
            "changed",
            format!(
                "{name} in the file does not have the task's statement{why}. Your code must leave \
                 the task's own lines meaning what they say."
            ),
        ))
    };
    for name in expect {
        let Some(&d) = own.get(name.as_str()) else {
            return Some(outcome(
                "missing",
                format!(
                    "The file built, but it has no declaration called {name}. Keep the task's \
                     statements as they are, outside any namespace of yours."
                ),
            ));
        };
        let Some(r) = fixed.get(name.as_str()) else {
            return Some(outcome(
                "fault",
                "QED could not check the task's own statement. This is a fault in the course, not \
                 in your code."
                    .into(),
            ));
        };
        if d.type_sha256 != r.type_sha256 {
            return changed(name, String::new());
        }
        if !varies_name(name) && !same(d, r, &fixed, own) {
            return changed(name, ": its definition changed".into());
        }
        if varies.is_empty() {
            if r.statement_sha256.is_empty() || d.statement_sha256 != r.statement_sha256 {
                return changed(name, ": a definition it rests on changed".into());
            }
            if d.kind == "theorem" {
                continue;
            }
        }
        let mut seen: BTreeSet<&str> = BTreeSet::from([name.as_str()]);
        let mut stack = vec![d];
        while let Some(d) = stack.pop() {
            for u in &d.uses {
                let u = u.as_str();
                if !seen.insert(u) {
                    continue;
                }
                if let Some(r) = fixed.get(u)
                    && !varies_name(u)
                {
                    let Some(mine) = own.get(u) else {
                        return changed(name, format!(": {u} is not the task's"));
                    };
                    if !same(mine, r, &fixed, own) {
                        return changed(name, format!(": {u} is not the task's"));
                    }
                }
                if let Some(next) = own.get(u) {
                    stack.push(next);
                }
            }
        }
    }
    None
}

/// Whether `mine` is the reference's `r`: the same kind and type, and
///
/// - for a theorem, nothing more: its proof may differ;
/// - for a constructor, the same statement hash. Its type mentions its inductive type, so the
///   hash covers that type's closure, which covers every constructor of the type;
/// - for an inductive type, the same statement hash, and the same constructors with the same
///   statement hashes. Its own statement hash covers its type only. A structure's constructor
///   `mk` is not listed ([`listing::auxiliary`]), so without a listed constructor its
///   projections, the definitions under its name, stand in for it;
/// - for anything else, the same value hash.
fn same(mine: &Decl, r: &Decl, fixed: &BTreeMap<&str, &Decl>, own: &BTreeMap<&str, &Decl>) -> bool {
    if mine.kind != r.kind || mine.type_sha256 != r.type_sha256 {
        return false;
    }
    let same_statement = |a: &Decl, b: &Decl| {
        !b.statement_sha256.is_empty() && a.statement_sha256 == b.statement_sha256
    };
    match r.kind.as_str() {
        "theorem" => true,
        "constructor" => same_statement(mine, r),
        "inductive" => {
            if !same_statement(mine, r) {
                return false;
            }
            let prefix = format!("{}.", r.name);
            let children = |m: &BTreeMap<&str, &Decl>, kind: &str| -> BTreeSet<String> {
                m.range::<str, _>((
                    std::ops::Bound::Included(prefix.as_str()),
                    std::ops::Bound::Unbounded,
                ))
                .take_while(|(n, _)| n.starts_with(&prefix))
                .filter(|(_, d)| d.kind == kind)
                .map(|(n, _)| n.to_string())
                .collect()
            };
            let constructors = children(fixed, "constructor");
            let kind = if constructors.is_empty() {
                "def"
            } else {
                "constructor"
            };
            let theirs = if constructors.is_empty() {
                children(fixed, "def")
            } else {
                constructors
            };
            if kind == "constructor" && children(own, kind) != theirs {
                return false;
            }
            theirs
                .iter()
                .all(|n| match (own.get(n.as_str()), fixed.get(n.as_str())) {
                    (Some(a), Some(b)) => same_statement(a, b),
                    _ => false,
                })
        }
        _ => mine.value_sha256 == r.value_sha256,
    }
}

/// What a declaration reaches through the file's own constants, as the verifier recorded it.
enum Reach<'a> {
    /// Every constant, auxiliary ones of the file included.
    Recorded(&'a [String]),
    /// More constants than the verifier records for one declaration.
    Cut,
    /// A verification from before QED recorded it: the rules follow `uses` through the listed
    /// declarations instead.
    Unrecorded,
}

fn reach(d: &Decl) -> Reach<'_> {
    match &d.module_uses {
        None => Reach::Unrecorded,
        Some(m) if m.iter().any(|u| u == listing::MODULE_USES_CUT) => Reach::Cut,
        Some(m) => Reach::Recorded(m),
    }
}

/// The learner's theorem of an equivalence must not rest on the course's proposition or on the
/// equivalence itself, directly or through any constant of the file.
fn self_reference(mine: &Decl, own: &BTreeMap<&str, &Decl>) -> Option<Outcome> {
    let refers = |u: &str| {
        outcome(
            "not_equivalent",
            format!(
                "{} refers to {u}, the course's own statement. Write the statement in your own \
                 words.",
                mine.name
            ),
        )
    };
    match reach(mine) {
        Reach::Recorded(all) => all
            .iter()
            .find(|u| *u == STATEMENT || *u == SAME)
            .map(|u| refers(u)),
        Reach::Cut => Some(outcome(
            "not_equivalent",
            format!(
                "{} rests on more constants than QED follows, so it cannot show that it does not \
                 refer to the course's own statement. Write a shorter statement.",
                mine.name
            ),
        )),
        Reach::Unrecorded => self_reference_by_uses(mine, own),
    }
}

/// [`self_reference`] for a verification without `module_uses`: through the listed declarations,
/// refusing a constant of the file QED cannot look into.
fn self_reference_by_uses(mine: &Decl, own: &BTreeMap<&str, &Decl>) -> Option<Outcome> {
    let mut seen: BTreeSet<&str> = BTreeSet::from([mine.name.as_str()]);
    let mut stack = vec![mine];
    while let Some(d) = stack.pop() {
        for u in &d.uses {
            let u = u.as_str();
            if u == STATEMENT || u == SAME {
                return Some(outcome(
                    "not_equivalent",
                    format!(
                        "{} refers to {u}, the course's own statement. Write the statement in \
                         your own words.",
                        mine.name
                    ),
                ));
            }
            if let Some(next) = own.get(u) {
                if seen.insert(u) {
                    stack.push(next);
                }
            } else if unseen(u, own) {
                return Some(outcome(
                    "not_equivalent",
                    format!(
                        "{} uses {u}, and QED cannot look inside it. Declare your helpers as \
                         plain theorems and definitions with names of your own.",
                        d.name
                    ),
                ));
            }
        }
    }
    None
}

/// The constant that holds the course's proposition, and the theorem that relates it to the
/// learner's (`Course::file` in qed-web).
const STATEMENT: &str = "qed_statement";
const SAME: &str = "qed_same";

fn outcome(code: &'static str, detail: String) -> Outcome {
    Outcome {
        code,
        detail: Some(detail),
    }
}

fn not_equivalent() -> Outcome {
    outcome(
        "not_equivalent",
        "Lean could not show that your statement says the same as the sentence. Compare yours \
         with it word by word."
            .into(),
    )
}

fn standard(axiom: &str) -> bool {
    listing::STANDARD_AXIOMS.contains(&axiom)
}

/// An `error` requirement: the build failed, and the first message of the learner's lines and
/// after is that error, in a region of at most `max` declarations.
///
/// Only the first message counts. Text a learner prints (with `#eval`, or in a name) can look
/// like an error line, but it always comes inside a message the learner caused, and that
/// message is printed before it.
fn expected_error(want: &str, max: u32, rec: &Recorded) -> Outcome {
    let other = |found: String| {
        outcome(
            "other_error",
            format!("The task asks for a file that fails with: {want}. {found}"),
        )
    };
    if rec.result == Built::Pass {
        return other("This one built without an error.".into());
    }
    let first = rec
        .messages
        .iter()
        .find(|m| m.line >= rec.region_lines.start);
    let Some(m) = first else {
        return other("QED found no message of Lean's in your lines.".into());
    };
    let matches = m.severity == Severity::Error && rec.region_lines.contains(&m.line) && {
        let want = want.trim();
        if want.contains('\n') {
            m.text.trim() == want
        } else {
            m.text.lines().next().unwrap_or("").trim() == want
        }
    };
    if !matches {
        return other(format!(
            "Lean's first message was:\n{}",
            quote(m, &rec.region_lines)
        ));
    }
    let n = declarations_in(&rec.region);
    if n > max as usize {
        return outcome(
            "not_minimal",
            format!(
                "Lean gave the right error, but your code has {n} declarations. Make the smallest \
                 example: at most {max}."
            ),
        );
    }
    Outcome {
        code: "solved",
        detail: None,
    }
}

/// Declarations at a line start of `text`, past attributes and modifiers.
fn declarations_in(text: &str) -> usize {
    const KEYWORDS: &[&str] = &[
        "theorem",
        "lemma",
        "def",
        "example",
        "abbrev",
        "instance",
        "structure",
        "inductive",
        "class",
        "axiom",
        "opaque",
    ];
    const MODIFIERS: &[&str] = &[
        "private",
        "protected",
        "noncomputable",
        "partial",
        "unsafe",
        "nonrec",
    ];
    text.lines()
        .filter(|l| {
            let mut rest = *l;
            loop {
                if rest.starts_with("@[")
                    && let Some(i) = rest.find(']')
                {
                    rest = rest[i + 1..].trim_start();
                    continue;
                }
                match MODIFIERS
                    .iter()
                    .find_map(|m| word(rest, m).map(str::trim_start))
                {
                    Some(r) => rest = r,
                    None => break,
                }
            }
            KEYWORDS.iter().any(|k| word(rest, k).is_some())
        })
        .count()
}

/// `text` after the word `w` at its start.
fn word<'a>(text: &'a str, w: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(w)?;
    rest.chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || "({[:⦃".contains(c))
        .then_some(rest)
}

/// A message with its place: lines of the learner's code counted from their first.
fn quote(m: &Message, region: &Range<u32>) -> String {
    let place = if region.contains(&m.line) {
        format!("Line {} of your code", m.line - region.start + 1)
    } else {
        format!("Line {}, column {}, of the file", m.line, m.column + 1)
    };
    let text: Vec<&str> = m.text.lines().take(15).collect();
    format!("{place}: {}", text.join("\n").trim_end())
}

/// Whether a constant a declaration uses may be one of the file's that QED does not list, so
/// that QED cannot see what it uses: a name the verifier leaves out
/// ([`listing::auxiliary`]) whose parent is a declaration of the file, or that has no parent, or
/// a part starting with `_` or `«` (Lean's private and hygienic names). A generated name of a
/// constant from outside the file, such as `Prod.mk` or `Nat.rec`, is fine. Only verifications
/// without `module_uses` need this guess, and it cannot see a declaration the file names like
/// one of Lean's (`instance Foo.mk`).
fn unseen(name: &str, own: &BTreeMap<&str, &Decl>) -> bool {
    if name
        .split('.')
        .any(|p| p.starts_with('_') || p.starts_with('«'))
    {
        return true;
    }
    if !listing::auxiliary(name, "") {
        return false;
    }
    match name.rsplit_once('.') {
        Some((parent, _)) => own.contains_key(parent),
        None => true,
    }
}

/// The first forbidden constant a declaration of the file reaches through the file's own
/// constants.
fn forbidden(forbid: &[String], own: &BTreeMap<&str, &Decl>) -> Option<Outcome> {
    if own.values().any(|d| matches!(reach(d), Reach::Unrecorded)) {
        return forbidden_by_uses(forbid, own);
    }
    let banned: BTreeSet<&str> = forbid.iter().map(|f| f.trim()).collect();
    let mut through: Option<(&str, &str)> = None;
    for (&top, &d) in own {
        match reach(d) {
            Reach::Cut => {
                return Some(outcome(
                    "forbidden",
                    format!(
                        "{top} rests on more constants than QED follows, so it cannot show that \
                         your code does without {}. Split it into smaller declarations.",
                        forbid.join(", ")
                    ),
                ));
            }
            Reach::Recorded(all) => {
                let Some(u) = all.iter().find(|u| banned.contains(u.as_str())) else {
                    continue;
                };
                if d.uses.contains(u) {
                    return Some(outcome(
                        "forbidden",
                        format!("{top} uses {u}. The task asks you to do without it."),
                    ));
                }
                through.get_or_insert((top, u.as_str()));
            }
            Reach::Unrecorded => {}
        }
    }
    through.map(|(top, u)| {
        outcome(
            "forbidden",
            format!(
                "{top} uses {u} through other declarations of the file. The task asks you to do \
                 without {u}."
            ),
        )
    })
}

/// [`forbidden`] for a verification without `module_uses`: through the listed declarations,
/// refusing a constant of the file QED cannot look into.
fn forbidden_by_uses(forbid: &[String], own: &BTreeMap<&str, &Decl>) -> Option<Outcome> {
    let banned: BTreeSet<&str> = forbid.iter().map(|f| f.trim()).collect();
    let mut direct: Option<(&str, &str)> = None;
    let mut hidden: Option<(&str, &str)> = None;
    for (&top, &d) in own {
        let mut seen: BTreeSet<&str> = BTreeSet::from([top]);
        let mut stack = vec![d];
        while let Some(d) = stack.pop() {
            for u in &d.uses {
                let u = u.as_str();
                if banned.contains(u) {
                    if d.name != top {
                        return Some(outcome(
                            "forbidden",
                            format!(
                                "{top} uses {u} through {}. The task asks you to do without {u}.",
                                d.name
                            ),
                        ));
                    }
                    direct.get_or_insert((top, u));
                } else if let Some(next) = own.get(u) {
                    if seen.insert(u) {
                        stack.push(next);
                    }
                } else if unseen(u, own) {
                    hidden.get_or_insert((d.name.as_str(), u));
                }
            }
        }
    }
    if let Some((d, u)) = direct {
        return Some(outcome(
            "forbidden",
            format!("{d} uses {u}. The task asks you to do without it."),
        ));
    }
    hidden.map(|(d, u)| {
        outcome(
            "forbidden",
            format!(
                "{d} uses {u}, and QED cannot look inside it, so it cannot show that your code \
                 does without {}. Declare your helpers as plain theorems: not private, and with \
                 names that do not start with _.",
                forbid.join(", ")
            ),
        )
    })
}

/// A `clean` requirement: the whole build log, and no warning in it. What could silence a
/// warning is refused before ([`refused_text`]).
fn unclean(rec: &Recorded) -> Option<Outcome> {
    if !rec.log_complete {
        return Some(outcome(
            "fault",
            "QED could not read the whole build log, so it cannot show there were no warnings. \
             Send it again in a few minutes."
                .into(),
        ));
    }
    rec.messages
        .iter()
        .find(|m| m.severity == Severity::Warning)
        .map(|m| outcome("warnings", quote(m, &rec.region_lines)))
}

/// Words that change what Lean reads, prints or checks: options, message filters, linters,
/// macros, syntax, elaborators and code run while the file is built. A task whose requirement
/// reads the build log or follows what declarations use (`clean`, `error`, `equivalent`,
/// `forbid`) takes none of them.
const META: &[&str] = &[
    "set_option",
    "#guard_msgs",
    "guard_msgs",
    "nolint",
    "macro",
    "macro_rules",
    "syntax",
    "elab",
    "elab_rules",
    "notation",
    "notation3",
    "infix",
    "infixl",
    "infixr",
    "prefix",
    "postfix",
    "run_cmd",
    "run_elab",
    "run_meta",
    "run_tac",
    "by_elab",
    "#eval",
    "initialize",
    "builtin_initialize",
    "attribute",
    // Mathlib's.
    "simproc",
    "dsimproc",
    "declare_simp_like_tactic",
];

/// Parts of an attribute's name that make it a hook into Lean's elaborator.
const META_ATTRIBUTES: &[&str] = &["elab", "macro", "tactic", "command", "term_parser"];

/// What the learner's text may not hold, read outside comments and string literals:
/// metaprogramming where a requirement depends on it.
fn refused_text(req: &Requirements, region: &str) -> Option<Outcome> {
    let reads =
        req.clean || req.error.is_some() || req.equivalent.is_some() || !req.forbid.is_empty();
    if !reads {
        return None;
    }
    let code = code_only(region);
    let token = tokens(&code)
        .find(|t| META.contains(&t.trim_end_matches('!')))
        .map(str::to_string)
        .or_else(|| {
            attributes(&code)
                .into_iter()
                .find(|a| META_ATTRIBUTES.iter().any(|m| a.contains(m)))
                .map(|a| format!("@[{a}]"))
        });
    token.map(|t| {
        outcome(
            "forbidden",
            format!("This task does not take {t}. Remove it and check again."),
        )
    })
}

fn ident_char(c: char) -> bool {
    c.is_alphanumeric() || "_'.!?#«»".contains(c)
}

/// The words of `code`: runs of characters that make up Lean names and `#commands`.
fn tokens(code: &str) -> impl Iterator<Item = &str> {
    code.split(|c: char| !ident_char(c))
        .filter(|t| !t.is_empty())
}

/// The insides of every `@[…]` in `code`.
fn attributes(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = code;
    while let Some(i) = rest.find("@[") {
        let after = &rest[i + 2..];
        let end = after.find(']').unwrap_or(after.len());
        out.push(after[..end].to_string());
        rest = &after[end..];
    }
    out
}

/// `text` with comments and string literals blanked, keeping the code inside `{…}` of a string,
/// where an interpolated string holds terms.
fn code_only(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut depth = 0usize; // nesting of `/- … -/`
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if depth > 0 {
            if c == '/' && next == Some('-') {
                depth += 1;
                i += 2;
            } else if c == '-' && next == Some('/') {
                depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            out.push(' ');
            continue;
        }
        if c == '/' && next == Some('-') {
            depth = 1;
            i += 2;
            out.push(' ');
            continue;
        }
        if c == '-' && next == Some('-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }
        let prev_ident = i > 0 && ident_char(chars[i - 1]);
        if c == 'r' && !prev_ident && matches!(next, Some('"') | Some('#')) {
            // A raw string: `r"…"`, `r#"…"#`, ending at a quote and as many hashes.
            let hashes = chars[i + 1..].iter().take_while(|c| **c == '#').count();
            if chars.get(i + 1 + hashes) == Some(&'"') {
                i += hashes + 2;
                loop {
                    if i >= chars.len() {
                        break;
                    }
                    if chars[i] == '"' && (1..=hashes).all(|k| chars.get(i + k) == Some(&'#')) {
                        i += hashes + 1;
                        break;
                    }
                    i += 1;
                }
                out.push(' ');
                continue;
            }
        }
        if c == '\'' && !prev_ident {
            // A character literal: `'a'`, `'\n'`, `'"'`.
            let len = if next == Some('\\') { 4 } else { 3 };
            if chars.get(i + len - 1) == Some(&'\'') {
                i += len;
                out.push(' ');
                continue;
            }
        }
        if c == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                match chars[i] {
                    '\\' => i += 2,
                    '{' => {
                        // Interpolated terms stay code.
                        i += 1;
                        out.push(' ');
                        let mut braces = 1;
                        while i < chars.len() && braces > 0 {
                            match chars[i] {
                                '{' => braces += 1,
                                '}' => braces -= 1,
                                _ => {}
                            }
                            if braces > 0 {
                                out.push(chars[i]);
                            }
                            i += 1;
                        }
                        out.push(' ');
                    }
                    _ => i += 1,
                }
            }
            i += 1;
            out.push(' ');
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Every declaration of the file: `sorry` (unless allowed), then other axioms, then the kernels.
fn judge_all(sorry_allowed: bool, rec: &Recorded) -> Outcome {
    if !sorry_allowed
        && let Some(d) = rec
            .declarations
            .iter()
            .find(|d| d.axioms.iter().any(|a| a == "sorryAx"))
    {
        return outcome(
            "sorry",
            format!(
                "{} still contains sorry. Lean accepts it and marks it unfinished.",
                d.name
            ),
        );
    }
    for d in &rec.declarations {
        let extra: Vec<&str> = d
            .axioms
            .iter()
            .map(String::as_str)
            .filter(|a| !standard(a) && *a != "sorryAx")
            .collect();
        if !extra.is_empty() {
            return outcome(
                "axioms",
                format!(
                    "Lean accepted {}, but it rests on {}, beyond Lean's standard axioms.",
                    d.name,
                    extra.join(", ")
                ),
            );
        }
    }
    let too_few = Outcome {
        code: "fault",
        detail: Some("Too few of QED's kernels accepted this check. Send it again later.".into()),
    };
    if !listing::enough(&listing::judge(&[], &rec.kernels).kernels, &rec.kernels) {
        return too_few;
    }
    for d in &rec.declarations {
        if !listing::enough(
            &listing::judge(&d.axioms, &rec.kernels).kernels,
            &rec.kernels,
        ) {
            return too_few;
        }
    }
    Outcome {
        code: "solved",
        detail: None,
    }
}

/// Lean's messages in a build log, in order. Both of Lean's forms are read:
/// `error: Main.lean:4:2: text` (Lake) and `Main.lean:4:2: error: text` (Lean). Lines that follow
/// a message belong to it until the next message or a line of Lake's own.
pub fn messages(log: &str) -> Vec<Message> {
    const SEVERITIES: [(&str, Severity); 3] = [
        ("error:", Severity::Error),
        ("warning:", Severity::Warning),
        ("info:", Severity::Info),
    ];
    let mut out: Vec<Message> = Vec::new();
    let mut open = false;
    for l in log.lines() {
        let t = l.trim_start();
        let lake = SEVERITIES
            .iter()
            .find_map(|(p, s)| t.strip_prefix(p).map(|rest| (*s, rest.trim_start())));
        let header = match lake {
            // Lake's own lines (`error: Lean exited with code 1`) end a message.
            Some((s, rest)) => located(rest).map(|(line, column, text)| (s, line, column, text)),
            None => located(t).and_then(|(line, column, rest)| {
                let rest = rest.trim_start();
                SEVERITIES
                    .iter()
                    .find_map(|(p, s)| rest.strip_prefix(p).map(|text| (*s, line, column, text)))
            }),
        };
        if let Some((severity, line, column, text)) = header {
            out.push(Message {
                severity,
                line,
                column,
                text: text.trim().to_string(),
            });
            open = true;
            continue;
        }
        let chrome = lake.is_some()
            || ["✔", "✖", "⚠", "Some required", "Build completed"]
                .iter()
                .any(|p| t.starts_with(p));
        if chrome {
            open = false;
        } else if open && let Some(m) = out.last_mut() {
            m.text.push('\n');
            m.text.push_str(l);
        }
    }
    for m in &mut out {
        m.text = m.text.trim_end().to_string();
    }
    out
}

/// `(line, column, rest)` of text that starts with `<path>.lean:<line>:<col>:`.
fn located(s: &str) -> Option<(u32, u32, &str)> {
    let i = s.find(".lean:")?;
    if s[..i].is_empty() || s[..i].contains(char::is_whitespace) {
        return None;
    }
    let rest = &s[i + ".lean:".len()..];
    let (line, rest) = rest.split_once(':')?;
    let (col, rest) = rest.split_once(':')?;
    Some((line.trim().parse().ok()?, col.trim().parse().ok()?, rest))
}

fn node(parts: &[&[u8]]) -> [u8; 32] {
    let mut s = Sha256::new();
    for p in parts {
        s.update(p);
    }
    s.finalize().into()
}

/// The exported type `Iff left R` as QED's verifier hashes it, for `right_type_sha256` the
/// hash of `R` and `left` a constant without universe parameters. The verifier's hash is a
/// Merkle hash over the expression's structure (`qed-verify`, `export.rs`: `const_hash`,
/// `app_hash`; a test there compares the two), so the type of `qed_same` can be checked from the
/// recorded hash of the learner's theorem alone.
pub fn iff_type_sha256(left: &str, right_type_sha256: &str) -> Option<String> {
    let right: [u8; 32] = hex::decode(right_type_sha256).ok()?.try_into().ok()?;
    let constant = |name: &str| {
        node(&[
            &[0x22],
            &(name.len() as u64).to_be_bytes(),
            name.as_bytes(),
            &0u64.to_be_bytes(),
        ])
    };
    let applied = node(&[&[0x23], &constant("Iff"), &constant(left)]);
    Some(hex::encode(node(&[&[0x23], &applied, &right])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kernels() -> Vec<CountedKernel> {
        vec![
            CountedKernel {
                name: "kernel:lean".into(),
                family: "lean".into(),
                own: true,
                standard_axioms_only: false,
            },
            CountedKernel {
                name: "kernel:nanoda".into(),
                family: "nanoda".into(),
                own: false,
                standard_axioms_only: false,
            },
        ]
    }

    fn decl(name: &str, ty: &str, line: u32) -> Decl {
        Decl {
            name: name.into(),
            kind: "theorem".into(),
            type_sha256: ty.into(),
            value_sha256: None,
            statement_sha256: format!("s:{ty}"),
            axioms: vec!["propext".into()],
            uses: vec![],
            module_uses: None,
            line: Some(line),
        }
    }

    /// `evaluate` with expected names and plan theorems given as (name, type): the reference and
    /// the plan state each with the statement hash `decl` gives that type.
    fn eval(
        req: &Requirements,
        expect: &[(String, String)],
        rec: &Recorded,
        plan: Option<&[(String, String)]>,
    ) -> Outcome {
        let names: Vec<String> = expect.iter().map(|(n, _)| n.clone()).collect();
        let reference: Vec<Decl> = expect.iter().map(|(n, t)| decl(n, t, 1)).collect();
        let plan: Option<Vec<Decl>> = plan.map(|p| p.iter().map(|(n, t)| decl(n, t, 1)).collect());
        evaluate(req, &names, &reference, rec, plan.as_deref())
    }

    fn uses(mut d: Decl, names: &[&str]) -> Decl {
        d.uses = names.iter().map(|n| n.to_string()).collect();
        d
    }

    fn axioms(mut d: Decl, names: &[&str]) -> Decl {
        d.axioms = names.iter().map(|n| n.to_string()).collect();
        d
    }

    fn msg(severity: Severity, line: u32, text: &str) -> Message {
        Message {
            severity,
            line,
            column: 2,
            text: text.into(),
        }
    }

    /// A passing file whose learner wrote lines 5 to 7.
    fn passed(declarations: Vec<Decl>) -> Recorded {
        Recorded {
            result: Built::Pass,
            declarations,
            kernels: kernels(),
            messages: vec![],
            log_complete: true,
            region_lines: 5..8,
            region: "theorem mine : P := by\n  simp\n".into(),
        }
    }

    fn failed(messages: Vec<Message>, region: &str) -> Recorded {
        Recorded {
            result: Built::Fail,
            declarations: vec![],
            kernels: vec![],
            messages,
            log_complete: true,
            region_lines: 5..8,
            region: region.into(),
        }
    }

    fn expect(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(n, t)| (n.to_string(), t.to_string()))
            .collect()
    }

    fn code(o: &Outcome) -> &'static str {
        o.code
    }

    fn hex_of(b: u8) -> String {
        hex::encode([b; 32])
    }

    #[test]
    fn a_verified_file_with_the_expected_types_is_solved() {
        let rec = passed(vec![decl("double_two", "T", 9), decl("helper", "H", 5)]);
        let o = eval(
            &Requirements::default(),
            &expect(&[("double_two", "T")]),
            &rec,
            None,
        );
        assert_eq!(
            o,
            Outcome {
                code: "solved",
                detail: None
            }
        );
    }

    #[test]
    fn an_expected_name_with_another_type_is_changed_and_without_it_missing() {
        let req = Requirements::default();
        let rec = passed(vec![decl("double_two", "U", 9)]);
        let o = eval(&req, &expect(&[("double_two", "T")]), &rec, None);
        assert_eq!(code(&o), "changed");
        assert!(o.detail.unwrap().contains("double_two"));
        let rec = passed(vec![decl("other", "T", 9)]);
        let o = eval(&req, &expect(&[("double_two", "T")]), &rec, None);
        assert_eq!(code(&o), "missing");
        assert!(o.detail.unwrap().contains("double_two"));
    }

    // Review Focus 1: a region that opens a namespace renames what `after` declares. The fixed
    // theorem is then missing under its name, however true the renamed one is.
    #[test]
    fn a_namespace_opened_in_the_region_leaves_the_fixed_theorem_missing() {
        let rec = passed(vec![decl("Mine.double_two", "T", 9)]);
        let o = eval(
            &Requirements::default(),
            &expect(&[("double_two", "T")]),
            &rec,
            None,
        );
        assert_eq!(code(&o), "missing");
    }

    // Review Focus 1: notation or a macro from the region makes `after` elaborate to another
    // type; the exported type differs from the reference's. Redeclaring a fixed name, the
    // course's `qed_statement` included, stops the build.
    #[test]
    fn notation_or_a_redeclared_name_never_solves_a_fixed_theorem() {
        let req = Requirements::default();
        let rec = passed(vec![decl("double_two", "type under new notation", 9)]);
        let o = eval(&req, &expect(&[("double_two", "T")]), &rec, None);
        assert_eq!(code(&o), "changed");

        let rec = failed(
            vec![msg(
                Severity::Error,
                6,
                "'qed_statement' has already been declared",
            )],
            "theorem mine : True := trivial\ndef qed_statement : Prop := True\n",
        );
        let eq = Requirements {
            equivalent: Some(Equivalent {
                theorem: "mine".into(),
                statement: "∀ n : Nat, n + 0 = n".into(),
                tactic: "simp".into(),
            }),
            ..Requirements::default()
        };
        let o = eval(&eq, &[], &rec, None);
        assert_eq!(code(&o), "failed");
        assert_eq!(
            o.detail.as_deref(),
            Some("Line 2 of your code: 'qed_statement' has already been declared")
        );
    }

    #[test]
    fn a_failed_build_quotes_the_first_error_in_the_learners_lines() {
        let rec = failed(
            vec![
                msg(Severity::Warning, 3, "unused variable `h`"),
                msg(Severity::Error, 11, "unsolved goals"),
                msg(Severity::Error, 7, "unknown identifier 'foo'\nmore"),
            ],
            "x",
        );
        let o = eval(&Requirements::default(), &[], &rec, None);
        assert_eq!(code(&o), "failed");
        assert_eq!(
            o.detail.as_deref(),
            Some("Line 3 of your code: unknown identifier 'foo'\nmore")
        );
        // An error only outside the learner's lines is named by its place in the file.
        let rec = failed(vec![msg(Severity::Error, 11, "unsolved goals")], "x");
        let o = eval(&Requirements::default(), &[], &rec, None);
        assert_eq!(
            o.detail.as_deref(),
            Some("Line 11, column 3, of the file: unsolved goals")
        );
        let rec = failed(vec![], "x");
        assert!(
            eval(&Requirements::default(), &[], &rec, None)
                .detail
                .unwrap()
                .contains("playground")
        );
    }

    #[test]
    fn an_expected_error_counts_only_as_the_first_message_of_a_small_region() {
        let req = Requirements {
            error: Some("unknown identifier 'foo'".into()),
            max_declarations: Some(1),
            ..Requirements::default()
        };
        let one = "theorem t : foo := rfl\n";
        let rec = failed(
            vec![msg(Severity::Error, 5, "unknown identifier 'foo'")],
            one,
        );
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");

        let two = "def a := 1\n@[simp] private theorem t : foo := rfl\n";
        let rec = failed(
            vec![msg(Severity::Error, 6, "unknown identifier 'foo'")],
            two,
        );
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "not_minimal");
        assert!(o.detail.unwrap().contains('2'));

        let rec = failed(vec![msg(Severity::Error, 5, "type mismatch")], one);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "other_error");
        assert_eq!(code(&eval(&req, &[], &passed(vec![]), None)), "other_error");
        // An error in the fixed lines after the region is not the learner's example.
        let rec = failed(
            vec![msg(Severity::Error, 9, "unknown identifier 'foo'")],
            one,
        );
        assert_eq!(code(&eval(&req, &[], &rec, None)), "other_error");
        // A message the learner printed (with `#eval`) comes before any error text it holds, so
        // the first message decides.
        let rec = failed(
            vec![
                msg(Severity::Info, 5, ""),
                msg(Severity::Error, 5, "unknown identifier 'foo'"),
            ],
            one,
        );
        assert_eq!(code(&eval(&req, &[], &rec, None)), "other_error");
        // Messages of the fixed lines before the region do not count.
        let rec = failed(
            vec![
                msg(Severity::Warning, 2, "declaration uses 'sorry'"),
                msg(Severity::Error, 5, "unknown identifier 'foo'"),
            ],
            one,
        );
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");
    }

    // Review Focus 2: the forbidden constant reached through a helper the learner wrote is
    // still refused, and the message names the constant and the helper.
    #[test]
    fn a_forbidden_constant_through_a_helper_is_named() {
        let req = Requirements {
            forbid: vec!["Nat.add_comm".into()],
            ..Requirements::default()
        };
        let rec = passed(vec![
            uses(decl("mine", "T", 9), &["helper", "Eq.refl"]),
            uses(decl("helper", "H", 5), &["step"]),
            uses(decl("step", "S", 6), &["Nat.add_comm", "Nat.add"]),
        ]);
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "forbidden");
        let d = o.detail.unwrap();
        assert!(d.contains("Nat.add_comm"), "{d}");
        assert!(d.contains("step"), "{d}");
        assert!(d.contains("helper") || d.contains("mine"), "{d}");

        let clean = passed(vec![uses(decl("mine", "T", 9), &["Nat.add"])]);
        assert_eq!(code(&eval(&req, &[], &clean, None)), "solved");
    }

    // A private helper, or one whose name starts with `_`, is not among the declarations QED
    // lists, so QED cannot see what it uses. The check fails closed.
    #[test]
    fn a_helper_qed_cannot_look_into_is_refused() {
        let req = Requirements {
            forbid: vec!["Nat.add_comm".into()],
            ..Requirements::default()
        };
        for hidden in [
            "_private.Main.0.helper",
            "_helper",
            "mine.proof_1",
            "«_aux»",
        ] {
            let rec = passed(vec![uses(decl("mine", "T", 9), &[hidden, "Nat.add"])]);
            let o = eval(&req, &[], &rec, None);
            assert_eq!(code(&o), "forbidden", "{hidden}");
            assert!(o.detail.unwrap().contains(hidden));
        }
        // Without a forbid requirement, such helpers are fine.
        let rec = passed(vec![uses(
            decl("mine", "T", 9),
            &["_private.Main.0.helper"],
        )]);
        assert_eq!(
            code(&eval(&Requirements::default(), &[], &rec, None)),
            "solved"
        );
    }

    #[test]
    fn clean_needs_a_whole_log_without_warnings() {
        let req = Requirements {
            clean: true,
            ..Requirements::default()
        };
        let mut rec = passed(vec![decl("mine", "T", 5)]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");
        rec.messages = vec![
            msg(Severity::Info, 6, "4"),
            msg(Severity::Warning, 6, "unused variable `h`"),
        ];
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "warnings");
        assert_eq!(
            o.detail.as_deref(),
            Some("Line 2 of your code: unused variable `h`")
        );
        rec.messages.clear();
        rec.log_complete = false;
        assert_eq!(code(&eval(&req, &[], &rec, None)), "fault");
        // An option or a message filter in the region could hide the warnings.
        rec.log_complete = true;
        for hide in [
            "set_option linter.unusedVariables false in\n",
            "#guard_msgs (drop warning) in\n",
        ] {
            rec.region = format!("{hide}theorem mine : P := by simp\n");
            assert_eq!(code(&eval(&req, &[], &rec, None)), "forbidden", "{hide}");
        }
    }

    fn equivalence() -> Requirements {
        Requirements {
            equivalent: Some(Equivalent {
                theorem: "mine".into(),
                statement: "∀ n : Nat, n + 0 = n".into(),
                tactic: "simp".into(),
            }),
            ..Requirements::default()
        }
    }

    #[test]
    fn an_equivalence_needs_qed_same_of_exactly_the_right_type() {
        let req = equivalence();
        let t = hex_of(1);
        let same = iff_type_sha256("qed_statement", &t).unwrap();
        let rec = passed(vec![decl("mine", &t, 5), decl("qed_same", &same, 12)]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");

        // Another constant in place of the course's statement, as a namespace in the region
        // would make it.
        let other = iff_type_sha256("Mine.qed_statement", &t).unwrap();
        let rec = passed(vec![decl("mine", &t, 5), decl("qed_same", &other, 12)]);
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "not_equivalent");
        assert_eq!(
            o.detail.as_deref(),
            Some(
                "Lean could not show that your statement says the same as the sentence. \
                 Compare yours with it word by word."
            )
        );
        // The equivalence about another theorem of the learner's.
        let rec = passed(vec![
            decl("mine", &t, 5),
            decl("Mine.mine", &hex_of(2), 6),
            decl(
                "qed_same",
                &iff_type_sha256("qed_statement", &hex_of(2)).unwrap(),
                12,
            ),
        ]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "not_equivalent");
        // `qed_same` missing, renamed, or resting on sorry or another axiom.
        let rec = passed(vec![decl("mine", &t, 5), decl("Mine.qed_same", &same, 12)]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "not_equivalent");
        for ax in [&["sorryAx"][..], &["Mine.cheat"][..]] {
            let rec = passed(vec![
                decl("mine", &t, 5),
                axioms(decl("qed_same", &same, 12), ax),
            ]);
            assert_eq!(code(&eval(&req, &[], &rec, None)), "not_equivalent");
        }
        // Without the learner's theorem there is nothing to compare.
        let rec = passed(vec![decl("qed_same", &same, 12)]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "missing");
        // The fixed proof of the equivalence failed after the learner's lines.
        let rec = failed(vec![msg(Severity::Error, 12, "simp made no progress")], "x");
        assert_eq!(code(&eval(&req, &[], &rec, None)), "not_equivalent");
    }

    #[test]
    fn the_equivalence_type_is_a_merkle_node_of_iff() {
        let node = |parts: &[&[u8]]| -> [u8; 32] {
            let mut s = Sha256::new();
            for p in parts {
                s.update(p);
            }
            s.finalize().into()
        };
        let constant = |name: &str| {
            node(&[
                &[0x22],
                &(name.len() as u64).to_be_bytes(),
                name.as_bytes(),
                &0u64.to_be_bytes(),
            ])
        };
        let t = [9u8; 32];
        let f = node(&[&[0x23], &constant("Iff"), &constant("qed_statement")]);
        let want = hex::encode(node(&[&[0x23], &f, &t]));
        assert_eq!(
            iff_type_sha256("qed_statement", &hex::encode(t)).as_deref(),
            Some(want.as_str())
        );
        assert!(iff_type_sha256("qed_statement", "not hex").is_none());
        assert!(iff_type_sha256("qed_statement", "abcd").is_none());
    }

    #[test]
    fn a_project_keeps_every_theorem_of_the_learners_plan() {
        let req = Requirements {
            plan_of: Some("P.1".into()),
            ..Requirements::default()
        };
        let plan = expect(&[("step_one", "A"), ("main", "M")]);
        let rec = passed(vec![decl("step_one", "A", 5), decl("main", "M", 7)]);
        assert_eq!(code(&eval(&req, &[], &rec, Some(&plan))), "solved");
        let rec = passed(vec![decl("step_one", "A", 5), decl("main", "M2", 7)]);
        let o = eval(&req, &[], &rec, Some(&plan));
        assert_eq!(code(&o), "plan_changed");
        assert!(o.detail.unwrap().contains("main"));
        let rec = passed(vec![decl("main", "M", 7)]);
        assert_eq!(code(&eval(&req, &[], &rec, Some(&plan))), "plan_changed");
        // No solved plan to build on.
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "plan_changed");
        assert!(o.detail.unwrap().contains("P.1"));
    }

    #[test]
    fn the_region_keeps_the_lines_the_task_fixes() {
        let req = Requirements {
            contains: vec!["theorem mine : P := by".into()],
            ..Requirements::default()
        };
        let rec = passed(vec![decl("mine", "T", 5)]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");
        let mut rec = rec;
        rec.region = "theorem mine : Q := by\n  simp\n".into();
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "changed");
        assert!(o.detail.unwrap().contains("theorem mine : P := by"));
    }

    #[test]
    fn min_theorems_counts_the_learners_own_theorems() {
        let req = Requirements {
            min_theorems: 2,
            ..Requirements::default()
        };
        // Line 3 is fixed text before the region; a def is not a theorem.
        let mut d = decl("f", "F", 6);
        d.kind = "def".into();
        let rec = passed(vec![decl("given", "G", 3), decl("a", "A", 5), d]);
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "missing");
        assert!(o.detail.unwrap().contains('2'));
        let rec = passed(vec![decl("a", "A", 5), decl("b", "B", 7)]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");
    }

    #[test]
    fn every_declaration_is_judged() {
        let req = Requirements::default();
        let rec = passed(vec![
            decl("a", "A", 5),
            axioms(decl("b", "B", 6), &["sorryAx"]),
        ]);
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "sorry");
        assert!(o.detail.unwrap().contains('b'));
        let plan = Requirements {
            sorry: true,
            ..Requirements::default()
        };
        assert_eq!(code(&eval(&plan, &[], &rec, None)), "solved");

        let rec = passed(vec![axioms(decl("a", "A", 5), &["propext", "Mine.cheat"])]);
        let o = eval(&plan, &[], &rec, None);
        assert_eq!(code(&o), "axioms");
        assert!(o.detail.unwrap().contains("Mine.cheat"));

        let mut rec = passed(vec![decl("a", "A", 5)]);
        rec.kernels.truncate(1);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "fault");
        rec.kernels.clear();
        rec.declarations.clear();
        assert_eq!(code(&eval(&req, &[], &rec, None)), "fault");
    }

    // Fix round 1, A1: the region declares the fixed definition and theorem first, then `#exit`
    // (or a namespace), so the course's copies never count. The theorem's type names `spec`
    // and hashes the same; its statement hash covers `spec`'s value and does not.
    fn spec_reference() -> Vec<Decl> {
        let mut spec = decl("spec", "Prop", 9);
        spec.kind = "def".into();
        spec.value_sha256 = Some("hard".into());
        spec.statement_sha256 = "s:spec".into();
        let mut t = uses(decl("t", "T", 10), &["spec"]);
        t.statement_sha256 = "s:t with hard spec".into();
        vec![spec, t]
    }

    fn spec_learner(value: &str, statement: &str) -> Vec<Decl> {
        let mut r = spec_reference();
        r[0].value_sha256 = Some(value.into());
        r[0].line = Some(5);
        r[1].statement_sha256 = statement.into();
        r[1].line = Some(6);
        r
    }

    #[test]
    fn a_fixed_definition_declared_first_and_exit_is_changed() {
        let names = vec!["t".to_string()];
        let reference = spec_reference();
        let honest = passed(spec_learner("hard", "s:t with hard spec"));
        let req = Requirements::default();
        assert_eq!(
            code(&evaluate(&req, &names, &reference, &honest, None)),
            "solved"
        );
        let rec = passed(spec_learner("True", "s:t with spec := True"));
        assert_eq!(
            code(&evaluate(&req, &names, &reference, &rec, None)),
            "changed"
        );
        // With a constant that varies, the walk compares `spec` by value.
        let req = Requirements {
            varies: vec!["helper".into()],
            ..Requirements::default()
        };
        let o = evaluate(&req, &names, &reference, &rec, None);
        assert_eq!(code(&o), "changed");
        assert!(o.detail.unwrap().contains("spec"));
        assert_eq!(
            code(&evaluate(&req, &names, &reference, &honest, None)),
            "solved"
        );
        // A constant that varies may differ.
        let req = Requirements {
            varies: vec!["spec".into()],
            ..Requirements::default()
        };
        assert_eq!(
            code(&evaluate(&req, &names, &reference, &rec, None)),
            "solved"
        );
    }

    #[test]
    fn a_namespace_that_moves_the_fixed_copies_away_is_changed() {
        let names = vec!["t".to_string()];
        let reference = spec_reference();
        let mut decls = spec_learner("True", "s:t with spec := True");
        let mut moved = spec_reference();
        for d in &mut moved {
            d.name = format!("Junk.{}", d.name);
        }
        decls.extend(moved);
        let rec = passed(decls);
        let req = Requirements::default();
        assert_eq!(
            code(&evaluate(&req, &names, &reference, &rec, None)),
            "changed"
        );
    }

    #[test]
    fn a_plan_whose_definition_changed_is_not_kept() {
        let req = Requirements {
            plan_of: Some("P.1".into()),
            ..Requirements::default()
        };
        let mut main = decl("main", "Good id", 5);
        main.statement_sha256 = "s:main with Good hard".into();
        let plan = vec![main.clone()];
        let rec = passed(vec![main.clone()]);
        assert_eq!(code(&evaluate(&req, &[], &[], &rec, Some(&plan))), "solved");
        main.statement_sha256 = "s:main with Good := True".into();
        let rec = passed(vec![main]);
        assert_eq!(
            code(&evaluate(&req, &[], &[], &rec, Some(&plan))),
            "plan_changed"
        );
    }

    // A3: a learner theorem stated through the course's proposition is equivalent to it by
    // `Iff.rfl`.
    #[test]
    fn a_statement_through_qed_statement_is_not_equivalent() {
        let req = equivalence();
        let t = hex_of(3);
        let same = iff_type_sha256("qed_statement", &t).unwrap();
        let rec = passed(vec![
            uses(decl("mine", &t, 5), &["qed_statement"]),
            decl("qed_same", &same, 12),
        ]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "not_equivalent");
        let mut s = uses(decl("S", "Prop", 5), &["qed_statement"]);
        s.kind = "def".into();
        let rec = passed(vec![
            s,
            uses(decl("mine", &t, 6), &["S"]),
            decl("qed_same", &same, 12),
        ]);
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "not_equivalent");
        assert!(o.detail.unwrap().contains("qed_statement"));
    }

    fn module_uses(mut d: Decl, names: &[&str]) -> Decl {
        d.module_uses = Some(names.iter().map(|n| n.to_string()).collect());
        d
    }

    // A4: a declaration the learner names like one of Lean's own is not listed. What it uses
    // reaches the learner's theorem through `module_uses`.
    #[test]
    fn a_helper_named_like_lean_s_own_cannot_carry_a_forbidden_constant() {
        let req = Requirements {
            forbid: vec!["Nat.add_comm".into()],
            ..Requirements::default()
        };
        // `instance (priority := low) Foo.mk : Inhabited (∀ a b : Nat, a + b = b + a) :=
        // ⟨Nat.add_comm⟩`, and `theorem t … := (Foo.mk).default a b`; or Mathlib's
        // `alias Foo.mk := Nat.add_comm`.
        let mine = uses(decl("t", "T", 7), &["Foo.mk", "Inhabited.default"]);
        let mut rec = passed(vec![module_uses(
            mine.clone(),
            &["Foo.mk", "Inhabited", "Inhabited.default", "Nat.add_comm"],
        )]);
        rec.region = "instance (priority := low) Foo.mk : Inhabited (∀ a b : Nat, a + b = b + a) \
                      := ⟨Nat.add_comm⟩\ntheorem t (a b : Nat) : a + b = b + a := \
                      (Foo.mk).default a b\n"
            .into();
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "forbidden");
        assert_eq!(
            o.detail.as_deref(),
            Some(
                "t uses Nat.add_comm through other declarations of the file. The task asks you \
                 to do without Nat.add_comm."
            )
        );
        // Used directly, it is named so.
        let rec = passed(vec![module_uses(
            uses(decl("t", "T", 7), &["Nat.add_comm"]),
            &["Nat.add_comm"],
        )]);
        assert_eq!(
            eval(&req, &[], &rec, None).detail.as_deref(),
            Some("t uses Nat.add_comm. The task asks you to do without it.")
        );
        // Without it, the same names are fine, and so is a constant named like Lean's own.
        let rec = passed(vec![module_uses(
            uses(decl("t", "T", 7), &["Foo.mk", "Prod.mk", "Nat.rec"]),
            &["Foo.mk", "Nat.add", "Prod.mk", "Nat.rec"],
        )]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");
        // A list the verifier cut cannot show the constant is absent.
        let rec = passed(vec![module_uses(
            mine,
            &["Foo.mk", listing::MODULE_USES_CUT],
        )]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "forbidden");
    }

    // Verifications from before `module_uses` follow `uses` through the listed declarations and
    // refuse what they cannot look into.
    #[test]
    fn without_module_uses_the_closure_of_listed_declarations_is_followed() {
        let req = Requirements {
            forbid: vec!["Nat.add_comm".into()],
            ..Requirements::default()
        };
        let rec = passed(vec![uses(decl("mine", "T", 6), &["mk"])]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "forbidden");
        let mut f = decl("f", "F", 5);
        f.kind = "def".into();
        let rec = passed(vec![f, uses(decl("mine", "T", 6), &["f.match_1"])]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "forbidden");
        // A generated name of a constant from outside the file is fine.
        let rec = passed(vec![uses(
            decl("mine", "T", 6),
            &["Prod.mk", "Prod", "Nat.rec"],
        )]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");
    }

    // A3 through a helper named like Lean's own: `instance (priority := low) Foo.mk : Inhabited
    // Prop := ⟨qed_statement⟩` and `theorem mine : (Foo.mk).default := …`.
    #[test]
    fn a_statement_through_an_unlisted_helper_is_not_equivalent() {
        let req = equivalence();
        let t = hex_of(3);
        let same = iff_type_sha256("qed_statement", &t).unwrap();
        let mine = uses(decl("mine", &t, 5), &["Foo.mk", "Inhabited.default"]);
        let rec = passed(vec![
            module_uses(
                mine.clone(),
                &["Foo.mk", "Inhabited", "Inhabited.default", "qed_statement"],
            ),
            module_uses(
                decl("qed_same", &same, 12),
                &["Iff", "mine", "qed_statement"],
            ),
        ]);
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "not_equivalent");
        assert!(o.detail.unwrap().contains("qed_statement"));
        // The learner's own statement, through the same helper, is.
        let rec = passed(vec![
            module_uses(
                mine,
                &["Foo.mk", "Inhabited", "Inhabited.default", "Nat.add"],
            ),
            module_uses(
                decl("qed_same", &same, 12),
                &["Iff", "mine", "qed_statement"],
            ),
        ]);
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");
    }

    fn kind(mut d: Decl, k: &str) -> Decl {
        d.kind = k.into();
        d
    }

    fn statement(mut d: Decl, s: &str) -> Decl {
        d.statement_sha256 = s.into();
        d
    }

    /// The task: `inductive Color | red | green` and `def next` in the starter, `next` varies,
    /// and after it `theorem next_next : ∀ c : Color, next (next c) = c`. A constructor's
    /// statement covers its type's closure, which covers every constructor.
    fn color(constructors: &[&str], closure: &str) -> Vec<Decl> {
        let mut out = vec![
            uses(decl("next_next", "NN", 9), &["Color", "next", "Eq"]),
            statement(kind(decl("Color", "Type", 5), "inductive"), "s:Type"),
            uses(kind(decl("next", "Color → Color", 6), "def"), &["Color"]),
        ];
        for c in constructors {
            out.push(statement(
                kind(decl(&format!("Color.{c}"), "Color", 5), "constructor"),
                &format!("s:Color with {closure}"),
            ));
        }
        out
    }

    // A1 through `varies`: an inductive type is compared with its constructors.
    #[test]
    fn an_inductive_type_with_other_constructors_is_changed() {
        let names = vec!["next_next".to_string()];
        let reference = color(&["green", "red"], "red green");
        let req = Requirements {
            varies: vec!["next".into()],
            ..Requirements::default()
        };
        let honest = passed(color(&["green", "red"], "red green"));
        assert_eq!(
            code(&evaluate(&req, &names, &reference, &honest, None)),
            "solved"
        );
        let fewer = passed(color(&["red"], "red"));
        let o = evaluate(&req, &names, &reference, &fewer, None);
        assert_eq!(code(&o), "changed");
        assert!(o.detail.unwrap().contains("Color"));
        // A structure's constructor `mk` is not listed; its projections stand in for it.
        let point = |field: &str| {
            vec![
                uses(decl("p", "P", 9), &["Point", "Point.x"]),
                statement(kind(decl("Point", "Type", 5), "inductive"), "s:Type"),
                statement(
                    kind(decl("Point.x", "Point → Nat", 5), "def"),
                    &format!("s:Point.x with {field}"),
                ),
            ]
        };
        let names = vec!["p".to_string()];
        let req = Requirements {
            varies: vec!["other".into()],
            ..Requirements::default()
        };
        assert_eq!(
            code(&evaluate(
                &req,
                &names,
                &point("x"),
                &passed(point("x")),
                None
            )),
            "solved"
        );
        assert_eq!(
            code(&evaluate(
                &req,
                &names,
                &point("x"),
                &passed(point("x y")),
                None
            )),
            "changed"
        );
    }

    // An expected definition is compared with its value, whether or not something varies.
    #[test]
    fn an_expected_definition_with_another_value_is_changed() {
        let names = vec!["double".to_string()];
        let def = |value: &str| {
            let mut d = kind(decl("double", "Nat → Nat", 5), "def");
            d.value_sha256 = Some(value.into());
            d
        };
        let reference = vec![def("n + n")];
        for varies in [vec![], vec!["other".to_string()]] {
            let req = Requirements {
                varies,
                ..Requirements::default()
            };
            let honest = passed(vec![def("n + n")]);
            assert_eq!(
                code(&evaluate(&req, &names, &reference, &honest, None)),
                "solved"
            );
            let other = passed(vec![def("0")]);
            assert_eq!(
                code(&evaluate(&req, &names, &reference, &other, None)),
                "changed"
            );
        }
    }

    // A5: metaprogramming anywhere in the region, outside comments and strings.
    #[test]
    fn metaprogramming_is_refused_where_a_requirement_depends_on_it() {
        let clean = Requirements {
            clean: true,
            ..Requirements::default()
        };
        let forbid = Requirements {
            forbid: vec!["Nat.add_comm".into()],
            ..Requirements::default()
        };
        let error = Requirements {
            error: Some("unknown identifier 'foo'".into()),
            max_declarations: Some(1),
            ..Requirements::default()
        };
        let cases: [(&Requirements, &str, &str); 6] = [
            (
                &clean,
                "theorem mine : P := by set_option linter.all false in simp\n",
                "set_option",
            ),
            (
                &forbid,
                "macro \"cheat\" : tactic => `(tactic| sorry)\n",
                "macro",
            ),
            (&error, "#eval IO.println \"x\"\n#check foo\n", "#eval"),
            (&clean, "@[command_elab] def x := 1\n", "@[command_elab]"),
            (
                &forbid,
                "def s := s!\"{by run_tac pure ()}\"\nsyntax \"x\" : term\n",
                "run_tac",
            ),
            (
                &clean,
                "def r := r#\"a\" \"#\nnotation \"x\" => 1\n",
                "notation",
            ),
        ];
        for (req, text, token) in cases {
            let mut rec = passed(vec![decl("mine", "T", 5)]);
            rec.result = if req.error.is_some() {
                Built::Fail
            } else {
                Built::Pass
            };
            rec.region = text.into();
            let o = eval(req, &[], &rec, None);
            assert_eq!(code(&o), "forbidden", "{text}");
            assert_eq!(
                o.detail.as_deref(),
                Some(
                    format!("This task does not take {token}. Remove it and check again.").as_str()
                ),
                "{text}"
            );
        }
        // Words in comments and strings, and tasks without such a requirement, are fine.
        let mut rec = passed(vec![decl("mine", "T", 5)]);
        rec.region = "-- set_option\n/- macro /- nested -/ elab -/\ndef s := \"#eval\"\n".into();
        assert_eq!(code(&eval(&clean, &[], &rec, None)), "solved");
        rec.region = "macro \"x\" : term => `(1)\n".into();
        assert_eq!(
            code(&eval(&Requirements::default(), &[], &rec, None)),
            "solved"
        );
    }

    // Core's `run_tac` and `by_elab`, and Mathlib's commands that add notation or simp procedures.
    #[test]
    fn more_metaprogramming_is_refused() {
        let req = Requirements {
            clean: true,
            ..Requirements::default()
        };
        for (text, token) in [
            ("theorem mine : P := by run_tac pure ()\n", "run_tac"),
            ("def x : Nat := by_elab pure (Lean.mkNatLit 1)\n", "by_elab"),
            ("notation3 \"x\" => 1\n", "notation3"),
            (
                "simproc reduceFoo (foo _) := fun _ => pure .continue\n",
                "simproc",
            ),
            (
                "dsimproc reduceBar (bar _) := fun _ => pure .continue\n",
                "dsimproc",
            ),
            (
                "declare_simp_like_tactic cheat \"cheat\" (config := {})\n",
                "declare_simp_like_tactic",
            ),
        ] {
            let mut rec = passed(vec![decl("mine", "T", 5)]);
            rec.region = text.into();
            let o = eval(&req, &[], &rec, None);
            assert_eq!(code(&o), "forbidden", "{text}");
            assert!(o.detail.unwrap().contains(token), "{text}");
        }
    }

    #[test]
    fn messages_are_read_in_both_forms() {
        let log = "✔ [1/3] Built Lean\n\
                   info: ./././Main.lean:3:0: 4\n\
                   error: Main.lean:2:0: fake\n\
                   warning: ./././Main.lean:5:8: unused variable `h`\n\
                   note: this linter can be disabled\n\
                   error: ./././Main.lean:6:2: unsolved goals\n\
                   case succ\n\
                   ⊢ 0 + (k + 1) = k + 1\n\
                   Main.lean:9:1: error: unknown identifier 'foo'\n\
                   error: Lean exited with code 1\n\
                   Some required builds logged failures:";
        let m = messages(log);
        let got: Vec<(Severity, u32, &str)> = m
            .iter()
            .map(|m| (m.severity, m.line, m.text.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (Severity::Info, 3, "4"),
                (Severity::Error, 2, "fake"),
                (
                    Severity::Warning,
                    5,
                    "unused variable `h`\nnote: this linter can be disabled"
                ),
                (
                    Severity::Error,
                    6,
                    "unsolved goals\ncase succ\n⊢ 0 + (k + 1) = k + 1"
                ),
                (Severity::Error, 9, "unknown identifier 'foo'"),
            ]
        );
        // A message's own first line is read by its prefix, never by text after the position.
        let m = messages("info: ./././Main.lean:3:0: error: not an error");
        assert_eq!(m[0].severity, Severity::Info);
        assert_eq!(m[0].text, "error: not an error");
        assert!(messages("Build completed successfully.").is_empty());
    }

    #[test]
    fn an_empty_requirement_list_reads_from_nothing() {
        let r: Requirements = serde_json::from_str("{}").expect("an empty object");
        assert!(r.is_empty());
        let r: Requirements =
            serde_json::from_str(r#"{"error": "unknown identifier", "max_declarations": 1}"#)
                .expect("an error requirement");
        assert!(!r.is_empty());
        assert!(serde_json::from_str::<Requirements>(r#"{"clear": true}"#).is_err());
    }
}
