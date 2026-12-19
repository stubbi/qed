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
//! request whose result would be public sees public records only. A lookup by hash probes each
//! scope it may see on its own index key, so another owner's private record is never read: it
//! answers as a record that does not exist would, through the same query, with the same response.
//!
//! **Off.** [`record_module`] refuses unless `QED_EXPORT_CHECKS` names the environment, so while
//! it names none the tables stay empty and every lookup finds nothing.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};
use sqlx::{PgExecutor, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::module::is_sha256;
use crate::registry_entries::counting::{
    self, CheckFacts, ConstantFacts, Defect, KernelFacts, Link, ModuleFacts, NotCounted,
};
use crate::registry_entries::{
    Constant, ConstantKind, Entry, EntryKind, ExportChecks, Import, LibraryRef, Limits,
    MAX_NAME_BYTES, ModuleKey, OverLimit, Scope, Sizes, is_lean_module, namespace_account,
};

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
    /// The export's sizes and the closure's together.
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

/// Why the worker could not record a module. A run whose module is refused keeps its verdict;
/// it only makes no entries.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error("QED_EXPORT_CHECKS does not name {0}, so no entry is recorded there")]
    ExportChecksOff(String),
    #[error("the module cannot be recorded: {0}")]
    Invalid(String),
    #[error("the verification cannot make entries: {0}")]
    Verification(String),
    #[error("the namespace {0} belongs to another account, or is not this account's name")]
    NamespaceNotOwned(String),
    #[error("the import {0} is no registry module the run's scope may use")]
    UnknownImport(String),
    #[error(transparent)]
    OverLimit(#[from] OverLimit),
    #[error("the registry module {0} is recorded in this scope already")]
    ModuleExists(String),
    #[error("the entry {0} is recorded in this scope already")]
    EntryExists(String),
    #[error("the namespace binds {0} already")]
    NameBound(String),
    #[error("the namespace binds the Lean module name {0} already")]
    ModuleNameBound(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// One counted kernel's result on a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelResult {
    pub kernel: String,
    pub binary_sha256: String,
    /// The `qed.kernel-build/v1` identity.
    pub kernel_build_sha256: String,
    /// The kernel's export parser, by source commit and path.
    pub parser: String,
    pub accepted: bool,
    pub cpu_ms: u64,
}

/// What a run gives the registry when every counted kernel accepted its declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewModule {
    pub environment: String,
    pub image_digest: String,
    pub name_table_sha256: String,
    pub lean_module: String,
    pub imports: Vec<Import>,
    pub namespace: String,
    pub entries: Vec<Entry>,
    pub verification_id: Uuid,
    pub verifier_sha256: String,
    pub kernels: Vec<KernelResult>,
}

/// A re-check of a module by the counted kernels of a link of its chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCheck {
    pub verification_id: Uuid,
    pub environment: String,
    pub image_digest: String,
    pub verifier_sha256: String,
    pub kernels: Vec<KernelResult>,
}

/// What [`record_module`] recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    pub id: ModuleId,
    pub module_sha256: String,
    /// Each entry's key, in the run's order.
    pub entries: Vec<String>,
}

/// A module a defect record touches: one whose check rests on something it names, or one whose
/// closure holds such a module. Its run is `verification_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Touched {
    pub id: ModuleId,
    pub module_sha256: String,
    pub lean_module: String,
    pub environment: String,
    pub scope_owner: Option<Uuid>,
    pub verification_id: Uuid,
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
                n.name as namespace, m.closure_bytes, m.closure_lines, m.closure_declarations,
                m.closure_modules, m.depth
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

/// The module a namespace binds under a Lean module name, if `scope` may see it.
pub async fn resolve_module(
    pool: &PgPool,
    scope: Scope,
    namespace: &str,
    lean_module: &str,
) -> sqlx::Result<Option<ModuleRef>> {
    let row = sqlx::query(&format!(
        "select {MODULE_REF}
         from registry_namespaces n
         join registry_bindings b on b.namespace_id = n.id and b.kind = 'module' and b.name = $2
         join registry_modules m on m.id = b.module_id
         where n.name = $1 and (b.scope_owner is null or b.scope_owner = $3)"
    ))
    .bind(namespace)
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
    let row = sqlx::query(&format!(
        "select {MODULE_REF}, e.entry_sha256, e.kind as entry_kind, e.statement, e.copy, e.axioms,
                c.name as constant, c.kind as constant_kind, c.type_sha256, c.value_sha256,
                c.statement_sha256
         from registry_namespaces n
         join registry_bindings b on b.namespace_id = n.id and b.kind = 'constant' and b.name = $2
         join registry_modules m on m.id = b.module_id
         join registry_entries e on e.id = b.entry_id
         join registry_constants c on c.entry_id = e.id and c.position = b.position
         where n.name = $1 and (b.scope_owner is null or b.scope_owner = $3)"
    ))
    .bind(namespace)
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
         join registry_modules m on m.id = e.module_id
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
    let facts = facts(pool, &closure.modules, link, verifier).await?;
    let due = counting::evaluate(&facts, None, link, defects, verifier)?;
    Ok(due
        .into_iter()
        .map(|i| Due {
            id: closure.modules[i].id,
            module_sha256: closure.modules[i].module_sha256.clone(),
        })
        .collect())
}

/// Whether one module counts in `link`, its closure included: what `relist` asks of each module
/// [`touched_by`] names, and so of the run that made it.
pub async fn module_counting(
    pool: &PgPool,
    module: ModuleId,
    link: &Link<'_>,
    defects: &[Defect],
    verifier: &str,
) -> Result<Vec<Due>, IntakeError> {
    let mut members = closure_members(pool, &[module.0]).await?;
    let subject = members
        .iter()
        .position(|m| m.id == module)
        .ok_or(sqlx::Error::RowNotFound)?;
    // The module comes after its closure.
    let s = members.remove(subject);
    members.push(s);
    let facts = facts(pool, &members, link, verifier).await?;
    let due = counting::evaluate(&facts, Some(members.len() - 1), link, defects, verifier)?;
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
/// entries.
async fn facts(
    pool: &PgPool,
    modules: &[ClosureModule],
    link: &Link<'_>,
    verifier: &str,
) -> sqlx::Result<Vec<ModuleFacts>> {
    let ids: Vec<i64> = modules.iter().map(|m| m.id.0).collect();
    let mut checks: HashMap<i64, Vec<CheckFacts>> = HashMap::new();
    let rows = sqlx::query(
        "select c.id, c.module_id, c.verification_id, c.environment_id, c.image_digest,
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
         where module_id = any($1) and verifier_sha256 = $2 and environment_id = $3",
    )
    .bind(&ids)
    .bind(verifier)
    .bind(&link.environment)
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
            "select e.module_id, c0.name as entry, r.module, r.name, r.closure_sha256
             from registry_library_refs r
             join registry_entries e on e.id = r.entry_id
             join registry_constants c0 on c0.entry_id = e.id and c0.position = 0
             where e.module_id = any($1)
             order by e.module_id, e.position, r.name",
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
            "select e.module_id, c.name, c.kind, e.levels, c.type_sha256, c.value_sha256, e.copy
             from registry_constants c join registry_entries e on e.id = c.entry_id
             where e.module_id = any($1)
             order by e.module_id, e.position, c.position",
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
        .map(|m| ModuleFacts {
            module_sha256: m.module_sha256.clone(),
            lean_module: m.lean_module.clone(),
            environment: m.environment.clone(),
            image: m.image_digest.clone(),
            checks: checks.remove(&m.id.0).unwrap_or_default(),
            trusted: trusted.get(&m.id.0).cloned(),
            library: library.remove(&m.id.0).unwrap_or_default(),
            constants: names.remove(&m.id.0).unwrap_or_default(),
        })
        .collect())
}

/// Every entry of `closure`, with its canonical lines, in import order and each module's order:
/// what the reader resolves the submission's names against and what the slot request carries
/// (ADR 0056, decision 5). Each entry's lines are hashed again and its key computed again from
/// what is stored, and so is each module's hash; a difference refuses the submission
/// (`registry_entry_damaged`). Bounded by decision 1's limit, which [`closure`] applied.
pub async fn load(pool: &PgPool, closure: &Closure) -> Result<Vec<LoadedModule>, IntakeError> {
    let ids: Vec<i64> = closure.modules.iter().map(|m| m.id.0).collect();
    let rows = sqlx::query(
        "select e.id, e.module_id, e.entry_sha256, e.environment_id, e.kind, e.levels, e.form,
                e.lines, e.lines_sha256, e.entry_refs, e.closure_sha256, e.axioms, e.statement,
                e.copy
         from registry_entries e where e.module_id = any($1)
         order by e.module_id, e.position",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let entry_ids: Vec<i64> = rows.iter().map(|r| r.get("id")).collect();
    let mut constants = constants_of(pool, &entry_ids).await?;
    let mut library: HashMap<i64, Vec<LibraryRef>> = HashMap::new();
    for r in sqlx::query(
        "select r.entry_id, r.module, r.name, r.closure_sha256
         from registry_library_refs r join registry_entries e on e.id = r.entry_id
         where e.module_id = any($1)
         order by r.entry_id, r.name, r.module",
    )
    .bind(&ids)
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
            constants: constants.remove(&id).unwrap_or_default(),
            form: r.get("form"),
            lines: r.get("lines"),
            library: library.remove(&id).unwrap_or_default(),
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
            imports: m.imports.clone(),
            entries,
        });
    }
    Ok(out)
}

/// Record a run's module and its entries, in the transaction that records the run's
/// verification or one after it (an entry exists once its run is sealed). The scope is the
/// verification's: a private run makes private entries of its requester, a public run public
/// ones, which may import public modules only. The namespace is the owner's, made on first use.
/// On an error the caller rolls the transaction back: nothing of the module stays.
pub async fn record_module(
    tx: &mut Transaction<'_, Postgres>,
    gate: &ExportChecks,
    limits: &Limits,
    m: &NewModule,
) -> Result<Recorded, RecordError> {
    if !gate.names(&m.environment) {
        return Err(RecordError::ExportChecksOff(m.environment.clone()));
    }
    if let Some(p) = module_problem(m, limits) {
        return Err(RecordError::Invalid(p));
    }
    let account = namespace_account(&m.namespace).map_err(RecordError::Invalid)?;

    // The scope comes from the sealed verification, never from the caller.
    let v = sqlx::query(
        "select v.visibility, v.owner_id, c.owner_id as candidate_owner,
                c.visibility as candidate_visibility, v.environment_id, v.result, v.runner,
                v.attestation_sha256
         from verifications v left join candidates c on c.id = v.candidate_id
         where v.id = $1",
    )
    .bind(m.verification_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| RecordError::Verification("no such verification".into()))?;
    let visibility: String = v.get("visibility");
    let v_owner: Option<Uuid> = v.get("owner_id");
    let c_owner: Option<Uuid> = v.get("candidate_owner");
    let owner = v_owner
        .or(c_owner)
        .ok_or_else(|| RecordError::Verification("it has no owner".into()))?;
    if v.get::<String, _>("runner") != "qed" {
        return Err(RecordError::Verification("it is not QED's own run".into()));
    }
    if !matches!(v.get::<String, _>("result").as_str(), "pass" | "fail") {
        return Err(RecordError::Verification("it ended in a fault".into()));
    }
    if v.get::<Option<String>, _>("environment_id").as_deref() != Some(m.environment.as_str()) {
        return Err(RecordError::Verification(
            "it ran in another environment".into(),
        ));
    }
    if visibility == "private"
        && (v
            .get::<Option<String>, _>("candidate_visibility")
            .as_deref()
            != Some("private")
            || c_owner.is_none()
            || v_owner.is_some_and(|o| Some(o) != c_owner))
    {
        return Err(RecordError::Verification(
            "its owner and visibility disagree with its request's".into(),
        ));
    }
    let scope = Scope::of(&visibility, owner);
    let scope_owner = scope.owner();

    // The namespace belongs to the account its first part names.
    sqlx::query(
        "insert into registry_namespaces (name, owner_id)
         select $1, i.id from identities i where i.id = $2 and i.handle = 'qed:' || $3
         on conflict (name) do nothing",
    )
    .bind(&m.namespace)
    .bind(owner)
    .bind(account)
    .execute(&mut **tx)
    .await?;
    let namespace: Option<(i64, Uuid)> =
        sqlx::query_as("select id, owner_id from registry_namespaces where name = $1")
            .bind(&m.namespace)
            .fetch_optional(&mut **tx)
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
    let rows = probe_modules(&mut **tx, &hashes, scope_owner).await?;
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
    let (member_ids, members) = member_sums(&mut **tx, &import_ids).await?;
    let own = Sizes::of_entries(&m.entries);
    let total = own.plus(members);
    limits.check(total)?;

    // Every entry it refers to is in its closure or earlier in the module, and none is a
    // statement entry, which is a target and never a dependency.
    let keys: Vec<String> = m.entries.iter().map(Entry::key).collect();
    let refs: Vec<String> = m
        .entries
        .iter()
        .flat_map(|e| e.entries.iter().cloned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let in_closure: HashSet<String> = sqlx::query_scalar(
        "select entry_sha256 from registry_entries
         where module_id = any($1) and entry_sha256 = any($2) and not statement",
    )
    .bind(&member_ids)
    .bind(&refs)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect();
    for (i, e) in m.entries.iter().enumerate() {
        let earlier = |r: &String| {
            keys[..i]
                .iter()
                .zip(&m.entries)
                .any(|(k, d)| k == r && !d.statement)
        };
        if let Some(r) = e
            .entries
            .iter()
            .find(|r| !in_closure.contains(*r) && !earlier(r))
        {
            return Err(RecordError::Invalid(format!(
                "{} refers to the entry {r}, which is not in its closure or earlier in the module, or is a statement entry",
                e.constants[0].name
            )));
        }
    }

    let module_sha256 = ModuleKey {
        environment: &m.environment,
        lean_module: &m.lean_module,
        imports: &m.imports,
        entries: m
            .entries
            .iter()
            .zip(&keys)
            .map(|(e, k)| (k.clone(), e.lines_sha256()))
            .collect(),
    }
    .sha256();
    let id: Option<i64> = sqlx::query_scalar(
        "insert into registry_modules (module_sha256, environment_id, image_digest,
             name_table_sha256, lean_module, imports, namespace_id, owner_id, visibility,
             own_bytes, own_lines, own_declarations, closure_bytes, closure_lines,
             closure_declarations, closure_modules, depth, verification_id, attestation_sha256)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18,
                 $19)
         on conflict do nothing
         returning id",
    )
    .bind(&module_sha256)
    .bind(&m.environment)
    .bind(&m.image_digest)
    .bind(&m.name_table_sha256)
    .bind(&m.lean_module)
    .bind(json!(m.imports))
    .bind(namespace_id)
    .bind(owner)
    .bind(&visibility)
    .bind(own.bytes as i64)
    .bind(own.lines as i64)
    .bind(own.declarations as i64)
    .bind(total.bytes as i64)
    .bind(total.lines as i64)
    .bind(total.declarations as i64)
    .bind(member_ids.len() as i32)
    .bind(depth)
    .bind(m.verification_id)
    .bind(v.get::<String, _>("attestation_sha256"))
    .fetch_optional(&mut **tx)
    .await?;
    let Some(id) = id else {
        return Err(RecordError::ModuleExists(module_sha256));
    };
    sqlx::query(
        "insert into registry_module_closure (module_id, member_id)
         select $1, unnest($2::bigint[])",
    )
    .bind(id)
    .bind(&member_ids)
    .execute(&mut **tx)
    .await?;

    let entries: Vec<Value> = m
        .entries
        .iter()
        .zip(&keys)
        .enumerate()
        .map(|(i, (e, k))| {
            json!({
                "position": i, "entry_sha256": k, "kind": e.kind.as_str(), "levels": e.levels,
                "form": e.form, "lines": e.lines, "lines_sha256": e.lines_sha256(),
                "entry_refs": e.entries, "closure_sha256": e.closure_sha256, "axioms": e.axioms,
                "statement": e.statement, "copy": e.copy,
            })
        })
        .collect();
    let added: Vec<i32> = sqlx::query_scalar(
        "insert into registry_entries (module_id, position, entry_sha256, scope_owner,
             environment_id, kind, levels, form, lines, lines_sha256, entry_refs, closure_sha256,
             axioms, statement, copy)
         select $1, e.position, e.entry_sha256, $2, $3, e.kind,
                array(select x from jsonb_array_elements_text(e.levels) with ordinality t(x, i)
                      order by i),
                e.form, e.lines, e.lines_sha256,
                array(select x from jsonb_array_elements_text(e.entry_refs) with ordinality t(x, i)
                      order by i),
                e.closure_sha256,
                array(select x from jsonb_array_elements_text(e.axioms) with ordinality t(x, i)
                      order by i),
                e.statement, e.copy
         from jsonb_to_recordset($4) as e(position int, entry_sha256 text, kind text,
              levels jsonb, form text, lines text, lines_sha256 text, entry_refs jsonb,
              closure_sha256 text, axioms jsonb, statement boolean, copy boolean)
         on conflict do nothing
         returning position",
    )
    .bind(id)
    .bind(scope_owner)
    .bind(&m.environment)
    .bind(Value::Array(entries))
    .fetch_all(&mut **tx)
    .await?;
    if added.len() != m.entries.len() {
        let added: HashSet<usize> = added.into_iter().map(|p| p as usize).collect();
        let first = (0..m.entries.len())
            .find(|i| !added.contains(i))
            .unwrap_or(0);
        return Err(RecordError::EntryExists(
            m.entries[first].constants[0].name.clone(),
        ));
    }

    let constants: Vec<Value> = m
        .entries
        .iter()
        .enumerate()
        .flat_map(|(i, e)| {
            e.constants.iter().enumerate().map(move |(j, c)| {
                json!({
                    "entry": i, "position": j, "name": c.name, "kind": c.kind.as_str(),
                    "type_sha256": c.type_sha256, "value_sha256": c.value_sha256,
                    "statement_sha256": c.statement_sha256,
                })
            })
        })
        .collect();
    let constant_count = constants.len();
    sqlx::query(
        "insert into registry_constants (entry_id, position, name, kind, type_sha256,
             value_sha256, statement_sha256)
         select e.id, c.position, c.name, c.kind, c.type_sha256, c.value_sha256,
                c.statement_sha256
         from jsonb_to_recordset($2) as c(entry int, position int, name text, kind text,
              type_sha256 text, value_sha256 text, statement_sha256 text)
         join registry_entries e on e.module_id = $1 and e.position = c.entry",
    )
    .bind(id)
    .bind(Value::Array(constants))
    .execute(&mut **tx)
    .await?;
    let refs: Vec<Value> = m
        .entries
        .iter()
        .enumerate()
        .flat_map(|(i, e)| {
            e.library.iter().map(move |r| {
                json!({"entry": i, "module": r.module, "name": r.name,
                       "closure_sha256": r.closure_sha256})
            })
        })
        .collect();
    sqlx::query(
        "insert into registry_library_refs (entry_id, module, name, closure_sha256)
         select e.id, r.module, r.name, r.closure_sha256
         from jsonb_to_recordset($2) as r(entry int, module text, name text,
              closure_sha256 text)
         join registry_entries e on e.module_id = $1 and e.position = r.entry",
    )
    .bind(id)
    .bind(Value::Array(refs))
    .execute(&mut **tx)
    .await?;

    // The namespace binds the Lean module name and every declaration name, once and for good.
    let bound: Option<i32> = sqlx::query_scalar(
        "insert into registry_bindings (namespace_id, kind, name, module_id, scope_owner)
         values ($1, 'module', $2, $3, $4)
         on conflict do nothing returning 1",
    )
    .bind(namespace_id)
    .bind(&m.lean_module)
    .bind(id)
    .bind(scope_owner)
    .fetch_optional(&mut **tx)
    .await?;
    if bound.is_none() {
        return Err(RecordError::ModuleNameBound(m.lean_module.clone()));
    }
    let bound: HashSet<String> = sqlx::query_scalar(
        "insert into registry_bindings (namespace_id, kind, name, module_id, entry_id, position,
             scope_owner)
         select $1, 'constant', c.name, $2, c.entry_id, c.position, $3
         from registry_constants c join registry_entries e on e.id = c.entry_id
         where e.module_id = $2
         on conflict do nothing returning name",
    )
    .bind(namespace_id)
    .bind(id)
    .bind(scope_owner)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect();
    if bound.len() != constant_count {
        let name = m
            .entries
            .iter()
            .flat_map(|e| &e.constants)
            .find(|c| !bound.contains(&c.name))
            .map(|c| c.name.clone())
            .unwrap_or_default();
        return Err(RecordError::NameBound(name));
    }

    insert_check(
        tx,
        id,
        "made",
        &NewCheck {
            verification_id: m.verification_id,
            environment: m.environment.clone(),
            image_digest: m.image_digest.clone(),
            verifier_sha256: m.verifier_sha256.clone(),
            kernels: m.kernels.clone(),
        },
    )
    .await?;
    // The run's own trusted checks passed, or it would have made no entries.
    record_trusted_check(
        &mut **tx,
        ModuleId(id),
        &m.verifier_sha256,
        &m.environment,
        Ok(()),
    )
    .await?;
    Ok(Recorded {
        id: ModuleId(id),
        module_sha256,
        entries: keys,
    })
}

/// Why `m` cannot be recorded, before anything is read.
fn module_problem(m: &NewModule, limits: &Limits) -> Option<String> {
    if !is_lean_module(&m.lean_module) {
        return Some(format!("{:?} is not a Lean module name", m.lean_module));
    }
    if m.image_digest.is_empty() || m.image_digest.len() > MAX_NAME_BYTES {
        return Some("the library image's digest is missing".into());
    }
    if !is_sha256(&m.name_table_sha256) || !is_sha256(&m.verifier_sha256) {
        return Some("the name table and the verifier are named by SHA-256".into());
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
            Import::Library(name) => is_lean_module(name),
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
        if e.environment != m.environment {
            return Some("an entry was checked in another environment".into());
        }
        if let Some(p) = e.problem(limits) {
            return Some(p);
        }
        if let Some(c) = e.constants.iter().find(|c| !names.insert(c.name.as_str())) {
            return Some(format!("the module declares {} twice", c.name));
        }
    }
    kernels_problem(&m.kernels, true)
}

fn kernels_problem(kernels: &[KernelResult], all_accepted: bool) -> Option<String> {
    if kernels.is_empty() {
        return Some("no counted kernel result".into());
    }
    let mut seen = HashSet::new();
    for k in kernels {
        if k.kernel.is_empty()
            || k.kernel.len() > 128
            || !seen.insert(&k.kernel)
            || !is_sha256(&k.binary_sha256)
            || !is_sha256(&k.kernel_build_sha256)
            || k.parser.is_empty()
            || k.parser.len() > 512
        {
            return Some(format!("the kernel result of {:?} is malformed", k.kernel));
        }
        if all_accepted && !k.accepted {
            return Some(format!(
                "{} did not accept the module: only accepted declarations become entries",
                k.kernel
            ));
        }
    }
    None
}

async fn insert_check(
    tx: &mut Transaction<'_, Postgres>,
    module: i64,
    kind: &str,
    c: &NewCheck,
) -> Result<(), RecordError> {
    let check: Option<i64> = sqlx::query_scalar(
        "insert into registry_checks (module_id, verification_id, kind, environment_id,
             image_digest, verifier_sha256)
         values ($1, $2, $3, $4, $5, $6)
         on conflict do nothing returning id",
    )
    .bind(module)
    .bind(c.verification_id)
    .bind(kind)
    .bind(&c.environment)
    .bind(&c.image_digest)
    .bind(&c.verifier_sha256)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(check) = check else {
        return Ok(());
    };
    let col = |f: &dyn Fn(&KernelResult) -> String| c.kernels.iter().map(f).collect::<Vec<_>>();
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
        c.kernels
            .iter()
            .map(|k| k.cpu_ms as i64)
            .collect::<Vec<_>>(),
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Record a re-check of a module by the counted kernels of a link of its chain (ADR 0056,
/// decision 13): evidence that keeps it counting where an earlier acceptance no longer does, or a
/// rejection that takes it back with everything whose closure held it. A second record of the
/// same run is ignored.
pub async fn record_check(
    tx: &mut Transaction<'_, Postgres>,
    module: ModuleId,
    check: &NewCheck,
) -> Result<(), RecordError> {
    if let Some(p) = kernels_problem(&check.kernels, false) {
        return Err(RecordError::Invalid(p));
    }
    if !is_sha256(&check.verifier_sha256) || check.image_digest.is_empty() {
        return Err(RecordError::Invalid(
            "a check names its verifier by SHA-256 and its image by digest".into(),
        ));
    }
    insert_check(tx, module.0, "recheck", check).await
}

/// Record the outcome of the trusted checks of decisions 2 to 4 over a module under `verifier`
/// in `environment`, from stored data. The first outcome stays.
pub async fn record_trusted_check<'e, E: PgExecutor<'e>>(
    ex: E,
    module: ModuleId,
    verifier: &str,
    environment: &str,
    outcome: Result<(), &str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "insert into registry_trusted_checks (module_id, verifier_sha256, environment_id, passed,
             reason)
         values ($1, $2, $3, $4, $5)
         on conflict do nothing",
    )
    .bind(module.0)
    .bind(verifier)
    .bind(environment)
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

/// The modules a defect record touches, in pages of `limit` after `after`: every module one of
/// whose checks names something the record names (a binary, a kernel build, a verifier, an image
/// or an environment), and every module whose closure holds one. With each, the run that made
/// it. When a record arrives or is withdrawn, `relist` asks [`module_counting`] of each again
/// under the records then active, and lists or takes back its run (ADR 0052, decision 6). Read
/// from indexes and the stored closures, without recursion.
pub async fn touched_by(
    pool: &PgPool,
    defect: &Defect,
    after: Option<ModuleId>,
    limit: i64,
) -> sqlx::Result<Vec<Touched>> {
    let affects: Vec<&String> = defect.affects.iter().collect();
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
         )
         select m.id, m.module_sha256, m.lean_module, m.environment_id, m.scope_owner,
                m.verification_id
         from registry_modules m join touched t on t.module_id = m.id
         where m.id > $2
         order by m.id
         limit $3",
    )
    .bind(&affects)
    .bind(after.map_or(0, |a| a.0))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Touched {
            id: ModuleId(r.get("id")),
            module_sha256: r.get("module_sha256"),
            lean_module: r.get("lean_module"),
            environment: r.get("environment_id"),
            scope_owner: r.get("scope_owner"),
            verification_id: r.get("verification_id"),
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
