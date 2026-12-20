//! Fresh private statement pairs, resolved for the authenticated owner. No
//! imported bytes reach a checker until the child and registry agree.
use super::{entries::FC, reader::Table, seams::ReadError};
use anyhow::{Context, ensure};
use qed_core::{
    attestation::EnvironmentRecord,
    db::registry_entries::{self as db, CurrentImports, LoadedModule},
    export_check::{Request, Subject, Target, Visibility, defects},
    registry_entries::{
        Sizes,
        counting::{Defect, Effect, Link},
    },
};
use qed_verify::{
    delta::{self, DeltaRequest, sealed},
    name_table::CountingTable,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

pub(super) struct Resolver {
    pool: sqlx::PgPool,
    image: CountingTable,
    verifier: String,
    kernels: BTreeSet<String>,
    active: Vec<Defect>,
}

#[derive(Debug)]
pub struct Resolved {
    pub(super) header: Vec<qed_verify::kernel_export::Import>,
    pub(super) library: Vec<String>,
    pub(super) wire: Vec<u8>,
    pub(super) pool: qed_verify::kernel_export::Pool,
    pub(super) digest: String,
    original: Request,
}

pub(super) fn libraries(read: &super::seams::Read) -> &[String] {
    read.resolved
        .as_ref()
        .map_or(&read.library_modules, |r| &r.library)
}

pub(super) fn bind(
    req: &Request,
    read: &super::seams::Read,
    header: Vec<qed_verify::kernel_export::Import>,
    modules: &[LoadedModule],
) -> anyhow::Result<Resolved> {
    use qed_verify::kernel_export as ke;
    ensure!(
        allowed(req)
            && matches!(&req.subject,Subject::Pair{target:Target::Statement{entry_sha256},..} if read.target_sha256.as_ref()==Some(entry_sha256)),
        "resolved target differs"
    );
    let sha = read.target_sha256.as_deref().context("missing target")?;
    ensure!(
        read.claim.target.as_deref() == Some(statement(modules, sha)?),
        "wrong statement name"
    );
    let requested: BTreeSet<_> = req.imports.iter().map(|i| (&i.module, &i.hash)).collect();
    let roots: BTreeSet<_> = header
        .iter()
        .filter_map(|i| i.registry.as_ref().map(|h| (&i.module, h)))
        .collect();
    ensure!(
        roots == requested && requested.len() == req.imports.len(),
        "wrong registry bindings"
    );
    let digest =
        qed_core::library_replay::image_sha256(&read.image).context("unbound library image")?;
    let pool = ke::Pool {
        environment: req.environment.clone(),
        image_digest: format!("sha256:{digest}"),
        name_table_sha256: read.name_table_sha256.clone(),
    };
    let mut template = super::input::template(read, &pool);
    template.imports = header.clone();
    let request = super::input::fill(template, read.canonical.clone(), read.canonical_bytes)?;
    let bound = super::closure_input::bind(
        request,
        &pool,
        &read.image,
        read.declarations.len() as u64,
        modules,
    )?;
    Ok(Resolved {
        header,
        library: bound.library_order,
        wire: serde_json::to_vec(&bound.request)?,
        pool,
        digest: read.canonical_sha256.clone(),
        original: req.clone(),
    })
}

pub(super) fn allowed(req: &Request) -> bool {
    req.environment == FC
        && req.visibility == Visibility::Private
        && req.fresh
        && req.candidate.is_none()
        && !req.namespace.is_empty()
        && !req.imports.is_empty()
        && matches!(&req.subject,Subject::Pair{target:Target::Statement{entry_sha256},expected,style}
            if qed_core::library_replay::is_sha256(entry_sha256) && style=="statement" && !expected.is_empty())
}

pub(super) fn matches(req: &Request, read: &super::seams::Read) -> bool {
    let Some(c) = &read.resolved else {
        return req.imports.is_empty()
            && !matches!(
                req.subject,
                Subject::Pair {
                    target: Target::Statement { .. },
                    ..
                }
            );
    };
    allowed(req)
        && c.original == *req
        && matches!(&req.subject,Subject::Pair{target:Target::Statement{entry_sha256},..} if read.target_sha256.as_ref()==Some(entry_sha256))
}

fn refuse(code: &str, message: &str) -> ReadError {
    ReadError::Refused {
        code: code.into(),
        message: message.into(),
        next_step: "Use a current checked challenge visible to this account or send Lean source."
            .into(),
    }
}

impl Resolver {
    pub(super) fn new(
        pool: sqlx::PgPool,
        table: &Table,
        env: &EnvironmentRecord,
        binaries: &[(String, String)],
    ) -> anyhow::Result<Self> {
        let image = CountingTable::open(&table.path, &table.sha256, FC, &table.image)
            .map_err(anyhow::Error::msg)?;
        let kernels: BTreeSet<_> = binaries.iter().map(|(n, _)| n.clone()).collect();
        ensure!(
            kernels.len() == 2 && binaries.len() == 2 && env.id == FC,
            "unexpected registry profile"
        );
        let records = defects::RECORDS;
        let active = records
            .iter()
            .filter(|d| !records.iter().any(|r| r.supersedes.contains(&d.id)))
            .filter_map(|d| {
                let effect = match d.effect {
                    defects::Effect::MayAccept => Effect::MayAccept,
                    defects::Effect::MayReject => Effect::MayReject,
                    defects::Effect::MayFault => return None,
                };
                Some(Defect {
                    id: d.id.into(),
                    effect,
                    affects: d.affects.iter().map(|a| a.to_string()).collect(),
                })
            })
            .collect();
        Ok(Self {
            pool,
            image,
            kernels,
            verifier: env.verifier_sha256.clone(),
            active,
        })
    }
    pub(super) async fn load(&self, req: &Request) -> Result<Arc<Vec<LoadedModule>>, ReadError> {
        if !allowed(req) {
            return Err(refuse(
                "unsupported_export_check",
                "Only fresh private statement pairs are supported here.",
            ));
        }
        let link = Link {
            environment: FC.into(),
            earlier: Vec::new(),
            image: &self.image,
            counted: BTreeMap::from([(FC.into(), self.kernels.clone())]),
        };
        let sizes = Sizes {
            bytes: req.export.bytes,
            ..Sizes::default()
        };
        match db::current_imports(
            &self.pool,
            req.owner,
            &req.imports,
            sizes,
            &link,
            &self.active,
            &self.verifier,
        )
        .await
        {
            Ok(CurrentImports::Ready(m)) => Ok(Arc::new(m)),
            Ok(CurrentImports::Recheck(_)) => Err(refuse(
                "entry_not_counted",
                "A trusted check is due under this verifier.",
            )),
            Err(db::IntakeError::Database(_)) => {
                Err(ReadError::Fault("registry unavailable".into()))
            }
            Err(e) => Err(refuse(
                e.code(),
                "The imported registry closure is unavailable for this check.",
            )),
        }
    }
}

pub(super) fn prepare(
    req: &Request,
    ask: &mut DeltaRequest,
    work: &Path,
    modules: &[LoadedModule],
) -> anyhow::Result<()> {
    let Subject::Pair {
        target: Target::Statement { entry_sha256 },
        expected,
        ..
    } = &req.subject
    else {
        anyhow::bail!("missing statement")
    };
    ensure!(allowed(req), "unsupported registry scope");
    ask.target = Some(delta::Target {
        name: statement(modules, entry_sha256)?.into(),
        expected: expected.clone(),
        disproof: false,
        allow_disproof: true,
    });
    ask.registry_imports = req
        .imports
        .iter()
        .map(|i| (i.module.clone(), i.hash.clone()))
        .collect();
    ensure!(
        ask.registry_imports.len() == req.imports.len(),
        "duplicate registry binding"
    );
    let data: Vec<_> = modules
        .iter()
        .map(|m| sealed::Module {
            hash: m.module_sha256.clone(),
            name: m.lean_module.clone(),
            imports: m.imports.clone(),
            entries: m.entries.iter().map(|r| r.entry.clone()).collect(),
        })
        .collect();
    let bytes = serde_json::to_vec(&data)?;
    ensure!(
        bytes.len() as u64 <= delta::MAX_ENTRY_BYTES,
        "registry file too large"
    );
    let path = work.join("checked-imports.json");
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?
        .write_all(&bytes)?;
    ask.sealed_registry = Some(sealed::File {
        path,
        sha256: qed_core::sha256_hex(&bytes),
    });
    Ok(())
}

fn statement<'a>(modules: &'a [LoadedModule], entry_sha256: &str) -> anyhow::Result<&'a str> {
    let mut found = modules
        .iter()
        .flat_map(|m| &m.entries)
        .filter(|e| e.entry_sha256 == entry_sha256);
    let entry = &found.next().context("missing target")?.entry;
    ensure!(
        found.next().is_none() && entry.statement && !entry.copy && entry.constants.len() == 1,
        "not a unique statement"
    );
    Ok(entry.constants[0].name.as_str())
}
