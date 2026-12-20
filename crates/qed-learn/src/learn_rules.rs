//! What QED must find in a course task's checked file before the task counts as solved.
//!
//! The course definition (`web/courses/*.json`, read by `qed-web`) states these requirements
//! per task. They live here, beside the export parser whose hashes they compare, and `qed-core`
//! re-exports them, so the server and the check in the browser (`qed-learn-wasm`) read one
//! definition. Nothing here judges what a statement means:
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
    /// The plan must be the learner's own project: no other learner has solved this task with
    /// a plan of the same statements (`qed-core`'s `learn_rules::project_sha256`, `same_project`).
    /// QED sets it on the course's final submission; a course file cannot. Left out of the JSON
    /// when false, so that the hash of every other task stays as it was.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub own_project: bool,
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
/// export. The browser is sent the reference's and the plan's as JSON (`qed-learn-wasm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// The Merkle hash of the constant and everything it refers to, transitively: a
    /// definition's value and an inductive type's constructors included (`qed-verify`,
    /// `export.rs`). Recorded for course drafts only.
    pub closure_sha256: Option<String>,
    /// The line of the file it starts on, when recorded.
    pub line: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

/// A message of Lean's build log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// The counting kernels that accepted the run (`qed-core`'s `listing::counted_kernels`).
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
    /// What the constants of the file refer to. None when the verification did not record it.
    pub graph: Option<ModuleGraph>,
}

/// The most names a [`ModuleGraph`] holds, its constants and their references together. A 64 kB
/// region of chained definitions needs about 17,600.
pub const MAX_GRAPH_NAMES: usize = 200_000;

/// The constants a course draft's own module adds, auxiliary and unlisted ones included, each
/// with the constants its type and value refer to directly (`qed-verify`,
/// `analysis::module_graph`). Its size is linear in the file's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleGraph {
    pub refs: BTreeMap<String, Vec<String>>,
    /// The verifier stopped at [`MAX_GRAPH_NAMES`]: `refs` is empty and shows nothing.
    #[serde(default)]
    pub cut: bool,
}

impl ModuleGraph {
    /// Every constant `from` reaches, following the module's own constants and stopping at
    /// others. None when `from` is not a constant of the module.
    pub fn reach(&self, from: &str) -> Option<BTreeSet<&str>> {
        let mut out: BTreeSet<&str> = BTreeSet::new();
        let mut stack: Vec<&str> = vec![self.refs.get_key_value(from)?.0.as_str()];
        while let Some(c) = stack.pop() {
            for r in self.refs.get(c).into_iter().flatten() {
                if out.insert(r.as_str()) && self.refs.contains_key(r.as_str()) {
                    stack.push(r.as_str());
                }
            }
        }
        Some(out)
    }

    /// The module's constants that reach `target`, through the module's own constants.
    fn reaching(&self, target: &str) -> BTreeSet<&str> {
        let mut back: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (c, rs) in &self.refs {
            for r in rs {
                back.entry(r.as_str()).or_default().push(c.as_str());
            }
        }
        let mut out: BTreeSet<&str> = BTreeSet::new();
        let mut stack = vec![target];
        while let Some(c) = stack.pop() {
            for &p in back.get(c).into_iter().flatten() {
                if out.insert(p) {
                    stack.push(p);
                }
            }
        }
        out
    }
}

/// The outcome of a check: one of the codes below, and what the page says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub code: &'static str,
    pub detail: Option<String>,
}

/// Every outcome code a check can end with: those [`evaluate`] gives, and `same_project`, which
/// the settle step gives when another learner solved the final submission with the same
/// project first. Only `solved` counts.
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
    "same_project",
    "fault",
];

/// Judge a learner's file against a task's requirements: [`evaluate_in_file`], then, for a file
/// that meets them, the kernel requirement: enough of QED's counted kernels accepted the run and
/// each of its declarations, as the listing rule needs ([`listing::enough`]). This is QED's
/// verdict, the only one that counts.
///
/// A task that asks for an error is solved by a build that failed, which no kernel checked, so
/// its outcome is that of [`evaluate_in_file`].
pub fn evaluate(
    req: &Requirements,
    expect: &[String],
    reference: &[Decl],
    rec: &Recorded,
    plan: Option<&[Decl]>,
) -> Outcome {
    let o = evaluate_in_file(req, expect, reference, rec, plan);
    if o.code != "solved" || req.error.is_some() {
        return o;
    }
    counted(rec)
}

/// Judge a learner's file against a task's requirements, in a fixed order: what the region may
/// not hold, an expected error, a failed build, the expected names, `forbid`, `clean`,
/// `equivalent`, `plan_of`, `contains`, `min_theorems`, then the axioms of every declaration.
/// It reads nothing of `rec.kernels`: the check in the browser runs it with Lean's own kernel
/// alone, and [`evaluate`] adds the kernel requirement on the server.
///
/// `expect` names the declarations the task fixes; `reference` is what the verification of the
/// task's reference file recorded; `plan` the theorems of the learner's solved plan, when the
/// task builds on one. Every fact used is from the kernel-checked export (names, hashes, axioms,
/// uses), from Lean's build log, or from the learner's text, which is only ever read to refuse.
pub fn evaluate_in_file(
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
        let region = &rec.region_lines;
        let left_open = |m: &Message| m.line <= region.end.saturating_add(1) && unreadable(&m.text);
        if req.equivalent.is_some() && first.is_some_and(|m| m.line >= region.end && !left_open(m))
        {
            return not_equivalent();
        }
        let errors = || {
            rec.messages
                .iter()
                .filter(|m| m.severity == Severity::Error)
        };
        // The learner's own lines first, then the `by` that opens their proof.
        let mine = errors()
            .find(|m| region.contains(&m.line))
            .or_else(|| errors().find(|m| m.line + 1 == region.start && unsolved(&m.text)));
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
        && let Some(o) = forbidden(&req.forbid, &own, rec.graph.as_ref())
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
        if let Some(o) = self_reference(mine, rec.graph.as_ref()) {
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
    // Only code counts: a line kept inside a comment or a string is not Lean the file runs.
    let code = code_only(&rec.region);
    for line in &req.contains {
        if !code.lines().any(|l| as_written(l).trim() == line.trim()) {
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
/// - the expected declaration itself must be the reference's ([`same`]), unless it varies;
/// - with nothing in `varies`, its `statement_sha256` must equal the reference's. It covers the
///   closure of the constants its type mentions, values of definitions included.
/// - with constants that vary, every other constant of the reference reached from it through
///   `uses` must be the reference's ([`same`]).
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
    let compare = |name: &str, mine: &Decl, r: &Decl, why: String| match same(mine, r) {
        Same::Yes => None,
        Same::No => changed(name, why),
        Same::Unknown => Some(unfollowed()),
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
        if !varies_name(name)
            && let Some(o) = compare(name, d, r, ": its definition changed".into())
        {
            return Some(o);
        }
        if varies.is_empty() {
            if r.statement_sha256.is_empty() || d.statement_sha256 != r.statement_sha256 {
                return changed(name, ": a definition it rests on changed".into());
            }
            continue;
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
                    if let Some(o) = compare(name, mine, r, format!(": {u} is not the task's")) {
                        return Some(o);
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

enum Same {
    Yes,
    No,
    /// A closure hash is missing on one side.
    Unknown,
}

/// Whether `mine` is the reference's `r`: the same kind and type, and for anything but a theorem
/// the same `closure_sha256`. A closure hash follows every constant the declaration refers to,
/// unlisted ones of the file included (a definition's `f._unary`), and covers a definition's
/// value and an inductive type's constructors, in their order. The `statement_sha256` of an
/// inductive type or a constructor does not cover its block: references inside a block leave the
/// block out. A theorem is compared by its type:
/// its proof may differ. A fixed definition or inductive type therefore may not rest on a
/// constant that varies.
fn same(mine: &Decl, r: &Decl) -> Same {
    if mine.kind != r.kind || mine.type_sha256 != r.type_sha256 {
        return Same::No;
    }
    if r.kind == "theorem" {
        return Same::Yes;
    }
    match (&mine.closure_sha256, &r.closure_sha256) {
        (Some(a), Some(b)) if !b.is_empty() => {
            if a == b {
                Same::Yes
            } else {
                Same::No
            }
        }
        _ => Same::Unknown,
    }
}

/// The outcome when QED cannot follow what the file's constants use: the verification recorded
/// no graph of them, or cut it at its bound. QED fails closed.
fn unfollowed() -> Outcome {
    outcome(
        "fault",
        "QED could not follow every helper in this file. Send it again; if it happens again, the \
         course has a fault."
            .into(),
    )
}

/// The learner's theorem of an equivalence must not rest on the course's proposition or on the
/// equivalence itself, directly or through any constant of the file.
fn self_reference(mine: &Decl, graph: Option<&ModuleGraph>) -> Option<Outcome> {
    let Some(reached) = graph.filter(|g| !g.cut).and_then(|g| g.reach(&mine.name)) else {
        return Some(unfollowed());
    };
    [STATEMENT, SAME]
        .into_iter()
        .find(|u| reached.contains(u))
        .map(|u| {
            outcome(
                "not_equivalent",
                format!(
                    "{} refers to {u}, the course's own statement. Write the statement in your \
                     own words.",
                    mine.name
                ),
            )
        })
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

/// A line of the checked file as the learner wrote it: the course names each `example` at a
/// line start `theorem qed_example_{k}` (`Course::file`), and a task fixes the line as the
/// video writes it.
fn as_written(line: &str) -> std::borrow::Cow<'_, str> {
    let named = line.strip_prefix("theorem qed_example_").and_then(|rest| {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let after = &rest[digits..];
        (digits > 0
            && after
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || "({[:⦃".contains(c)))
        .then_some(after)
    });
    match named {
        Some(after) => format!("example{after}").into(),
        None => line.into(),
    }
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
///
/// Two places outside the region still belong to the learner. Lean reports a proof that stops
/// early ("unsolved goals") at the `by` that opens it, on the line before the region; any other
/// message there is about the course's own statement and keeps its place in the file. And code
/// the learner left open (a bracket, a `match`) makes Lean fail to read the first line after it.
fn quote(m: &Message, region: &Range<u32>) -> String {
    let after = region.end != u32::MAX
        && (m.line == region.end || m.line == region.end + 1)
        && unreadable(&m.text);
    let place = if region.contains(&m.line) {
        format!("Line {} of your code", m.line - region.start + 1)
    } else if m.line + 1 == region.start && unsolved(&m.text) {
        BEFORE_REGION.to_string()
    } else if after {
        AFTER_REGION.to_string()
    } else {
        format!("Line {}, column {}, of the file", m.line, m.column + 1)
    };
    let text: Vec<&str> = m.text.lines().take(15).collect();
    format!("{place}: {}", text.join("\n").trim_end())
}

/// The place [`quote`] gives a message on the line before the learner's code: the `by` that
/// opens their proof.
pub const BEFORE_REGION: &str = "The line before your code";
/// The place [`quote`] gives a message Lean could not read just after the learner's code.
pub const AFTER_REGION: &str = "The line after your code";

/// Whether Lean's message says the proof ended with goals left.
fn unsolved(text: &str) -> bool {
    text.trim_start()
        .to_lowercase()
        .starts_with("unsolved goals")
}

/// Whether Lean's message says it could not read the code: a parse error.
fn unreadable(text: &str) -> bool {
    let t = text.trim_start().to_lowercase();
    t.starts_with("unexpected ") || t.starts_with("expected ")
}

/// The first forbidden constant a declaration of the file reaches, directly or through any
/// constant of the file, unlisted ones included.
fn forbidden(
    forbid: &[String],
    own: &BTreeMap<&str, &Decl>,
    graph: Option<&ModuleGraph>,
) -> Option<Outcome> {
    let Some(g) = graph.filter(|g| !g.cut) else {
        return Some(unfollowed());
    };
    if own.keys().any(|n| !g.refs.contains_key(*n)) {
        return Some(unfollowed());
    }
    let banned: BTreeSet<&str> = forbid.iter().map(|f| f.trim()).collect();
    let reaching: Vec<(&str, BTreeSet<&str>)> =
        banned.iter().map(|&b| (b, g.reaching(b))).collect();
    for &top in own.keys() {
        for (b, from) in &reaching {
            if !from.contains(top) {
                continue;
            }
            let uses_b = |c: &str| g.refs.get(c).is_some_and(|rs| rs.iter().any(|r| r == b));
            let via = (!uses_b(top))
                .then(|| g.reach(top))
                .flatten()
                .and_then(|reached| reached.into_iter().find(|&c| uses_b(c)));
            return Some(outcome(
                "forbidden",
                match via {
                    None => format!("{top} uses {b}. The task asks you to do without it."),
                    Some(via) => format!(
                        "{top} uses {b} through {via}. The task asks you to do without {b}."
                    ),
                },
            ));
        }
    }
    None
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

/// Words a task that reads the build log (`clean`, `error`) also refuses: code Lean runs or links
/// in place of what the kernel checks, whose messages and behaviour the log would show.
const META_LOG: &[&str] = &["native_decide", "implemented_by", "extern", "unsafe"];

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
    let log = req.clean || req.error.is_some();
    let code = code_only(region);
    let token = tokens(&code)
        .find(|t| {
            let t = t.trim_end_matches('!');
            META.contains(&t) || (log && META_LOG.contains(&t))
        })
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

/// Every declaration of the file: `sorry` (unless allowed), then other axioms.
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
    // A plan may leave proofs open, never definitions: a later task compares its statements,
    // and a statement about a definition that is `sorry` says nothing that can be kept.
    if sorry_allowed
        && let Some(d) = rec
            .declarations
            .iter()
            .find(|d| d.kind != "theorem" && d.axioms.iter().any(|a| a == "sorryAx"))
    {
        return outcome(
            "sorry",
            format!(
                "Plans may leave proofs as sorry, not definitions: {}.",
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
    Outcome {
        code: "solved",
        detail: None,
    }
}

/// The kernel requirement: the run, and each declaration of the file with its axioms, accepted by
/// enough of QED's counted kernels.
fn counted(rec: &Recorded) -> Outcome {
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

/// The lines of a check's file the learner wrote, from the first line of the region and the line
/// after it, as a check stores them (`qed-web`, `Course::region`). Checks from before the end was
/// stored ran to the end of the file.
pub fn region_lines(start: i32, end: Option<i32>) -> Range<u32> {
    let start = u32::try_from(start).unwrap_or(1);
    let end = end.and_then(|e| u32::try_from(e).ok()).unwrap_or(u32::MAX);
    start..end.max(start)
}

/// The text of `lines` of the checked file `source`, each line ended by a newline: the learner's
/// code as the rules read it ([`Recorded::region`]).
pub fn learner_text(source: &str, lines: &Range<u32>) -> String {
    source
        .lines()
        .enumerate()
        .filter(|(i, _)| lines.contains(&(*i as u32 + 1)))
        .map(|(_, l)| format!("{l}\n"))
        .collect()
}

/// Lean's messages in a build log, in order. Both of Lean's forms are read:
/// `error: Main.lean:4:2: text` (Lake) and `Main.lean:4:2: error: text` (Lean). Lines that follow
/// a message belong to it until the next message or a line of Lake's own.
pub fn messages(log: &str) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    let mut open = false;
    for l in log.lines() {
        let t = l.trim_start();
        let lake = severity(t).map(|(s, rest)| (s, rest.trim_start()));
        let header = match lake {
            // Lake's own lines (`error: Lean exited with code 1`) end a message.
            Some((s, rest)) => located(rest).map(|(line, column, text)| (s, line, column, text)),
            None => located(t).and_then(|(line, column, rest)| {
                severity(rest.trim_start()).map(|(s, text)| (s, line, column, text))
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

/// The severity `s` starts with and the text after it: `error:`, or a named message such as
/// `error(lean.unknownIdentifier):`, which Lean 4.36 prints for errors that have a name.
fn severity(s: &str) -> Option<(Severity, &str)> {
    const SEVERITIES: [(&str, Severity); 3] = [
        ("error", Severity::Error),
        ("warning", Severity::Warning),
        ("info", Severity::Info),
    ];
    SEVERITIES.iter().find_map(|(p, sev)| {
        let rest = s.strip_prefix(p)?;
        if let Some(text) = rest.strip_prefix(':') {
            return Some((*sev, text));
        }
        let (name, text) = rest.strip_prefix('(')?.split_once("):")?;
        let named = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
        named.then_some((*sev, text))
    })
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
                parser: None,
            },
            CountedKernel {
                name: "kernel:nanoda".into(),
                family: "nanoda".into(),
                own: false,
                standard_axioms_only: false,
                parser: None,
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
            closure_sha256: None,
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
        // The verifier's graph holds the listed declarations with what they use; a test adds
        // the unlisted constants of the file with [`helper`].
        let graph = ModuleGraph {
            refs: declarations
                .iter()
                .map(|d| (d.name.clone(), d.uses.clone()))
                .collect(),
            cut: false,
        };
        Recorded {
            result: Built::Pass,
            graph: Some(graph),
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
            graph: None,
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

    /// [`evaluate_in_file`] as `eval` calls [`evaluate`].
    fn eval_in_file(
        req: &Requirements,
        expect: &[(String, String)],
        rec: &Recorded,
        plan: Option<&[(String, String)]>,
    ) -> Outcome {
        let names: Vec<String> = expect.iter().map(|(n, _)| n.clone()).collect();
        let reference: Vec<Decl> = expect.iter().map(|(n, t)| decl(n, t, 1)).collect();
        let plan: Option<Vec<Decl>> = plan.map(|p| p.iter().map(|(n, t)| decl(n, t, 1)).collect());
        evaluate_in_file(req, &names, &reference, rec, plan.as_deref())
    }

    /// The check in the browser has Lean's own kernel only. `evaluate_in_file` applies every rule
    /// but the kernel count, and `evaluate` adds the count, so the two differ only on a file that
    /// meets every other rule.
    #[test]
    fn the_kernel_count_is_the_only_rule_evaluate_adds() {
        let without_kernels = |mut rec: Recorded| {
            rec.kernels.clear();
            rec
        };
        let too_few = Outcome {
            code: "fault",
            detail: Some(
                "Too few of QED's kernels accepted this check. Send it again later.".into(),
            ),
        };
        let none = Requirements::default();
        let want = expect(&[("mine", "P")]);

        // A file that meets the task, with QED's kernels: solved either way.
        let good = passed(vec![decl("mine", "P", 5)]);
        assert_eq!(code(&eval_in_file(&none, &want, &good, None)), "solved");
        assert_eq!(code(&eval(&none, &want, &good, None)), "solved");
        // Without them, the file still meets the task, and QED's verdict is the kernel count's.
        let browser = without_kernels(good);
        assert_eq!(code(&eval_in_file(&none, &want, &browser, None)), "solved");
        assert_eq!(eval(&none, &want, &browser, None), too_few);
        // One kernel family alone is not enough either.
        let mut one = browser.clone();
        one.kernels = kernels().into_iter().filter(|k| k.own).collect();
        assert_eq!(eval(&none, &want, &one, None), too_few);

        // A rule of the file decides before the kernels, in both.
        type Case = (Requirements, Vec<(String, String)>, Recorded);
        let cases: Vec<Case> = vec![
            (
                none.clone(),
                want.clone(),
                passed(vec![axioms(decl("mine", "P", 5), &["sorryAx"])]),
            ),
            (
                none.clone(),
                want.clone(),
                passed(vec![axioms(decl("mine", "P", 5), &["Demo.big"])]),
            ),
            (
                none.clone(),
                want.clone(),
                passed(vec![decl("mine", "Q", 5)]),
            ),
            (none.clone(), want.clone(), passed(vec![])),
            (
                none.clone(),
                want.clone(),
                failed(vec![msg(Severity::Error, 6, "unsolved goals")], "  simp\n"),
            ),
            (
                Requirements {
                    min_theorems: 2,
                    ..Requirements::default()
                },
                vec![],
                passed(vec![decl("mine", "P", 5)]),
            ),
        ];
        for (req, want, rec) in &cases {
            for rec in [rec.clone(), without_kernels(rec.clone())] {
                let in_file = eval_in_file(req, want, &rec, None);
                assert_ne!(code(&in_file), "solved", "{rec:?}");
                assert_eq!(eval(req, want, &rec, None), in_file, "{rec:?}");
            }
        }

        // A task that asks for an error is solved by a failed build, which no kernel checked.
        let error = Requirements {
            error: Some("unknown identifier 'foo'".into()),
            max_declarations: Some(1),
            ..Requirements::default()
        };
        let rec = failed(
            vec![msg(Severity::Error, 5, "unknown identifier 'foo'")],
            "theorem t : foo := rfl\n",
        );
        assert!(rec.kernels.is_empty());
        assert_eq!(code(&eval_in_file(&error, &[], &rec, None)), "solved");
        assert_eq!(code(&eval(&error, &[], &rec, None)), "solved");
    }

    #[test]
    fn the_learners_lines_are_read_as_a_check_stores_them() {
        let file = "-- T, episode 1.1, task 1\n\ntheorem t : True := by\n  simp\n  done\n\nend\n";
        let lines = region_lines(4, Some(6));
        assert_eq!(lines, 4..6);
        assert_eq!(learner_text(file, &lines), "  simp\n  done\n");
        // A check from before the end was stored runs to the end of the file.
        assert_eq!(
            learner_text(file, &region_lines(4, None)),
            "  simp\n  done\n\nend\n"
        );
        assert_eq!(region_lines(-1, Some(3)), 1..3);
        assert_eq!(learner_text(file, &region_lines(9, Some(12))), "");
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
        // A proof that stops early: Lean names the `by` on the line before the region.
        let rec = failed(
            vec![msg(Severity::Error, 4, "unsolved goals\nn : Nat\n⊢ n = n")],
            "x",
        );
        let o = eval(&Requirements::default(), &[], &rec, None);
        assert_eq!(
            o.detail.as_deref(),
            Some("The line before your code: unsolved goals\nn : Nat\n⊢ n = n")
        );
        // Any other message on that line is about the course's statement, not the learner's.
        let rec = failed(
            vec![msg(Severity::Error, 4, "type mismatch\n  h\nhas type")],
            "x",
        );
        let o = eval(&Requirements::default(), &[], &rec, None);
        assert_eq!(
            o.detail.as_deref(),
            Some("Line 4, column 3, of the file: type mismatch\n  h\nhas type")
        );
        // Code left open breaks the first line after the region; other messages there do not.
        let rec = failed(
            vec![msg(
                Severity::Error,
                9,
                "unexpected token 'theorem'; expected ')'",
            )],
            "x",
        );
        let o = eval(&Requirements::default(), &[], &rec, None);
        assert_eq!(
            o.detail.as_deref(),
            Some("The line after your code: unexpected token 'theorem'; expected ')'")
        );
        let rec = failed(vec![msg(Severity::Error, 9, "type mismatch")], "x");
        let o = eval(&Requirements::default(), &[], &rec, None);
        assert_eq!(
            o.detail.as_deref(),
            Some("Line 9, column 3, of the file: type mismatch")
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
    // lists. The graph of the file's constants holds it, so QED follows it.
    #[test]
    fn a_helper_qed_does_not_list_is_followed() {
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
            let mine = || uses(decl("mine", "T", 9), &[hidden, "Nat.add"]);
            let rec = helper(passed(vec![mine()]), hidden, &["Nat.add_comm"]);
            let o = eval(&req, &[], &rec, None);
            assert_eq!(code(&o), "forbidden", "{hidden}");
            assert!(o.detail.unwrap().contains(hidden));
            let rec = helper(passed(vec![mine()]), hidden, &["Nat.mul"]);
            assert_eq!(code(&eval(&req, &[], &rec, None)), "solved", "{hidden}");
        }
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
        // The checked file names each example; the task fixes it as the video writes it.
        let req = Requirements {
            contains: vec!["example : 7 * 8 = 56 := by".into()],
            ..Requirements::default()
        };
        rec.region = "theorem qed_example_1 : 7 * 8 = 56 := by\n  decide\n".into();
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");
        rec.region = "theorem qed_example_1x : 7 * 8 = 56 := by\n  decide\n".into();
        assert_eq!(code(&eval(&req, &[], &rec, None)), "changed");
        rec.region = "theorem qed_example_2 : 7 * 8 = 57 := by\n  decide\n".into();
        assert_eq!(code(&eval(&req, &[], &rec, None)), "changed");
        // A line in a block comment or a string is not code.
        rec.region =
            "/-\ntheorem qed_example_1 : 7 * 8 = 56 := by\n-/\ntheorem t1 : True := trivial\n"
                .into();
        assert_eq!(code(&eval(&req, &[], &rec, None)), "changed");
        rec.region = "def s := \"\nexample : 7 * 8 = 56 := by\n\"\n".into();
        assert_eq!(code(&eval(&req, &[], &rec, None)), "changed");
        rec.region = "theorem qed_example_1 : 7 * 8 = 56 := by -- the first\n  decide\n".into();
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");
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
        // A plan leaves proofs open, never definitions.
        let rec = passed(vec![
            kind(axioms(decl("double", "D", 3), &["sorryAx"]), "def"),
            axioms(decl("b", "B", 6), &["sorryAx"]),
        ]);
        let o = eval(&plan, &[], &rec, None);
        assert_eq!(code(&o), "sorry");
        assert_eq!(
            o.detail.as_deref(),
            Some("Plans may leave proofs as sorry, not definitions: double.")
        );
        let rec = passed(vec![
            kind(decl("double", "D", 3), "def"),
            axioms(decl("b", "B", 6), &["sorryAx"]),
        ]);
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
        spec.closure_sha256 = Some("c:hard".into());
        spec.statement_sha256 = "s:spec".into();
        let mut t = uses(decl("t", "T", 10), &["spec"]);
        t.statement_sha256 = "s:t with hard spec".into();
        vec![spec, t]
    }

    fn spec_learner(value: &str, statement: &str) -> Vec<Decl> {
        let mut r = spec_reference();
        r[0].value_sha256 = Some(value.into());
        r[0].closure_sha256 = Some(format!("c:{value}"));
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

    /// `rec` with a constant of the file the verifier does not list, and what it refers to.
    fn helper(mut rec: Recorded, name: &str, refs: &[&str]) -> Recorded {
        if let Some(g) = rec.graph.as_mut() {
            g.refs
                .insert(name.into(), refs.iter().map(|r| r.to_string()).collect());
        }
        rec
    }

    // A4: a declaration the learner names like one of Lean's own is not listed. What it uses
    // reaches the learner's theorem through the graph of the file's constants.
    #[test]
    fn a_helper_named_like_lean_s_own_cannot_carry_a_forbidden_constant() {
        let req = Requirements {
            forbid: vec!["Nat.add_comm".into()],
            ..Requirements::default()
        };
        // `instance (priority := low) Foo.mk : Inhabited (∀ a b : Nat, a + b = b + a) :=
        // ⟨Nat.add_comm⟩`, and `theorem t … := (Foo.mk).default a b`; or Mathlib's
        // `alias Foo.mk := Nat.add_comm`.
        let t = || uses(decl("t", "T", 7), &["Foo.mk", "Inhabited.default"]);
        let rec = helper(passed(vec![t()]), "Foo.mk", &["Inhabited", "Nat.add_comm"]);
        let o = eval(&req, &[], &rec, None);
        assert_eq!(code(&o), "forbidden");
        assert_eq!(
            o.detail.as_deref(),
            Some(
                "t uses Nat.add_comm through Foo.mk. The task asks you to do without Nat.add_comm."
            )
        );
        // Used directly, it is named so.
        let rec = passed(vec![uses(decl("t", "T", 7), &["Nat.add_comm"])]);
        assert_eq!(
            eval(&req, &[], &rec, None).detail.as_deref(),
            Some("t uses Nat.add_comm. The task asks you to do without it.")
        );
        // Without it, the same names are fine, and so is a constant named like Lean's own.
        let rec = helper(
            passed(vec![uses(
                decl("t", "T", 7),
                &["Foo.mk", "Prod.mk", "Nat.rec"],
            )]),
            "Foo.mk",
            &["Nat.add"],
        );
        assert_eq!(code(&eval(&req, &[], &rec, None)), "solved");
    }

    // Without a graph of the file's constants, or with one the verifier cut, QED cannot follow
    // what the file uses, and fails closed.
    #[test]
    fn a_file_qed_cannot_follow_is_a_fault() {
        let unfollowed = Some(
            "QED could not follow every helper in this file. Send it again; if it happens again, \
             the course has a fault.",
        );
        let forbid = Requirements {
            forbid: vec!["Nat.add_comm".into()],
            ..Requirements::default()
        };
        let t = hex_of(3);
        let same = iff_type_sha256("qed_statement", &t).unwrap();
        let equivalent = || {
            passed(vec![
                uses(decl("mine", &t, 5), &["Nat.add"]),
                decl("qed_same", &same, 12),
            ])
        };
        for (req, rec) in [
            (&forbid, passed(vec![decl("t", "T", 7)])),
            (&equivalence(), equivalent()),
        ] {
            assert_eq!(code(&eval(req, &[], &rec, None)), "solved");
            let mut none = rec.clone();
            none.graph = None;
            let mut cut = rec.clone();
            cut.graph = Some(ModuleGraph {
                refs: BTreeMap::new(),
                cut: true,
            });
            // A listed declaration the graph does not hold.
            let mut partial = rec.clone();
            if let Some(g) = partial.graph.as_mut() {
                g.refs.clear();
            }
            for r in [none, cut, partial] {
                let o = eval(req, &[], &r, None);
                assert_eq!((code(&o), o.detail.as_deref()), ("fault", unfollowed));
            }
        }
    }

    // A3 through a helper named like Lean's own: `instance (priority := low) Foo.mk : Inhabited
    // Prop := ⟨qed_statement⟩` and `theorem mine : (Foo.mk).default := …`.
    #[test]
    fn a_statement_through_an_unlisted_helper_is_not_equivalent() {
        let req = equivalence();
        let t = hex_of(3);
        let same = iff_type_sha256("qed_statement", &t).unwrap();
        let rec = |inside: &str| {
            helper(
                passed(vec![
                    uses(decl("mine", &t, 5), &["Foo.mk", "Inhabited.default"]),
                    uses(
                        decl("qed_same", &same, 12),
                        &["Iff", "mine", "qed_statement"],
                    ),
                    kind(decl("qed_statement", "Prop", 2), "def"),
                ]),
                "Foo.mk",
                &["Inhabited", inside],
            )
        };
        let o = eval(&req, &[], &rec("qed_statement"), None);
        assert_eq!(code(&o), "not_equivalent");
        assert!(o.detail.unwrap().contains("qed_statement"));
        // The learner's own statement, through the same helper, is.
        assert_eq!(code(&eval(&req, &[], &rec("Nat.add"), None)), "solved");
    }

    fn kind(mut d: Decl, k: &str) -> Decl {
        d.kind = k.into();
        d
    }

    fn closure(mut d: Decl, c: &str) -> Decl {
        d.closure_sha256 = Some(c.into());
        d
    }

    /// The task: `inductive Color | red | green` and `def next` in the starter, `next` varies,
    /// and after it `theorem next_next : ∀ c : Color, next (next c) = c`. The closure hash of
    /// `Color` and of each constructor covers every constructor, in order.
    fn color(constructors: &str) -> Vec<Decl> {
        let mut out = vec![
            uses(decl("next_next", "NN", 9), &["Color", "next", "Eq"]),
            closure(
                kind(decl("Color", "Type", 5), "inductive"),
                &format!("c:Color {constructors}"),
            ),
            closure(
                uses(kind(decl("next", "Color → Color", 6), "def"), &["Color"]),
                "c:next",
            ),
        ];
        for c in constructors.split(' ') {
            out.push(closure(
                kind(decl(&format!("Color.{c}"), "Color", 5), "constructor"),
                &format!("c:Color {constructors}"),
            ));
        }
        out
    }

    // A1 through `varies`: an inductive type is compared by its closure hash, which covers its
    // constructors.
    #[test]
    fn an_inductive_type_with_other_constructors_is_changed() {
        let names = vec!["next_next".to_string()];
        let reference = color("red green");
        let req = Requirements {
            varies: vec!["next".into()],
            ..Requirements::default()
        };
        let honest = passed(color("red green"));
        assert_eq!(
            code(&evaluate(&req, &names, &reference, &honest, None)),
            "solved"
        );
        for other in ["red", "green red"] {
            let o = evaluate(&req, &names, &reference, &passed(color(other)), None);
            assert_eq!(code(&o), "changed", "{other}");
            assert!(o.detail.unwrap().contains("Color"));
        }
    }

    // A fixed `def f` by well-founded recursion has the value `f._unary ⟨a, b⟩`. A region that
    // declares its own `f._unary` and `f` first, then `namespace X`, keeps `f`'s type and value
    // hash; its closure hash follows `f._unary` and differs.
    #[test]
    fn a_fixed_definition_over_another_unlisted_helper_is_changed() {
        let names = vec!["t".to_string(), "f".to_string()];
        let f = |c: &str| {
            let mut d = closure(
                uses(kind(decl("f", "Nat → Nat → Nat", 3), "def"), &["f._unary"]),
                c,
            );
            d.value_sha256 = Some("f._unary ⟨a, b⟩".into());
            d
        };
        let t = || uses(decl("t", "T", 9), &["f"]);
        let reference = vec![t(), f("c:f over the course's f._unary")];
        for varies in [vec![], vec!["other".to_string()]] {
            let req = Requirements {
                varies,
                ..Requirements::default()
            };
            let honest = passed(vec![t(), f("c:f over the course's f._unary")]);
            assert_eq!(
                code(&evaluate(&req, &names, &reference, &honest, None)),
                "solved"
            );
            let own = passed(vec![t(), f("c:f over the region's f._unary")]);
            assert_eq!(
                code(&evaluate(&req, &names, &reference, &own, None)),
                "changed"
            );
            // A reached definition is compared the same way.
            let req = Requirements {
                varies: vec!["other".into()],
                ..Requirements::default()
            };
            let names = vec!["t".to_string()];
            assert_eq!(
                code(&evaluate(&req, &names, &reference, &own, None)),
                "changed"
            );
        }
        // Without a closure hash on either side QED cannot compare, and fails closed.
        let mut bare = f("");
        bare.closure_sha256 = None;
        let o = evaluate(
            &Requirements::default(),
            &names,
            &reference,
            &passed(vec![t(), bare]),
            None,
        );
        assert_eq!(code(&o), "fault");
    }

    // An expected definition is compared with its closure, whether or not something varies.
    #[test]
    fn an_expected_definition_with_another_value_is_changed() {
        let names = vec!["double".to_string()];
        let def = |value: &str| closure(kind(decl("double", "Nat → Nat", 5), "def"), value);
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

    // Tasks that read the build log also refuse code Lean runs or links in place of what the
    // kernel checks. Tasks that do not read it take these words.
    #[test]
    fn a_task_that_reads_the_log_refuses_native_code() {
        let clean = Requirements {
            clean: true,
            ..Requirements::default()
        };
        let error = Requirements {
            error: Some("unknown identifier 'foo'".into()),
            max_declarations: Some(1),
            ..Requirements::default()
        };
        let forbid = Requirements {
            forbid: vec!["Nat.mul".into()],
            ..Requirements::default()
        };
        for (text, token) in [
            (
                "theorem mine : 2 + 2 = 4 := by native_decide\n",
                "native_decide",
            ),
            (
                "@[implemented_by fast] def slow : Nat := 1\n",
                "implemented_by",
            ),
            (
                "@[extern \"lean_nat_add\"] def add' : Nat → Nat → Nat := Nat.add\n",
                "extern",
            ),
            ("unsafe def u : Nat := 1\n", "unsafe"),
        ] {
            for req in [&clean, &error] {
                let mut rec = passed(vec![decl("mine", "T", 5)]);
                if req.error.is_some() {
                    rec.result = Built::Fail;
                }
                rec.region = text.into();
                let o = eval(req, &[], &rec, None);
                assert_eq!(code(&o), "forbidden", "{text}");
                assert!(o.detail.unwrap().contains(token), "{text}");
            }
            let mut rec = passed(vec![decl("mine", "T", 5)]);
            rec.region = text.into();
            assert_eq!(code(&eval(&forbid, &[], &rec, None)), "solved", "{text}");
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
    fn named_errors_of_lean_4_36_are_read() {
        // The first three lines are captured from `lean Main.lean` of leanprover/lean4:v4.36.0
        // in the verifier image. The last two are constructed: a named error in Lake's form
        // (Lake 4.36 drops the name), and a severity whose name is not a Lean name.
        let log = "Main.lean:3:2: error: omega could not prove the goal:\n\
                   Main.lean:4:28: error(lean.unknownIdentifier): Unknown identifier `foo`\n\
                   Main.lean:5:17: error(lean.unknownIdentifier): Unknown constant `Nat.foo`\n\
                   error(lean.unknownIdentifier): Main.lean:7:8: Unknown identifier `nonexist`\n\
                   error(no name): Main.lean:8:0: not a header";
        let got: Vec<(Severity, u32, String)> = messages(log)
            .into_iter()
            .map(|m| (m.severity, m.line, m.text))
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    Severity::Error,
                    3,
                    "omega could not prove the goal:".to_string()
                ),
                (Severity::Error, 4, "Unknown identifier `foo`".to_string()),
                (Severity::Error, 5, "Unknown constant `Nat.foo`".to_string()),
                (
                    Severity::Error,
                    7,
                    "Unknown identifier `nonexist`\nerror(no name): Main.lean:8:0: not a header"
                        .to_string()
                ),
            ]
        );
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
