//! Private direct-library exports. Registration consumes the reader's exact entries only
//! after the database has sealed the matching kernel evidence. No reuse or public listing.
use super::{KernelRun, Read, Request};
use anyhow::{Context, ensure};
use qed_core::{
    export_check::Visibility,
    library_replay::{image_sha256, is_sha256},
    registry_entries::{Entry, Import, ModuleKey},
    run::{StepKind, StepVerdict},
};
use qed_verify::delta::{DeltaRequest, MAX_ENTRY_BYTES, Reading};
use std::io::{BufRead, BufReader, Read as _};

pub(super) const FC: &str = "v4.33.1-fc-9097e2f9";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    entry: Entry,
    entry_sha256: String,
}

pub(super) fn verified(ask: &DeltaRequest, r: &Reading) -> anyhow::Result<Vec<Entry>> {
    let Some(path) = &ask.entries_out else {
        return Ok(Vec::new());
    };
    let file = std::fs::File::open(path)?;
    // The limit on the units excludes JSON quoting and references.
    let max = MAX_ENTRY_BYTES * 3;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= max,
        "entry file too large"
    );
    let mut rows = BufReader::new(file.take(max + 1)).lines();
    let mut result = Vec::new();
    let mut declared = r.declarations.iter();
    let mut size = 0u64;
    for summary in &r.entries {
        let row: Row = serde_json::from_str(&rows.next().context("missing entry")??)?;
        let entry = row.entry;
        size += entry.lines.len() as u64;
        ensure!(
            size <= MAX_ENTRY_BYTES
                && entry.environment == ask.environment
                && entry.form == r.canonical.form
                && (!entry.statement || (!entry.copy && entry.constants.len() == 1))
                && entry.lines.ends_with('\n')
                && entry.lines.len() as u64 == summary.lines_bytes
                && entry.lines_sha256() == summary.lines_sha256
                && row.entry_sha256 == summary.entry_sha256
                && entry.key() == summary.entry_sha256
                && entry.constants.len() == summary.names.len()
                && !entry.constants.is_empty(),
            "entry differs from the reading"
        );
        for (i, c) in entry.constants.iter().enumerate() {
            let d = declared.next().context("missing declaration")?;
            ensure!(
                d.name == c.name
                    && d.statement_entry == entry.statement
                    && summary.names[i] == c.name
                    && (if d.kind == "def" {
                        "definition"
                    } else {
                        &d.kind
                    }) == c.kind.as_str()
                    && d.type_sha256 == c.type_sha256
                    && c.statement_sha256
                        .as_ref()
                        .is_none_or(|s| s == &d.statement_sha256)
                    && (i != 0
                        || (d.closure_sha256 == entry.closure_sha256
                            && d.copy == entry.copy
                            && d.level_params == entry.levels
                            && d.axioms == entry.axioms)),
                "entry constant differs from the reading"
            );
        }
        result.push(entry);
    }
    ensure!(
        size == r.entry_bytes && rows.next().is_none(),
        "entry file differs"
    );
    Ok(result)
}

pub(super) fn imports(read: &Read) -> Vec<Import> {
    if let Some(c) = &read.resolved {
        return c
            .header
            .iter()
            .map(|i| match &i.registry {
                Some(h) => Import::Registry(h.clone()),
                None => Import::Library(i.module.clone()),
            })
            .collect();
    }
    read.library_modules
        .iter()
        .cloned()
        .map(Import::Library)
        .collect()
}

fn module_key(req: &Request, read: &Read) -> String {
    let entries = read
        .entries
        .iter()
        .map(|e| (e.key(), e.lines_sha256()))
        .collect();
    ModuleKey {
        environment: &req.environment,
        image_digest: &read.image,
        lean_module: &req.module,
        imports: &imports(read),
        entries,
    }
    .sha256()
}

/// Probe only names this private check owns. Insertion checks them again under
/// the transaction to cover collisions between this query and the seal.
pub(super) async fn preflight(
    pool: &sqlx::PgPool,
    req: &Request,
    read: &Read,
) -> anyhow::Result<Option<qed_core::db::export_checks::End>> {
    use qed_core::db::registry_entries::RecordError as E;
    use qed_core::registry_entries::{display_name, namespace_account};
    let unavailable = || refusal(&E::NamespaceNotOwned(req.namespace.clone()));
    let Ok(handle) = namespace_account(&req.namespace) else {
        return Ok(unavailable());
    };
    let owns: bool = sqlx::query_scalar(
        "select exists(select 1 from identities i
        where i.id=$1 and i.handle='qed:' || $2 and not exists
        (select 1 from registry_namespaces n where n.name=$3 and n.owner_id<>i.id))",
    )
    .bind(req.owner)
    .bind(handle)
    .bind(&req.namespace)
    .fetch_one(pool)
    .await?;
    if !owns {
        return Ok(unavailable());
    }
    let mut constants = Vec::new();
    for entry in &read.entries {
        let hash = entry.key();
        for (position, c) in entry.constants.iter().enumerate() {
            constants.push(serde_json::json!({"n":c.name,"printed":display_name(&c.name),"pos":position,"sha":hash}));
        }
    }
    let conflict:bool = sqlx::query_scalar(
        "select exists(select 1 from registry_namespaces ns
            join registry_bindings b on b.namespace_id=ns.id and b.kind='module' and b.name=$3
            join registry_modules m on m.id=b.module_id
            where ns.name=$1 and ns.owner_id=$2 and (m.module_sha256<>$4 or b.scope_owner is distinct from $2))
         or exists(select 1 from registry_namespaces ns
            join registry_bindings b on b.namespace_id=ns.id and b.kind='constant'
            join registry_entries e on e.id=b.entry_id
            join jsonb_to_recordset($5) as x(n text, printed text, pos int, sha text)
              on b.name=x.n or b.display_name=x.printed
            where ns.name=$1 and ns.owner_id=$2 and
              (b.name<>x.n or b.position<>x.pos or e.entry_sha256<>x.sha or b.scope_owner is distinct from $2))")
        .bind(&req.namespace).bind(req.owner).bind(&req.module).bind(module_key(req,read))
        .bind(serde_json::Value::Array(constants)).fetch_one(pool).await?;
    Ok(if conflict {
        refusal(&E::NameBound(req.module.clone()))
    } else {
        None
    })
}

pub(super) fn bind(
    req: &Request,
    read: &Read,
    kernels: &mut [KernelRun],
    expected: &[(String, String)],
) -> anyhow::Result<()> {
    if read.entries.is_empty()
        || kernels.is_empty()
        || !kernels.iter().all(|k| k.step.verdict == StepVerdict::Ok)
    {
        return Ok(());
    }
    ensure!(
        req.environment == FC
            && req.visibility == Visibility::Private
            && super::imports::matches(req, read)
            && !req.namespace.is_empty()
            && kernels.len() == expected.len()
            && kernels.len() == 2,
        "unexpected registry scope or profile"
    );
    let module = module_key(req, read);
    ensure!(is_sha256(&module), "invalid module identity");
    for k in kernels {
        let step = &mut k.step;
        let name = step
            .name
            .strip_prefix("kernel:")
            .context("missing kernel name")?;
        let binary = &expected
            .iter()
            .find(|(n, _)| n == name)
            .context("unknown kernel")?
            .1;
        image_sha256(&step.image).context("unpinned checker image")?;
        let parser = step
            .outputs
            .get("parser")
            .and_then(|v| v.as_str())
            .context("missing export parser")?;
        let build = super::builds::identity(name, binary, parser)?;
        ensure!(
            step.kind == StepKind::Kernel
                && step.counts
                && step.exit_code == Some(0)
                && step.signal.is_none()
                && is_sha256(binary),
            "missing counted checker evidence"
        );
        step.outputs
            .insert("registry_module_sha256".into(), module.clone().into());
        step.outputs
            .insert("binary_sha256".into(), binary.clone().into());
        step.outputs
            .insert("kernel_build_sha256".into(), build.into());
    }
    Ok(())
}

pub(super) fn refusal(
    error: &qed_core::db::registry_entries::RecordError,
) -> Option<qed_core::db::export_checks::End> {
    use qed_core::db::export_checks::End;
    use qed_core::db::registry_entries::RecordError as E;
    use qed_core::registry_entries::OverLimit;
    let (code, message, next) = match error {
        E::Database(_) | E::Verification(_) | E::ExportChecksOff(_) => return None,
        E::NamespaceNotOwned(_) => (
            "namespace_not_owned",
            "The namespace is not available.",
            "Use your own account namespace.",
        ),
        E::NameBound(_) | E::ModuleNameBound(_) => (
            "name_taken",
            "A name is already bound in this namespace.",
            "Use another namespace or change the submitted name.",
        ),
        E::OverLimit(e) => (
            OverLimit::CODE,
            "The registry closure exceeds the limit.",
            e.next_step(),
        ),
        E::UnknownImport(_) => (
            "registry_module_unknown",
            "The import is unavailable.",
            "Check the imported module hash.",
        ),
        E::Invalid(_) => (
            "invalid_registry_module",
            "The module cannot be registered.",
            "Check its names and export format.",
        ),
    };
    Some(End {
        outcome: super::Outcome::Refused,
        code: Some(super::Code::Refused),
        reader_code: Some(code.into()),
        reason: Some(message.into()),
        next_step: Some(next.into()),
        run_id: None,
        verification_id: None,
        detail: None,
    })
}

pub(super) fn statements_match(req: &Request, read: &Read) -> bool {
    let Some(mut names) = req.private_challenge() else {
        return false;
    };
    if !read.claim.conditional
        || read.claim.theorem.is_some()
        || read.claim.target.is_some()
        || read.claim.polarity.is_some()
        || read.target_sha256.is_some()
    {
        return false;
    }
    let mut declared = read.declarations.iter();
    let mut axioms = std::collections::BTreeSet::new();
    for entry in &read.entries {
        if entry
            .problem(&qed_core::registry_entries::Limits::INITIAL)
            .is_some()
            || entry.environment != FC
            || entry.statement && (entry.copy || entry.constants.len() != 1)
        {
            return false;
        }
        let key = entry.key();
        for c in &entry.constants {
            let Some(d) = declared.next() else {
                return false;
            };
            if d.name != c.name
                || d.entry_sha256 != key
                || entry.statement != names.remove(c.name.as_str())
                || entry.statement && (d.kind != "theorem" || d.axioms != entry.axioms)
                || !entry.statement
                    && d.axioms
                        .iter()
                        .any(|a| !super::ALLOWED_AXIOMS.contains(&a.as_str()))
            {
                return false;
            }
            axioms.extend(d.axioms.iter().cloned());
        }
    }
    names.is_empty()
        && declared.next().is_none()
        && axioms.into_iter().eq(read.claim.axioms.iter().cloned())
}
