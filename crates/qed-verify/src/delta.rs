//! The reader's delta mode (ADR 0056, Work 3; docs/export-format.md, "The reading"): what QED
//! makes of a submitted delta export before any kernel sees it.
//!
//! [`read`] takes the client's bytes within decision 1's limits, resolves every constant they
//! name outside the submission (the library image through the name table, or an imported registry
//! entry through [`Registry`]), refuses what decision 2 and 4 refuse, writes the canonical export
//! the kernels read, prints each declaration's statement with binder kinds QED trusts, and checks
//! a pair's statement against its target (decision 3). It runs no code from the export, and every
//! walk over it is iterative. In production it runs in the analysis child
//! (`pipeline/analyze.rs`), which limits its own memory and CPU.
//!
//! A refusal is no verdict: the request ends with a code, a message and the constant it is about.
//! A pin that does not hold is a verdict, which the run records.

use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::canonical::{self, Unit};
use crate::export::{
    DeltaLimits, Export, ExportError, ExternFacts, Kind, Limits, NATIVE_CONSTANTS, NamePart, hx,
};
use crate::name_table::{Decl, Resolution, Table, resolve};
use crate::pretty;

pub mod sealed;

/// The answer's schema.
pub const SCHEMA: &str = "qed.delta-reading/v1";

/// Decision 1's limits on the export (chosen in ADR 0056; Work 1's measurement sets them again).
pub const MAX_EXPORT_BYTES: u64 = 16 << 20;
pub const MAX_LINE_BYTES: usize = 1 << 20;
pub const MAX_DECLARATIONS: u64 = 20_000;
pub const MAX_IMPORTS: usize = 256;
pub const MAX_REGISTRY_MODULES: usize = 256;
/// The deepest expression the reader takes, chosen here: the printer stops at depth 400, and the
/// reader's own walks are iterative, so this bounds only how much work one expression makes.
pub const MAX_DEPTH: u64 = 10_000;
/// The longest name, chosen as the registry's longest declaration name (#350).
pub const MAX_NAME_BYTES: usize = 4096;
/// The most expression nodes the walks for each declaration's references visit in all, chosen
/// here ([`DeltaLimits::max_walk`]). CI reads a made-up export at every limit at once and reports
/// how long it took (docs/export-format.md, "The reading").
pub const MAX_WALK: u64 = 4_000_000;
/// The most bytes the run's entries take, each written as a canonical export of its own, chosen
/// here: four times the export's cap, for the expressions entries share in the export and each
/// writes again.
pub const MAX_ENTRY_BYTES: u64 = 4 * MAX_EXPORT_BYTES;
/// The most bytes the printed statements of one reading take in all, chosen here: each is cut at
/// 16,384 characters, and an export can give many declarations one long statement.
pub const MAX_STATEMENT_BYTES: u64 = 8 << 20;
/// The reader's CPU in the analysis child (ADR 0056, decision 1).
pub const CPU_SECONDS: u64 = 5;
/// The address space of the child that reads a delta export, apart from a pair analysis's.
pub const CHILD_MEMORY_BYTES: u64 = 512 << 20;
/// Readings at once in one worker, apart from pair analyses.
pub const CHILD_AT_ONCE: usize = 2;

/// The axioms a new declaration's closure may rest on (decision 4).
pub const ALLOWED_AXIOMS: [&str; 3] = ["propext", "Classical.choice", "Quot.sound"];
/// The axioms `native_decide` rests on before v4.36.
const NATIVE_AXIOMS: [&str; 2] = ["Lean.ofReduceBool", "Lean.ofReduceNat"];

/// An entry of a registry module, as the reader needs it (ADR 0056, decision 6). The registry's
/// own record (`qed.entry/v1`) has more; these are the fields the reader resolves, compares and
/// prints with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub name: String,
    /// As [`Kind::as_str`] spells it.
    pub kind: String,
    pub level_params: Vec<String>,
    pub type_sha256: String,
    pub closure_sha256: String,
    pub statement_sha256: String,
    /// A theorem's value hash, for the copy rule.
    #[serde(default)]
    pub value_sha256: Option<String>,
    /// The binder kinds of the type's leading `∀`s, as the name table gives them.
    pub binders: String,
    pub axioms: Vec<String>,
    pub entry_sha256: String,
    /// Marked as a copy of a library theorem of its name.
    #[serde(default)]
    pub copy: bool,
    /// A statement entry: a target only, never a dependency (decision 3).
    #[serde(default)]
    pub statement: bool,
    /// Why the entry does not count in the environment the submission is checked in; `None` when
    /// it counts.
    #[serde(default)]
    pub not_counted: Option<String>,
}

impl RegistryEntry {
    /// Recover a theorem or named proposition in the bounded analysis child. The caller must
    /// first resolve the owner-scoped, sealed module and use its authenticated entry key.
    /// Counting and kernel replay are separate. A statement is never a proof dependency.
    pub fn from_target(
        entry: &qed_core::registry_entries::Entry,
        sealed_key: &str,
        request: &DeltaRequest,
        not_counted: Option<String>,
    ) -> Result<Self, String> {
        Self::from_stored(entry, sealed_key, request, not_counted, false)
    }

    fn from_stored(
        entry: &qed_core::registry_entries::Entry,
        sealed_key: &str,
        request: &DeltaRequest,
        not_counted: Option<String>,
        dependency: bool,
    ) -> Result<Self, String> {
        if entry.environment != request.environment
            || entry.form != canonical::FORM
            || !matches!(
                entry.kind,
                qed_core::registry_entries::EntryKind::Theorem
                    | qed_core::registry_entries::EntryKind::Definition
            )
            || entry.copy
            || entry.lines.len() as u64 > MAX_EXPORT_BYTES
            || entry.problem(&Default::default()).is_some()
            || entry.key() != sealed_key
        {
            return Err("invalid or substituted registry target".into());
        }
        let [c] = entry.constants.as_slice() else {
            return Err("expected one target constant".into());
        };
        let (binders, statement_sha256, kind) =
            Export::registry_target(entry, &request.lean_version, &request.lean_githash)?;
        // The wire field is a string in v1. A non-proposition helper has
        // no statement hash. Reject it as a target here and again at pinning.
        let statement_sha256 = match statement_sha256 {
            Some(h) => h,
            None if dependency && request.target.as_ref().is_none_or(|t| t.name != c.name) => {
                String::new()
            }
            None => return Err("only a theorem or named proposition can be a target".into()),
        };
        Ok(Self {
            name: c.name.clone(),
            kind: kind.as_str().into(),
            level_params: entry.levels.clone(),
            type_sha256: c.type_sha256.clone(),
            closure_sha256: entry.closure_sha256.clone(),
            statement_sha256,
            value_sha256: c.value_sha256.clone(),
            binders,
            axioms: entry.axioms.clone(),
            entry_sha256: sealed_key.into(),
            copy: false,
            statement: entry.statement,
            not_counted,
        })
    }
}

/// A registry module: a run's entries under one Lean module name (`qed.registry-module/v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryModule {
    /// Its hash, by which submissions import it.
    pub hash: String,
    /// The Lean module name it is recorded under.
    pub module: String,
    /// Library modules it imports, by name.
    pub library_imports: Vec<String>,
    /// Registry modules it imports, by hash.
    pub registry_imports: Vec<String>,
    pub entries: Vec<RegistryEntry>,
    /// The bytes of its canonical lines and its declarations, as it records them.
    pub bytes: u64,
    pub declarations: u64,
}

/// Where the reader finds registry modules. The registry (ADR 0056, decision 6) implements it over
/// its store; a module the submitter may not see is one it does not return.
pub trait Registry {
    fn module(&self, hash: &str) -> Option<RegistryModule>;
}

/// Registry modules held in memory: what the analysis child gets in its request, and what tests
/// use.
#[derive(Debug, Clone, Default)]
pub struct InMemoryRegistry {
    modules: HashMap<String, RegistryModule>,
}

impl InMemoryRegistry {
    pub fn new(modules: impl IntoIterator<Item = RegistryModule>) -> InMemoryRegistry {
        InMemoryRegistry {
            modules: modules.into_iter().map(|m| (m.hash.clone(), m)).collect(),
        }
    }
}

impl Registry for InMemoryRegistry {
    fn module(&self, hash: &str) -> Option<RegistryModule> {
        self.modules.get(hash).cloned()
    }
}

/// A pair's target (decision 3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// A constant of the library image, or a statement entry of an imported registry module.
    pub name: String,
    /// The solution's expected names; the first the submission declares must state the target.
    pub expected: Vec<String>,
    /// Whether the solution must state `Not` of the target.
    #[serde(default)]
    pub disproof: bool,
    /// Statement pairs without a requested polarity may also prove the negation (ADR 0056,
    /// decision 3). An explicit `disproof` still requires the negation.
    #[serde(default)]
    pub allow_disproof: bool,
}

/// What the reader is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaRequest {
    /// The submitted delta export.
    pub export: PathBuf,
    /// The library name table of the environment's image.
    pub table: PathBuf,
    /// The table's SHA-256, as the image's record gives it. The caller checks the file against it
    /// before the reading ([`crate::name_table::check_sha256`]; `Analyzer::delta` does), and the
    /// reading reports it.
    pub name_table_sha256: String,
    /// The image's digest and the environment, which the table's header must name.
    pub image: String,
    pub environment: String,
    /// The environment's Lean version and githash, which the export must name.
    pub lean_version: String,
    pub lean_githash: String,
    /// The header imports that are registry modules: Lean module name to registry module hash.
    #[serde(default)]
    pub registry_imports: BTreeMap<String, String>,
    /// Every registry module of the submission's closure, for a reader that runs apart from the
    /// registry (the analysis child).
    #[serde(default)]
    pub registry: Vec<RegistryModule>,
    /// Private, owner-resolved inputs for the bounded child only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_registry: Option<sealed::File>,
    /// The submission's theorems that are statement entries (decision 3).
    #[serde(default)]
    pub statements: Vec<String>,
    #[serde(default)]
    pub target: Option<Target>,
    /// What the submission's namespace binds: each name to the `entry_sha256` of its entry. A new
    /// name it binds to another entry is refused, and so is a new name that prints as one of its
    /// names (ADR 0056, decision 2).
    #[serde(default)]
    pub namespace: BTreeMap<String, String>,
    /// Where to write the canonical export.
    #[serde(default)]
    pub canonical_out: Option<PathBuf>,
    /// Where to write the run's entries, one `qed.entry/v1` record a line ([`EntryRecord`]).
    #[serde(default)]
    pub entries_out: Option<PathBuf>,
}

/// A refusal at intake (docs/export-format.md, "The reading").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub constant: Option<String>,
    /// What the submitter can do ([`next_step`]).
    pub next_step: String,
}

fn refuse(code: &str, message: impl Into<String>) -> Refusal {
    Refusal {
        code: code.into(),
        message: message.into(),
        constant: None,
        next_step: next_step(code).into(),
    }
}

fn refuse_at(code: &str, constant: &str, message: impl Into<String>) -> Refusal {
    Refusal {
        code: code.into(),
        message: message.into(),
        constant: Some(constant.into()),
        next_step: next_step(code).into(),
    }
}

/// What a submitter refused with `code` can do next.
pub fn next_step(code: &str) -> &'static str {
    match code {
        "export_malformed" => {
            "Write the export again with qed-export --delta of the environment's Lean version."
        }
        "export_too_large" | "registry_closure_too_large" => {
            "Split the module into smaller modules, or send the Lean source instead."
        }
        "wrong_environment" => {
            "Export the module with the environment's Lean version, or check it in an environment of the version it was written with."
        }
        "unresolved_name" | "ambiguous_name" | "environment_mismatch" => {
            "Build the module against the environment's library and the registry modules it imports, then export it again."
        }
        "name_taken" | "display_name_taken" | "private_name" => {
            "Rename the declaration the refusal names."
        }
        "declaration_kind" | "unsafe_or_partial" => {
            "Remove the declaration the refusal names, or send the Lean source instead."
        }
        "axiom_not_allowed" | "native_decide" => {
            "Prove it without the axiom the refusal names: only propext, Classical.choice and Quot.sound are allowed."
        }
        "entry_not_counted" => {
            "Import a registry module whose entries count in this environment, or wait for the entry's re-check."
        }
        "cyclic" => "Order the declarations so that none mentions one that comes after it.",
        _ => "Send the Lean source instead.",
    }
}

/// A declaration of the submission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declared {
    pub name: String,
    /// The name as a page prints it (`display_name` in `pretty.rs`).
    pub display: String,
    pub kind: String,
    pub level_params: Vec<String>,
    pub type_sha256: String,
    pub closure_sha256: String,
    pub statement_sha256: String,
    pub axioms: Vec<String>,
    /// The same as each library theorem of its name (decision 2).
    pub copy: bool,
    /// A copy the closure already holds: left out of the canonical export.
    pub left_out: bool,
    /// A statement entry (decision 3).
    pub statement_entry: bool,
    /// The type as QED prints it, with trusted binder kinds.
    pub statement: String,
    /// Its entry, by index in [`Reading::entries`]; `None` for a copy left out.
    #[serde(default)]
    pub entry: Option<u32>,
}

/// A run's entry: one declaration of the canonical export, or an inductive block, as its own
/// canonical unit (ADR 0056, decision 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntrySummary {
    /// The `qed.entry/v1` key the registry stores it under ([`EntryRecord::key`]).
    pub entry_sha256: String,
    /// Its names, the main one first, in the order of its lines.
    pub names: Vec<String>,
    /// Its unit: a canonical export of it alone, meta line first.
    pub lines_sha256: String,
    pub lines_bytes: u64,
}

/// A constant of an entry, as the registry keys it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryConstant {
    pub name: String,
    /// `definition`, `theorem`, `opaque`, `inductive`, `constructor` or `recursor`.
    pub kind: String,
    pub type_sha256: String,
    pub value_sha256: Option<String>,
    pub statement_sha256: Option<String>,
}

/// A library constant an entry mentions, as the reader resolved it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EntryLibraryRef {
    pub module: String,
    pub name: String,
    pub closure_sha256: String,
}

/// A line of [`DeltaRequest::entries_out`]: an entry with everything its key holds, in the fields
/// of the registry's `Entry` (#350).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryRecord {
    pub environment: String,
    /// `definition`, `theorem`, `opaque` or `inductive`.
    pub kind: String,
    pub levels: Vec<String>,
    pub constants: Vec<EntryConstant>,
    pub form: String,
    pub lines: String,
    pub library: Vec<EntryLibraryRef>,
    /// The keys of the entries it mentions: imported ones, and earlier ones of this run.
    pub entries: Vec<String>,
    pub closure_sha256: String,
    pub axioms: Vec<String>,
    pub statement: bool,
    pub copy: bool,
}

impl EntryRecord {
    /// `entry_sha256`: the SHA-256 of the canonical JSON of `qed.entry/v1`, as the registry
    /// computes it (`registry_entries::Entry::key` of #350).
    pub fn key(&self) -> String {
        let mut library = self.library.clone();
        library.sort_by(|a, b| a.name.cmp(&b.name).then(a.module.cmp(&b.module)));
        let entries: std::collections::BTreeSet<&String> = self.entries.iter().collect();
        let axioms: std::collections::BTreeSet<&String> = self.axioms.iter().collect();
        let value = serde_json::json!({
            "schema": "qed.entry/v1",
            "environment": self.environment,
            "kind": self.kind,
            "levels": self.levels,
            "constants": self.constants.iter().map(|c| serde_json::json!({
                "name": c.name,
                "kind": c.kind,
                "type_sha256": c.type_sha256,
                "value_sha256": c.value_sha256,
                "statement_sha256": c.statement_sha256,
            })).collect::<Vec<_>>(),
            "form": self.form,
            "lines_sha256": sha256_hex(self.lines.as_bytes()),
            "closure_sha256": self.closure_sha256,
            "axioms": axioms,
            "statement": self.statement,
            "copy": self.copy,
            "library": library.iter().map(|r| serde_json::json!({
                "module": r.module,
                "name": r.name,
                "closure_sha256": r.closure_sha256,
            })).collect::<Vec<_>>(),
            "entries": entries,
        });
        qed_core::canonical::sha256_of(&value).unwrap_or_default()
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

/// Whether the solution states the target (decision 3). A pin that does not hold fails the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    pub target: String,
    pub disproof: bool,
    /// The expected name the submission declares, if any.
    pub declaration: Option<String>,
    pub holds: bool,
    pub reason: String,
}

/// The canonical export the reader wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalRef {
    pub form: String,
    pub sha256: String,
    pub bytes: u64,
    pub lines: u64,
    pub declarations: u64,
}

/// What the reader read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    pub schema: String,
    pub module: String,
    /// The name table it read, as the request gave it.
    pub name_table_sha256: String,
    /// All direct imports in header order, preserving interleaved registry and library names.
    pub direct_imports: Vec<String>,
    /// The header's imports that are library modules, and the registry modules of the closure.
    pub library_imports: Vec<String>,
    pub registry_modules: Vec<String>,
    pub export_sha256: String,
    pub export_bytes: u64,
    pub canonical: CanonicalRef,
    /// The submission's declarations in the canonical export's order, then the copies left out.
    pub declarations: Vec<Declared>,
    /// The run's entries, in the canonical export's order.
    pub entries: Vec<EntrySummary>,
    #[serde(default)]
    pub pin: Option<Pin>,
    /// The library constant's `closure_sha256` or the statement entry's `entry_sha256` the
    /// target resolved to.
    #[serde(default)]
    pub target_sha256: Option<String>,
    /// The deepest expression of the export.
    pub max_depth: u64,
    /// The expression nodes the walks for references visited ([`MAX_WALK`]).
    pub walked: u64,
    /// The bytes of the printed statements ([`MAX_STATEMENT_BYTES`]).
    pub statement_bytes: u64,
    /// The bytes of the entries' units ([`MAX_ENTRY_BYTES`]).
    pub entry_bytes: u64,
    /// The `_unsafe_rec` definitions Lean added for its compiler, left out of the canonical
    /// export.
    #[serde(default)]
    pub left_out_unsafe: Vec<String>,
}

/// The reader's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Read(Box<Reading>),
    Refused(Refusal),
    /// Something on QED's side, not the submission's: a missing table, a table of another image.
    Fault {
        message: String,
    },
}

/// Only the analysis child may decode stored canonical units.
pub(crate) fn read_child(req: &DeltaRequest) -> Outcome {
    let registry = match &req.sealed_registry {
        Some(file) => match sealed::resolve(req, file) {
            Ok(r) => r,
            Err(e) => {
                return Outcome::Fault {
                    message: format!("invalid sealed registry input: {e:#}"),
                };
            }
        },
        None => InMemoryRegistry::new(req.registry.clone()),
    };
    read(req, &registry)
}

/// Read the delta export `request` names, with registry modules from `registry`.
pub fn read(request: &DeltaRequest, registry: &dyn Registry) -> Outcome {
    match read_inner(request, registry) {
        Ok(r) => Outcome::Read(Box::new(r)),
        Err(Stop::Refused(r)) => Outcome::Refused(r),
        Err(Stop::Fault(message)) => Outcome::Fault { message },
    }
}

enum Stop {
    Refused(Refusal),
    Fault(String),
}

impl From<Refusal> for Stop {
    fn from(r: Refusal) -> Stop {
        Stop::Refused(r)
    }
}

/// What a constant outside the submission resolved to.
#[derive(Clone)]
enum Outside {
    Library(Decl),
    Entry(RegistryEntry),
}

impl Outside {
    fn type_sha256(&self) -> &str {
        match self {
            Outside::Library(d) => &d.ty,
            Outside::Entry(e) => &e.type_sha256,
        }
    }
    fn level_params(&self) -> &[String] {
        match self {
            Outside::Library(d) => &d.level_params,
            Outside::Entry(e) => &e.level_params,
        }
    }
    fn facts(&self) -> Result<ExternFacts, String> {
        match self {
            Outside::Library(d) => d.facts(),
            Outside::Entry(e) => Ok(ExternFacts {
                closure: unhex(&e.closure_sha256)?,
                axioms: e.axioms.clone(),
                // The reader refuses a declaration whose closure mentions them, so no entry's does.
                native: false,
            }),
        }
    }
    fn binders(&self) -> &str {
        match self {
            Outside::Library(d) => &d.binders,
            Outside::Entry(e) => &e.binders,
        }
    }
    fn kind(&self) -> &str {
        match self {
            Outside::Library(d) => &d.kind,
            Outside::Entry(e) => &e.kind,
        }
    }
}

fn unhex(s: &str) -> Result<[u8; 32], String> {
    hex::decode(s)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| format!("{s:?} is not a SHA-256"))
}

/// Whether a new theorem is the same as every library theorem of its name: the same universe
/// parameters, type hash and value hash (decision 2).
pub(crate) fn same_as_library(
    decls: &[Decl],
    lps: &[String],
    ty: &str,
    value: Option<&str>,
) -> bool {
    !decls.is_empty()
        && decls.iter().all(|d| {
            d.kind == Kind::Thm.as_str()
                && d.level_params == lps
                && d.ty == ty
                && d.value.as_deref().is_some_and(|v| Some(v) == value)
        })
}

/// Whether a new constant is the same as each of `decls`: the same kind, universe parameters, type
/// hash and value hash. Only constants with a value can be the same.
fn same_declaration(
    decls: &[Decl],
    kind: Kind,
    lps: &[String],
    ty: &str,
    value: Option<&str>,
) -> bool {
    value.is_some()
        && decls.iter().all(|d| {
            d.kind == kind.as_str()
                && d.level_params == lps
                && d.ty == ty
                && d.value.as_deref() == value
        })
}

/// The parts of name `n` of the export, outermost first.
fn parts_of(x: &Export, n: u32) -> Vec<NamePart> {
    let mut out = Vec::new();
    let mut at = n;
    while at != 0 {
        let (pre, part) = x.name_part(at).clone();
        out.push(part);
        at = pre;
    }
    out.reverse();
    out
}

/// The module part `M` of a private name `_private.M.N.rest`, spelled as QED spells names; `None`
/// for a name that is not private.
fn private_module(parts: &[NamePart]) -> Option<String> {
    if parts.first() != Some(&NamePart::Str("_private".into())) {
        return None;
    }
    let k = parts.iter().position(|p| matches!(p, NamePart::Num(_)))?;
    let mut s = String::new();
    for p in &parts[1..k] {
        let part = match p {
            NamePart::Str(x) => crate::export::escape_part(x),
            NamePart::Num(n) => n.to_string(),
            NamePart::Anonymous => return None,
        };
        s = crate::export::join_name(&s, &part);
    }
    Some(s)
}

fn read_inner(req: &DeltaRequest, registry: &dyn Registry) -> Result<Reading, Stop> {
    let table = Table::open(&req.table).map_err(Stop::Fault)?;
    if table.header.image != req.image || table.header.environment != req.environment {
        return Err(Stop::Fault(format!(
            "the name table is for {} ({}), the request for {} ({})",
            table.header.image, table.header.environment, req.image, req.environment
        )));
    }
    if table.header.lean.version != req.lean_version
        || table.header.lean.githash != req.lean_githash
    {
        return Err(Stop::Fault(
            "the name table and the mounted environment use different Lean builds".into(),
        ));
    }
    let file = std::fs::File::open(&req.export)
        .map_err(|e| Stop::Fault(format!("{}: {e}", req.export.display())))?;
    let limits = Limits {
        max_bytes: MAX_EXPORT_BYTES,
        max_line_bytes: MAX_LINE_BYTES,
    };
    let delta_limits = DeltaLimits {
        max_name_bytes: MAX_NAME_BYTES,
        max_walk: MAX_WALK,
    };
    let mut x = match Export::parse_delta(file, limits, delta_limits) {
        Ok(x) => x,
        Err(ExportError::NameTooLong { line, max }) => {
            return Err(refuse(
                "export_too_large",
                format!("line {line} spells a name longer than {max} bytes"),
            )
            .into());
        }
        Err(ExportError::Walk(n)) => {
            return Err(refuse(
                "export_too_large",
                format!(
                    "finding what each declaration mentions visits more than {n} expressions: the declarations share too much"
                ),
            )
            .into());
        }
        Err(ExportError::TooLarge(_)) => {
            return Err(refuse(
                "export_too_large",
                format!("the export is larger than {} MiB", MAX_EXPORT_BYTES >> 20),
            )
            .into());
        }
        Err(ExportError::LineTooLong(l)) => {
            return Err(refuse(
                "export_too_large",
                format!("line {l} is longer than {} MiB", MAX_LINE_BYTES >> 20),
            )
            .into());
        }
        Err(ExportError::Io(e)) => return Err(Stop::Fault(format!("reading the export: {e}"))),
        Err(e) => return Err(refuse("export_malformed", e.to_string()).into()),
    };
    let Some(header) = x.meta.delta.clone() else {
        return Err(refuse("export_malformed", "the export is not a delta export").into());
    };
    if x.meta.lean_version != req.lean_version || x.meta.lean_githash != req.lean_githash {
        return Err(refuse(
            "wrong_environment",
            format!(
                "the export was written by Lean {} ({}); the environment has {} ({})",
                x.meta.lean_version, x.meta.lean_githash, req.lean_version, req.lean_githash
            ),
        )
        .into());
    }
    if header.imports.contains(&header.module) {
        return Err(refuse_at(
            "export_malformed",
            &header.module,
            format!("{} imports itself", header.module),
        )
        .into());
    }
    if table.module(&header.module).is_some() {
        return Err(refuse_at(
            "name_taken",
            &header.module,
            format!("the library image has a module {}", header.module),
        )
        .into());
    }
    if header.imports.len() > MAX_IMPORTS {
        return Err(refuse(
            "export_too_large",
            format!(
                "the module has {} imports, over {MAX_IMPORTS}",
                header.imports.len()
            ),
        )
        .into());
    }
    let own: Vec<usize> = (0..x.consts.len())
        .filter(|&i| x.consts[i].kind != Kind::Extern)
        .collect();
    if own.len() as u64 > MAX_DECLARATIONS {
        return Err(refuse(
            "export_too_large",
            format!(
                "the export declares {} constants, over {MAX_DECLARATIONS}",
                own.len()
            ),
        )
        .into());
    }
    let max_depth = x.max_depth();
    if max_depth > MAX_DEPTH {
        return Err(refuse(
            "export_too_large",
            format!("an expression is nested {max_depth} deep, over {MAX_DEPTH}"),
        )
        .into());
    }

    // The imports: library modules by name, registry modules through the request's map.
    let mut library_roots: Vec<u32> = Vec::new();
    let mut library_imports: Vec<String> = Vec::new();
    let mut registry_roots: Vec<String> = Vec::new();
    for i in &header.imports {
        if let Some(hash) = req.registry_imports.get(i) {
            if table.module(i).is_some() {
                return Err(refuse_at(
                    "ambiguous_name",
                    i,
                    format!("{i} names both a module of the library image and a registry module"),
                )
                .into());
            }
            registry_roots.push(hash.clone());
            let Some(m) = registry.module(hash) else {
                return Err(refuse_at(
                    "unresolved_name",
                    i,
                    format!("the module imports {i}, a registry module the submitter may not see or that does not exist"),
                )
                .into());
            };
            if m.module != *i {
                return Err(refuse_at(
                    "unresolved_name",
                    i,
                    format!(
                        "the module imports {i}, but registry module {hash} is recorded as {}",
                        m.module
                    ),
                )
                .into());
            }
        } else if let Some(k) = table.module(i) {
            library_roots.push(k);
            library_imports.push(i.clone());
        } else {
            return Err(refuse_at(
                "unresolved_name",
                i,
                format!("the module imports {i}, which is neither a module of the library image nor a registry module the request names"),
            )
            .into());
        }
    }
    // The registry closure, and the library modules it imports.
    let mut modules: Vec<RegistryModule> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut stack = registry_roots.clone();
    while let Some(h) = stack.pop() {
        if !seen.insert(h.clone()) {
            continue;
        }
        let Some(m) = registry.module(&h) else {
            return Err(refuse(
                "unresolved_name",
                format!("registry module {h} is not one the submitter may see"),
            )
            .into());
        };
        if table.module(&m.module).is_some() || m.module == header.module {
            return Err(refuse_at(
                "ambiguous_name",
                &m.module,
                format!(
                    "registry module {h} is recorded as {}, which names {}",
                    m.module,
                    if m.module == header.module {
                        "the submission's own module"
                    } else {
                        "a module of the library image"
                    }
                ),
            )
            .into());
        }
        for l in &m.library_imports {
            match table.module(l) {
                Some(k) => library_roots.push(k),
                None => {
                    return Err(refuse(
                        "environment_mismatch",
                        format!("registry module {} imports {l}, which this library image does not have", m.module),
                    )
                    .into());
                }
            }
        }
        stack.extend(m.registry_imports.iter().cloned());
        modules.push(m);
    }
    if modules.len() > MAX_REGISTRY_MODULES {
        return Err(refuse(
            "registry_closure_too_large",
            format!(
                "the closure has {} registry modules, over {MAX_REGISTRY_MODULES}",
                modules.len()
            ),
        )
        .into());
    }
    let closure = table.closure(&library_roots);

    // Entries of the closure, by name. Two modules may declare one name only as copies alike.
    let mut entries: HashMap<String, RegistryEntry> = HashMap::new();
    for m in &modules {
        for e in &m.entries {
            if let Some(why) = &e.not_counted {
                return Err(refuse_at(
                    "entry_not_counted",
                    &e.name,
                    format!(
                        "the entry {} of {} does not count in this environment: {why}",
                        e.name, m.module
                    ),
                )
                .into());
            }
            if let Some(prev) = entries.get(&e.name) {
                let alike = prev.copy
                    && e.copy
                    && prev.statement_sha256 == e.statement_sha256
                    && prev.value_sha256 == e.value_sha256;
                if !alike {
                    return Err(refuse_at(
                        "ambiguous_name",
                        &e.name,
                        format!("two registry modules of the closure declare {}", e.name),
                    )
                    .into());
                }
                continue;
            }
            let lib = table.lookup(&e.name).map_err(Stop::Fault)?;
            if let Some(line) = lib {
                let copy = e.copy
                    && same_as_library(
                        &line.decls,
                        &e.level_params,
                        &e.type_sha256,
                        e.value_sha256.as_deref(),
                    );
                if !copy {
                    return Err(refuse_at(
                        "name_taken",
                        &e.name,
                        format!(
                            "the library image declares {}, which an imported entry declares too",
                            e.name
                        ),
                    )
                    .into());
                }
            }
            entries.insert(e.name.clone(), e.clone());
        }
    }

    // Every extern line resolves to one declaration, with the type QED holds for it.
    let mut outside: HashMap<String, Outside> = HashMap::new();
    for i in x.externs().collect::<Vec<_>>() {
        let c = &x.consts[i];
        if NATIVE_CONSTANTS.contains(&c.name.as_str()) {
            return Err(refuse_at(
                "native_decide",
                &c.name,
                format!(
                    "the export mentions {}, which native_decide rests on",
                    c.name
                ),
            )
            .into());
        }
        let lib = table
            .lookup(&c.name)
            .map_err(Stop::Fault)?
            .map(|l| resolve(&l.decls, &closure));
        let found = match (entries.get(&c.name), lib) {
            (Some(e), None | Some(Resolution::None)) => Outside::Entry(e.clone()),
            (Some(e), Some(Resolution::One(d))) if e.copy => Outside::Library(d),
            (None, Some(Resolution::One(d))) => Outside::Library(d),
            (None, None | Some(Resolution::None)) => {
                return Err(refuse_at(
                    "unresolved_name",
                    &c.name,
                    format!("{} is neither in the library modules the submission reaches nor an entry it imports", c.name),
                )
                .into());
            }
            _ => {
                return Err(refuse_at(
                    "ambiguous_name",
                    &c.name,
                    format!("{} resolves to two different declarations", c.name),
                )
                .into());
            }
        };
        if found.level_params() != c.level_params.as_slice()
            || found.type_sha256() != hx(&x.type_hash(c))
        {
            return Err(refuse_at(
                "environment_mismatch",
                &c.name,
                format!(
                    "the export gives {} another type than QED holds for it",
                    c.name
                ),
            )
            .into());
        }
        if let Outside::Entry(e) = &found
            && e.statement
        {
            return Err(refuse_at(
                "axiom_not_allowed",
                &c.name,
                format!(
                    "{} is a statement entry, which is a target only and never a dependency",
                    c.name
                ),
            )
            .into());
        }
        outside.insert(c.name.clone(), found);
    }
    let mut facts: HashMap<String, ExternFacts> = HashMap::new();
    for (n, o) in &outside {
        facts.insert(n.clone(), o.facts().map_err(Stop::Fault)?);
    }
    x.settle_externs(|c| facts.get(&c.name).cloned())
        .map_err(Stop::Fault)?;

    // Lean adds `X._unsafe_rec`, an unchecked definition, for its compiler alone when it defines X
    // by recursion. No kernel needs it, and nothing safe may mention it, so it is left out of the
    // canonical export. The `_unsafe_rec` of a `partial def` X, where X is an opaque,
    // is refused as decision 4 has it, and so is one that a kept declaration mentions.
    let mut compiler_only: HashSet<usize> = HashSet::new();
    for &i in &own {
        let c = &x.consts[i];
        let Some(base) = c.name.strip_suffix("._unsafe_rec") else {
            continue;
        };
        // Lean 4.33 writes it with `partial` safety; earlier versions wrote `unsafe`.
        let unsafe_def =
            c.kind == Kind::Def && (c.is_unsafe || c.safety == "unsafe" || c.safety == "partial");
        let by_recursion = x
            .index_of(base)
            .is_some_and(|b| x.consts[b].kind == Kind::Def && !x.is_unchecked(b));
        if unsafe_def && by_recursion {
            compiler_only.insert(i);
        }
    }
    for &j in &own {
        if !compiler_only.contains(&j) {
            for r in x.refs(j).collect::<Vec<_>>() {
                compiler_only.remove(&r);
            }
        }
    }
    let left_out_unsafe: Vec<String> = own
        .iter()
        .filter(|i| compiler_only.contains(i))
        .map(|&i| x.consts[i].name.clone())
        .collect();
    let own: Vec<usize> = own
        .into_iter()
        .filter(|i| !compiler_only.contains(i))
        .collect();

    // The new names.
    let name_index: HashMap<&str, u32> = {
        let mut m = HashMap::new();
        for k in 0..x.names_count() as u32 {
            m.entry(x.name_str(k)).or_insert(k);
        }
        m
    };
    let own_names: HashSet<&str> = own.iter().map(|&i| x.consts[i].name.as_str()).collect();
    let statements: HashSet<&str> = req.statements.iter().map(String::as_str).collect();
    let entry_displays: HashSet<String> = entries.keys().map(|n| pretty::display_name(n)).collect();
    // Every module of the image: a realized private constant's mentions must each resolve to one
    // declaration across all of it.
    let everywhere = vec![true; table.modules.len()];
    let mut own_displays: HashMap<String, &str> = HashMap::new();
    let mut copies: HashMap<usize, bool> = HashMap::new();
    for &i in &own {
        let c = &x.consts[i];
        match c.kind {
            Kind::Axiom | Kind::Quot => {
                return Err(refuse_at(
                    "declaration_kind",
                    &c.name,
                    format!("{} is a new {}; only definitions, theorems, opaques and inductive types may be added", c.name, c.kind.as_str()),
                )
                .into());
            }
            _ => {}
        }
        if x.is_unchecked(i) || c.safety == "unsafe" {
            // For an `_unsafe_rec`, why it was not left out.
            let why = match c.name.strip_suffix("._unsafe_rec") {
                None => String::new(),
                Some(base) => match x.index_of(base) {
                    None => format!("; {base} is not in the export"),
                    Some(b) if x.consts[b].kind == Kind::Extern => {
                        format!("; {base} is declared outside this module")
                    }
                    Some(b) if x.consts[b].kind != Kind::Def => format!(
                        "; {base} is a {}, as a partial def is",
                        x.consts[b].kind.as_str()
                    ),
                    Some(b) if x.is_unchecked(b) => format!("; {base} is unsafe or partial too"),
                    Some(_) => match own.iter().find(|&&j| x.refs(j).any(|r| r == i)) {
                        Some(&j) => format!("; {} mentions it", x.consts[j].name),
                        None => format!("; it is a {} with {} safety", c.kind.as_str(), c.safety),
                    },
                },
            };
            return Err(refuse_at(
                "unsafe_or_partial",
                &c.name,
                format!(
                    "{} is unsafe or partial, and no kernel checks it{why}",
                    c.name
                ),
            )
            .into());
        }
        if let Some(a) = c.all.iter().find(|a| !own_names.contains(a.as_str())) {
            return Err(refuse_at(
                "export_malformed",
                &c.name,
                format!(
                    "{} lists {a} with it, which the export does not declare",
                    c.name
                ),
            )
            .into());
        }
        let parts = parts_of(&x, name_index[c.name.as_str()]);
        if let Some(m) = private_module(&parts)
            && m != header.module
        {
            return Err(refuse_at(
                "private_name",
                &c.name,
                format!("{} is private to {m}, not to {}", c.name, header.module),
            )
            .into());
        }
        let display = pretty::display_name(&c.name);
        if let Some(other) = own_displays.insert(display.clone(), &c.name) {
            return Err(refuse_at(
                "display_name_taken",
                &c.name,
                format!("{} and {other} would both print as {display}", c.name),
            )
            .into());
        }
        if entries.contains_key(&c.name) {
            return Err(refuse_at(
                "name_taken",
                &c.name,
                format!("an imported entry already declares {}", c.name),
            )
            .into());
        }
        let mut copy = false;
        if let Some(line) = table.lookup(&c.name).map_err(Stop::Fault)? {
            let ty = hx(&x.type_hash(c));
            let value = x.value_hash(c).map(|v| hx(&v));
            if c.kind != Kind::Thm
                || !same_as_library(&line.decls, &c.level_params, &ty, value.as_deref())
            {
                return Err(refuse_at(
                    "name_taken",
                    &c.name,
                    format!("the library image already declares {}", c.name),
                )
                .into());
            }
            copy = true;
            let left_out = matches!(resolve(&line.decls, &closure), Resolution::One(_));
            copies.insert(i, left_out);
        }
        if !copy {
            // The library constants it would print as: a public one of that name, and private
            // ones of any module that print so.
            let mut clashing: Vec<Decl> = Vec::new();
            if display != c.name
                && let Some(line) = table.lookup(&display).map_err(Stop::Fault)?
            {
                clashing.extend(line.decls);
            }
            for p in table
                .private_names_displayed_as(&display)
                .map_err(Stop::Fault)?
            {
                if let Some(line) = table.lookup(&p).map_err(Stop::Fault)? {
                    clashing.extend(line.decls);
                }
            }
            // Lean realizes some private constants again in each module that needs them (a
            // match splitter, an equation lemma), under that module's private prefix. Such a
            // constant prints as the library's and is the same declaration, so the page says
            // nothing false; any other clash is refused. The hashes name the constants it
            // mentions, so each of those must be a library constant that resolves to one
            // declaration across the whole image (owner accepted 19 Dec 2026).
            let realized = display != c.name
                && !clashing.is_empty()
                && same_declaration(
                    &clashing,
                    c.kind,
                    &c.level_params,
                    &hx(&x.type_hash(c)),
                    x.value_hash(c).map(|v| hx(&v)).as_deref(),
                )
                && mentions_resolve_once(&x, i, &outside, &table, &everywhere)?;
            let taken = (!clashing.is_empty() && !realized) || entry_displays.contains(&display);
            if taken {
                return Err(refuse_at(
                    "display_name_taken",
                    &c.name,
                    format!(
                        "{} would print as {display}, which names another constant",
                        c.name
                    ),
                )
                .into());
            }
        }
        if statements.contains(c.name.as_str()) && c.kind != Kind::Thm {
            return Err(refuse_at(
                "declaration_kind",
                &c.name,
                format!(
                    "{} is named as a statement entry but is a {}",
                    c.name,
                    c.kind.as_str()
                ),
            )
            .into());
        }
    }
    if let Some(s) = req
        .statements
        .iter()
        .find(|s| !own_names.contains(s.as_str()))
    {
        return Err(refuse_at(
            "export_malformed",
            s,
            format!(
                "the request names {s} as a statement entry, which the export does not declare"
            ),
        )
        .into());
    }

    // Axioms.
    for &i in &own {
        if copies.get(&i) == Some(&true) {
            continue;
        }
        let c = &x.consts[i];
        if x.native(i) {
            return Err(refuse_at(
                "native_decide",
                &c.name,
                format!(
                    "{} mentions Lean.reduceBool or Lean.reduceNat, itself or through a constant it mentions, which a kernel evaluates with compiled code",
                    c.name
                ),
            )
            .into());
        }
        let axioms = x.axioms(i);
        if let Some(a) = axioms.iter().find(|a| NATIVE_AXIOMS.contains(&a.as_str())) {
            return Err(refuse_at(
                "native_decide",
                &c.name,
                format!("{} rests on {a}, which native_decide adds", c.name),
            )
            .into());
        }
        let statement = statements.contains(c.name.as_str());
        if let Some(a) = axioms
            .iter()
            .find(|a| !ALLOWED_AXIOMS.contains(&a.as_str()) && !(statement && *a == "sorryAx"))
        {
            return Err(refuse_at(
                "axiom_not_allowed",
                &c.name,
                format!(
                    "{} rests on {a}; only propext, Classical.choice and Quot.sound are allowed",
                    c.name
                ),
            )
            .into());
        }
        // An open problem has its own placeholder. A transitive sorry
        // belongs to another declaration and cannot be used even here.
        if statement
            && (!x.proof_mentions_sorry(i)
                || x.refs(i).any(|j| {
                    x.consts[j].name != "sorryAx" && x.axioms(j).iter().any(|a| a == "sorryAx")
                }))
        {
            return Err(refuse_at(
                "axiom_not_allowed",
                &c.name,
                format!(
                    "{} must have its own sorryAx value and no dependency on another placeholder",
                    c.name
                ),
            )
            .into());
        }
        if statement && x.statement_rests_on_sorry(i) {
            return Err(refuse_at(
                "axiom_not_allowed",
                &c.name,
                format!("the statement of {} rests on sorryAx", c.name),
            )
            .into());
        }
    }

    // The order the kernels add the declarations in.
    let units = order(&x, &own, &copies)?;
    // Both independent writers require a declaration in every input unit.
    // A header and externs alone, or only copies already in scope, cannot
    // constitute a check. Refuse before producing canonical or registry data.
    if units.is_empty() {
        return Err(refuse("export_malformed", "no declarations remain to check").into());
    }
    let canonical = canonical::write(&x, &units, &req.lean_version, &req.lean_githash);
    // What the kernels read must be what the reading lists: every declaration kept, by name,
    // kind and type, and nothing else.
    let fact = |i: usize| {
        (
            x.consts[i].name.as_str(),
            x.consts[i].kind,
            x.type_hash(&x.consts[i]),
        )
    };
    let mut listed: Vec<_> = own
        .iter()
        .copied()
        .filter(|i| copies.get(i) != Some(&true))
        .map(fact)
        .collect();
    let mut written: Vec<_> = canonical.written.iter().copied().map(fact).collect();
    listed.sort();
    written.sort();
    if listed != written {
        let missing = listed
            .iter()
            .find(|d| !written.contains(d))
            .or_else(|| written.iter().find(|d| !listed.contains(d)))
            .map_or("", |d| d.0);
        return Err(refuse_at(
            "export_malformed",
            missing,
            format!("the canonical export and the reading disagree on {missing}"),
        )
        .into());
    }
    if let Some(out) = &req.canonical_out {
        std::fs::write(out, &canonical.bytes)
            .map_err(|e| Stop::Fault(format!("writing {}: {e}", out.display())))?;
    }

    // The run's entries: each unit as a canonical export of its own, keyed as the registry keys it.
    let mut entries_file = match &req.entries_out {
        None => None,
        Some(p) => Some(std::io::BufWriter::new(
            std::fs::File::create(p)
                .map_err(|e| Stop::Fault(format!("writing {}: {e}", p.display())))?,
        )),
    };
    let mut summaries: Vec<EntrySummary> = Vec::with_capacity(units.len());
    let mut entry_of: HashMap<usize, u32> = HashMap::new();
    let mut unit_bytes: u64 = 0;
    for u in &units {
        let unit = canonical::write(
            &x,
            std::slice::from_ref(u),
            &req.lean_version,
            &req.lean_githash,
        );
        unit_bytes += unit.bytes.len() as u64;
        if unit_bytes > MAX_ENTRY_BYTES {
            return Err(refuse(
                "export_too_large",
                format!(
                    "the entries, each written as a canonical export of its own, take more than {} MiB: the declarations share too much",
                    MAX_ENTRY_BYTES >> 20
                ),
            )
            .into());
        }
        let members = unit.written.clone();
        let main = members[0];
        let mut library: std::collections::BTreeSet<EntryLibraryRef> = Default::default();
        let mut mentioned: std::collections::BTreeSet<String> = Default::default();
        for &m in &members {
            for r in x.refs(m) {
                let rc = &x.consts[r];
                if rc.kind == Kind::Extern {
                    match &outside[&rc.name] {
                        Outside::Library(d) => {
                            library.insert(library_ref(&table, &rc.name, d));
                        }
                        Outside::Entry(e) => {
                            mentioned.insert(e.entry_sha256.clone());
                        }
                    }
                } else if copies.get(&r) == Some(&true) {
                    // A copy left out is the library theorem the closure holds.
                    if let Some(line) = table.lookup(&rc.name).map_err(Stop::Fault)?
                        && let Resolution::One(d) = resolve(&line.decls, &closure)
                    {
                        library.insert(library_ref(&table, &rc.name, &d));
                    }
                } else if let Some(&k) = entry_of.get(&r) {
                    mentioned.insert(summaries[k as usize].entry_sha256.clone());
                }
            }
        }
        let constants = members
            .iter()
            .map(|&m| {
                let c = &x.consts[m];
                EntryConstant {
                    name: c.name.clone(),
                    kind: constant_kind(c.kind).into(),
                    type_sha256: hx(&x.type_hash(c)),
                    value_sha256: x.value_hash(c).map(|v| hx(&v)),
                    statement_sha256: (c.kind == Kind::Thm).then(|| hx(&x.statement_hash(m))),
                }
            })
            .collect();
        let mc = &x.consts[main];
        let record = EntryRecord {
            environment: req.environment.clone(),
            kind: match mc.kind {
                Kind::Inductive => "inductive",
                k => constant_kind(k),
            }
            .into(),
            levels: mc.level_params.clone(),
            constants,
            form: canonical::FORM.into(),
            lines: String::from_utf8(unit.bytes).map_err(|e| Stop::Fault(e.to_string()))?,
            library: library.into_iter().collect(),
            entries: mentioned.into_iter().collect(),
            closure_sha256: hx(&x.closure_hash(main)),
            axioms: x.axioms(main),
            statement: statements.contains(mc.name.as_str()),
            copy: copies.contains_key(&main),
        };
        let key = record.key();
        if let Some(f) = &mut entries_file {
            use std::io::Write as _;
            serde_json::to_writer(
                &mut *f,
                &serde_json::json!({"entry": &record, "entry_sha256": key}),
            )
            .and_then(|()| f.write_all(b"\n").map_err(serde_json::Error::io))
            .map_err(|e| Stop::Fault(format!("writing the entries: {e}")))?;
        }
        let k = summaries.len() as u32;
        for &m in &members {
            entry_of.insert(m, k);
        }
        summaries.push(EntrySummary {
            entry_sha256: key,
            names: members.iter().map(|&m| x.consts[m].name.clone()).collect(),
            lines_sha256: unit.sha256,
            lines_bytes: record.lines.len() as u64,
        });
    }
    if let Some(mut f) = entries_file {
        use std::io::Write as _;
        f.flush()
            .map_err(|e| Stop::Fault(format!("writing the entries: {e}")))?;
    }
    let closure_bytes: u64 =
        modules.iter().map(|m| m.bytes).sum::<u64>() + canonical.bytes.len() as u64;
    let closure_declarations: u64 =
        modules.iter().map(|m| m.declarations).sum::<u64>() + canonical.declarations;
    if closure_bytes > MAX_EXPORT_BYTES || closure_declarations > MAX_DECLARATIONS {
        return Err(refuse(
            "registry_closure_too_large",
            format!(
                "the export and its registry closure have {closure_bytes} bytes of canonical lines and {closure_declarations} declarations, over {} MiB or {MAX_DECLARATIONS}",
                MAX_EXPORT_BYTES >> 20
            ),
        )
        .into());
    }

    // What the namespace binds (decision 2): a name only to its own entry, and no name another
    // prints as.
    let bound_displays: HashMap<String, &str> = req
        .namespace
        .keys()
        .map(|n| (pretty::display_name(n), n.as_str()))
        .collect();
    for e in &summaries {
        for n in &e.names {
            if let Some(bound) = req.namespace.get(n)
                && *bound != e.entry_sha256
            {
                return Err(refuse_at(
                    "name_taken",
                    n,
                    format!("the namespace already binds {n} to entry {bound}"),
                )
                .into());
            }
            let display = pretty::display_name(n);
            if let Some(other) = bound_displays.get(&display)
                && other != n
            {
                return Err(refuse_at(
                    "display_name_taken",
                    n,
                    format!("{n} would print as {display}, which the namespace binds to {other}"),
                )
                .into());
            }
        }
    }

    // Statements, printed with the binder kinds QED holds for the constants outside.
    let mut trusted = pretty::Trusted::default();
    for (n, o) in &outside {
        trusted.binders.insert(n.clone(), o.binders().to_string());
        if o.kind() == Kind::Inductive.as_str() {
            trusted.inductives.insert(n.clone());
        }
    }
    let run: HashSet<String> = own_names
        .iter()
        .map(|n| n.to_string())
        .chain(entries.keys().cloned())
        .collect();
    // The canonical export's order, then the copies left out.
    let in_order: Vec<usize> = canonical
        .written
        .iter()
        .copied()
        .chain(own.iter().copied().filter(|i| copies.get(i) == Some(&true)))
        .collect();
    let mut declarations = Vec::with_capacity(in_order.len());
    let mut statement_bytes: u64 = 0;
    for i in in_order {
        let c = &x.consts[i];
        let statement = pretty::type_text_trusted(&x, i, &run, &trusted);
        statement_bytes += statement.len() as u64;
        if statement_bytes > MAX_STATEMENT_BYTES {
            return Err(refuse_at(
                "export_too_large",
                &c.name,
                format!(
                    "the statements print to more than {} MiB",
                    MAX_STATEMENT_BYTES >> 20
                ),
            )
            .into());
        }
        declarations.push(Declared {
            name: c.name.clone(),
            display: pretty::display_name(&c.name),
            kind: c.kind.as_str().to_string(),
            level_params: c.level_params.clone(),
            type_sha256: hx(&x.type_hash(c)),
            closure_sha256: hx(&x.closure_hash(i)),
            statement_sha256: hx(&x.statement_hash(i)),
            axioms: x.axioms(i),
            copy: copies.contains_key(&i),
            left_out: copies.get(&i) == Some(&true),
            statement_entry: statements.contains(c.name.as_str()),
            statement,
            entry: entry_of.get(&i).copied(),
        });
    }

    let (pin, target_sha256) = match &req.target {
        None => (None, None),
        Some(t) => {
            let (p, sha) =
                pin(&x, t, &entries, &table, &closure, &entry_of).map_err(Stop::Fault)?;
            (Some(p), sha)
        }
    };

    Ok(Reading {
        schema: SCHEMA.into(),
        module: header.module.clone(),
        direct_imports: header.imports.clone(),
        name_table_sha256: req.name_table_sha256.clone(),
        library_imports,
        registry_modules: modules.iter().map(|m| m.hash.clone()).collect(),
        export_sha256: x.sha256.clone(),
        export_bytes: x.bytes,
        canonical: CanonicalRef {
            form: canonical::FORM.into(),
            sha256: canonical.sha256.clone(),
            bytes: canonical.bytes.len() as u64,
            lines: canonical.lines,
            declarations: canonical.declarations,
        },
        declarations,
        entries: summaries,
        pin,
        target_sha256,
        max_depth,
        walked: x.walked(),
        statement_bytes,
        entry_bytes: unit_bytes,
        left_out_unsafe,
    })
}

/// A library constant as an entry records it: the module of the declaration it resolved to.
fn library_ref(table: &Table, name: &str, d: &Decl) -> EntryLibraryRef {
    EntryLibraryRef {
        module: table
            .modules
            .get(d.module as usize)
            .map(|m| m.module.clone())
            .unwrap_or_default(),
        name: name.to_string(),
        closure_sha256: d.closure.clone(),
    }
}

/// The registry's name for a constant's kind.
fn constant_kind(k: Kind) -> &'static str {
    match k {
        Kind::Def => "definition",
        Kind::Thm => "theorem",
        Kind::Opaque => "opaque",
        Kind::Inductive => "inductive",
        Kind::Ctor => "constructor",
        Kind::Rec => "recursor",
        _ => "other",
    }
}

/// Whether every constant that constant `i` mentions is a library constant that resolves to one
/// declaration across the whole image (`everywhere`).
fn mentions_resolve_once(
    x: &Export,
    i: usize,
    outside: &HashMap<String, Outside>,
    table: &Table,
    everywhere: &[bool],
) -> Result<bool, Stop> {
    for r in x.refs(i) {
        let name = &x.consts[r].name;
        if x.consts[r].kind != Kind::Extern
            || !matches!(outside.get(name), Some(Outside::Library(_)))
        {
            return Ok(false);
        }
        let Some(line) = table.lookup(name).map_err(Stop::Fault)? else {
            return Ok(false);
        };
        if !matches!(resolve(&line.decls, everywhere), Resolution::One(_)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The units of the canonical export: each after every unit of the submission it mentions; among
/// those that may come next, the least name first. Left-out copies are not units: a mention of one
/// is a mention of the library theorem. A cycle among the units refuses the submission.
fn order(x: &Export, own: &[usize], copies: &HashMap<usize, bool>) -> Result<Vec<Unit>, Refusal> {
    // A unit's key: a block by its first type in `all`, any other constant by its own name.
    let unit_of = |i: usize| -> Unit {
        match x.consts[i].block {
            Some(b) => Unit::Block(b),
            None => Unit::Decl(i),
        }
    };
    let unit_name = |u: &Unit| -> String {
        match *u {
            Unit::Decl(i) => x.consts[i].name.clone(),
            Unit::Block(b) => {
                let members = x.block(b);
                members
                    .iter()
                    .find(|&&i| x.consts[i].kind == Kind::Inductive)
                    .and_then(|&i| x.consts[i].all.first().cloned())
                    .unwrap_or_else(|| x.consts[members[0]].name.clone())
            }
        }
    };
    let kept: Vec<usize> = own
        .iter()
        .copied()
        .filter(|i| copies.get(i) != Some(&true))
        .collect();
    let mut units: Vec<Unit> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut of_const: HashMap<usize, usize> = HashMap::new();
    for &i in &kept {
        let u = unit_of(i);
        let name = unit_name(&u);
        let k = *index.entry(name).or_insert_with(|| {
            units.push(u);
            units.len() - 1
        });
        of_const.insert(i, k);
    }
    let mut deps: Vec<HashSet<usize>> = vec![HashSet::new(); units.len()];
    let mut users: Vec<Vec<usize>> = vec![Vec::new(); units.len()];
    for &i in &kept {
        let k = of_const[&i];
        for r in x.refs(i) {
            if let Some(&j) = of_const.get(&r)
                && j != k
                && deps[k].insert(j)
            {
                users[j].push(k);
            }
        }
    }
    let names: Vec<String> = units.iter().map(unit_name).collect();
    let mut waiting: Vec<usize> = deps.iter().map(HashSet::len).collect();
    let mut ready: BinaryHeap<std::cmp::Reverse<(String, usize)>> = BinaryHeap::new();
    for (k, w) in waiting.iter().enumerate() {
        if *w == 0 {
            ready.push(std::cmp::Reverse((names[k].clone(), k)));
        }
    }
    let mut out = Vec::with_capacity(units.len());
    while let Some(std::cmp::Reverse((_, k))) = ready.pop() {
        out.push(units[k].clone());
        for &u in &users[k] {
            waiting[u] -= 1;
            if waiting[u] == 0 {
                ready.push(std::cmp::Reverse((names[u].clone(), u)));
            }
        }
    }
    if out.len() < units.len() {
        let stuck = (0..units.len()).find(|&k| waiting[k] > 0).unwrap_or(0);
        return Err(refuse_at(
            "cyclic",
            &names[stuck],
            format!(
                "{} and declarations it mentions mention each other",
                names[stuck]
            ),
        ));
    }
    Ok(out)
}

/// Decision 3: whether the first expected name the submission declares states the target.
fn pin(
    x: &Export,
    t: &Target,
    entries: &HashMap<String, RegistryEntry>,
    table: &Table,
    closure: &[bool],
    entry_of: &HashMap<usize, u32>,
) -> Result<(Pin, Option<String>), String> {
    let fail = |declaration: Option<String>, reason: String| Pin {
        target: t.name.clone(),
        disproof: t.disproof,
        declaration,
        holds: false,
        reason,
    };
    // The target's statement and universe parameters, from the entry or the library, never from
    // the submission.
    let (lps, statement, target_sha256) = match entries.get(&t.name) {
        Some(e) if e.statement_sha256.is_empty() => {
            return Ok((
                fail(None, "a helper definition is not a target".into()),
                None,
            ));
        }
        Some(e) => (
            e.level_params.clone(),
            e.statement_sha256.clone(),
            e.entry_sha256.clone(),
        ),
        None => {
            let Some(line) = table.lookup(&t.name)? else {
                return Ok((
                    fail(
                        None,
                        format!(
                            "{} is neither in the library image nor an imported entry",
                            t.name
                        ),
                    ),
                    None,
                ));
            };
            let d = match resolve(&line.decls, closure) {
                Resolution::One(d) => d,
                _ => match resolve(&line.decls, &vec![true; table.modules.len()]) {
                    Resolution::One(d) => d,
                    _ => {
                        return Ok((
                            fail(
                                None,
                                format!("the library image declares {} more than one way", t.name),
                            ),
                            None,
                        ));
                    }
                },
            };
            (d.level_params, d.statement, d.closure)
        }
    };
    let target = Some(target_sha256);
    let Some((name, i)) = t.expected.iter().find_map(|n| {
        x.index_of(n)
            .filter(|i| entry_of.contains_key(i))
            .map(|i| (n.clone(), i))
    }) else {
        return Ok((
            fail(
                None,
                "the submission declares none of the expected names".into(),
            ),
            target,
        ));
    };
    if x.consts[i].kind != Kind::Thm {
        return Ok((
            fail(
                Some(name.clone()),
                format!("{name} is a {}, not a theorem", x.consts[i].kind.as_str()),
            ),
            target,
        ));
    }
    let proof = !t.disproof
        && x.statement_hash_as(i, &lps)
            .is_some_and(|h| hx(&h) == statement);
    let disproof = !proof
        && (t.disproof || t.allow_disproof)
        && x.negated_statement_hash_as(i, &lps)
            .is_some_and(|h| hx(&h) == statement);
    let holds = proof || disproof;
    let pin = Pin {
        target: t.name.clone(),
        disproof: t.disproof || disproof,
        declaration: Some(name.clone()),
        holds,
        reason: if holds {
            String::new()
        } else if t.disproof {
            format!("{name} does not state Not of what {} states", t.name)
        } else {
            format!("{name} does not state what {} states", t.name)
        },
    };
    Ok((pin, target))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::testing::W;

    const IMAGE: &str = "ghcr.io/test/env@sha256:00";
    /// A library constant whose name takes 4,000 bytes.
    static LONG_NAME: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| "L".repeat(4000));
    const ENV: &str = "v4.33.1-test";

    /// The library image: `Lib` declares the axioms, `P`, `Not`, `g`, `f`, theorems and a private
    /// theorem.
    fn lib() -> W {
        let mut w = W::delta("Lib", &[]);
        let prop = w.prop();
        let one = w.succ(0);
        let ty1 = w.sort(one);
        for a in ["propext", "sorryAx", "badAx", "Lean.ofReduceBool"] {
            w.axiom(a, &[], prop);
        }
        w.def("P", &[], prop, prop);
        w.def("Lean.reduceBool", &[], prop, prop);
        let p = w.c("P", &[]);
        let arrow = w.pi("a", "default", prop, prop);
        let b0 = w.bvar(0);
        let id = w.lam("a", "default", prop, b0);
        w.def("Not", &[], arrow, id);
        // g : ∀ (n : Prop), Prop, explicit; f.{u} : ∀ {α : Sort u}, α → α.
        let g_ty = w.pi("n", "default", prop, prop);
        w.def("g", &[], g_ty, id);
        let u = w.param("u");
        let su = w.sort(u);
        let b1 = w.bvar(1);
        let inner = w.pi("x", "default", b0, b1);
        let f_ty = w.pi("α", "implicit", su, inner);
        let inner_v = w.lam("x", "default", b0, b0);
        let f_val = w.lam("α", "implicit", su, inner_v);
        w.def("f", &["u"], f_ty, f_val);
        let propext = w.c("propext", &[]);
        w.thm("lib_thm", &[], p, propext);
        w.thm("conj", &[], p, propext);
        let sorry = w.c("sorryAx", &[]);
        w.thm("open_problem", &[], p, sorry);
        w.thm("_private.Lib.0.secret", &[], p, propext);
        // Qm, a private theorem that mentions it, and a private definition, for the realized
        // constants of departure 1; viaReduce, whose value mentions Lean.reduceBool.
        w.def("Qm", &[], prop, p);
        let q = w.c("Qm", &[]);
        w.thm("_private.Lib.0.usesQm", &[], q, propext);
        w.def("_private.Lib.0.helper", &[], prop, p);
        let reduce = w.c("Lean.reduceBool", &[]);
        w.def("viaReduce", &[], prop, reduce);
        // h4 : Prop → Prop → Prop → Prop → Prop, and a constant with a long name, for long
        // statements.
        let mut h4_ty = prop;
        for _ in 0..4 {
            h4_ty = w.pi("a", "default", prop, h4_ty);
        }
        w.def("h4", &[], h4_ty, id);
        w.def(&LONG_NAME, &[], prop, p);
        let _ = ty1;
        w
    }

    struct Setup {
        dir: tempfile::TempDir,
        table: PathBuf,
        table_sha256: String,
    }

    fn setup(extra: &[String]) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("table");
        let mut stream = lib().finish();
        for e in extra {
            stream.push_str(e);
        }
        let f = std::fs::File::create(&table).unwrap();
        let built =
            crate::name_table::build(stream.as_bytes(), IMAGE, ENV, Limits::default(), f).unwrap();
        Setup {
            dir,
            table,
            table_sha256: built.sha256,
        }
    }

    impl Setup {
        fn request(&self, export: &str) -> DeltaRequest {
            // One file per request, so that an earlier request still reads its own export.
            let path = tempfile::Builder::new()
                .suffix(".ndjson")
                .tempfile_in(self.dir.path())
                .unwrap()
                .into_temp_path()
                .keep()
                .unwrap();
            std::fs::write(&path, export).unwrap();
            DeltaRequest {
                export: path,
                table: self.table.clone(),
                name_table_sha256: self.table_sha256.clone(),
                image: IMAGE.into(),
                environment: ENV.into(),
                lean_version: "4.33.1".into(),
                lean_githash: "abc".into(),
                registry_imports: BTreeMap::new(),
                registry: vec![],
                sealed_registry: None,
                statements: vec![],
                target: None,
                namespace: BTreeMap::new(),
                canonical_out: Some(self.dir.path().join("canonical.ndjson")),
                entries_out: Some(self.dir.path().join("entries.ndjson")),
            }
        }

        fn read(&self, export: &str) -> Outcome {
            read(&self.request(export), &InMemoryRegistry::default())
        }
    }

    /// A submission `Sub` importing `Lib`, with extern lines for `P` and the constants `names`
    /// (each of type `P`, or `Prop` for axioms and `P` itself).
    fn sub(names: &[&str]) -> W {
        let mut w = W::delta("Sub", &["Lib"]);
        let prop = w.prop();
        w.ext("P", &[], prop);
        let p = w.c("P", &[]);
        for n in names {
            let ty = if ["propext", "sorryAx", "badAx", "Lean.ofReduceBool"].contains(n) {
                prop
            } else {
                p
            };
            w.ext(n, &[], ty);
        }
        w
    }

    fn refused(o: &Outcome) -> (&str, Option<&str>) {
        match o {
            Outcome::Refused(r) => (r.code.as_str(), r.constant.as_deref()),
            other => panic!("not refused: {other:?}"),
        }
    }

    fn reading(o: Outcome) -> Reading {
        match o {
            Outcome::Read(r) => *r,
            other => panic!("not read: {other:?}"),
        }
    }

    #[test]
    fn empty_units_never_reach_the_counted_writers() {
        let s = setup(&[]);
        let mut copy = sub(&["propext"]);
        let p = copy.c("P", &[]);
        let pe = copy.c("propext", &[]);
        copy.thm("lib_thm", &[], p, pe);
        for text in [sub(&[]).finish(), copy.finish()] {
            let req = s.request(&text);
            assert_eq!(
                refused(&read(&req, &InMemoryRegistry::default())),
                ("export_malformed", None)
            );
            assert!(!req.canonical_out.unwrap().exists());
            assert!(!req.entries_out.unwrap().exists());
        }
    }

    #[test]
    fn an_honest_submission_reads_and_pins_its_target() {
        let s = setup(&[]);
        let mut w = sub(&["lib_thm"]);
        let p = w.c("P", &[]);
        let lt = w.c("lib_thm", &[]);
        w.thm("sol", &[], p, lt);
        let mut req = s.request(&w.finish());
        req.target = Some(Target {
            name: "conj".into(),
            expected: vec!["missing".into(), "sol".into()],
            disproof: false,
            allow_disproof: false,
        });
        let r = reading(read(&req, &InMemoryRegistry::default()));
        assert_eq!(r.module, "Sub");
        assert_eq!(r.library_imports, vec!["Lib".to_string()]);
        assert_eq!(r.declarations.len(), 1);
        let d = &r.declarations[0];
        assert_eq!((d.name.as_str(), d.kind.as_str()), ("sol", "theorem"));
        assert_eq!(d.axioms, vec!["propext".to_string()]);
        assert_eq!(d.statement, "P");
        let pin = r.pin.unwrap();
        assert!(pin.holds, "{pin:?}");
        assert_eq!(pin.declaration.as_deref(), Some("sol"));
        // The canonical export holds the theorem and no extern line, and is on disk.
        let canonical = std::fs::read_to_string(req.canonical_out.unwrap()).unwrap();
        assert_eq!(r.canonical.bytes, canonical.len() as u64);
        assert!(!canonical.contains("extern"));
        assert_eq!(
            canonical
                .lines()
                .filter(|l| l.starts_with(r#"{"thm""#))
                .count(),
            1
        );
        // As a disproof, the same theorem does not state `Not P`.
        req.target = Some(Target {
            name: "conj".into(),
            expected: vec!["sol".into()],
            disproof: true,
            allow_disproof: false,
        });
        req.canonical_out = None;
        let pin = reading(read(&req, &InMemoryRegistry::default()))
            .pin
            .unwrap();
        assert!(!pin.holds);
        // Asking for a disproof always requires the negation.
        req.target.as_mut().unwrap().allow_disproof = true;
        assert!(
            !reading(read(&req, &InMemoryRegistry::default()))
                .pin
                .unwrap()
                .holds
        );
    }

    #[test]
    fn a_disproof_states_not_of_the_target() {
        let s = setup(&[]);
        // Not's type in the library is `Prop → Prop`.
        let mut w = sub(&["propext"]);
        let prop = w.prop();
        let arrow = w.pi("a", "default", prop, prop);
        w.ext("Not", &[], arrow);
        let p = w.c("P", &[]);
        let not = w.c("Not", &[]);
        let ty = w.e(format!(r#""app":{{"arg":{p},"fn":{not}}}"#));
        let pe = w.c("propext", &[]);
        w.thm("refute", &[], ty, pe);
        let mut req = s.request(&w.finish());
        req.target = Some(Target {
            name: "conj".into(),
            expected: vec!["refute".into()],
            disproof: true,
            allow_disproof: false,
        });
        let pin = reading(read(&req, &InMemoryRegistry::default()))
            .pin
            .unwrap();
        assert!(pin.holds, "{pin:?}");
        req.target.as_mut().unwrap().disproof = false;
        assert!(
            !reading(read(&req, &InMemoryRegistry::default()))
                .pin
                .unwrap()
                .holds
        );
        req.target.as_mut().unwrap().allow_disproof = true;
        let pin = reading(read(&req, &InMemoryRegistry::default()))
            .pin
            .unwrap();
        assert!(pin.holds && pin.disproof, "{pin:?}");
    }

    // Attack corpus, ADR 0056 "Qualification", the classes Work 3 covers.

    #[test]
    fn shadowing_a_library_name_is_refused() {
        let s = setup(&[]);
        let mut w = sub(&[]);
        let prop = w.prop();
        w.def("Not", &[], prop, prop);
        assert_eq!(refused(&s.read(&w.finish())), ("name_taken", Some("Not")));
    }

    #[test]
    fn a_lookalike_definition_in_the_statement_fails_the_pin() {
        let s = setup(&[]);
        let mut w = sub(&["propext"]);
        let prop = w.prop();
        w.def("My.P", &[], prop, prop);
        let my = w.c("My.P", &[]);
        let pe = w.c("propext", &[]);
        w.thm("sol", &[], my, pe);
        let mut req = s.request(&w.finish());
        req.target = Some(Target {
            name: "conj".into(),
            expected: vec!["sol".into()],
            disproof: false,
            allow_disproof: false,
        });
        let pin = reading(read(&req, &InMemoryRegistry::default()))
            .pin
            .unwrap();
        assert!(!pin.holds);
        assert_eq!(pin.reason, "sol does not state what conj states");
        // A client that gives the target's `Not` another type to make `Not P` read as `P`.
        let mut w = sub(&["Not", "propext"]);
        let p = w.c("P", &[]);
        let not = w.c("Not", &[]);
        let ty = w.e(format!(r#""app":{{"arg":{p},"fn":{not}}}"#));
        let pe = w.c("propext", &[]);
        w.thm("sol", &[], ty, pe);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("environment_mismatch", Some("Not"))
        );
    }

    #[test]
    fn private_names_of_another_module_or_printing_as_a_library_name_are_refused() {
        let s = setup(&[]);
        let mut w = sub(&["propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        w.thm("_private.Other.0.x", &[], p, pe);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("private_name", Some("_private.Other.0.x"))
        );
        let mut w = sub(&["propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        w.thm("_private.Sub.0.Not", &[], p, pe);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("display_name_taken", Some("_private.Sub.0.Not"))
        );
        // A new public name that prints as the library's private `secret`.
        let mut w = sub(&["propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        w.thm("secret", &[], p, pe);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("display_name_taken", Some("secret"))
        );
        // A private constant Lean realized again: the same as the library's `secret`, which it
        // prints as. Read, and printed as the library's is.
        let mut w = sub(&["propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        w.thm("_private.Sub.0.secret", &[], p, pe);
        let r = reading(s.read(&w.finish()));
        assert_eq!(r.declarations[0].display, "secret");
        // The same name with another proof is not the same declaration.
        let mut w = sub(&["badAx"]);
        let p = w.c("P", &[]);
        let bad = w.c("badAx", &[]);
        w.thm("_private.Sub.0.secret", &[], p, bad);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("display_name_taken", Some("_private.Sub.0.secret"))
        );
        // Private to its own module, under a fresh display name: read.
        let mut w = sub(&["propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        w.thm("_private.Sub.0.fresh", &[], p, pe);
        let r = reading(s.read(&w.finish()));
        assert_eq!(r.declarations[0].display, "fresh");
    }

    #[test]
    fn smuggled_axioms_are_refused() {
        let s = setup(&[]);
        // A new axiom.
        let mut w = sub(&[]);
        let p = w.c("P", &[]);
        w.axiom("cheat", &[], p);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("declaration_kind", Some("cheat"))
        );
        // A library axiom outside the three.
        let mut w = sub(&["badAx"]);
        let p = w.c("P", &[]);
        let bad = w.c("badAx", &[]);
        w.thm("sol", &[], p, bad);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("axiom_not_allowed", Some("sol"))
        );
        // sorryAx, in a theorem and through a definition.
        let mut w = sub(&["sorryAx"]);
        let p = w.c("P", &[]);
        let sorry = w.c("sorryAx", &[]);
        w.thm("sol", &[], p, sorry);
        let text = w.finish();
        assert_eq!(refused(&s.read(&text)), ("axiom_not_allowed", Some("sol")));
        // As a statement entry, a sorry proof is what it is; its statement may not rest on one.
        let mut req = s.request(&text);
        req.statements = vec!["sol".into()];
        let r = reading(read(&req, &InMemoryRegistry::default()));
        assert!(r.declarations[0].statement_entry);
        let mut w = sub(&["sorryAx"]);
        let prop = w.prop();
        let sorry = w.c("sorryAx", &[]);
        w.def("Q", &[], prop, sorry);
        let q = w.c("Q", &[]);
        w.thm("sol", &[], q, sorry);
        let mut req = s.request(&w.finish());
        req.statements = vec!["sol".into()];
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::default())),
            ("axiom_not_allowed", Some("Q"))
        );
    }

    #[test]
    fn native_decide_is_refused() {
        let s = setup(&[]);
        let mut w = sub(&["Lean.ofReduceBool"]);
        let p = w.c("P", &[]);
        let ax = w.c("Lean.ofReduceBool", &[]);
        w.thm("sol", &[], p, ax);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("native_decide", Some("sol"))
        );
        let mut w = sub(&["Lean.reduceBool"]);
        let p = w.c("P", &[]);
        let rb = w.c("Lean.reduceBool", &[]);
        w.thm("sol", &[], p, rb);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("native_decide", Some("Lean.reduceBool"))
        );
    }

    #[test]
    fn malformed_and_huge_exports_are_refused() {
        let s = setup(&[]);
        assert_eq!(refused(&s.read("not json\n")).0, "export_malformed");
        let mut whole = W::whole();
        let prop = whole.prop();
        whole.def("x", &[], prop, prop);
        assert_eq!(refused(&s.read(&whole.finish())).0, "export_malformed");
        let mut w = sub(&[]);
        let long = format!(
            r#"{{"in":9,"str":{{"pre":0,"str":"{}"}}}}"#,
            "a".repeat(MAX_LINE_BYTES)
        );
        w.raw(&long);
        assert_eq!(refused(&s.read(&w.finish())).0, "export_too_large");
        // Over 16 MiB of well-formed lines; the expression lines of `sub` come first.
        let base = sub(&[]).finish();
        let n = base.lines().filter(|l| l.starts_with(r#"{"ie""#)).count();
        let mut text = base;
        let mut k = n;
        while text.len() as u64 <= MAX_EXPORT_BYTES {
            text.push_str(&format!("{{\"bvar\":0,\"ie\":{k}}}\n"));
            k += 1;
        }
        assert_eq!(refused(&s.read(&text)).0, "export_too_large");
        // Too deep.
        let mut w = sub(&[]);
        let mut e = w.prop();
        let b0 = w.bvar(0);
        for _ in 0..MAX_DEPTH {
            e = w.e(format!(r#""app":{{"arg":{b0},"fn":{e}}}"#));
        }
        let p = w.c("P", &[]);
        w.def("deep", &[], p, e);
        assert_eq!(refused(&s.read(&w.finish())).0, "export_too_large");
        // Too many declarations.
        let mut w = sub(&[]);
        let prop = w.prop();
        for k in 0..=MAX_DECLARATIONS {
            w.def(&format!("d{k}"), &[], prop, prop);
        }
        let text = w.finish();
        assert!(text.len() as u64 <= MAX_EXPORT_BYTES);
        assert_eq!(refused(&s.read(&text)).0, "export_too_large");
    }

    /// Expressions just within the depth limit are read, hashed, written and printed without
    /// running out of stack. A long run of binders is printed up to the printer's cap; how long
    /// the printer takes on such shapes is bounded by the child's CPU limit, not here.
    #[test]
    fn the_deepest_expressions_taken_are_read_to_the_end() {
        let s = setup(&[]);
        let mut w = sub(&["propext"]);
        let prop = w.prop();
        let g_ty = w.pi("n", "default", prop, prop);
        w.ext("g", &[], g_ty);
        let g = w.c("g", &[]);
        let p = w.c("P", &[]);
        // g (g (… (g P))), MAX_DEPTH - 1 deep, and ∀ (x x_1 … : Prop), P with 2,000 binders.
        let mut nested = p;
        let mut binders = p;
        for k in 0..MAX_DEPTH - 2 {
            nested = w.e(format!(r#""app":{{"arg":{nested},"fn":{g}}}"#));
            if k < 2_000 {
                binders = w.pi("x", "default", prop, binders);
            }
        }
        let pe = w.c("propext", &[]);
        w.thm("nested", &[], nested, pe);
        w.thm("binders", &[], binders, pe);
        let text = w.finish();
        let r = reading(s.read(&text));
        assert_eq!(r.max_depth, MAX_DEPTH - 1);
        assert_eq!(r.declarations.len(), 2);
        let by_name = |n: &str| r.declarations.iter().find(|d| d.name == n).unwrap();
        assert!(by_name("nested").statement.starts_with("g (g (g "));
        assert!(by_name("binders").statement.starts_with("∀ (x x_1 x_2 "));
    }

    #[test]
    fn unsafe_and_partial_declarations_are_refused() {
        let s = setup(&[]);
        for safety in ["partial", "unsafe"] {
            let mut w = sub(&[]);
            let prop = w.prop();
            w.def_with("loop", &[], prop, prop, safety);
            assert_eq!(
                refused(&s.read(&w.finish())),
                ("unsafe_or_partial", Some("loop")),
                "{safety}"
            );
        }
    }

    #[test]
    fn compiler_only_unsafe_definitions_are_left_out_and_partial_ones_refused() {
        let s = setup(&[]);
        // wf by well-founded recursion; wf, and wf._unsafe_rec for the compiler, which mentions
        // itself.
        let mut w = sub(&[]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        w.def("wf", &[], prop, p);
        let rec = w.c("wf._unsafe_rec", &[]);
        w.def_with("wf._unsafe_rec", &[], prop, rec, "unsafe");
        let text = w.finish();
        let r = reading(s.read(&text));
        assert_eq!(r.left_out_unsafe, vec!["wf._unsafe_rec".to_string()]);
        assert_eq!(r.declarations.len(), 1);
        assert_eq!(r.canonical.declarations, 1);
        // Only canonical names take part in the statement comparison, even if a request
        // names an omitted compiler definition first.
        let mut req = s.request(&text);
        req.target = Some(Target {
            name: "conj".into(),
            expected: vec!["wf._unsafe_rec".into(), "wf".into()],
            disproof: false,
            allow_disproof: true,
        });
        let pin = reading(read(&req, &InMemoryRegistry::default()))
            .pin
            .unwrap();
        assert_eq!(pin.declaration.as_deref(), Some("wf"));
        assert!(!pin.holds);
        // Lean 4.33 writes it with `partial` safety.
        let partial = text.replace(r#""safety":"unsafe""#, r#""safety":"partial""#);
        assert_ne!(partial, text);
        let r = reading(s.read(&partial));
        assert_eq!(r.left_out_unsafe, vec!["wf._unsafe_rec".to_string()]);
        // A partial def f: an opaque, and loop._unsafe_rec.
        let mut w = sub(&[]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        let f = w.name("loop");
        w.raw(&format!(
            r#"{{"opaque":{{"all":[{f}],"isUnsafe":false,"levelParams":[],"name":{f},"type":{prop},"value":{p}}}}}"#
        ));
        let rec = w.c("loop._unsafe_rec", &[]);
        w.def_with("loop._unsafe_rec", &[], prop, rec, "unsafe");
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("unsafe_or_partial", Some("loop._unsafe_rec"))
        );
        // A safe definition that mentions wf._unsafe_rec keeps it, and is refused with it.
        let mut w = sub(&[]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        w.def("wf", &[], prop, p);
        let rec = w.c("wf._unsafe_rec", &[]);
        w.def_with("wf._unsafe_rec", &[], prop, rec, "unsafe");
        w.def("h", &[], prop, rec);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("unsafe_or_partial", Some("wf._unsafe_rec"))
        );
    }

    #[test]
    fn unresolved_ambiguous_and_mismatched_names_are_refused() {
        let s = setup(&[]);
        let mut w = sub(&["Nope"]);
        let p = w.c("P", &[]);
        let nope = w.c("Nope", &[]);
        w.thm("sol", &[], p, nope);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("unresolved_name", Some("Nope"))
        );
        let w = W::delta("Sub", &["Elsewhere"]);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("unresolved_name", Some("Elsewhere"))
        );
        // The client gives P another type.
        let mut w = W::delta("Sub", &["Lib"]);
        let one = w.succ(0);
        let ty1 = w.sort(one);
        w.ext("P", &[], ty1);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("environment_mismatch", Some("P"))
        );
        // Another Lean.
        let text = sub(&[])
            .finish()
            .replacen(r#""version":"4.33.1""#, r#""version":"4.36.0""#, 1);
        assert_eq!(refused(&s.read(&text)).0, "wrong_environment");
    }

    #[test]
    fn a_copy_of_a_library_theorem_is_left_out_and_any_other_clash_refused() {
        let s = setup(&[]);
        let mut w = sub(&["propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        w.thm("lib_thm", &[], p, pe);
        let lt = w.c("lib_thm", &[]);
        w.thm("sol", &[], p, lt);
        let r = reading(s.read(&w.finish()));
        let copy = r.declarations.iter().find(|d| d.name == "lib_thm").unwrap();
        assert!(copy.copy && copy.left_out);
        assert_eq!(r.canonical.declarations, 1);
        // The same name with another proof is not a copy.
        let mut w = sub(&["badAx"]);
        let p = w.c("P", &[]);
        let bad = w.c("badAx", &[]);
        w.thm("lib_thm", &[], p, bad);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("name_taken", Some("lib_thm"))
        );
    }

    #[test]
    fn declarations_that_mention_each_other_are_refused() {
        let s = setup(&[]);
        let mut w = sub(&[]);
        let prop = w.prop();
        let b = w.c("b", &[]);
        w.def("a", &[], prop, b);
        let a = w.c("a", &[]);
        w.def("b", &[], prop, a);
        assert_eq!(refused(&s.read(&w.finish())).0, "cyclic");
    }

    #[test]
    fn the_printer_takes_binder_kinds_from_the_table_not_the_client() {
        let s = setup(&[]);
        // The client marks `g`'s explicit argument implicit, which would hide it.
        let mut w = sub(&["propext"]);
        let prop = w.prop();
        let g_ty = w.pi("n", "implicit", prop, prop);
        w.ext("g", &[], g_ty);
        let g = w.c("g", &[]);
        let p = w.c("P", &[]);
        let gp = w.e(format!(r#""app":{{"arg":{p},"fn":{g}}}"#));
        let pe = w.c("propext", &[]);
        w.thm("sol", &[], gp, pe);
        let r = reading(s.read(&w.finish()));
        assert_eq!(r.declarations[0].statement, "g P");
    }

    /// A registry module `R` with one theorem `r_thm : P` and one statement entry `open_q : P`,
    /// hashed from a delta export of it.
    fn registry_module(not_counted: Option<String>) -> RegistryModule {
        let mut w = W::delta("R", &["Lib"]);
        let prop = w.prop();
        w.ext("P", &[], prop);
        w.ext("propext", &[], prop);
        w.ext("sorryAx", &[], prop);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        let so = w.c("sorryAx", &[]);
        w.thm("r_thm", &[], p, pe);
        w.thm("open_q", &[], p, so);
        let s = setup(&[w.finish()]);
        let table = Table::open(&s.table).unwrap();
        let entry = |name: &str, statement: bool| {
            let d = table.lookup(name).unwrap().unwrap().decls[0].clone();
            RegistryEntry {
                name: name.into(),
                kind: d.kind,
                level_params: d.level_params,
                type_sha256: d.ty,
                closure_sha256: d.closure,
                statement_sha256: d.statement,
                value_sha256: d.value,
                binders: d.binders,
                axioms: d.axioms,
                entry_sha256: format!("entry-{name}"),
                copy: false,
                statement,
                not_counted: not_counted.clone(),
            }
        };
        RegistryModule {
            hash: "h-r".into(),
            module: "R".into(),
            library_imports: vec!["Lib".into()],
            registry_imports: vec![],
            entries: vec![entry("r_thm", false), entry("open_q", true)],
            bytes: 1000,
            declarations: 2,
        }
    }

    fn sub_importing_r(uses: &str) -> String {
        let mut w = W::delta("Sub", &["Lib", "R"]);
        let prop = w.prop();
        w.ext("P", &[], prop);
        let p = w.c("P", &[]);
        w.ext(uses, &[], p);
        let r = w.c(uses, &[]);
        w.thm("sol", &[], p, r);
        w.finish()
    }

    /// The review's probe (H1): a block whose second type is not in the first type's `all`, with
    /// a constructor of type `P`. The canonical export would have held `T` and `T.mk` alone while
    /// the reading listed `U.cheat : P`. The parser refuses it for its order
    /// (`export::tests::a_delta_block_is_taken_only_in_lean4exports_order`); this checks the reader
    /// refuses it, and with the parser's check gone, the comparison of the canonical export with
    /// the reading refuses it still.
    #[test]
    fn a_block_is_read_only_with_its_members_in_lean4exports_order() {
        let s = setup(&[]);
        let block = |types: &[(&str, &[&str], &[&str])], ctors: &[(&str, &str)], recs: &[&str]| {
            let mut w = sub(&[]);
            let prop = w.prop();
            w.inductive(types, ctors, recs, prop);
            w.finish()
        };
        let two = [
            ("T", &["T", "U"][..], &["T.mk"][..]),
            ("U", &["T", "U"], &["U.mk"]),
        ];
        let ctors = [("T.mk", "T"), ("U.mk", "U")];
        // Lean's Name.quickCmp puts one of the two recursors first; the other order is refused.
        let (fine, swapped) = (
            block(&two, &ctors, &["T.rec", "U.rec"]),
            block(&two, &ctors, &["U.rec", "T.rec"]),
        );
        let (good, bad, recs) = match s.read(&fine) {
            Outcome::Read(_) => (fine, swapped, ["T.rec", "U.rec"]),
            _ => (swapped, fine, ["U.rec", "T.rec"]),
        };
        assert_eq!(refused(&s.read(&bad)).0, "export_malformed");
        // In order, every member is in the canonical export and in the reading, as one entry.
        let r = reading(s.read(&good));
        assert_eq!(r.canonical.declarations, 6);
        assert_eq!(r.declarations.len(), 6);
        assert_eq!(r.entries.len(), 1);
        assert_eq!(r.entries[0].names[..4], ["T", "U", "T.mk", "U.mk"]);
        assert!(r.declarations.iter().all(|d| d.entry == Some(0)));
        // The probe.
        let probe = block(
            &[("T", &["T"], &["T.mk"]), ("U", &["T"], &["U.cheat"])],
            &[("T.mk", "T"), ("U.cheat", "U")],
            &["T.rec"],
        );
        assert_eq!(refused(&s.read(&probe)).0, "export_malformed");
        // Each of these is `good` but for one thing.
        let other_all = block(
            &[("T", &["T", "U"], &["T.mk"]), ("U", &["U", "T"], &["U.mk"])],
            &ctors,
            &recs,
        );
        assert_eq!(refused(&s.read(&other_all)).0, "export_malformed");
        let unlisted = block(
            &[("T", &["T", "U"], &["T.mk"]), ("U", &["T", "U"], &[])],
            &ctors,
            &recs,
        );
        assert_eq!(refused(&s.read(&unlisted)).0, "export_malformed");
        let crossed = block(&two, &[("T.mk", "U"), ("U.mk", "U")], &recs);
        assert_eq!(refused(&s.read(&crossed)).0, "export_malformed");
    }

    /// Each entry is a canonical export of its own, keyed as the registry keys it; an entry that
    /// mentions an earlier one names its key, and the declarations come in the canonical order.
    #[test]
    fn each_entry_is_a_unit_of_its_own_with_the_registrys_key() {
        let s = setup(&[]);
        let mut w = sub(&["propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        w.thm("b_second", &[], p, pe);
        let first = w.c("b_second", &[]);
        w.thm("a_first", &[], p, first);
        let req = s.request(&w.finish());
        let r = reading(read(&req, &InMemoryRegistry::default()));
        let names: Vec<&str> = r.declarations.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["b_second", "a_first"]);
        assert_eq!(r.entries.len(), 2);
        let text = std::fs::read_to_string(req.entries_out.as_ref().unwrap()).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        for (line, summary) in lines.iter().zip(&r.entries) {
            let record: EntryRecord = serde_json::from_value(line["entry"].clone()).unwrap();
            assert_eq!(record.key(), summary.entry_sha256);
            assert_eq!(line["entry_sha256"], summary.entry_sha256.as_str());
            assert!(record.lines.starts_with(r#"{"meta":"#));
            assert_eq!(sha256_hex(record.lines.as_bytes()), summary.lines_sha256);
            assert_eq!(record.library[0].module, "Lib");
        }
        let second: EntryRecord = serde_json::from_value(lines[1]["entry"].clone()).unwrap();
        assert_eq!(second.entries, vec![r.entries[0].entry_sha256.clone()]);
        assert_eq!(second.constants[0].kind, "theorem");
        assert!(second.constants[0].statement_sha256.is_some());
    }

    #[test]
    fn registry_statement_recovers_binders_from_the_sealed_unit() {
        let s = setup(&[]);
        let mut w = sub(&["sorryAx"]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        let inner = w.pi("y", "instImplicit", prop, p);
        let ty = w.pi("x", "implicit", prop, inner);
        let sorry = w.c("sorryAx", &[]);
        w.thm("open_q", &[], ty, sorry);
        let mut req = s.request(&w.finish());
        req.statements = vec!["open_q".into()];
        let r = reading(read(&req, &InMemoryRegistry::default()));
        let text = std::fs::read_to_string(req.entries_out.as_ref().unwrap()).unwrap();
        let row: serde_json::Value = serde_json::from_str(&text).unwrap();
        let entry: qed_core::registry_entries::Entry =
            serde_json::from_value(row["entry"].clone()).unwrap();
        let key = &r.entries[0].entry_sha256;
        let target = RegistryEntry::from_target(&entry, key, &req, Some("expired".into())).unwrap();
        let imports = vec![qed_core::registry_entries::Import::Library("Lib".into())];
        let hash = qed_core::registry_entries::ModuleKey {
            environment: &req.environment,
            image_digest: &req.image,
            lean_module: "R",
            imports: &imports,
            entries: vec![(entry.key(), entry.lines_sha256())],
        }
        .sha256();
        let module = sealed::Module {
            hash: hash.clone(),
            name: "R".into(),
            imports,
            entries: vec![entry.clone()],
        };
        let path = s.dir.path().join("sealed.json");
        let bytes = serde_json::to_vec(&[module]).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let file = sealed::File {
            path: path.clone(),
            sha256: qed_core::sha256_hex(&bytes),
        };
        let mut ask = req.clone();
        ask.registry_imports.insert("R".into(), hash.clone());
        let registry = sealed::resolve(&ask, &file).unwrap();
        assert_eq!(registry.module(&hash).unwrap().entries[0].binders, "13");
        ask.image.push('x');
        assert!(sealed::resolve(&ask, &file).is_err());
        ask.image.clone_from(&req.image);
        std::fs::write(&path, b"[]").unwrap();
        assert!(sealed::resolve(&ask, &file).is_err());
        assert_eq!(target.binders, "13");
        assert_eq!(target.statement_sha256, r.declarations[0].statement_sha256);
        assert!(target.statement);
        assert_eq!(target.not_counted.as_deref(), Some("expired"));

        let mut bad = entry.clone();
        bad.lines = bad.lines.replace("instImplicit", "default");
        assert_ne!(bad.lines, entry.lines);
        assert!(RegistryEntry::from_target(&bad, key, &req, None).is_err());
        let mut bad = entry.clone();
        bad.constants[0].name = "other".into();
        assert!(RegistryEntry::from_target(&bad, &bad.key(), &req, None).is_err());
        let mut bad = entry.clone();
        bad.lines.push_str("{}\n");
        assert!(RegistryEntry::from_target(&bad, &bad.key(), &req, None).is_err());
        req.lean_githash = "different".into();
        assert!(RegistryEntry::from_target(&entry, key, &req, None).is_err());
    }

    #[test]
    fn statement_placeholders_are_direct_and_do_not_use_other_open_problems() {
        let s = setup(&[]);
        for mode in ["closed", "indirect", "both"] {
            let mut w = sub(&["sorryAx", "open_problem", "lib_thm"]);
            let p = w.c("P", &[]);
            let other = w.c("open_problem", &[]);
            let sorry = w.c("sorryAx", &[]);
            let value = match mode {
                "closed" => w.c("lib_thm", &[]),
                "indirect" => other,
                _ => w.e(format!(r#""app":{{"arg":{other},"fn":{sorry}}}"#)),
            };
            w.thm("st", &[], p, value);
            let mut req = s.request(&w.finish());
            req.statements = vec!["st".into()];
            assert_eq!(
                refused(&read(&req, &InMemoryRegistry::default())),
                ("axiom_not_allowed", Some("st"))
            );
        }
    }

    #[test]
    fn a_statement_entry_whose_statement_rests_on_sorry_is_refused() {
        let s = setup(&[]);
        let mut w = sub(&["sorryAx"]);
        let prop = w.prop();
        let g_ty = w.pi("n", "default", prop, prop);
        w.ext("g", &[], g_ty);
        let g = w.c("g", &[]);
        let so = w.c("sorryAx", &[]);
        let ty = w.e(format!(r#""app":{{"arg":{so},"fn":{g}}}"#));
        w.thm("st", &[], ty, so);
        let mut req = s.request(&w.finish());
        req.statements = vec!["st".into()];
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::default())),
            ("axiom_not_allowed", Some("st"))
        );
    }

    #[test]
    fn statement_entries_must_be_theorems_and_all_must_name_the_exports_own() {
        let s = setup(&[]);
        let mut w = sub(&[]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        w.def("d", &[], prop, p);
        let mut req = s.request(&w.finish());
        req.statements = vec!["d".into()];
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::default())),
            ("declaration_kind", Some("d"))
        );
        // A definition whose `all` names a constant the export does not declare.
        let mut w = sub(&[]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        let n = w.name("d");
        let ghost = w.name("ghost");
        w.raw(&format!(
            r#"{{"def":{{"all":[{n},{ghost}],"hints":{{"regular":1}},"levelParams":[],"name":{n},"safety":"safe","type":{prop},"value":{p}}}}}"#
        ));
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("export_malformed", Some("d"))
        );
    }

    #[test]
    fn imports_over_the_limit_or_of_the_modules_own_name_are_refused() {
        let s = setup(&[]);
        let many: Vec<String> = (0..=MAX_IMPORTS).map(|k| format!("M{k}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let w = W::delta("Sub", &many);
        assert_eq!(refused(&s.read(&w.finish())).0, "export_too_large");
        // A module that imports itself, and one named as a library module.
        let w = W::delta("Sub", &["Lib", "Sub"]);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("export_malformed", Some("Sub"))
        );
        let w = W::delta("Lib", &["Lib"]);
        assert_eq!(refused(&s.read(&w.finish())).0, "export_malformed");
        let w = W::delta("Lib", &[]);
        assert_eq!(refused(&s.read(&w.finish())), ("name_taken", Some("Lib")));
        // A registry import that carries a library module's name.
        let reg = InMemoryRegistry::new([registry_module(None)]);
        let mut req = s.request(&W::delta("Sub", &["Lib"]).finish());
        req.registry_imports.insert("Lib".into(), "h-r".into());
        assert_eq!(refused(&read(&req, &reg)), ("ambiguous_name", Some("Lib")));
    }

    #[test]
    fn an_extern_with_other_universe_parameters_is_an_environment_mismatch() {
        let s = setup(&[]);
        let mut w = W::delta("Sub", &["Lib"]);
        let prop = w.prop();
        // P's type is Prop either way; only its universe parameters differ.
        w.ext("P", &["u"], prop);
        let p = w.c("P", &[]);
        w.def("d", &[], prop, p);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("environment_mismatch", Some("P"))
        );
    }

    #[test]
    fn names_longer_than_the_limit_are_refused() {
        let s = setup(&[]);
        let mut w = sub(&[]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        w.def(&"x".repeat(MAX_NAME_BYTES + 1), &[], prop, p);
        assert_eq!(refused(&s.read(&w.finish())).0, "export_too_large");
    }

    #[test]
    fn two_own_constants_that_print_alike_are_refused() {
        let s = setup(&[]);
        let mut w = sub(&[]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        w.def("foo", &[], prop, p);
        w.def("_private.Sub.0.foo", &[], prop, p);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("display_name_taken", Some("_private.Sub.0.foo"))
        );
    }

    /// Departure 1, as the owner accepted it on 19 Dec 2026: a realized private constant reads
    /// when it is the same declaration as the library constant it prints as, a definition too, and
    /// every name it mentions resolves to one declaration across the whole image.
    #[test]
    fn a_realized_private_constant_must_be_the_same_declaration_over_names_that_resolve_once() {
        let s = setup(&[]);
        // A definition, the same as the library's private helper.
        let mut w = sub(&[]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        w.def("_private.Sub.0.helper", &[], prop, p);
        let r = reading(s.read(&w.finish()));
        assert_eq!(r.declarations[0].display, "helper");
        // The same type and value as the library's theorem `secret`, as a definition: refused.
        let mut w = sub(&["propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        w.def("_private.Sub.0.secret", &[], p, pe);
        assert_eq!(
            refused(&s.read(&w.finish())),
            ("display_name_taken", Some("_private.Sub.0.secret"))
        );
        // The same as the library's usesQm: read while Qm resolves once in the whole image.
        let realize = || {
            let mut w = sub(&["propext"]);
            let prop = w.prop();
            w.ext("Qm", &[], prop);
            let q = w.c("Qm", &[]);
            let pe = w.c("propext", &[]);
            w.thm("_private.Sub.0.usesQm", &[], q, pe);
            w.finish()
        };
        reading(s.read(&realize()));
        // Another module of the image declares Qm otherwise. Sub's closure does not reach it, but
        // the hashes name Qm, so the page could print a statement about the other Qm.
        let mut other = W::delta("Lib2", &[]);
        let prop = other.prop();
        let b0 = other.bvar(0);
        let id = other.lam("a", "default", prop, b0);
        let arrow = other.pi("a", "default", prop, prop);
        other.def("Qm", &[], arrow, id);
        let s2 = setup(&[other.finish()]);
        assert_eq!(
            refused(&s2.read(&realize())),
            ("display_name_taken", Some("_private.Sub.0.usesQm"))
        );
    }

    #[test]
    fn a_library_definition_that_mentions_reduce_bool_is_refused_where_it_is_used() {
        let s = setup(&[]);
        let mut w = sub(&["propext"]);
        let prop = w.prop();
        w.ext("viaReduce", &[], prop);
        let v = w.c("viaReduce", &[]);
        let pe = w.c("propext", &[]);
        w.thm("t", &[], v, pe);
        assert_eq!(refused(&s.read(&w.finish())), ("native_decide", Some("t")));
    }

    #[test]
    fn names_the_namespace_binds_are_taken_unless_by_the_same_entry() {
        let s = setup(&[]);
        let mut w = sub(&["propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        w.thm("sol", &[], p, pe);
        let export = w.finish();
        let key = reading(s.read(&export)).entries[0].entry_sha256.clone();
        let mut req = s.request(&export);
        req.namespace.insert("sol".into(), "0".repeat(64));
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::default())),
            ("name_taken", Some("sol"))
        );
        // The same entry again: read.
        req.namespace.insert("sol".into(), key);
        reading(read(&req, &InMemoryRegistry::default()));
        // A new name that prints as a name the namespace binds.
        let mut w = sub(&["propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        w.thm("_private.Sub.0.bound", &[], p, pe);
        let mut req = s.request(&w.finish());
        req.namespace.insert("bound".into(), "1".repeat(64));
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::default())),
            ("display_name_taken", Some("_private.Sub.0.bound"))
        );
    }

    #[test]
    fn registry_closures_that_clash_or_reach_outside_the_image_are_refused() {
        let s = setup(&[]);
        // An imported entry that carries a library name, not as a copy.
        let mut m = registry_module(None);
        m.entries[0].name = "lib_thm".into();
        let mut req = s.request(&sub_importing_r("open_q"));
        req.registry_imports.insert("R".into(), "h-r".into());
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::new([m]))),
            ("name_taken", Some("lib_thm"))
        );
        // Two registry modules that declare one name, not as copies alike.
        let r = registry_module(None);
        let mut r2 = registry_module(None);
        r2.hash = "h-r2".into();
        r2.module = "R2".into();
        r2.entries[0].statement_sha256 = "f".repeat(64);
        let mut w = W::delta("Sub", &["Lib", "R", "R2"]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        w.ext("P", &[], prop);
        w.def("d", &[], prop, p);
        let mut req = s.request(&w.finish());
        req.registry_imports.insert("R".into(), "h-r".into());
        req.registry_imports.insert("R2".into(), "h-r2".into());
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::new([r.clone(), r2]))),
            ("ambiguous_name", Some("r_thm"))
        );
        // A registry module that imports a library module this image does not have.
        let mut r3 = registry_module(None);
        r3.library_imports.push("Nope".into());
        let mut req = s.request(&sub_importing_r("r_thm"));
        req.registry_imports.insert("R".into(), "h-r".into());
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::new([r3]))).0,
            "environment_mismatch"
        );
        // A new private name that prints as an imported entry.
        let mut w = W::delta("Sub", &["Lib", "R"]);
        let prop = w.prop();
        w.ext("P", &[], prop);
        let p = w.c("P", &[]);
        w.def("_private.Sub.0.r_thm", &[], prop, p);
        let mut req = s.request(&w.finish());
        req.registry_imports.insert("R".into(), "h-r".into());
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::new([r]))),
            ("display_name_taken", Some("_private.Sub.0.r_thm"))
        );
    }

    #[test]
    fn statements_that_print_to_more_than_the_limit_are_refused() {
        let s = setup(&[]);
        let mut w = sub(&["propext"]);
        let prop = w.prop();
        let mut h4_ty = prop;
        for _ in 0..4 {
            h4_ty = w.pi("a", "default", prop, h4_ty);
        }
        w.ext("h4", &[], h4_ty);
        w.ext(&LONG_NAME, &[], prop);
        let long = w.c(&LONG_NAME, &[]);
        let mut ty = w.c("h4", &[]);
        for _ in 0..4 {
            ty = w.e(format!(r#""app":{{"arg":{long},"fn":{ty}}}"#));
        }
        let pe = w.c("propext", &[]);
        // Each prints to some 16,000 bytes; 600 of them to more than 8 MiB.
        let n = (MAX_STATEMENT_BYTES / 16_000 + 75) as usize;
        for k in 0..n {
            w.thm(&format!("long{k:04}"), &[], ty, pe);
        }
        assert_eq!(refused(&s.read(&w.finish())).0, "export_too_large");
    }

    #[test]
    fn a_registry_module_recorded_as_a_library_module_is_refused() {
        let s = setup(&[]);
        let mut r = registry_module(None);
        r.registry_imports = vec!["h-x".into()];
        let mut x = registry_module(None);
        x.hash = "h-x".into();
        x.module = "Lib".into();
        x.entries.clear();
        let mut req = s.request(&sub_importing_r("r_thm"));
        req.registry_imports.insert("R".into(), "h-r".into());
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::new([r, x]))),
            ("ambiguous_name", Some("Lib"))
        );
    }

    /// A made-up export at the reader's limits at once, with `shared` applications in a proof
    /// every declaration shares: 20,000 declarations, an export of some 16 MiB, statements of
    /// some 8 MB, and one expression nested 9,999 deep.
    fn at_the_limits(shared: usize) -> String {
        let mut w = sub(&["propext"]);
        let prop = w.prop();
        let mut h4_ty = prop;
        for _ in 0..4 {
            h4_ty = w.pi("a", "default", prop, h4_ty);
        }
        w.ext("h4", &[], h4_ty);
        let g_ty = w.pi("n", "default", prop, prop);
        w.ext("g", &[], g_ty);
        let g = w.c("g", &[]);
        let p = w.c("P", &[]);
        // A statement of some 400 bytes: h4 applied to four names of 96 bytes.
        let names: Vec<String> = (0..4).map(|k| format!("{}{k}", "s".repeat(95))).collect();
        let mut ty = w.c("h4", &[]);
        for n in &names {
            w.def(n, &[], prop, p);
            let c = w.c(n, &[]);
            ty = w.e(format!(r#""app":{{"arg":{c},"fn":{ty}}}"#));
        }
        let mut proof = w.c("propext", &[]);
        for _ in 0..shared {
            proof = w.e(format!(r#""app":{{"arg":{proof},"fn":{g}}}"#));
        }
        let declarations = MAX_DECLARATIONS as usize - names.len() - 1;
        for k in 0..declarations {
            // A distinct literal of 620 bytes in each proof fills the export's bytes.
            let lit = w.e(format!(r#""strVal":"{k:0620}""#));
            let v = w.e(format!(r#""app":{{"arg":{lit},"fn":{proof}}}"#));
            w.thm(&format!("t{k:05}"), &[], ty, v);
        }
        let mut deep = p;
        for _ in 0..(MAX_DEPTH - 2) {
            deep = w.e(format!(r#""app":{{"arg":{deep},"fn":{g}}}"#));
        }
        w.thm("deep", &[], p, deep);
        w.finish()
    }

    /// How long readings at the limits take in this process: one that reads, and one whose
    /// declarations share so much that its entries go over [`MAX_ENTRY_BYTES`]. With
    /// `QED_DELTA_LIMITS_DIR` set it leaves the table and the first export there, so that CI
    /// reads it again in an analysis child with its limits (scripts/export-delta-check.sh). Run it
    /// with `cargo test --release -p qed-verify --lib at_the_limits -- --ignored --nocapture`.
    #[test]
    #[ignore = "writes exports of some 16 MiB; CI runs it to measure"]
    fn a_reading_at_the_limits_stays_within_its_cpu() {
        let s = setup(&[]);
        let text = at_the_limits(30);
        let req = s.request(&text);
        let started = std::time::Instant::now();
        let r = reading(read(&req, &InMemoryRegistry::default()));
        let took = started.elapsed();
        eprintln!(
            "read in process in {took:?}: export {} bytes, {} declarations, walked {}, statements {} bytes, entries {} bytes, deepest {}, canonical {} bytes, reading {} bytes",
            text.len(),
            r.declarations.len(),
            r.walked,
            r.statement_bytes,
            r.entry_bytes,
            r.max_depth,
            r.canonical.bytes,
            serde_json::to_vec(&r).unwrap().len()
        );
        assert!(took.as_secs() < CPU_SECONDS, "{took:?}");
        if let Ok(dir) = std::env::var("QED_DELTA_LIMITS_DIR") {
            let dir = PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::copy(&s.table, dir.join("table")).unwrap();
            std::fs::write(dir.join("export.ndjson"), &text).unwrap();
            std::fs::write(dir.join("environment"), ENV).unwrap();
        }
        let shared = at_the_limits(150);
        let started = std::time::Instant::now();
        let o = s.read(&shared);
        let took = started.elapsed();
        eprintln!("refused in process in {took:?}: {o:?}");
        assert_eq!(refused(&o).0, "export_too_large");
        assert!(took.as_secs() < CPU_SECONDS, "{took:?}");
    }

    #[test]
    fn a_safe_non_prop_definition_is_an_import_only() {
        let s = setup(&[]);
        let mut w = sub(&[]);
        let prop = w.prop();
        let ty = w.pi("p", "default", prop, prop);
        let b = w.bvar(0);
        let value = w.lam("p", "default", prop, b);
        w.def("fcPropIdentity", &[], ty, value);
        let mut req = s.request(&w.finish());
        let r = reading(read(&req, &InMemoryRegistry::default()));
        let rows = std::fs::read_to_string(req.entries_out.as_ref().unwrap()).unwrap();
        let row: serde_json::Value = serde_json::from_str(&rows).unwrap();
        let entry = serde_json::from_value(row["entry"].clone()).unwrap();
        let key = &r.entries[0].entry_sha256;
        assert!(RegistryEntry::from_target(&entry, key, &req, None).is_err());
        let helper = RegistryEntry::from_stored(&entry, key, &req, None, true).unwrap();
        assert_eq!(helper.name, "fcPropIdentity");
        assert!(helper.statement_sha256.is_empty());
        req.target = Some(Target {
            name: "fcPropIdentity".into(),
            expected: vec!["sol".into()],
            disproof: false,
            allow_disproof: true,
        });
        assert!(RegistryEntry::from_stored(&entry, key, &req, None, true).is_err());
    }

    #[test]
    fn named_proposition_pins_its_constant_and_closure_never_prop() {
        let s = setup(&[]);
        let mut w = sub(&[]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        w.def("H", &[], prop, p);
        let source = s.request(&w.finish());
        let r = reading(read(&source, &InMemoryRegistry::default()));
        let rows = std::fs::read_to_string(source.entries_out.as_ref().unwrap()).unwrap();
        let row: serde_json::Value = serde_json::from_str(&rows).unwrap();
        let entry = serde_json::from_value(row["entry"].clone()).unwrap();
        let h =
            RegistryEntry::from_target(&entry, &r.entries[0].entry_sha256, &source, None).unwrap();
        assert!(!h.statement);
        let check = |target: RegistryEntry, prove_prop: bool| {
            let mut module = registry_module(None);
            module.entries = vec![target];
            let mut proof = W::delta("Sub", &["Lib", "R"]);
            let prop = proof.prop();
            proof.ext("H", &[], prop);
            proof.ext("propext", &[], prop);
            let pe = proof.c("propext", &[]);
            let ty = if prove_prop { prop } else { proof.c("H", &[]) };
            proof.thm("sol", &[], ty, pe);
            let mut req = s.request(&proof.finish());
            req.registry_imports.insert("R".into(), "h-r".into());
            req.target = Some(Target {
                name: "H".into(),
                expected: vec!["sol".into()],
                disproof: false,
                allow_disproof: false,
            });
            reading(read(&req, &InMemoryRegistry::new([module])))
                .pin
                .unwrap()
                .holds
        };
        assert!(check(h.clone(), false));
        assert!(!check(h.clone(), true));
        let mut other = h;
        other.closure_sha256 = "b".repeat(64);
        assert!(!check(other, false));
    }

    #[test]
    fn stored_theorems_keep_the_statement_out_of_the_proof_closure() {
        let s = setup(&[]);
        let mut w = sub(&["sorryAx", "propext"]);
        let p = w.c("P", &[]);
        let pe = w.c("propext", &[]);
        let so = w.c("sorryAx", &[]);
        w.thm("r_thm", &[], p, pe);
        w.thm("open_q", &[], p, so);
        let mut source = s.request(&w.finish());
        source.statements = vec!["open_q".into()];
        let r = reading(read(&source, &InMemoryRegistry::default()));
        let rows = std::fs::read_to_string(source.entries_out.as_ref().unwrap()).unwrap();
        assert_eq!(rows.lines().count(), 2);
        let mut module = registry_module(None);
        module.entries = rows
            .lines()
            .zip(&r.entries)
            .map(|(line, summary)| {
                let row: serde_json::Value = serde_json::from_str(line).unwrap();
                let entry = serde_json::from_value(row["entry"].clone()).unwrap();
                RegistryEntry::from_target(&entry, &summary.entry_sha256, &source, None).unwrap()
            })
            .collect();
        let reg = InMemoryRegistry::new([module]);
        let mut proof = s.request(&sub_importing_r("r_thm"));
        proof.registry_imports.insert("R".into(), "h-r".into());
        proof.target = Some(Target {
            name: "open_q".into(),
            expected: vec!["sol".into()],
            disproof: false,
            allow_disproof: false,
        });
        let result = reading(read(&proof, &reg));
        assert!(result.pin.unwrap().holds);
        assert_eq!(result.declarations[0].axioms, ["propext"]);
        let mut misuse = s.request(&sub_importing_r("open_q"));
        misuse.registry_imports = proof.registry_imports;
        assert_eq!(
            refused(&read(&misuse, &reg)),
            ("axiom_not_allowed", Some("open_q"))
        );
    }

    #[test]
    fn registry_entries_resolve_through_the_registry() {
        let s = setup(&[]);
        let reg = InMemoryRegistry::new([registry_module(None)]);
        let mut req = s.request(&sub_importing_r("r_thm"));
        req.registry_imports.insert("R".into(), "h-r".into());
        let r = reading(read(&req, &reg));
        assert_eq!(r.registry_modules, vec!["h-r".to_string()]);
        assert_eq!(r.direct_imports, ["Lib", "R"]);
        assert_eq!(r.declarations[0].axioms, vec!["propext".to_string()]);
        // Pinned against the statement entry.
        req.target = Some(Target {
            name: "open_q".into(),
            expected: vec!["sol".into()],
            disproof: false,
            allow_disproof: false,
        });
        assert!(reading(read(&req, &reg)).pin.unwrap().holds);
        // A statement entry is never a dependency.
        let mut req2 = s.request(&sub_importing_r("open_q"));
        req2.registry_imports.insert("R".into(), "h-r".into());
        assert_eq!(
            refused(&read(&req2, &reg)),
            ("axiom_not_allowed", Some("open_q"))
        );
        // An entry that does not count, an import under another name, a module not visible.
        let not = InMemoryRegistry::new([registry_module(Some("a defect record".into()))]);
        assert_eq!(refused(&read(&req, &not)).0, "entry_not_counted");
        let mut renamed = registry_module(None);
        renamed.module = "R2".into();
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::new([renamed]))),
            ("unresolved_name", Some("R"))
        );
        assert_eq!(
            refused(&read(&req, &InMemoryRegistry::default())),
            ("unresolved_name", Some("R"))
        );
        // A new name an entry has.
        let mut w = W::delta("Sub", &["Lib", "R"]);
        let prop = w.prop();
        w.ext("P", &[], prop);
        let p = w.c("P", &[]);
        w.ext("propext", &[], prop);
        let pe = w.c("propext", &[]);
        w.thm("r_thm", &[], p, pe);
        let mut req3 = s.request(&w.finish());
        req3.registry_imports.insert("R".into(), "h-r".into());
        assert_eq!(refused(&read(&req3, &reg)), ("name_taken", Some("r_thm")));
        // The closure's sizes count against decision 1's caps.
        let mut big = registry_module(None);
        big.bytes = MAX_EXPORT_BYTES;
        let o = read(&req, &InMemoryRegistry::new([big]));
        assert_eq!(refused(&o).0, "registry_closure_too_large", "{o:?}");
    }

    #[test]
    fn a_table_of_another_lean_build_is_a_fault() {
        let s = setup(&[]);
        let mut req = s.request(&sub(&[]).finish());
        req.lean_githash = "def".into();
        assert!(matches!(
            read(&req, &InMemoryRegistry::default()),
            Outcome::Fault { .. }
        ));
    }

    #[test]
    fn a_table_of_another_image_is_a_fault_not_a_refusal() {
        let s = setup(&[]);
        let mut req = s.request(&sub(&[]).finish());
        req.image = "ghcr.io/test/env@sha256:11".into();
        assert!(matches!(
            read(&req, &InMemoryRegistry::default()),
            Outcome::Fault { .. }
        ));
    }
}
