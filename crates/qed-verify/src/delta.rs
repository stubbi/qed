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
use crate::export::{Export, ExportError, ExternFacts, Kind, Limits, NamePart, hx};
use crate::name_table::{Decl, Resolution, Table, resolve};
use crate::pretty;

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
/// The reader's CPU in the analysis child (ADR 0056, decision 1).
pub const CPU_SECONDS: u64 = 5;

/// The axioms a new declaration's closure may rest on (decision 4).
pub const ALLOWED_AXIOMS: [&str; 3] = ["propext", "Classical.choice", "Quot.sound"];
/// The axioms `native_decide` rests on before v4.36.
const NATIVE_AXIOMS: [&str; 2] = ["Lean.ofReduceBool", "Lean.ofReduceNat"];
/// Constants a declaration may not mention at all.
const NATIVE_CONSTANTS: [&str; 2] = ["Lean.reduceBool", "Lean.reduceNat"];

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
}

/// What the reader is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaRequest {
    /// The submitted delta export.
    pub export: PathBuf,
    /// The library name table of the environment's image.
    pub table: PathBuf,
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
    /// The submission's theorems that are statement entries (decision 3).
    #[serde(default)]
    pub statements: Vec<String>,
    #[serde(default)]
    pub target: Option<Target>,
    /// Where to write the canonical export.
    #[serde(default)]
    pub canonical_out: Option<PathBuf>,
}

/// A refusal at intake (docs/export-format.md, "The reading").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub constant: Option<String>,
}

fn refuse(code: &str, message: impl Into<String>) -> Refusal {
    Refusal {
        code: code.into(),
        message: message.into(),
        constant: None,
    }
}

fn refuse_at(code: &str, constant: &str, message: impl Into<String>) -> Refusal {
    Refusal {
        code: code.into(),
        message: message.into(),
        constant: Some(constant.into()),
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
    /// The header's imports that are library modules, and the registry modules of the closure.
    pub library_imports: Vec<String>,
    pub registry_modules: Vec<String>,
    pub export_sha256: String,
    pub export_bytes: u64,
    pub canonical: CanonicalRef,
    pub declarations: Vec<Declared>,
    #[serde(default)]
    pub pin: Option<Pin>,
    /// The deepest expression of the export.
    pub max_depth: u64,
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
fn same_as_library(decls: &[Decl], lps: &[String], ty: &str, value: Option<&str>) -> bool {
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
    let file = std::fs::File::open(&req.export)
        .map_err(|e| Stop::Fault(format!("{}: {e}", req.export.display())))?;
    let limits = Limits {
        max_bytes: MAX_EXPORT_BYTES,
        max_line_bytes: MAX_LINE_BYTES,
    };
    let mut x = match Export::parse(file, limits) {
        Ok(x) => x,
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
            let display = pretty::display_name(&c.name);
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
            // nothing false; any other clash is refused.
            let realized = display != c.name
                && !clashing.is_empty()
                && same_declaration(
                    &clashing,
                    c.kind,
                    &c.level_params,
                    &hx(&x.type_hash(c)),
                    x.value_hash(c).map(|v| hx(&v)).as_deref(),
                );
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
    let canonical = canonical::write(&x, &units, &req.lean_version, &req.lean_githash);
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
    if let Some(out) = &req.canonical_out {
        std::fs::write(out, &canonical.bytes)
            .map_err(|e| Stop::Fault(format!("writing {}: {e}", out.display())))?;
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
    let mut declarations = Vec::with_capacity(own.len());
    for &i in &own {
        let c = &x.consts[i];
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
            statement: pretty::type_text_trusted(&x, i, &run, &trusted),
        });
    }

    let pin = match &req.target {
        None => None,
        Some(t) => Some(pin(&x, t, &entries, &table, &closure, &copies).map_err(Stop::Fault)?),
    };

    Ok(Reading {
        schema: SCHEMA.into(),
        module: header.module.clone(),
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
        pin,
        max_depth,
        left_out_unsafe,
    })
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
    copies: &HashMap<usize, bool>,
) -> Result<Pin, String> {
    let fail = |declaration: Option<String>, reason: String| Pin {
        target: t.name.clone(),
        disproof: t.disproof,
        declaration,
        holds: false,
        reason,
    };
    // The target's statement and universe parameters, from the entry or the library, never from
    // the submission.
    let (lps, statement) = match entries.get(&t.name) {
        Some(e) => (e.level_params.clone(), e.statement_sha256.clone()),
        None => {
            let Some(line) = table.lookup(&t.name)? else {
                return Ok(fail(
                    None,
                    format!(
                        "{} is neither in the library image nor an imported entry",
                        t.name
                    ),
                ));
            };
            let d = match resolve(&line.decls, closure) {
                Resolution::One(d) => d,
                _ => match resolve(&line.decls, &vec![true; table.modules.len()]) {
                    Resolution::One(d) => d,
                    _ => {
                        return Ok(fail(
                            None,
                            format!("the library image declares {} more than one way", t.name),
                        ));
                    }
                },
            };
            (d.level_params, d.statement)
        }
    };
    let Some((name, i)) = t.expected.iter().find_map(|n| {
        x.index_of(n)
            .filter(|&i| x.consts[i].kind != Kind::Extern && copies.get(&i) != Some(&true))
            .map(|i| (n.clone(), i))
    }) else {
        return Ok(fail(
            None,
            "the submission declares none of the expected names".into(),
        ));
    };
    if x.consts[i].kind != Kind::Thm {
        return Ok(fail(
            Some(name.clone()),
            format!("{name} is a {}, not a theorem", x.consts[i].kind.as_str()),
        ));
    }
    let found = if t.disproof {
        x.negated_statement_hash_as(i, &lps)
    } else {
        x.statement_hash_as(i, &lps)
    };
    let holds = found.is_some_and(|h| hx(&h) == statement);
    Ok(Pin {
        target: t.name.clone(),
        disproof: t.disproof,
        declaration: Some(name.clone()),
        holds,
        reason: if holds {
            String::new()
        } else if t.disproof {
            format!("{name} does not state Not of what {} states", t.name)
        } else {
            format!("{name} does not state what {} states", t.name)
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::testing::W;

    const IMAGE: &str = "ghcr.io/test/env@sha256:00";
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
        w.thm("_private.Lib.0.secret", &[], p, propext);
        let _ = ty1;
        w
    }

    struct Setup {
        dir: tempfile::TempDir,
        table: PathBuf,
    }

    fn setup(extra: &[String]) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("table");
        let mut stream = lib().finish();
        for e in extra {
            stream.push_str(e);
        }
        let f = std::fs::File::create(&table).unwrap();
        crate::name_table::build(stream.as_bytes(), IMAGE, ENV, Limits::default(), f).unwrap();
        Setup { dir, table }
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
                image: IMAGE.into(),
                environment: ENV.into(),
                lean_version: "4.33.1".into(),
                lean_githash: "abc".into(),
                registry_imports: BTreeMap::new(),
                registry: vec![],
                statements: vec![],
                target: None,
                canonical_out: Some(self.dir.path().join("canonical.ndjson")),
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
        });
        req.canonical_out = None;
        let pin = reading(read(&req, &InMemoryRegistry::default()))
            .pin
            .unwrap();
        assert!(!pin.holds);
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

    #[test]
    fn registry_entries_resolve_through_the_registry() {
        let s = setup(&[]);
        let reg = InMemoryRegistry::new([registry_module(None)]);
        let mut req = s.request(&sub_importing_r("r_thm"));
        req.registry_imports.insert("R".into(), "h-r".into());
        let r = reading(read(&req, &reg));
        assert_eq!(r.registry_modules, vec!["h-r".to_string()]);
        assert_eq!(r.declarations[0].axioms, vec!["propext".to_string()]);
        // Pinned against the statement entry.
        req.target = Some(Target {
            name: "open_q".into(),
            expected: vec!["sol".into()],
            disproof: false,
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
