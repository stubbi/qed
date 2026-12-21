//! Registry entries and registry modules in the database (ADR 0056, decision 6;
//! `migrations/0450_registry_entries.sql`): what the worker records from a run of the `export`
//! kind, and the read paths that the reader and the kernels call at intake.
//!
//! The read paths, in the order an intake calls them:
//!
//! 1. [`resolve_module`] and [`resolve_name`] turn a name in a namespace into a module or an
//!    entry; [`find_module`] and [`find_entry`] find one by hash (a header's import, a pair's
//!    statement target).
//! 2. [`closure`] resolves the header's registry imports and applies decision 1's closure limit
//!    from stored sizes, before anything else of the closure is read.
//! 3. [`counting`] decides whether every module of the closure counts in the environment the
//!    submission is checked in (`entry_not_counted` when one does not), and names the modules
//!    whose trusted checks under the current verifier are due.
//! 4. [`load`] reads the closure's entries, with their canonical lines, in import order, and
//!    checks every hash: what the reader resolves names against and what the slot request
//!    carries.
//!
//! **Scopes.** Every read takes a [`Scope`]. A private record is seen by its owner only, and a
//! request whose result would be public sees public records only. A module or entry lookup
//! probes each scope it may see on its own index key, so another owner's private record is never
//! read: it answers as a record that does not exist would, through the same query, with the same
//! response. A namespace binds a name once, whatever the scope, so a name lookup reads that one
//! binding on its key and checks its scope, with the same response as a missing name.
//!
//! **Sealed runs only.** What the registry records of a run (its environment, library image,
//! verifier, the module its counted kernels checked and their results) is read from the run's
//! sealed attestation ([`RunFacts`]), never taken from the caller.
//!
//! **Off.** [`record_module`] and [`record_check`] refuse unless `QED_EXPORT_CHECKS` names the
//! environment, so while it names none the tables stay empty and every lookup finds nothing.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection, PgExecutor, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::attestation::Attestation;
use crate::module::is_sha256;
use crate::registry_entries::counting::{
    self, CheckFacts, ConstantFacts, Defect, KernelFacts, Link, ModuleFacts, NotCounted,
};
use crate::registry_entries::{
    Constant, ConstantKind, Entry, EntryKind, ExportChecks, Import, KernelResult, LibraryRef,
    Limits, ModuleKey, OverLimit, RunFacts, Scope, Sizes, display_name, is_lean_module,
    namespace_account, private_name_problem,
};
use crate::run::RunResult;

/// A registry module's row. Only the database gives one, so a module reached through one was
/// found within a scope or from the worker's own records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(i64);

/// A module as a lookup finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRef {
    pub id: ModuleId,
    pub module_sha256: String,
    pub lean_module: String,
    pub environment: String,
    pub visibility: String,
    pub namespace: String,
}

/// A declaration name bound in a namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameRef {
    pub module: ModuleRef,
    pub entry_sha256: String,
    pub entry_kind: EntryKind,
    pub constant: Constant,
    pub statement: bool,
    pub copy: bool,
    pub axioms: Vec<String>,
}

/// An entry found by its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRef {
    /// The first module of the scope that lists it.
    pub module: ModuleRef,
    pub entry_sha256: String,
    pub kind: EntryKind,
    pub levels: Vec<String>,
    pub constants: Vec<Constant>,
    pub closure_sha256: String,
    pub axioms: Vec<String>,
    pub statement: bool,
    pub copy: bool,
}

/// One module of a closure, without its entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosureModule {
    pub id: ModuleId,
    pub module_sha256: String,
    pub lean_module: String,
    pub environment: String,
    pub image_digest: String,
    pub imports: Vec<Import>,
    /// Its own entries' sizes, `modules` 1.
    pub sizes: Sizes,
}

/// A submission's registry closure, resolved within its scope and within decision 1's limits.
/// Only [`closure`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closure {
    scope: Scope,
    imports: Vec<ModuleRef>,
    modules: Vec<ClosureModule>,
    sizes: Sizes,
}

impl Closure {
    pub fn scope(&self) -> Scope {
        self.scope
    }
    /// The header's registry imports, in its order.
    pub fn imports(&self) -> &[ModuleRef] {
        &self.imports
    }
    /// Every module of the closure, in import order: a module's imports come before it.
    pub fn modules(&self) -> &[ClosureModule] {
        &self.modules
    }
    /// The export's sizes and the closure's together. An entry two modules list counts twice.
    pub fn sizes(&self) -> Sizes {
        self.sizes
    }
}

/// A module whose trusted checks under the current verifier are due, for
/// [`record_trusted_check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    pub id: ModuleId,
    pub module_sha256: String,
}

/// An entry as [`load`] reads it, with its hashes checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedEntry {
    pub entry_sha256: String,
    pub lines_sha256: String,
    pub entry: Entry,
}

/// A module of a closure with its entries, in the run's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModule {
    pub module_sha256: String,
    pub lean_module: String,
    pub environment: String,
    pub image_digest: String,
    pub imports: Vec<Import>,
    pub entries: Vec<LoadedEntry>,
}

/// Why an intake read refused a submission. Each has a code, a message and a next step.
#[derive(Debug, thiserror::Error)]
pub enum IntakeError {
    /// No module of this hash in the scope. Another owner's private module answers the same.
    #[error("QED has no registry module {0} that this submission may import")]
    UnknownModule(String),
    #[error(
        "the header imports {count} registry modules, more than the {limit} a submission may import"
    )]
    TooManyImports { count: u64, limit: u64 },
    #[error(transparent)]
    OverLimit(#[from] OverLimit),
    #[error(transparent)]
    NotCounted(#[from] NotCounted),
    /// A stored entry or module no longer hashes to its key (ADR 0056, decision 2).
    #[error(
        "the stored entry {entry} of the registry module {module_sha256} no longer hashes to its key"
    )]
    Damaged {
        module_sha256: String,
        entry: String,
    },
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

impl IntakeError {
    pub fn code(&self) -> &'static str {
        match self {
            IntakeError::UnknownModule(_) => "registry_module_unknown",
            IntakeError::TooManyImports { .. } => "too_many_imports",
            IntakeError::OverLimit(_) => OverLimit::CODE,
            IntakeError::NotCounted(_) => NotCounted::CODE,
            IntakeError::Damaged { .. } => "registry_entry_damaged",
            IntakeError::Database(_) => "internal",
        }
    }

    pub fn next_step(&self) -> &'static str {
        match self {
            IntakeError::UnknownModule(_) => {
                "Check the hash, or look the module up by its name in a namespace this account may see. A public submission imports public modules only."
            }
            IntakeError::TooManyImports { .. } => {
                "Import fewer registry modules, for example one that imports the others."
            }
            IntakeError::OverLimit(e) => e.next_step(),
            IntakeError::NotCounted(e) => e.next_step(),
            IntakeError::Damaged { .. } => {
                "Send the entry's declarations in this submission instead of importing it."
            }
            IntakeError::Database(_) => "Try again in a minute.",
        }
    }
}

/// Why the worker could not record a module or a check. A run whose module is refused keeps its
/// verdict; it only makes no entries. Nothing of a refused record stays.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error("QED_EXPORT_CHECKS does not name {0}, so no entry is recorded there")]
    ExportChecksOff(String),
    #[error("the module cannot be recorded: {0}")]
    Invalid(String),
    #[error("the verification cannot make entries or checks: {0}")]
    Verification(String),
    #[error("the namespace {0} belongs to another account, or is not this account's name")]
    NamespaceNotOwned(String),
    #[error("the import {0} is no registry module the run's scope may use")]
    UnknownImport(String),
    #[error(transparent)]
    OverLimit(#[from] OverLimit),
    #[error("the namespace binds {0}, or a name printed as it, already")]
    NameBound(String),
    #[error("the namespace binds the Lean module name {0} already")]
    ModuleNameBound(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// What a run gives the registry when every counted kernel accepted its declarations. Its
/// environment, image, verifier and kernel results come from the run's sealed attestation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewModule {
    pub verification_id: Uuid,
    pub lean_module: String,
    pub imports: Vec<Import>,
    pub namespace: String,
    pub entries: Vec<Entry>,
}

impl NewModule {
    /// The module's hash in `environment` with the library image `image_digest`: what each
    /// counted kernel step of the run names as `registry_module_sha256`. The reader's output
    /// gives it before any kernel runs.
    pub fn module_sha256(&self, environment: &str, image_digest: &str) -> String {
        ModuleKey {
            environment,
            image_digest,
            lean_module: &self.lean_module,
            imports: &self.imports,
            entries: self
                .entries
                .iter()
                .map(|e| (e.key(), e.lines_sha256()))
                .collect(),
        }
        .sha256()
    }
}

/// What [`record_module`] recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    pub id: ModuleId,
    pub module_sha256: String,
    /// Each entry's key, in the run's order.
    pub entries: Vec<String>,
    /// How many of them the scope held before this call and are listed again: all of them when
    /// the scope held the module already.
    pub reused: usize,
}

/// A run a defect record touches: one that made a module whose check rests on something the
/// record names, or whose closure holds such a module, or one whose registry imports hold one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Touched {
    pub verification_id: Uuid,
    /// The module the run made, if it made one.
    pub module: Option<ModuleId>,
}

/// A sealed run, as the registry reads it.
struct SealedRun {
    facts: RunFacts,
    visibility: String,
    owner: Option<Uuid>,
    scope: Scope,
    attestation_sha256: String,
}

const MODULE_REF: &str = "m.id, m.module_sha256, m.lean_module, m.environment_id, m.visibility,
     n.name as namespace";

fn module_ref(r: &sqlx::postgres::PgRow) -> ModuleRef {
    ModuleRef {
        id: ModuleId(r.get("id")),
        module_sha256: r.get("module_sha256"),
        lean_module: r.get("lean_module"),
        environment: r.get("environment_id"),
        visibility: r.get("visibility"),
        namespace: r.get("namespace"),
    }
}

/// Modules by hash in `owner`'s scope (`None`: public only), in the order of `hashes`, each the
/// public module where both scopes hold one. Each scope is probed on `registry_modules_key` with
/// its own key, so no other owner's row is read.
async fn probe_modules<'e, E: PgExecutor<'e>>(
    ex: E,
    hashes: &[String],
    owner: Option<Uuid>,
) -> sqlx::Result<Vec<sqlx::postgres::PgRow>> {
    sqlx::query(
        "select h.ord, m.id, m.module_sha256, m.lean_module, m.environment_id, m.visibility,
                m.scope_owner, n.name as namespace, m.closure_bytes, m.closure_lines,
                m.closure_declarations, m.closure_modules, m.depth
         from unnest($1::text[]) with ordinality as h(sha, ord)
         cross join lateral (
             select s.* from (
                 select p.*, 0 as preference from registry_modules p
                  where p.module_sha256 = h.sha and p.scope_owner is null
                 union all
                 select o.*, 1 from registry_modules o
                  where o.module_sha256 = h.sha and o.scope_owner = $2
             ) s order by s.preference limit 1
         ) m
         join registry_namespaces n on n.id = m.namespace_id
         order by h.ord",
    )
    .bind(hashes)
    .bind(owner)
    .fetch_all(ex)
    .await
}

/// The binding of kind `$2` and name `$3` in the namespace `n`, read on `registry_bindings_key`,
/// if it is public or the owner `$4`'s. A namespace binds a name once, whatever the scope, so the
/// one row is all a probe reads.
const BINDING: &str = "select b.* from registry_bindings b
     where b.namespace_id = n.id and b.kind = $2 and b.name = $3
       and (b.scope_owner is null or b.scope_owner = $4)";

fn resolve_module_sql() -> String {
    format!(
        "select {MODULE_REF}
         from registry_namespaces n
         cross join lateral ({BINDING}) b
         join registry_modules m on m.id = b.module_id
         where n.name = $1"
    )
}

fn resolve_name_sql() -> String {
    format!(
        "select {MODULE_REF}, e.entry_sha256, e.kind as entry_kind, e.statement, e.copy, e.axioms,
                c.name as constant, c.kind as constant_kind, c.type_sha256, c.value_sha256,
                c.statement_sha256
         from registry_namespaces n
         cross join lateral ({BINDING}) b
         join registry_modules m on m.id = b.module_id
         join registry_entries e on e.id = b.entry_id
         join registry_constants c on c.entry_id = e.id and c.position = b.position
         where n.name = $1"
    )
}

/// The module a namespace binds under a Lean module name, if `scope` may see it.
pub async fn resolve_module(
    pool: &PgPool,
    scope: Scope,
    namespace: &str,
    lean_module: &str,
) -> sqlx::Result<Option<ModuleRef>> {
    let row = sqlx::query(&resolve_module_sql())
        .bind(namespace)
        .bind("module")
        .bind(lean_module)
        .bind(scope.owner())
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(module_ref))
}

/// The entry constant a namespace binds under a declaration name, if `scope` may see it.
pub async fn resolve_name(
    pool: &PgPool,
    scope: Scope,
    namespace: &str,
    name: &str,
) -> sqlx::Result<Option<NameRef>> {
    let row = sqlx::query(&resolve_name_sql())
        .bind(namespace)
        .bind("constant")
        .bind(name)
        .bind(scope.owner())
        .fetch_optional(pool)
        .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    Ok(Some(NameRef {
        module: module_ref(&r),
        entry_sha256: r.get("entry_sha256"),
        entry_kind: entry_kind(r.get("entry_kind"))?,
        constant: Constant {
            name: r.get("constant"),
            kind: constant_kind(r.get("constant_kind"))?,
            type_sha256: r.get("type_sha256"),
            value_sha256: r.get("value_sha256"),
            statement_sha256: r.get("statement_sha256"),
        },
        statement: r.get("statement"),
        copy: r.get("copy"),
        axioms: r.get("axioms"),
    }))
}

/// A module by hash, if `scope` may see it: the public one where both scopes hold one.
pub async fn find_module(
    pool: &PgPool,
    scope: Scope,
    module_sha256: &str,
) -> sqlx::Result<Option<ModuleRef>> {
    let rows = probe_modules(pool, &[module_sha256.to_string()], scope.owner()).await?;
    Ok(rows.first().map(module_ref))
}

/// An entry by key, if `scope` may see it: the public one where both scopes hold one. A pair's
/// target that is a statement entry is found so.
pub async fn find_entry(
    pool: &PgPool,
    scope: Scope,
    entry_sha256: &str,
) -> sqlx::Result<Option<EntryRef>> {
    let row = sqlx::query(&format!(
        "select {MODULE_REF}, e.id as entry_id, e.entry_sha256, e.kind as entry_kind, e.levels,
                e.closure_sha256, e.axioms, e.statement, e.copy
         from (
             select s.* from (
                 select p.*, 0 as preference from registry_entries p
                  where p.entry_sha256 = $1 and p.scope_owner is null
                 union all
                 select o.*, 1 from registry_entries o
                  where o.entry_sha256 = $1 and o.scope_owner = $2
             ) s order by s.preference limit 1
         ) e
         cross join lateral (
             select me.module_id from registry_module_entries me
              where me.entry_id = e.id order by me.module_id limit 1
         ) home
         join registry_modules m on m.id = home.module_id
         join registry_namespaces n on n.id = m.namespace_id"
    ))
    .bind(entry_sha256)
    .bind(scope.owner())
    .fetch_optional(pool)
    .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    let entry_id: i64 = r.get("entry_id");
    let constants = constants_of(pool, &[entry_id])
        .await?
        .remove(&entry_id)
        .unwrap_or_default();
    Ok(Some(EntryRef {
        module: module_ref(&r),
        entry_sha256: r.get("entry_sha256"),
        kind: entry_kind(r.get("entry_kind"))?,
        levels: r.get("levels"),
        constants,
        closure_sha256: r.get("closure_sha256"),
        axioms: r.get("axioms"),
        statement: r.get("statement"),
        copy: r.get("copy"),
    }))
}

/// Resolve a header's registry imports in `scope` and apply decision 1's closure limit to the
/// export (`export`, its sizes) and the imports' transitive closure together, from the sizes each
/// module recorded. Nothing recurses: each module stores its closure and its closure's sums.
/// When the sum of the imports' closure sums is within the limits, so is their union, and no
/// member is read before the limit is known to hold. Otherwise one aggregate over the members
/// decides, bounded by `limits.imports` times `limits.modules` rows.
pub async fn closure(
    pool: &PgPool,
    scope: Scope,
    imports: &[String],
    export: Sizes,
    limits: &Limits,
) -> Result<Closure, IntakeError> {
    let mut seen = HashSet::new();
    let hashes: Vec<String> = imports
        .iter()
        .filter(|h| seen.insert(h.as_str()))
        .cloned()
        .collect();
    if hashes.len() as u64 > limits.imports {
        return Err(IntakeError::TooManyImports {
            count: hashes.len() as u64,
            limit: limits.imports,
        });
    }
    if let Some(bad) = hashes.iter().find(|h| !is_sha256(h)) {
        return Err(IntakeError::UnknownModule(bad.clone()));
    }
    let rows = probe_modules(pool, &hashes, scope.owner()).await?;
    let found: HashSet<String> = rows.iter().map(|r| r.get("module_sha256")).collect();
    if let Some(missing) = hashes.iter().find(|h| !found.contains(*h)) {
        return Err(IntakeError::UnknownModule(missing.clone()));
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.get("id")).collect();
    let upper = rows.iter().fold(export, |s, r| {
        s.plus(Sizes {
            bytes: r.get::<i64, _>("closure_bytes") as u64,
            lines: r.get::<i64, _>("closure_lines") as u64,
            declarations: r.get::<i64, _>("closure_declarations") as u64,
            modules: r.get::<i32, _>("closure_modules") as u64 + 1,
        })
    });
    if limits.check(upper).is_err() {
        let exact = export.plus(member_sums(pool, &ids).await?.1);
        limits.check(exact)?;
    }
    let modules = closure_members(pool, &ids).await?;
    let sizes = modules.iter().fold(export, |s, m| s.plus(m.sizes));
    Ok(Closure {
        scope,
        imports: rows.iter().map(module_ref).collect(),
        modules,
        sizes,
    })
}

/// The ids of `ids` and every module of their closures, and their own sizes summed.
async fn member_sums<'e, E: PgExecutor<'e>>(ex: E, ids: &[i64]) -> sqlx::Result<(Vec<i64>, Sizes)> {
    let r = sqlx::query(
        "select coalesce(array_agg(m.id), '{}') as ids, count(*) as modules,
                coalesce(sum(m.own_bytes), 0)::bigint as bytes,
                coalesce(sum(m.own_lines), 0)::bigint as lines,
                coalesce(sum(m.own_declarations), 0)::bigint as declarations
         from registry_modules m
         where m.id in (select c.member_id from registry_module_closure c
                         where c.module_id = any($1)
                        union select unnest($1::bigint[]))",
    )
    .bind(ids)
    .fetch_one(ex)
    .await?;
    Ok((
        r.get("ids"),
        Sizes {
            bytes: r.get::<i64, _>("bytes") as u64,
            lines: r.get::<i64, _>("lines") as u64,
            declarations: r.get::<i64, _>("declarations") as u64,
            modules: r.get::<i64, _>("modules") as u64,
        },
    ))
}

/// `ids` and every module of their closures, in import order.
async fn closure_members<'e, E: PgExecutor<'e>>(
    ex: E,
    ids: &[i64],
) -> sqlx::Result<Vec<ClosureModule>> {
    let rows = sqlx::query(
        "select m.id, m.module_sha256, m.lean_module, m.environment_id, m.image_digest, m.imports,
                m.own_bytes, m.own_lines, m.own_declarations
         from registry_modules m
         where m.id in (select c.member_id from registry_module_closure c
                         where c.module_id = any($1)
                        union select unnest($1::bigint[]))
         order by m.depth, m.module_sha256, m.id",
    )
    .bind(ids)
    .fetch_all(ex)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(ClosureModule {
                id: ModuleId(r.get("id")),
                module_sha256: r.get("module_sha256"),
                lean_module: r.get("lean_module"),
                environment: r.get("environment_id"),
                image_digest: r.get("image_digest"),
                imports: imports_of(r.get("imports"))?,
                sizes: Sizes {
                    bytes: r.get::<i64, _>("own_bytes") as u64,
                    lines: r.get::<i64, _>("own_lines") as u64,
                    declarations: r.get::<i64, _>("own_declarations") as u64,
                    modules: 1,
                },
            })
        })
        .collect()
}

/// A private worker must defer an import that needs a fresh trusted
/// check. Only Ready contains bytes that may be passed to the reader.
#[derive(Debug)]
pub enum CurrentImports {
    Ready(Vec<LoadedModule>),
    Recheck(Vec<Due>),
}

/// Resolve only the authenticated owner's visible closure for the current
/// environment and image. The caller supplies the mounted link, its verifier
/// digest and active policy. A different release must run its own trusted
/// checks before any stored lines are returned for dispatch.
pub async fn current_imports(
    pool: &PgPool,
    owner: Uuid,
    roots: &[crate::export_check::Import],
    export: Sizes,
    link: &Link<'_>,
    defects: &[Defect],
    verifier: &str,
) -> Result<CurrentImports, IntakeError> {
    let limits = Limits::INITIAL;
    if roots.len() as u64 > limits.imports {
        return Err(IntakeError::TooManyImports {
            count: roots.len() as u64,
            limit: limits.imports,
        });
    }
    let hashes: Vec<_> = roots.iter().map(|r| r.hash.clone()).collect();
    let c = closure(pool, Scope::Owner(owner), &hashes, export, &limits).await?;
    limits.check(c.sizes())?;
    let mut names = HashSet::new();
    for root in roots {
        if !names.insert(&root.module)
            || !c
                .imports()
                .iter()
                .any(|m| m.module_sha256 == root.hash && m.lean_module == root.module)
        {
            return Err(IntakeError::UnknownModule(root.hash.clone()));
        }
    }
    for m in c.modules() {
        if m.environment != link.environment || m.image_digest != link.image.digest() {
            return Err(IntakeError::UnknownModule(m.module_sha256.clone()));
        }
    }
    let due = counting(pool, &c, link, defects, verifier).await?;
    if !due.is_empty() {
        return Ok(CurrentImports::Recheck(due));
    }
    Ok(CurrentImports::Ready(load(pool, &c).await?))
}

/// Whether every module of `closure` counts in `link` under the active `defects`, as
/// [`counting`](crate::registry_entries::counting) defines it. On success, the modules whose
/// trusted checks under `verifier` in the link are due: the caller runs them from stored data and
/// records each with [`record_trusted_check`] before it uses the closure. A refusal is
/// `entry_not_counted`, naming each module that does not count and why.
pub async fn counting(
    pool: &PgPool,
    closure: &Closure,
    link: &Link<'_>,
    defects: &[Defect],
    verifier: &str,
) -> Result<Vec<Due>, IntakeError> {
    evaluate(pool, closure.modules.clone(), None, link, defects, verifier).await
}

/// Whether one module counts in `link`, its closure included.
pub async fn module_counting(
    pool: &PgPool,
    module: ModuleId,
    link: &Link<'_>,
    defects: &[Defect],
    verifier: &str,
) -> Result<Vec<Due>, IntakeError> {
    let members = closure_members(pool, &[module.0]).await?;
    evaluate(pool, members, Some(module), link, defects, verifier).await
}

/// Whether a run still counts in `link`: the module it recorded, if any, and every module of its
/// registry imports' closures. What `relist` asks of each run [`touched_by`] names, and what the
/// listing of a run of the export kind asks, in the transaction that lists it and after the run
/// is recorded, so that a record that arrived while the run was checked is read then.
pub async fn run_counting(
    pool: &PgPool,
    verification_id: Uuid,
    link: &Link<'_>,
    defects: &[Defect],
    verifier: &str,
) -> Result<Vec<Due>, IntakeError> {
    let made: Option<i64> = sqlx::query_scalar(
        "select module_id from registry_checks where verification_id = $1 and kind = 'made'",
    )
    .bind(verification_id)
    .fetch_optional(pool)
    .await?;
    let mut ids: Vec<i64> =
        sqlx::query_scalar("select module_id from registry_run_imports where verification_id = $1")
            .bind(verification_id)
            .fetch_all(pool)
            .await?;
    ids.extend(made);
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let members = closure_members(pool, &ids).await?;
    evaluate(pool, members, made.map(ModuleId), link, defects, verifier).await
}

/// Counting over `members`, with `subject`, if any, moved after the rest.
async fn evaluate(
    pool: &PgPool,
    mut members: Vec<ClosureModule>,
    subject: Option<ModuleId>,
    link: &Link<'_>,
    defects: &[Defect],
    verifier: &str,
) -> Result<Vec<Due>, IntakeError> {
    let at = match subject {
        Some(id) => {
            let i = members
                .iter()
                .position(|m| m.id == id)
                .ok_or(sqlx::Error::RowNotFound)?;
            let s = members.remove(i);
            members.push(s);
            Some(members.len() - 1)
        }
        None => None,
    };
    let facts = facts(pool, &members, link, verifier).await?;
    let due = counting::evaluate(&facts, at, link, defects, verifier)?;
    Ok(due
        .into_iter()
        .map(|i| Due {
            id: members[i].id,
            module_sha256: members[i].module_sha256.clone(),
        })
        .collect())
}

/// What counting reads of `modules`: their checks, their trusted checks under `verifier` in the
/// link, and, for each whose image is not the link's, the library constants and names of its
/// entries. Rule 4 compares those only for such a module: where the module's image is the
/// link's, the made acceptance, if it holds, is one with the link's image.
async fn facts(
    pool: &PgPool,
    modules: &[ClosureModule],
    link: &Link<'_>,
    verifier: &str,
) -> sqlx::Result<Vec<ModuleFacts>> {
    let ids: Vec<i64> = modules.iter().map(|m| m.id.0).collect();
    let mut checks: HashMap<i64, Vec<CheckFacts>> = HashMap::new();
    let rows = sqlx::query(
        "select c.id, c.module_id, c.verification_id, c.kind, c.environment_id, c.image_digest,
                c.verifier_sha256, k.kernel, k.binary_sha256, k.kernel_build_sha256, k.verdict
         from registry_checks c join registry_check_kernels k on k.check_id = c.id
         where c.module_id = any($1)
         order by c.module_id, c.id, k.kernel",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let mut last: Option<i64> = None;
    for r in &rows {
        let module: i64 = r.get("module_id");
        let check: i64 = r.get("id");
        let list = checks.entry(module).or_default();
        if last != Some(check) {
            list.push(CheckFacts {
                verification_id: r.get("verification_id"),
                made: r.get::<String, _>("kind") == "made",
                environment: r.get("environment_id"),
                image: r.get("image_digest"),
                verifier: r.get("verifier_sha256"),
                kernels: Vec::new(),
            });
            last = Some(check);
        }
        if let Some(c) = list.last_mut() {
            c.kernels.push(KernelFacts {
                kernel: r.get("kernel"),
                binary_sha256: r.get("binary_sha256"),
                kernel_build_sha256: r.get("kernel_build_sha256"),
                accepted: r.get::<String, _>("verdict") == "accepted",
            });
        }
    }
    let trusted: HashMap<i64, Result<(), String>> = sqlx::query(
        "select module_id, passed, reason from registry_trusted_checks
         where module_id = any($1) and verifier_sha256 = $2 and environment_id = $3
           and image_digest = $4",
    )
    .bind(&ids)
    .bind(verifier)
    .bind(&link.environment)
    .bind(link.image.digest())
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| {
        let outcome = if r.get("passed") {
            Ok(())
        } else {
            Err(r.get::<Option<String>, _>("reason").unwrap_or_default())
        };
        (r.get("module_id"), outcome)
    })
    .collect();
    let image = link.image.digest();
    let other: Vec<i64> = modules
        .iter()
        .filter(|m| m.image_digest != image)
        .map(|m| m.id.0)
        .collect();
    let mut library: HashMap<i64, Vec<(String, LibraryRef)>> = HashMap::new();
    let mut names: HashMap<i64, Vec<ConstantFacts>> = HashMap::new();
    if !other.is_empty() {
        for r in sqlx::query(
            "select me.module_id, c0.name as entry, r.module, r.name, r.closure_sha256
             from registry_module_entries me
             join registry_library_refs r on r.entry_id = me.entry_id
             join registry_constants c0 on c0.entry_id = me.entry_id and c0.position = 0
             where me.module_id = any($1)
             order by me.module_id, me.position, r.name",
        )
        .bind(&other)
        .fetch_all(pool)
        .await?
        {
            library.entry(r.get("module_id")).or_default().push((
                r.get("entry"),
                LibraryRef {
                    module: r.get("module"),
                    name: r.get("name"),
                    closure_sha256: r.get("closure_sha256"),
                },
            ));
        }
        for r in sqlx::query(
            "select me.module_id, c.name, c.kind, e.levels, c.type_sha256, c.value_sha256, e.copy
             from registry_module_entries me
             join registry_entries e on e.id = me.entry_id
             join registry_constants c on c.entry_id = e.id
             where me.module_id = any($1)
             order by me.module_id, me.position, c.position",
        )
        .bind(&other)
        .fetch_all(pool)
        .await?
        {
            names
                .entry(r.get("module_id"))
                .or_default()
                .push(ConstantFacts {
                    name: r.get("name"),
                    kind: constant_kind(r.get("kind"))?,
                    levels: r.get("levels"),
                    type_sha256: r.get("type_sha256"),
                    value_sha256: r.get("value_sha256"),
                    copy: r.get("copy"),
                });
        }
    }
    Ok(modules
        .iter()
        .map(|m| {
            let read = m.image_digest != image;
            ModuleFacts {
                module_sha256: m.module_sha256.clone(),
                lean_module: m.lean_module.clone(),
                environment: m.environment.clone(),
                image: m.image_digest.clone(),
                checks: checks.remove(&m.id.0).unwrap_or_default(),
                trusted: trusted.get(&m.id.0).cloned(),
                library: read.then(|| library.remove(&m.id.0).unwrap_or_default()),
                constants: read.then(|| names.remove(&m.id.0).unwrap_or_default()),
            }
        })
        .collect())
}

/// Every entry of `closure`, with its canonical lines, in import order and each module's order:
/// what the reader resolves the submission's names against and what the slot request carries
/// (ADR 0056, decision 5). Each entry's key is computed again from everything stored of it (its
/// lines, its constants and their hashes, its references, axioms and flags), and each module's
/// hash from its environment, image, name, imports and entries; a difference refuses the
/// submission (`registry_entry_damaged`). Bounded by decision 1's limit, which [`closure`]
/// applied.
pub async fn load(pool: &PgPool, closure: &Closure) -> Result<Vec<LoadedModule>, IntakeError> {
    let ids: Vec<i64> = closure.modules.iter().map(|m| m.id.0).collect();
    let rows = sqlx::query(
        "select me.module_id, e.id, e.entry_sha256, e.environment_id, e.kind, e.levels, e.form,
                e.lines, e.lines_sha256, e.entry_refs, e.closure_sha256, e.axioms, e.statement,
                e.copy
         from registry_module_entries me join registry_entries e on e.id = me.entry_id
         where me.module_id = any($1)
         order by me.module_id, me.position",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let entry_ids: Vec<i64> = rows
        .iter()
        .map(|r| r.get::<i64, _>("id"))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let constants = constants_of(pool, &entry_ids).await?;
    let mut library: HashMap<i64, Vec<LibraryRef>> = HashMap::new();
    for r in sqlx::query(
        "select entry_id, module, name, closure_sha256 from registry_library_refs
         where entry_id = any($1)
         order by entry_id, name, module",
    )
    .bind(&entry_ids)
    .fetch_all(pool)
    .await?
    {
        library
            .entry(r.get("entry_id"))
            .or_default()
            .push(LibraryRef {
                module: r.get("module"),
                name: r.get("name"),
                closure_sha256: r.get("closure_sha256"),
            });
    }
    let sha_of: HashMap<i64, &str> = closure
        .modules
        .iter()
        .map(|m| (m.id.0, m.module_sha256.as_str()))
        .collect();
    let mut by_module: HashMap<i64, Vec<LoadedEntry>> = HashMap::new();
    for r in &rows {
        let id: i64 = r.get("id");
        let module_id: i64 = r.get("module_id");
        let entry = Entry {
            environment: r.get("environment_id"),
            kind: entry_kind(r.get("kind"))?,
            levels: r.get("levels"),
            constants: constants.get(&id).cloned().unwrap_or_default(),
            form: r.get("form"),
            lines: r.get("lines"),
            library: library.get(&id).cloned().unwrap_or_default(),
            entries: r.get("entry_refs"),
            closure_sha256: r.get("closure_sha256"),
            axioms: r.get("axioms"),
            statement: r.get("statement"),
            copy: r.get("copy"),
        };
        let stored_key: String = r.get("entry_sha256");
        let stored_lines: String = r.get("lines_sha256");
        if entry.lines_sha256() != stored_lines || entry.key() != stored_key {
            return Err(IntakeError::Damaged {
                module_sha256: sha_of.get(&module_id).copied().unwrap_or_default().into(),
                entry: entry
                    .constants
                    .first()
                    .map_or_else(|| stored_key.clone(), |c| c.name.clone()),
            });
        }
        by_module.entry(module_id).or_default().push(LoadedEntry {
            entry_sha256: stored_key,
            lines_sha256: stored_lines,
            entry,
        });
    }
    let mut out = Vec::with_capacity(closure.modules.len());
    for m in &closure.modules {
        let entries = by_module.remove(&m.id.0).unwrap_or_default();
        let key = ModuleKey {
            environment: &m.environment,
            image_digest: &m.image_digest,
            lean_module: &m.lean_module,
            imports: &m.imports,
            entries: entries
                .iter()
                .map(|e| (e.entry_sha256.clone(), e.lines_sha256.clone()))
                .collect(),
        };
        if entries.is_empty() || key.sha256() != m.module_sha256 {
            return Err(IntakeError::Damaged {
                module_sha256: m.module_sha256.clone(),
                entry: m.lean_module.clone(),
            });
        }
        out.push(LoadedModule {
            module_sha256: m.module_sha256.clone(),
            lean_module: m.lean_module.clone(),
            environment: m.environment.clone(),
            image_digest: m.image_digest.clone(),
            imports: m.imports.clone(),
            entries,
        });
    }
    Ok(out)
}

/// The sealed run `id`, as the registry reads it: its stored attestation must hash to the digest
/// it was sealed with, which the transparency log must hold for this run, and agree with the
/// verification row on runner, environment and result. The
/// scope is the verification's: a private run is its requester's.
async fn sealed_run(conn: &mut PgConnection, id: Uuid) -> Result<SealedRun, RecordError> {
    let v = sqlx::query(
        "select v.visibility, v.owner_id, c.owner_id as candidate_owner,
                c.visibility as candidate_visibility, v.environment_id, v.result, v.runner,
                v.attestation, v.attestation_sha256, l.seq is not null as logged
         from verifications v left join candidates c on c.id = v.candidate_id
         left join log_entries l
           on l.verification_id = v.id and l.attestation_sha256 = v.attestation_sha256
         where v.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| RecordError::Verification("no such verification".into()))?;
    let wrong = |why: &str| RecordError::Verification(why.into());
    let sealed: String = v.get("attestation_sha256");
    let a: Attestation = serde_json::from_value(v.get("attestation"))
        .map_err(|_| wrong("its attestation is not one QED seals"))?;
    if a.attestation_sha256 != sealed || !a.check_seal() {
        return Err(wrong("its attestation does not hash to its seal"));
    }
    // The row's attestation and hash agree with each other; the log says they are the ones QED
    // sealed for this run.
    if !v.get::<bool, _>("logged") {
        return Err(wrong("its attestation is not the one QED logged for it"));
    }
    let facts = RunFacts::of(&a).map_err(RecordError::Verification)?;
    if v.get::<String, _>("runner") != "qed" || facts.runner != "qed" {
        return Err(wrong("it is not QED's own run"));
    }
    if v.get::<Option<String>, _>("environment_id").as_deref() != Some(facts.environment.as_str()) {
        return Err(wrong("its row and its attestation name other environments"));
    }
    if v.get::<String, _>("result") != facts.result.as_str() {
        return Err(wrong("its row and its attestation give other results"));
    }
    let visibility: String = v.get("visibility");
    let v_owner: Option<Uuid> = v.get("owner_id");
    let c_owner: Option<Uuid> = v.get("candidate_owner");
    let scope = match (visibility.as_str(), c_owner) {
        ("private", Some(owner))
            if v.get::<Option<String>, _>("candidate_visibility")
                .as_deref()
                == Some("private")
                && v_owner.is_none_or(|o| o == owner) =>
        {
            Scope::Owner(owner)
        }
        ("private", None) if v_owner.is_some() => {
            // A private check submitted through the export API can have no candidate.
            // Verify ownership through the exact completed check, never owner_id alone.
            let crate::attestation::Subject::Export(subject) = &a.subject else {
                return Err(wrong("a candidate-less run must be an export"));
            };
            let check = a
                .export_check
                .as_ref()
                .and_then(|r| Uuid::parse_str(&r.check).ok())
                .ok_or_else(|| wrong("missing export check"))?;
            let run = Uuid::parse_str(&a.run.run_id).map_err(|_| wrong("missing export run"))?;
            let owner = v_owner.ok_or_else(|| wrong("missing owner"))?;
            let linked: bool = sqlx::query_scalar(
                "select exists(select 1 from verifications v
                   join export_checks e on e.verification_id=v.id and e.run_id=v.run_id
                   join runs r on r.id=e.run_id and r.verification_id=v.id
                  where v.id=$1 and e.id=$2 and r.id=$3 and v.kind='export'
                    and e.owner_id=$4 and v.owner_id=e.owner_id
                    and v.candidate_id is null and e.candidate_id is null
                    and e.visibility='private' and v.visibility=e.visibility
                    and e.environment_id=v.environment_id and e.export_sha256=$5
                    and e.state='ended' and e.outcome=v.result and r.state='finished'
                    and e.request->>'namespace'=$6 and e.request->>'module'=$7)",
            )
            .bind(id)
            .bind(check)
            .bind(run)
            .bind(owner)
            .bind(&subject.submitted.sha256)
            .bind(&subject.namespace)
            .bind(&subject.module)
            .fetch_one(&mut *conn)
            .await?;
            if !linked || subject.visibility != crate::export_check::Visibility::Private {
                return Err(wrong("private export does not match the sealed request"));
            }
            Scope::Owner(owner)
        }
        ("private", _) => {
            return Err(wrong(
                "its owner and visibility disagree with its request's",
            ));
        }
        _ => Scope::Public,
    };
    Ok(SealedRun {
        facts,
        visibility,
        owner: v_owner.or(c_owner),
        scope,
        attestation_sha256: sealed,
    })
}

/// A savepoint of `tx`: a refused record rolls back to it and leaves nothing behind, even in a
/// transaction the caller goes on to commit.
async fn savepoint<'t>(
    tx: &'t mut Transaction<'_, Postgres>,
) -> Result<Transaction<'t, Postgres>, RecordError> {
    Ok(Acquire::begin(&mut **tx).await?)
}

/// Release the savepoint when `result` is a success, and roll back to it otherwise.
async fn settle<T>(
    sp: Transaction<'_, Postgres>,
    result: Result<T, RecordError>,
) -> Result<T, RecordError> {
    match result {
        Ok(v) => {
            sp.commit().await?;
            Ok(v)
        }
        Err(e) => {
            // A failed rollback leaves the transaction aborted, so nothing of the body commits.
            let _ = sp.rollback().await;
            Err(e)
        }
    }
}

/// Record a run's module and its entries, once its verification is recorded (an entry exists
/// once its run is sealed). Everything about the run is read from its sealed attestation: its
/// environment, library image and verifier, and its counted kernels, every one of which must
/// have accepted the module whose hash they name, which must be the hash of `m`. The scope is
/// the verification's: a private run makes private entries of its requester, a public run public
/// ones, which may import public modules only. The namespace is the owner's, made on first use.
/// An entry the scope holds already, from an earlier module, is listed again, not copied. A
/// module the scope holds already, from another run, is recorded against: this run's check, its
/// imports and its namespace's names are added to it. A retry of a recorded run gets what it
/// recorded. On any error nothing of the module stays.
pub async fn record_module(
    tx: &mut Transaction<'_, Postgres>,
    gate: &ExportChecks,
    limits: &Limits,
    m: &NewModule,
) -> Result<Recorded, RecordError> {
    let mut sp = savepoint(tx).await?;
    let result = record_module_in(&mut sp, gate, limits, m).await;
    settle(sp, result).await
}

async fn record_module_in(
    conn: &mut PgConnection,
    gate: &ExportChecks,
    limits: &Limits,
    m: &NewModule,
) -> Result<Recorded, RecordError> {
    let run = sealed_run(conn, m.verification_id).await?;
    let env = run.facts.environment.clone();
    if !gate.names(&env) {
        return Err(RecordError::ExportChecksOff(env));
    }
    if run.facts.result != RunResult::Pass {
        return Err(RecordError::Verification("it did not pass".into()));
    }
    if let Some(k) = run.facts.kernels.iter().find(|k| !k.accepted) {
        return Err(RecordError::Verification(format!(
            "its counted kernel {} did not accept the module: only accepted declarations become entries",
            k.kernel
        )));
    }
    if let Some(p) = module_problem(m, limits, &env) {
        return Err(RecordError::Invalid(p));
    }
    let image = run.facts.image_digest.clone();
    let module_sha256 = m.module_sha256(&env, &image);
    if module_sha256 != run.facts.module_sha256 {
        return Err(RecordError::Verification(
            "its counted kernels checked another module than this one".into(),
        ));
    }
    // A run is the check of one module: a retry of a recorded run gets what it recorded.
    if let Some(done) = recorded(conn, m.verification_id).await? {
        return Ok(done);
    }
    let owner = run
        .owner
        .ok_or_else(|| RecordError::Verification("it has no owner".into()))?;
    let account = namespace_account(&m.namespace).map_err(RecordError::Invalid)?;
    let scope_owner = run.scope.owner();

    // The namespace belongs to the account its first part names.
    sqlx::query(
        "insert into registry_namespaces (name, owner_id)
         select $1, i.id from identities i where i.id = $2 and i.handle = 'qed:' || $3
         on conflict (name) do nothing",
    )
    .bind(&m.namespace)
    .bind(owner)
    .bind(account)
    .execute(&mut *conn)
    .await?;
    let namespace: Option<(i64, Uuid)> =
        sqlx::query_as("select id, owner_id from registry_namespaces where name = $1")
            .bind(&m.namespace)
            .fetch_optional(&mut *conn)
            .await?;
    let namespace_id = match namespace {
        Some((id, o)) if o == owner => id,
        _ => return Err(RecordError::NamespaceNotOwned(m.namespace.clone())),
    };

    // The imports, in the run's scope, and the closure they give.
    let hashes: Vec<String> = m
        .imports
        .iter()
        .filter_map(|i| i.registry().map(str::to_string))
        .collect();
    let rows = probe_modules(&mut *conn, &hashes, scope_owner).await?;
    let found: HashSet<String> = rows.iter().map(|r| r.get("module_sha256")).collect();
    if let Some(missing) = hashes.iter().find(|h| !found.contains(*h)) {
        return Err(RecordError::UnknownImport(missing.clone()));
    }
    let import_ids: Vec<i64> = rows.iter().map(|r| r.get("id")).collect();
    let depth = rows
        .iter()
        .map(|r| r.get::<i32, _>("depth") + 1)
        .max()
        .unwrap_or(0);
    let (member_ids, members) = member_sums(&mut *conn, &import_ids).await?;
    let own = Sizes::of_entries(&m.entries);
    let total = own.plus(members);
    limits.check(total)?;

    // Every entry it refers to is listed by a module of its closure or is earlier in this one,
    // and none is a statement entry, which is a target and never a dependency.
    let keys: Vec<String> = m.entries.iter().map(Entry::key).collect();
    let refs: Vec<String> = m
        .entries
        .iter()
        .flat_map(|e| e.entries.iter().cloned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let in_closure: HashSet<String> = sqlx::query_scalar(
        "select e.entry_sha256
         from registry_module_entries me join registry_entries e on e.id = me.entry_id
         where me.module_id = any($1) and e.entry_sha256 = any($2) and not e.statement",
    )
    .bind(&member_ids)
    .bind(&refs)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    if let Some((e, r)) = unresolved_reference(&m.entries, &keys, &in_closure) {
        return Err(RecordError::Invalid(format!(
            "{} refers to the entry {r}, which is not in its closure or earlier in the module, or is a statement entry",
            e.constants[0].name
        )));
    }

    let id: Option<i64> = sqlx::query_scalar(
        "insert into registry_modules (module_sha256, environment_id, image_digest, lean_module,
             imports, namespace_id, owner_id, visibility, own_bytes, own_lines, own_declarations,
             closure_bytes, closure_lines, closure_declarations, closure_modules, depth,
             verification_id, attestation_sha256)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
         on conflict do nothing
         returning id",
    )
    .bind(&module_sha256)
    .bind(&env)
    .bind(&image)
    .bind(&m.lean_module)
    .bind(json!(m.imports))
    .bind(namespace_id)
    .bind(owner)
    .bind(&run.visibility)
    .bind(own.bytes as i64)
    .bind(own.lines as i64)
    .bind(own.declarations as i64)
    .bind(total.bytes as i64)
    .bind(total.lines as i64)
    .bind(total.declarations as i64)
    .bind(member_ids.len() as i32)
    .bind(depth)
    .bind(m.verification_id)
    .bind(&run.attestation_sha256)
    .fetch_optional(&mut *conn)
    .await?;
    // The scope holds the module already, from another run: this run records against it, in
    // its own namespace. Its entries, closure and order are the module's, since its hash is.
    let (id, made) = match id {
        Some(id) => (id, true),
        None => (held_module(conn, &module_sha256, scope_owner).await?, false),
    };
    if made {
        sqlx::query(
            "insert into registry_module_closure (module_id, member_id)
             select $1, unnest($2::bigint[])",
        )
        .bind(id)
        .bind(&member_ids)
        .execute(&mut *conn)
        .await?;
    }

    // Entries: new ones are inserted; ones the scope holds already are listed again.
    let rows: Vec<Value> = m
        .entries
        .iter()
        .zip(&keys)
        .map(|(e, k)| {
            json!({
                "entry_sha256": k, "kind": e.kind.as_str(), "levels": e.levels,
                "form": e.form, "lines": e.lines, "lines_sha256": e.lines_sha256(),
                "entry_refs": e.entries, "closure_sha256": e.closure_sha256, "axioms": e.axioms,
                "statement": e.statement, "copy": e.copy,
            })
        })
        .collect();
    let added: HashSet<String> = sqlx::query_scalar(
        "insert into registry_entries (entry_sha256, scope_owner, environment_id, kind, levels,
             form, lines, lines_sha256, entry_refs, closure_sha256, axioms, statement, copy)
         select e.entry_sha256, $1, $2, e.kind,
                array(select x from jsonb_array_elements_text(e.levels) with ordinality t(x, i)
                      order by i),
                e.form, e.lines, e.lines_sha256,
                array(select x from jsonb_array_elements_text(e.entry_refs) with ordinality t(x, i)
                      order by i),
                e.closure_sha256,
                array(select x from jsonb_array_elements_text(e.axioms) with ordinality t(x, i)
                      order by i),
                e.statement, e.copy
         from jsonb_to_recordset($3) as e(entry_sha256 text, kind text, levels jsonb, form text,
              lines text, lines_sha256 text, entry_refs jsonb, closure_sha256 text, axioms jsonb,
              statement boolean, copy boolean)
         order by e.entry_sha256
         on conflict do nothing
         returning entry_sha256",
    )
    .bind(scope_owner)
    .bind(&env)
    .bind(Value::Array(rows))
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let entry_ids: HashMap<String, i64> = sqlx::query_as::<_, (String, i64)>(
        "select entry_sha256, id from registry_entries
          where entry_sha256 = any($1) and scope_owner is null and $2::uuid is null
         union all
         select entry_sha256, id from registry_entries
          where entry_sha256 = any($1) and scope_owner = $2",
    )
    .bind(&keys)
    .bind(scope_owner)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let ids: Vec<i64> = keys
        .iter()
        .map(|k| entry_ids.get(k).copied().ok_or(sqlx::Error::RowNotFound))
        .collect::<Result<_, _>>()?;
    let constants: Vec<Value> = m
        .entries
        .iter()
        .zip(&keys)
        .zip(&ids)
        .filter(|((_, k), _)| added.contains(*k))
        .flat_map(|((e, _), entry_id)| {
            e.constants.iter().enumerate().map(move |(j, c)| {
                json!({
                    "entry_id": entry_id, "position": j, "name": c.name, "kind": c.kind.as_str(),
                    "type_sha256": c.type_sha256, "value_sha256": c.value_sha256,
                    "statement_sha256": c.statement_sha256,
                })
            })
        })
        .collect();
    sqlx::query(
        "insert into registry_constants (entry_id, position, name, kind, type_sha256,
             value_sha256, statement_sha256)
         select c.entry_id, c.position, c.name, c.kind, c.type_sha256, c.value_sha256,
                c.statement_sha256
         from jsonb_to_recordset($1) as c(entry_id bigint, position int, name text, kind text,
              type_sha256 text, value_sha256 text, statement_sha256 text)",
    )
    .bind(Value::Array(constants))
    .execute(&mut *conn)
    .await?;
    let library: Vec<Value> = m
        .entries
        .iter()
        .zip(&keys)
        .zip(&ids)
        .filter(|((_, k), _)| added.contains(*k))
        .flat_map(|((e, _), entry_id)| {
            e.library.iter().map(move |r| {
                json!({"entry_id": entry_id, "module": r.module, "name": r.name,
                       "closure_sha256": r.closure_sha256})
            })
        })
        .collect();
    sqlx::query(
        "insert into registry_library_refs (entry_id, module, name, closure_sha256)
         select r.entry_id, r.module, r.name, r.closure_sha256
         from jsonb_to_recordset($1) as r(entry_id bigint, module text, name text,
              closure_sha256 text)",
    )
    .bind(Value::Array(library))
    .execute(&mut *conn)
    .await?;
    if made {
        sqlx::query(
            "insert into registry_module_entries (module_id, position, entry_id)
             select $1, t.position - 1, t.entry_id
             from unnest($2::bigint[]) with ordinality as t(entry_id, position)",
        )
        .bind(id)
        .bind(&ids)
        .execute(&mut *conn)
        .await?;
    }

    // The namespace binds the Lean module name, and every declaration name and display name,
    // once and for good, whatever the scope. A name it binds to the same module or entry already
    // stays as it is. Names are inserted in (display name, name) order, the order of both unique
    // indexes' conflicts, so two records into one namespace never wait on each other in a cycle.
    let bound: Option<i32> = sqlx::query_scalar(
        "insert into registry_bindings (namespace_id, kind, name, display_name, module_id,
             scope_owner)
         values ($1, 'module', $2, $2, $3, $4)
         on conflict do nothing returning 1",
    )
    .bind(namespace_id)
    .bind(&m.lean_module)
    .bind(id)
    .bind(scope_owner)
    .fetch_optional(&mut *conn)
    .await?;
    if bound.is_none() {
        let held: Option<i64> = sqlx::query_scalar(
            "select module_id from registry_bindings
             where namespace_id = $1 and kind = 'module' and name = $2",
        )
        .bind(namespace_id)
        .bind(&m.lean_module)
        .fetch_optional(&mut *conn)
        .await?;
        if held != Some(id) {
            return Err(RecordError::ModuleNameBound(m.lean_module.clone()));
        }
    }
    let wanted: BTreeMap<&str, (i64, i32)> = m
        .entries
        .iter()
        .zip(&ids)
        .flat_map(|(e, entry_id)| {
            e.constants
                .iter()
                .enumerate()
                .map(move |(j, c)| (c.name.as_str(), (*entry_id, j as i32)))
        })
        .collect();
    let names: Vec<Value> = wanted
        .iter()
        .map(|(name, (entry_id, position))| {
            json!({"name": name, "display_name": display_name(name), "entry_id": entry_id,
                   "position": position})
        })
        .collect();
    let bound: HashSet<String> = sqlx::query_scalar(
        "insert into registry_bindings (namespace_id, kind, name, display_name, module_id,
             entry_id, position, scope_owner)
         select $1, 'constant', b.name, b.display_name, $2, b.entry_id, b.position, $3
         from jsonb_to_recordset($4) as b(name text, display_name text, entry_id bigint,
              position int)
         order by b.display_name, b.name
         on conflict do nothing returning name",
    )
    .bind(namespace_id)
    .bind(id)
    .bind(scope_owner)
    .bind(Value::Array(names))
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let unbound: Vec<&str> = wanted
        .keys()
        .copied()
        .filter(|n| !bound.contains(*n))
        .collect();
    if !unbound.is_empty() {
        let same: HashMap<String, (i64, i32)> = sqlx::query_as::<_, (String, i64, i32)>(
            "select name, entry_id, position from registry_bindings
             where namespace_id = $1 and kind = 'constant' and name = any($2)",
        )
        .bind(namespace_id)
        .bind(&unbound)
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .map(|(n, e, p)| (n, (e, p)))
        .collect();
        if let Some(name) = unbound.iter().find(|n| same.get(**n) != wanted.get(**n)) {
            return Err(RecordError::NameBound((*name).to_string()));
        }
    }

    if !insert_check(conn, id, "made", m.verification_id, &run.facts).await? {
        // Another call recorded this run while this one ran: what it recorded stands, if it is
        // this module. A re-check, or another module, refuses.
        return match recorded(conn, m.verification_id).await? {
            Some(done) if done.id == ModuleId(id) => Ok(done),
            _ => Err(RecordError::Verification(
                "it is recorded as the check of another module".into(),
            )),
        };
    }
    // The run's own trusted checks passed, or it would not have passed.
    record_trusted_check(
        &mut *conn,
        ModuleId(id),
        &run.facts.verifier_sha256,
        &env,
        &image,
        Ok(()),
    )
    .await?;
    insert_run_imports(conn, m.verification_id, &import_ids).await?;
    Ok(Recorded {
        id: ModuleId(id),
        module_sha256,
        reused: keys.len() - added.len(),
        entries: keys,
    })
}

/// What the run `verification_id` recorded, if it recorded a module: a retry gets it again. A
/// run recorded as a re-check made no module, and makes none.
async fn recorded(
    conn: &mut PgConnection,
    verification_id: Uuid,
) -> Result<Option<Recorded>, RecordError> {
    let row: Option<(i64, String, String)> = sqlx::query_as(
        "select m.id, m.module_sha256, c.kind
         from registry_checks c join registry_modules m on m.id = c.module_id
         where c.verification_id = $1",
    )
    .bind(verification_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((id, module_sha256, kind)) = row else {
        return Ok(None);
    };
    if kind != "made" {
        return Err(RecordError::Verification(
            "it is recorded as a re-check, which makes no module".into(),
        ));
    }
    let entries: Vec<String> = sqlx::query_scalar(
        "select e.entry_sha256
         from registry_module_entries me join registry_entries e on e.id = me.entry_id
         where me.module_id = $1 order by me.position",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Some(Recorded {
        id: ModuleId(id),
        module_sha256,
        reused: entries.len(),
        entries,
    }))
}

/// The module of `module_sha256` the scope of `owner` holds, probed on its key.
async fn held_module(
    conn: &mut PgConnection,
    module_sha256: &str,
    owner: Option<Uuid>,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "select id from registry_modules
          where module_sha256 = $1 and scope_owner is null and $2::uuid is null
         union all
         select id from registry_modules where module_sha256 = $1 and scope_owner = $2",
    )
    .bind(module_sha256)
    .bind(owner)
    .fetch_one(&mut *conn)
    .await
}

/// The first reference of `entries` (whose keys are `keys`) that is neither in `in_closure` nor
/// an earlier entry of the module that is not a statement entry, with the entry that makes it.
/// One lookup per reference, so a module of the limit's 20,000 entries takes no quadratic scan.
fn unresolved_reference<'a>(
    entries: &'a [Entry],
    keys: &[String],
    in_closure: &HashSet<String>,
) -> Option<(&'a Entry, &'a str)> {
    let mut first: HashMap<&str, usize> = HashMap::new();
    for (i, (k, e)) in keys.iter().zip(entries).enumerate() {
        if !e.statement {
            first.entry(k.as_str()).or_insert(i);
        }
    }
    entries.iter().enumerate().find_map(|(i, e)| {
        e.entries
            .iter()
            .find(|r| !in_closure.contains(*r) && first.get(r.as_str()).is_none_or(|&j| j >= i))
            .map(|r| (e, r.as_str()))
    })
}

/// The longest name the registry indexes: a declaration name a namespace binds, and a library
/// constant's name an entry refers to. A btree index entry holds at most about 2.7 KB, so a longer
/// name would fail its insert with an error instead of a refusal that names it.
pub const MAX_INDEXED_NAME_BYTES: usize = 1024;

/// Why `m` cannot be recorded in `environment`, before anything is read.
fn module_problem(m: &NewModule, limits: &Limits, environment: &str) -> Option<String> {
    if !is_lean_module(&m.lean_module) {
        return Some(format!("{:?} is not a Lean module name", m.lean_module));
    }
    if m.imports.len() as u64 > limits.imports {
        return Some(format!(
            "the header has more than {} imports",
            limits.imports
        ));
    }
    let mut seen = HashSet::new();
    for i in &m.imports {
        let ok = match i {
            Import::Library(name) => crate::registry_entries::is_library_module(name),
            Import::Registry(sha) => is_sha256(sha),
        };
        if !ok || !seen.insert(i) {
            return Some(format!("the import {i:?} is malformed or named twice"));
        }
    }
    if m.entries.is_empty() || m.entries.len() as u64 > limits.declarations {
        return Some(format!(
            "a module holds 1 to {} entries",
            limits.declarations
        ));
    }
    let mut names = HashSet::new();
    for e in &m.entries {
        if e.environment != environment {
            return Some("an entry was checked in another environment than its run".into());
        }
        if let Some(p) = e.problem(limits) {
            return Some(p);
        }
        let long = e
            .constants
            .iter()
            .map(|c| &c.name)
            .chain(e.library.iter().map(|r| &r.name))
            .find(|n| n.len() > MAX_INDEXED_NAME_BYTES);
        if let Some(n) = long {
            return Some(format!(
                "the name {}... is longer than the {MAX_INDEXED_NAME_BYTES} bytes the registry takes",
                n.chars().take(64).collect::<String>()
            ));
        }
        for c in &e.constants {
            if !names.insert(c.name.as_str()) {
                return Some(format!("the module declares {} twice", c.name));
            }
            if let Some(p) = private_name_problem(&c.name, &m.lean_module) {
                return Some(p);
            }
        }
    }
    None
}

/// Record the check of module `module` by the run `verification_id`, with the run's environment,
/// image, verifier and counted kernels. False when the run is recorded as a check already.
async fn insert_check(
    conn: &mut PgConnection,
    module: i64,
    kind: &str,
    verification_id: Uuid,
    run: &RunFacts,
) -> Result<bool, RecordError> {
    let check: Option<i64> = sqlx::query_scalar(
        "insert into registry_checks (module_id, verification_id, kind, environment_id,
             image_digest, verifier_sha256)
         values ($1, $2, $3, $4, $5, $6)
         on conflict do nothing returning id",
    )
    .bind(module)
    .bind(verification_id)
    .bind(kind)
    .bind(&run.environment)
    .bind(&run.image_digest)
    .bind(&run.verifier_sha256)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(check) = check else {
        return Ok(false);
    };
    let col = |f: &dyn Fn(&KernelResult) -> String| run.kernels.iter().map(f).collect::<Vec<_>>();
    sqlx::query(
        "insert into registry_check_kernels (check_id, kernel, binary_sha256,
             kernel_build_sha256, parser, verdict, cpu_ms)
         select $1, k.kernel, k.bin, k.build, k.parser, k.verdict, k.cpu
         from unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::bigint[])
              as k(kernel, bin, build, parser, verdict, cpu)",
    )
    .bind(check)
    .bind(col(&|k| k.kernel.clone()))
    .bind(col(&|k| k.binary_sha256.clone()))
    .bind(col(&|k| k.kernel_build_sha256.clone()))
    .bind(col(&|k| k.parser.clone()))
    .bind(col(&|k| {
        if k.accepted { "accepted" } else { "rejected" }.to_string()
    }))
    .bind(
        run.kernels
            .iter()
            .map(|k| k.cpu_ms as i64)
            .collect::<Vec<_>>(),
    )
    .execute(&mut *conn)
    .await?;
    Ok(true)
}

/// Record a re-check of a module by the counted kernels of a link of its chain (ADR 0056,
/// decision 13): evidence that keeps it counting where an earlier acceptance no longer does, or a
/// rejection that takes it back with everything whose closure held it. Read from the sealed run
/// `verification_id`, whose counted kernel steps must name this module, and whose scope must be
/// the module's: a re-check of a private module is its owner's private run. A run is the check of
/// one module; recording it again for the same module is ignored.
pub async fn record_check(
    tx: &mut Transaction<'_, Postgres>,
    gate: &ExportChecks,
    module: ModuleId,
    verification_id: Uuid,
) -> Result<(), RecordError> {
    let mut sp = savepoint(tx).await?;
    let result = record_check_in(&mut sp, gate, module, verification_id).await;
    settle(sp, result).await
}

async fn record_check_in(
    conn: &mut PgConnection,
    gate: &ExportChecks,
    module: ModuleId,
    verification_id: Uuid,
) -> Result<(), RecordError> {
    let run = sealed_run(conn, verification_id).await?;
    if !gate.names(&run.facts.environment) {
        return Err(RecordError::ExportChecksOff(run.facts.environment));
    }
    if run.facts.result == RunResult::Fault {
        return Err(RecordError::Verification("it ended in a fault".into()));
    }
    // Only a run that passed is an acceptance. One that failed is a rejection only when a counted
    // kernel rejected the module; otherwise it says nothing of the module.
    if run.facts.result != RunResult::Pass && run.facts.kernels.iter().all(|k| k.accepted) {
        return Err(RecordError::Verification(
            "it did not pass, and no counted kernel rejected the module".into(),
        ));
    }
    let row: Option<(String, Option<Uuid>)> =
        sqlx::query_as("select module_sha256, scope_owner from registry_modules where id = $1")
            .bind(module.0)
            .fetch_optional(&mut *conn)
            .await?;
    let Some((module_sha256, scope_owner)) = row else {
        return Err(RecordError::Verification("no such module".into()));
    };
    if run.facts.module_sha256 != module_sha256 {
        return Err(RecordError::Verification(
            "its counted kernels checked another module than this one".into(),
        ));
    }
    if run.scope.owner() != scope_owner {
        return Err(RecordError::Verification(
            "it is not in the module's scope".into(),
        ));
    }
    if !insert_check(conn, module.0, "recheck", verification_id, &run.facts).await? {
        let recorded: Option<i64> =
            sqlx::query_scalar("select module_id from registry_checks where verification_id = $1")
                .bind(verification_id)
                .fetch_optional(&mut *conn)
                .await?;
        if recorded != Some(module.0) {
            return Err(RecordError::Verification(
                "it is recorded as the check of another module".into(),
            ));
        }
    }
    Ok(())
}

/// Resolve the sealed roots in the verification owner's scope, even for
/// rejected and faulted runs that did not create a registry module.
pub(super) async fn record_sealed_imports(
    tx: &mut Transaction<'_, Postgres>,
    verification_id: Uuid,
    owner: Uuid,
    environment: &str,
    roots: &[crate::export_check::Import],
) -> anyhow::Result<()> {
    let hashes: Vec<_> = roots.iter().map(|r| r.hash.clone()).collect();
    let rows = probe_modules(&mut **tx, &hashes, Some(owner)).await?;
    anyhow::ensure!(rows.len() == roots.len(), "missing registry root");
    let mut ids = Vec::new();
    for (row, root) in rows.iter().zip(roots) {
        let module = module_ref(row);
        anyhow::ensure!(
            module.environment == environment
                && module.module_sha256 == root.hash
                && module.lean_module == root.module,
            "registry root differs from sealed import"
        );
        ids.push(module.id);
    }
    record_run_imports(tx, verification_id, &ids).await?;
    Ok(())
}

/// Record the registry modules a run of the export kind imported, so that [`touched_by`] finds
/// the run when one of them stops counting. [`record_module`] records them for a run that made a
/// module; the worker calls this for a run that made none. Every module must be one the run's
/// scope may import.
pub async fn record_run_imports(
    tx: &mut Transaction<'_, Postgres>,
    verification_id: Uuid,
    imports: &[ModuleId],
) -> Result<(), RecordError> {
    let imports: Vec<i64> = imports.iter().map(|m| m.0).collect();
    let mut sp = savepoint(tx).await?;
    let result = record_run_imports_in(&mut sp, verification_id, &imports).await;
    settle(sp, result).await
}

async fn record_run_imports_in(
    conn: &mut PgConnection,
    verification_id: Uuid,
    imports: &[i64],
) -> Result<(), RecordError> {
    let row: Option<(String, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
        "select v.visibility, v.owner_id, c.owner_id
         from verifications v left join candidates c on c.id = v.candidate_id
         where v.id = $1",
    )
    .bind(verification_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((visibility, v_owner, c_owner)) = row else {
        return Err(RecordError::Verification("no such verification".into()));
    };
    let owner = if visibility == "private" {
        v_owner.or(c_owner)
    } else {
        None
    };
    let outside: Option<String> = sqlx::query_scalar(
        "select module_sha256 from registry_modules
         where id = any($1) and scope_owner is not null and scope_owner is distinct from $2
         limit 1",
    )
    .bind(imports)
    .bind(owner)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(sha) = outside {
        return Err(RecordError::UnknownImport(sha));
    }
    insert_run_imports(conn, verification_id, imports).await
}

async fn insert_run_imports(
    conn: &mut PgConnection,
    verification_id: Uuid,
    imports: &[i64],
) -> Result<(), RecordError> {
    sqlx::query(
        "insert into registry_run_imports (verification_id, module_id)
         select $1, unnest($2::bigint[])
         on conflict do nothing",
    )
    .bind(verification_id)
    .bind(imports)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Record the outcome of the trusted checks of decisions 2 to 4 over a module under `verifier`
/// in `environment` with the library image `image_digest`, from stored data. The first outcome
/// stays. An environment whose image changes under the same id runs them again.
pub async fn record_trusted_check<'e, E: PgExecutor<'e>>(
    ex: E,
    module: ModuleId,
    verifier: &str,
    environment: &str,
    image_digest: &str,
    outcome: Result<(), &str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "insert into registry_trusted_checks (module_id, verifier_sha256, environment_id,
             image_digest, passed, reason)
         values ($1, $2, $3, $4, $5, $6)
         on conflict do nothing",
    )
    .bind(module.0)
    .bind(verifier)
    .bind(environment)
    .bind(image_digest)
    .bind(outcome.is_ok())
    .bind(
        outcome
            .err()
            .map(|r| r.chars().take(512).collect::<String>()),
    )
    .execute(ex)
    .await?;
    Ok(())
}

/// One page of the runs a defect record touches, each once, in order of verification id, after
/// `after` and at most `limit`: the runs that recorded a module one of whose checks names
/// something the record names (a binary, a kernel build, a verifier, an image or an environment),
/// or whose closure holds such a module, and the runs whose registry imports hold one. When a
/// record arrives or is withdrawn, `relist` asks [`run_counting`] of each under the records then
/// active, and lists or takes it back (ADR 0052, decision 6), and asks for the next page after
/// the last id it handled. Read from indexes and stored closures, without recursion. Only a
/// defect record starts this: the runs a rejecting re-check or a new counted kernel touches are
/// found by ADR 0052 Work 8's triggers, not here.
pub async fn touched_by(
    pool: &PgPool,
    defect: &Defect,
    after: Option<Uuid>,
    limit: i64,
) -> sqlx::Result<Vec<Touched>> {
    let affects: Vec<String> = defect.affects.iter().cloned().collect();
    let rows = sqlx::query(
        "with direct as (
             select c.module_id from registry_checks c
              where c.verifier_sha256 = any($1) or c.image_digest = any($1)
                 or c.environment_id = any($1)
             union
             select c.module_id from registry_check_kernels k
              join registry_checks c on c.id = k.check_id
              where k.binary_sha256 = any($1) or k.kernel_build_sha256 = any($1)
         ), touched as (
             select module_id from direct
             union
             select cl.module_id from registry_module_closure cl
              join direct d on d.module_id = cl.member_id
         ), runs as (
             select c.verification_id, c.module_id
               from registry_checks c join touched t on t.module_id = c.module_id
              where c.kind = 'made' and ($2::uuid is null or c.verification_id > $2)
             union all
             select i.verification_id, null::bigint
               from registry_run_imports i join touched t on t.module_id = i.module_id
              where $2::uuid is null or i.verification_id > $2
         )
         select verification_id, max(module_id) as module_id
         from runs group by verification_id order by verification_id limit $3",
    )
    .bind(affects)
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Touched {
            verification_id: r.get("verification_id"),
            module: r.get::<Option<i64>, _>("module_id").map(ModuleId),
        })
        .collect())
}

async fn constants_of(
    pool: &PgPool,
    entry_ids: &[i64],
) -> sqlx::Result<BTreeMap<i64, Vec<Constant>>> {
    let mut out: BTreeMap<i64, Vec<Constant>> = BTreeMap::new();
    for r in sqlx::query(
        "select entry_id, name, kind, type_sha256, value_sha256, statement_sha256
         from registry_constants where entry_id = any($1)
         order by entry_id, position",
    )
    .bind(entry_ids)
    .fetch_all(pool)
    .await?
    {
        out.entry(r.get("entry_id")).or_default().push(Constant {
            name: r.get("name"),
            kind: constant_kind(r.get("kind"))?,
            type_sha256: r.get("type_sha256"),
            value_sha256: r.get("value_sha256"),
            statement_sha256: r.get("statement_sha256"),
        });
    }
    Ok(out)
}

fn decode(what: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("a stored registry {what} is not one QED writes").into())
}

fn entry_kind(s: String) -> sqlx::Result<EntryKind> {
    EntryKind::parse(&s).ok_or_else(|| decode("entry kind"))
}

fn constant_kind(s: String) -> sqlx::Result<ConstantKind> {
    ConstantKind::parse(&s).ok_or_else(|| decode("constant kind"))
}

fn imports_of(v: Value) -> sqlx::Result<Vec<Import>> {
    serde_json::from_value(v).map_err(|_| decode("import list"))
}

#[cfg(test)]
mod tests;
