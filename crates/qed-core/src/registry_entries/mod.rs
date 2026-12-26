//! Registry entries and registry modules (ADR 0056, decision 6): what a run of the `export` kind
//! leaves for later submissions to import, the closure limit read at intake (decision 1), and the
//! rule that decides whether an entry counts in an environment (decisions 6 and 13, in
//! [`counting`]).
//!
//! An entry is one Lean declaration that every counted kernel of its run accepted: a definition,
//! a theorem, an opaque, or an inductive block with its constructors and recursors. A mutual
//! block is one entry, as `closure_sha256` hashes one. Its key, `entry_sha256`, is the SHA-256 of
//! the canonical JSON of [`ENTRY_SCHEMA`]. A run's entries form a registry module, whose hash is
//! the SHA-256 of the canonical JSON of [`MODULE_SCHEMA`]. Later submissions import registry
//! modules by hash, under the Lean module name the module records.
//!
//! Everything here is pure. The records, the lookups and the scopes are in
//! `db::registry_entries`. Nothing reads or writes them unless `QED_EXPORT_CHECKS` names the
//! environment ([`ExportChecks`]), and it names none until ADR 0056's qualification gate passes.

// The facts counting reads are filled from the database, so they are unused without `db`.
#[cfg_attr(not(feature = "db"), allow(dead_code))]
pub mod counting;

use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::canonical;
use crate::listing::STANDARD_AXIOMS;
use crate::module::is_sha256;

/// The schema of an entry's key.
pub const ENTRY_SCHEMA: &str = "qed.entry/v1";
/// The schema of a registry module's hash.
pub const MODULE_SCHEMA: &str = "qed.registry-module/v1";
/// The setting that names the environments this path serves, separated by commas.
pub const EXPORT_CHECKS_VAR: &str = "QED_EXPORT_CHECKS";
/// The axiom only a statement entry's value may rest on.
pub const SORRY_AXIOM: &str = "sorryAx";

/// The longest Lean module name, environment id, image reference and canonical form name taken.
pub const MAX_NAME_BYTES: usize = 512;
/// The longest declaration name taken.
pub const MAX_CONSTANT_BYTES: usize = 4096;
/// The longest namespace.
pub const MAX_NAMESPACE_BYTES: usize = 255;

/// What a kind of declaration an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Definition,
    Theorem,
    Opaque,
    Inductive,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::Definition => "definition",
            EntryKind::Theorem => "theorem",
            EntryKind::Opaque => "opaque",
            EntryKind::Inductive => "inductive",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "definition" => EntryKind::Definition,
            "theorem" => EntryKind::Theorem,
            "opaque" => EntryKind::Opaque,
            "inductive" => EntryKind::Inductive,
            _ => return None,
        })
    }
}

/// What kind of constant one name of an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstantKind {
    Definition,
    Theorem,
    Opaque,
    Inductive,
    Constructor,
    Recursor,
}

impl ConstantKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ConstantKind::Definition => "definition",
            ConstantKind::Theorem => "theorem",
            ConstantKind::Opaque => "opaque",
            ConstantKind::Inductive => "inductive",
            ConstantKind::Constructor => "constructor",
            ConstantKind::Recursor => "recursor",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "definition" => ConstantKind::Definition,
            "theorem" => ConstantKind::Theorem,
            "opaque" => ConstantKind::Opaque,
            "inductive" => ConstantKind::Inductive,
            "constructor" => ConstantKind::Constructor,
            "recursor" => ConstantKind::Recursor,
            _ => return None,
        })
    }

    /// Whether a constant of this kind may be a name of an entry of `entry`.
    fn fits(self, entry: EntryKind) -> bool {
        match entry {
            EntryKind::Inductive => matches!(
                self,
                ConstantKind::Inductive | ConstantKind::Constructor | ConstantKind::Recursor
            ),
            EntryKind::Definition => self == ConstantKind::Definition,
            EntryKind::Theorem => self == ConstantKind::Theorem,
            EntryKind::Opaque => self == ConstantKind::Opaque,
        }
    }
}

/// One name an entry adds, with the hashes the reader compares a client's types with and finds a
/// statement by (`docs/verification.md`, "Hashes").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Constant {
    pub name: String,
    pub kind: ConstantKind,
    pub type_sha256: String,
    /// For definitions, theorems and opaques.
    pub value_sha256: Option<String>,
    /// For theorems.
    pub statement_sha256: Option<String>,
}

/// A constant of the library image an entry refers to, as the reader resolved it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LibraryRef {
    pub module: String,
    pub name: String,
    pub closure_sha256: String,
}

/// An entry as the run that checked it gives it to the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The environment the run checked it in.
    pub environment: String,
    pub kind: EntryKind,
    /// Universe parameter names, in order.
    pub levels: Vec<String>,
    /// Every name the entry adds, its main name first.
    pub constants: Vec<Constant>,
    /// The version of the canonical form its lines are in, such as `qed.canonical-export/v1`.
    pub form: String,
    /// The entry's lines in that form: what each counted kernel reads and writes back.
    pub lines: String,
    /// Every library constant it refers to, as resolved.
    pub library: Vec<LibraryRef>,
    /// The key of every entry it refers to: an imported entry's, or an earlier entry's of the
    /// same submission.
    pub entries: Vec<String>,
    /// The SHA-256 of the closure of its main constant, as the reader computed it.
    pub closure_sha256: String,
    /// The axioms its closure rests on.
    pub axioms: Vec<String>,
    /// A theorem from a challenge's `statements` whose value is `sorry` (ADR 0056, decision 3): a
    /// target, never a dependency.
    pub statement: bool,
    /// A theorem the same, value included, as a library theorem of its name (ADR 0056, decision 2).
    pub copy: bool,
}

impl Entry {
    /// The SHA-256 of the entry's lines.
    pub fn lines_sha256(&self) -> String {
        crate::sha256_hex(self.lines.as_bytes())
    }

    /// The canonical JSON of `qed.entry/v1`: the environment, the kind, the universe parameters,
    /// every name with its kind and its type, value and statement hashes, the lines (which hold
    /// the type, the value and the inductive block, binder names and kinds included) by the form
    /// they are in and their SHA-256, every constant they refer to as resolved (a library constant
    /// by module, name and `closure_sha256`, an entry by its key), `closure_sha256`, the axioms,
    /// and whether it is a statement entry or a copy. Library constants are sorted by name,
    /// entries and axioms are sets. So everything the reader and the kernels read of a stored
    /// entry is under its key, and a stored entry whose fields changed no longer hashes to it.
    pub fn key_json(&self) -> Value {
        let mut library = self.library.clone();
        library.sort_by(|a, b| a.name.cmp(&b.name).then(a.module.cmp(&b.module)));
        let entries: BTreeSet<&String> = self.entries.iter().collect();
        let axioms: BTreeSet<&String> = self.axioms.iter().collect();
        json!({
            "schema": ENTRY_SCHEMA,
            "environment": self.environment,
            "kind": self.kind.as_str(),
            "levels": self.levels,
            "constants": self.constants.iter().map(|c| json!({
                "name": c.name,
                "kind": c.kind.as_str(),
                "type_sha256": c.type_sha256,
                "value_sha256": c.value_sha256,
                "statement_sha256": c.statement_sha256,
            })).collect::<Vec<_>>(),
            "form": self.form,
            "lines_sha256": self.lines_sha256(),
            "closure_sha256": self.closure_sha256,
            "axioms": axioms,
            "statement": self.statement,
            "copy": self.copy,
            "library": library.iter().map(|r| json!({
                "module": r.module,
                "name": r.name,
                "closure_sha256": r.closure_sha256,
            })).collect::<Vec<_>>(),
            "entries": entries,
        })
    }

    /// `entry_sha256`.
    pub fn key(&self) -> String {
        // Strings, nulls, booleans and arrays of them only: canonical JSON refuses nothing here.
        canonical::sha256_of(&self.key_json()).unwrap_or_default()
    }

    /// How many lines its canonical form has.
    pub fn line_count(&self) -> u64 {
        self.lines.lines().count() as u64
    }

    /// Why the registry cannot record this entry, for the worker's log; `None` when it can.
    pub fn problem(&self, limits: &Limits) -> Option<String> {
        if self.environment.is_empty() || self.environment.len() > MAX_NAME_BYTES {
            return Some("an entry's environment must be an environment id".into());
        }
        let main = self.constants.first().map_or("", |c| c.name.as_str());
        if self.constants.is_empty() {
            return Some("an entry adds at least one name".into());
        }
        for c in &self.constants {
            if let Some(p) = constant_problem(c, self.kind) {
                return Some(format!("{main}: {p}"));
            }
        }
        if self.kind == EntryKind::Inductive && self.constants[0].kind != ConstantKind::Inductive {
            return Some(format!("{main}: an inductive block starts with its type"));
        }
        if self
            .levels
            .iter()
            .any(|l| l.is_empty() || l.len() > MAX_NAME_BYTES)
        {
            return Some(format!(
                "{main}: a universe parameter name is empty or too long"
            ));
        }
        if self.form.is_empty() || self.form.len() > MAX_NAME_BYTES {
            return Some(format!("{main}: the canonical form's version is missing"));
        }
        if self.lines.is_empty() || self.lines.len() as u64 > limits.bytes {
            return Some(format!(
                "{main}: its lines must hold 1 to {} bytes",
                limits.bytes
            ));
        }
        if !is_sha256(&self.closure_sha256) {
            return Some(format!("{main}: closure_sha256 is not a SHA-256"));
        }
        if let Some(r) = self.library.iter().find(|r| {
            !is_sha256(&r.closure_sha256)
                || !is_library_module(&r.module)
                || r.name.is_empty()
                || r.name.len() > MAX_CONSTANT_BYTES
        }) {
            return Some(format!(
                "{main}: the library constant {} is malformed",
                r.name
            ));
        }
        let mut seen = HashSet::new();
        if let Some(r) = self.library.iter().find(|r| !seen.insert(&r.name)) {
            return Some(format!(
                "{main}: the library constant {} is named twice",
                r.name
            ));
        }
        if self.entries.iter().any(|e| !is_sha256(e)) {
            return Some(format!(
                "{main}: an entry it refers to is not named by its key"
            ));
        }
        if let Some(p) = self.axioms_problem() {
            return Some(format!("{main}: {p}"));
        }
        if self.statement && self.kind != EntryKind::Theorem {
            return Some(format!("{main}: only a theorem can be a statement entry"));
        }
        if self.copy && self.kind != EntryKind::Theorem {
            return Some(format!(
                "{main}: only a theorem can be a copy of a library theorem"
            ));
        }
        None
    }

    /// ADR 0056, decision 4: the standard three axioms, and `sorryAx` only for a statement entry,
    /// whose value is `sorry`.
    fn axioms_problem(&self) -> Option<String> {
        for a in &self.axioms {
            let allowed =
                STANDARD_AXIOMS.contains(&a.as_str()) || (self.statement && a == SORRY_AXIOM);
            if !allowed {
                return Some(format!(
                    "it rests on the axiom {a}, which this path refuses"
                ));
            }
        }
        if self.statement && !self.axioms.iter().any(|a| a == SORRY_AXIOM) {
            return Some("a statement entry's value is sorry, so it rests on sorryAx".into());
        }
        None
    }
}

fn constant_problem(c: &Constant, entry: EntryKind) -> Option<String> {
    if c.name.is_empty()
        || c.name.len() > MAX_CONSTANT_BYTES
        || c.name.chars().any(char::is_control)
    {
        return Some("a name is empty, too long or holds a control character".into());
    }
    if !c.kind.fits(entry) {
        return Some(format!(
            "{} is a {} in an entry of kind {}",
            c.name,
            c.kind.as_str(),
            entry.as_str()
        ));
    }
    if !is_sha256(&c.type_sha256) {
        return Some(format!("{}: type_sha256 is not a SHA-256", c.name));
    }
    let has_value = matches!(
        c.kind,
        ConstantKind::Definition | ConstantKind::Theorem | ConstantKind::Opaque
    );
    match &c.value_sha256 {
        Some(v) if has_value && is_sha256(v) => {}
        None if !has_value => {}
        _ => return Some(format!("{}: value_sha256 does not fit its kind", c.name)),
    }
    match &c.statement_sha256 {
        Some(s) if c.kind == ConstantKind::Theorem && is_sha256(s) => {}
        None if c.kind != ConstantKind::Theorem => {}
        _ => {
            return Some(format!(
                "{}: statement_sha256 does not fit its kind",
                c.name
            ));
        }
    }
    None
}

/// One import of a module's header: a module of the library image by name, or a registry module
/// by hash. A header keeps its order.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Import {
    Library(String),
    Registry(String),
}

impl Import {
    pub fn registry(&self) -> Option<&str> {
        match self {
            Import::Registry(h) => Some(h),
            Import::Library(_) => None,
        }
    }
}

/// What a registry module's hash covers: `qed.registry-module/v1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleKey<'a> {
    pub environment: &'a str,
    /// The library image the run checked it with, by digest (ADR 0058). Counting compares it
    /// with a later link's image (decision 6), so it is under the hash.
    pub image_digest: &'a str,
    /// The Lean module name the client compiled the submission as.
    pub lean_module: &'a str,
    pub imports: &'a [Import],
    /// Each entry's key and the SHA-256 of its lines, in the run's order.
    pub entries: Vec<(String, String)>,
}

impl ModuleKey<'_> {
    /// The canonical JSON: the environment, the library image's digest, the Lean module name, the
    /// header's imports in order, and each entry by its key and the SHA-256 of its lines. A kernel
    /// that receives a module's fields and its entries' lines can compute it without the rest of
    /// an entry's record.
    pub fn json(&self) -> Value {
        json!({
            "schema": MODULE_SCHEMA,
            "environment": self.environment,
            "image": self.image_digest,
            "module": self.lean_module,
            "imports": self.imports,
            "entries": self.entries.iter().map(|(e, l)| json!({
                "entry_sha256": e,
                "lines_sha256": l,
            })).collect::<Vec<_>>(),
        })
    }

    /// The module's hash.
    pub fn sha256(&self) -> String {
        canonical::sha256_of(&self.json()).unwrap_or_default()
    }
}

/// The sizes decision 1's closure limit reads: bytes of canonical lines, lines, declarations
/// (entries), and registry modules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sizes {
    pub bytes: u64,
    pub lines: u64,
    pub declarations: u64,
    pub modules: u64,
}

impl Sizes {
    /// The sizes of one module's own entries; `modules` is 0, since the module is not yet one.
    pub fn of_entries(entries: &[Entry]) -> Sizes {
        Sizes {
            bytes: entries.iter().map(|e| e.lines.len() as u64).sum(),
            lines: entries.iter().map(Entry::line_count).sum(),
            declarations: entries.len() as u64,
            modules: 0,
        }
    }

    pub fn plus(self, other: Sizes) -> Sizes {
        Sizes {
            bytes: self.bytes.saturating_add(other.bytes),
            lines: self.lines.saturating_add(other.lines),
            declarations: self.declarations.saturating_add(other.declarations),
            modules: self.modules.saturating_add(other.modules),
        }
    }
}

/// ADR 0056, decision 1: the export's caps apply to the export and every registry module of its
/// transitive closure together. Work 10 sets them again from step 1's measurements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub bytes: u64,
    pub declarations: u64,
    /// Registry modules in the closure, the submission itself not counted.
    pub modules: u64,
    /// Imports of one header.
    pub imports: u64,
}

impl Limits {
    pub const INITIAL: Limits = Limits {
        bytes: 16 << 20,
        declarations: 20_000,
        modules: 256,
        imports: 256,
    };

    /// Whether `sizes`, the export's and its closure's together, are within the limits.
    pub fn check(&self, sizes: Sizes) -> Result<(), OverLimit> {
        let limit = if sizes.bytes > self.bytes {
            Limit::Bytes
        } else if sizes.declarations > self.declarations {
            Limit::Declarations
        } else if sizes.modules > self.modules {
            Limit::Modules
        } else {
            return Ok(());
        };
        Err(OverLimit {
            limit,
            sizes,
            limits: *self,
        })
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits::INITIAL
    }
}

/// Which limit a closure is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    Bytes,
    Declarations,
    Modules,
}

/// A closure over decision 1's limits, with its sizes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "the submission and its registry closure hold {} bytes of canonical lines, {} declarations and {} registry modules, over the limit of {} bytes, {} declarations and {} modules",
    sizes.bytes, sizes.declarations, sizes.modules, limits.bytes, limits.declarations, limits.modules
)]
pub struct OverLimit {
    pub limit: Limit,
    pub sizes: Sizes,
    pub limits: Limits,
}

impl OverLimit {
    pub const CODE: &'static str = "closure_too_large";

    pub fn next_step(&self) -> &'static str {
        "Import fewer or smaller registry modules, or split the submission into modules that each import less."
    }
}

/// `QED_EXPORT_CHECKS`: the environments this path serves. It names none until ADR 0056's
/// qualification gate passes (Work 10), and while it names none, nothing records an entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportChecks {
    environments: BTreeSet<String>,
}

impl ExportChecks {
    /// The path off: no environment.
    pub fn off() -> Self {
        Self::default()
    }

    /// Environment ids separated by commas; spaces around each are ignored, and an empty value
    /// names none.
    pub fn parse(value: &str) -> Result<Self, String> {
        let mut environments = BTreeSet::new();
        for id in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if id.len() > MAX_NAME_BYTES
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            {
                return Err(format!(
                    "{EXPORT_CHECKS_VAR} names {id:?}, which is not an environment id; give ids such as v4.33.1-fc-9097e2f9, separated by commas"
                ));
            }
            environments.insert(id.to_string());
        }
        Ok(Self { environments })
    }

    /// The setting from the process environment. Unset is off.
    pub fn from_env() -> Result<Self, String> {
        match std::env::var(EXPORT_CHECKS_VAR) {
            Ok(v) => Self::parse(&v),
            Err(std::env::VarError::NotPresent) => Ok(Self::off()),
            Err(e) => Err(format!("{EXPORT_CHECKS_VAR}: {e}")),
        }
    }

    /// Whether the path serves `environment`.
    pub fn names(&self, environment: &str) -> bool {
        self.environments.contains(environment)
    }
}

/// Which records a submission may see and use (ADR 0025, decision 3; ADR 0056, decision 6): a
/// request whose result would be public sees public records only, a private request also its
/// owner's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Public,
    Owner(Uuid),
}

impl Scope {
    /// The scope of a request of `owner` with `visibility` `"public"` or `"private"`.
    pub fn of(visibility: &str, owner: Uuid) -> Scope {
        if visibility == "private" {
            Scope::Owner(owner)
        } else {
            Scope::Public
        }
    }

    /// The owner whose private records the scope holds, if any.
    pub fn owner(self) -> Option<Uuid> {
        match self {
            Scope::Public => None,
            Scope::Owner(o) => Some(o),
        }
    }
}

/// Whether `name` is a Lean module name QED takes: dot-separated parts of ASCII letters, digits,
/// `_` and `'`, as `module.rs` takes for module records.
pub fn is_lean_module(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name.split('.').all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '\'')
        })
}

/// Keep submitted names plain. Libraries also use quoted file components.
pub(crate) fn is_library_module(name: &str) -> bool {
    use crate::library_replay::{components, escaped};
    is_lean_module(name)
        || (name.len() <= MAX_NAME_BYTES
            && name.contains('«')
            && escaped(&components(name)).as_deref() == Ok(name))
}

/// The account a namespace belongs to, or why the name is not a namespace. A namespace is the
/// account's name (2 to 39 lowercase letters, digits or single hyphens) and one or more parts of
/// ASCII letters, digits, `_`, `.` and `-`, separated by `/`, such as `lefttosolve/pr-5812`.
pub fn namespace_account(name: &str) -> Result<&str, String> {
    let wrong = || {
        format!(
            "a namespace is an account's name and one or more parts separated by /, such as lefttosolve/pr-5812, of at most {MAX_NAMESPACE_BYTES} bytes"
        )
    };
    if name.len() > MAX_NAMESPACE_BYTES {
        return Err(wrong());
    }
    let mut parts = name.split('/');
    let account = parts.next().unwrap_or_default();
    let is_account = (2..=39).contains(&account.len())
        && !account.starts_with('-')
        && !account.ends_with('-')
        && !account.contains("--")
        && account
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let rest: Vec<&str> = parts.collect();
    let parts_ok = !rest.is_empty()
        && rest.iter().all(|p| {
            !p.is_empty()
                && *p != "."
                && *p != ".."
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        });
    if is_account && parts_ok {
        Ok(account)
    } else {
        Err(wrong())
    }
}

/// A constant's name as Lean prints it: a private name without its `_private.<module>.<n>.`
/// prefix, as `display_name` in qed-verify's `pretty.rs` has it. A namespace binds each display
/// name once (ADR 0056, decision 2).
pub fn display_name(name: &str) -> &str {
    match private_parts(name) {
        Some(Some((_, rest))) => rest,
        _ => name,
    }
}

/// `None` for a name that is not private; for a private name `_private.<M>.<n>.<rest>`, its
/// module part `M` and `rest`, or `None` inside when it is not of that form.
fn private_parts(name: &str) -> Option<Option<(&str, &str)>> {
    let tail = name.strip_prefix("_private.")?;
    let mut at = 0;
    for part in tail.split('.') {
        if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) {
            let module = tail.get(..at.max(1) - 1).unwrap_or_default();
            let rest = tail.get(at + part.len() + 1..).unwrap_or_default();
            return Some((!module.is_empty() && !rest.is_empty()).then_some((module, rest)));
        }
        at += part.len() + 1;
    }
    Some(None)
}

/// ADR 0056, decision 2: a private name's module part must be the submission's Lean module.
/// Otherwise an export could declare `_private.X.0.Nat.Prime` for a module `X` it is not, and a
/// page would print it as `Nat.Prime`.
pub fn private_name_problem(name: &str, lean_module: &str) -> Option<String> {
    match private_parts(name) {
        None => None,
        Some(Some((module, _))) if module == lean_module => None,
        Some(Some((module, _))) => Some(format!(
            "{name} is a private name of the module {module}, not of {lean_module}"
        )),
        Some(None) => Some(format!("{name} is not a private name Lean makes")),
    }
}

/// One counted kernel's result on a module, as the sealed run recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelResult {
    /// The kernel's name, as in its step `kernel:<name>`.
    pub kernel: String,
    pub binary_sha256: String,
    /// The `qed.kernel-build/v1` identity.
    pub kernel_build_sha256: String,
    /// The kernel's export parser, by source commit and path.
    pub parser: String,
    pub accepted: bool,
    pub cpu_ms: u64,
}

/// What the registry takes from a sealed run of the `export` kind, and from nothing else
/// (ADR 0056, decision 6). Each counted kernel step (`kind: kernel`, `counts: true`) names in its
/// outputs the registry module it checked (`registry_module_sha256`), its binary
/// (`binary_sha256`), its build (`kernel_build_sha256`) and its export parser (`parser`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFacts {
    pub runner: String,
    pub result: crate::run::RunResult,
    pub environment: String,
    /// The library image, `environment.images["environment"]`.
    pub image_digest: String,
    pub verifier_sha256: String,
    /// The registry module every counted kernel step checked.
    pub module_sha256: String,
    pub kernels: Vec<KernelResult>,
}

impl RunFacts {
    /// The facts of `a`, or why it is no run the registry can take a module or a check from.
    pub fn of(a: &crate::attestation::Attestation) -> Result<RunFacts, String> {
        use crate::run::{StepKind, StepVerdict};
        let image = a
            .environment
            .images
            .get("environment")
            .filter(|i| !i.is_empty() && i.len() <= MAX_NAME_BYTES)
            .ok_or("it names no library image")?;
        if !is_sha256(&a.environment.verifier_sha256) {
            return Err("it names no verifier by SHA-256".into());
        }
        let mut module: Option<&str> = None;
        let mut kernels: Vec<KernelResult> = Vec::new();
        for s in a
            .steps
            .iter()
            .filter(|s| s.kind == StepKind::Kernel && s.counts)
        {
            let out = |k: &str| s.outputs.get(k).and_then(Value::as_str).unwrap_or_default();
            let name = s.name.strip_prefix("kernel:").unwrap_or(&s.name);
            let accepted = match s.verdict {
                StepVerdict::Ok => true,
                StepVerdict::Rejected => false,
                _ => return Err(format!("its counted kernel {name} gave no verdict")),
            };
            let checked = out("registry_module_sha256");
            if !is_sha256(checked) || module.is_some_and(|m| m != checked) {
                return Err(format!(
                    "its counted kernel {name} names no registry module, or another one"
                ));
            }
            module = Some(checked);
            let k = KernelResult {
                kernel: name.to_string(),
                binary_sha256: out("binary_sha256").to_string(),
                kernel_build_sha256: out("kernel_build_sha256").to_string(),
                parser: out("parser").to_string(),
                accepted,
                cpu_ms: s.cpu_ms,
            };
            if k.kernel.is_empty()
                || k.kernel.len() > 128
                || kernels.iter().any(|o| o.kernel == k.kernel)
                || !is_sha256(&k.binary_sha256)
                || !is_sha256(&k.kernel_build_sha256)
                || k.parser.is_empty()
                || k.parser.len() > MAX_NAME_BYTES
            {
                return Err(format!(
                    "the result of its counted kernel {name} is malformed"
                ));
            }
            kernels.push(k);
        }
        let module = module.ok_or("no counted kernel of it checked a registry module")?;
        Ok(RunFacts {
            runner: a.run.runner.clone(),
            result: a.claim.result,
            environment: a.environment.id.clone(),
            image_digest: image.clone(),
            verifier_sha256: a.environment.verifier_sha256.clone(),
            module_sha256: module.to_string(),
            kernels,
        })
    }
}

#[cfg(test)]
mod tests;
