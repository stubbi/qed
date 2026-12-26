//! Direct library checks (ADR 0056, decisions 2 and 3). The operator pins the table separately
//! from the mounted image. Neither the submission nor the table itself can supply a pin.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use async_trait::async_trait;
use qed_core::attestation::{DeclarationsDigest, EnvironmentRecord};
use qed_core::export_check::{Request, Subject, Target};
use qed_core::library_basis::{Basis, basis};
use qed_core::library_replay::{image_sha256, is_sha256};
use qed_core::run::{StepKind, StepRecord, StepVerdict};
use qed_core::witness::{DeclarationHashes, declarations_sha256};
use qed_verify::delta::{self, DeltaRequest, Outcome, Reading};
use qed_verify::pipeline::{Analyzer, analyze::Usage, file_sha256};

use super::seams::{Declared, Given, Read, ReadClaim, ReadError, Reader};
use super::{LIBRARY_ROLE, steps};

const TABLES: &str = "/opt/qed/name-tables";
const WALL: Duration = Duration::from_secs(15);

pub(super) struct Approved;

impl Given for Approved {
    fn given(&self, environment: &str, image: &str) -> bool {
        basis(environment, image) == Basis::Given
    }
}

pub(super) struct Mounted {
    resolver: Option<super::imports::Resolver>,
    analyzer: Arc<Analyzer>,
    tables: BTreeMap<String, Table>,
}

pub(super) struct Table {
    pub(super) path: PathBuf,
    pub(super) sha256: String,
    pub(super) image: String,
    version: String,
    githash: String,
}

impl Mounted {
    /// The digest `QED_EXPORT_NAME_TABLES` pins for `environment`'s table.
    pub(super) fn table_sha256(&self, environment: &str) -> Option<&str> {
        self.tables.get(environment).map(|t| t.sha256.as_str())
    }

    pub fn new(
        analyzer: Arc<Analyzer>,
        environments: &BTreeMap<String, EnvironmentRecord>,
        serving: &qed_core::export_check::Serving,
        pool: sqlx::PgPool,
        counted: &BTreeMap<String, Vec<(String, String)>>,
    ) -> anyhow::Result<Self> {
        let pins = std::env::var("QED_EXPORT_NAME_TABLES")
            .context("export checks need QED_EXPORT_NAME_TABLES")?;
        let tables = tables(&pins, environments).context("invalid QED_EXPORT_NAME_TABLES")?;
        check_mounts(&tables, serving)?;
        let fc = super::entries::FC;
        let resolver = if serving.serves(fc) {
            Some(super::imports::Resolver::new(
                pool,
                tables.get(fc).context("missing FC table")?,
                environments.get(fc).context("missing FC environment")?,
                counted.get(fc).context("missing FC profile")?,
            )?)
        } else {
            None
        };
        Ok(Self {
            analyzer,
            tables,
            resolver,
        })
    }
}

/// Check the operator pin before claiming jobs. The analysis child still verifies its own input.
fn check_mounts(
    tables: &BTreeMap<String, Table>,
    serving: &qed_core::export_check::Serving,
) -> anyhow::Result<()> {
    for id in serving.environments() {
        let table = tables
            .get(id)
            .with_context(|| format!("QED_EXPORT_NAME_TABLES lacks a pin for {id}"))?;
        ensure!(table.path.is_file(), "missing name table for {id}");
        ensure!(
            file_sha256(&table.path)? == table.sha256,
            "name table digest differs for {id}"
        );
    }
    Ok(())
}

/// A duplicate or malformed pin invalidates the whole setting. Only an ADR 0058 environment
/// matched to the mounted image can contribute a path component.
fn tables(
    pins: &str,
    environments: &BTreeMap<String, EnvironmentRecord>,
) -> anyhow::Result<BTreeMap<String, Table>> {
    let mut tables = BTreeMap::new();
    for pin in pins.split(',') {
        let mut parts = pin.split(':');
        let (Some(id), Some(digest), Some(sha), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            anyhow::bail!("expected an environment, image SHA-256 and table SHA-256 per pin");
        };
        let env = environments
            .get(id)
            .context("unknown environment for a name table")?;
        let image = env
            .images
            .get(LIBRARY_ROLE)
            .context("no mounted library image")?;
        ensure!(
            env.id == id
                && Approved.given(id, image)
                && image_sha256(image) == Some(digest)
                && is_sha256(sha),
            "invalid image or name table pin for {id}"
        );
        let version = env
            .toolchain
            .strip_prefix("leanprover/lean4:v")
            .context("unknown Lean toolchain")?;
        ensure!(
            !version.is_empty()
                && env.lean_githash.len() == 40
                && env
                    .lean_githash
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "invalid Lean build for {id}"
        );
        let table = Table {
            path: Path::new(TABLES).join(format!("{id}.bin")),
            sha256: sha.into(),
            image: image.clone(),
            version: version.into(),
            githash: env.lean_githash.clone(),
        };
        ensure!(
            tables.insert(id.to_owned(), table).is_none(),
            "multiple name tables for {id}"
        );
    }
    Ok(tables)
}

fn request(
    req: &Request,
    table: &Table,
    export: &Path,
    work: &Path,
) -> Result<DeltaRequest, ReadError> {
    let unsupported = || ReadError::Refused {
        code: "unsupported_export_check".into(),
        message: "This check needs a module or a statement-style pair against a library constant, \
                  with direct library imports only."
            .into(),
        next_step: "Send the Lean source instead.".into(),
    };
    if !req.imports.is_empty() {
        return Err(unsupported());
    }
    let mut statements = Vec::new();
    let target = match &req.subject {
        Subject::Challenge { statements: names } if req.private_challenge().is_some() => {
            statements.clone_from(names);
            None
        }
        Subject::Module => None,
        Subject::Pair {
            target: Target::Library { name },
            expected,
            style,
        } if style == "statement" && !name.is_empty() && !expected.is_empty() => {
            Some(delta::Target {
                name: name.clone(),
                expected: expected.clone(),
                disproof: false,
                allow_disproof: true,
            })
        }
        _ => return Err(unsupported()),
    };
    Ok(DeltaRequest {
        export: export.to_owned(),
        table: table.path.clone(),
        name_table_sha256: table.sha256.clone(),
        image: table.image.clone(),
        environment: req.environment.clone(),
        lean_version: table.version.clone(),
        lean_githash: table.githash.clone(),
        registry_imports: BTreeMap::new(),
        registry: Vec::new(),
        sealed_registry: None,
        statements,
        target,
        namespace: BTreeMap::new(),
        canonical_out: Some(work.join("canonical.export")),
        entries_out: (req.environment == super::entries::FC
            && req.visibility == qed_core::export_check::Visibility::Private
            && !req.namespace.is_empty())
        .then(|| work.join("entries.ndjson")),
    })
}

/// Reader diagnostics can quote arbitrary export text. PostgreSQL text cannot hold NUL.
fn diagnostic(text: &str) -> String {
    text[..text.floor_char_boundary(8192)].replace(['\0', '\n', '\r'], " ")
}

#[async_trait]
impl Reader for Mounted {
    async fn read(&self, req: &Request, export: &Path, work: &Path) -> Result<Read, ReadError> {
        let table = self
            .tables
            .get(&req.environment)
            .ok_or_else(|| ReadError::Fault("no pinned name table for this environment".into()))?;
        let (ask, loaded) = if req.imports.is_empty() {
            (request(req, table, export, work)?, None)
        } else {
            let resolver = self
                .resolver
                .as_ref()
                .ok_or_else(|| ReadError::Fault("no registry resolver".into()))?;
            let modules = resolver.load(req).await?;
            let mut base = req.clone();
            base.imports.clear();
            base.subject = Subject::Module;
            let mut ask = request(&base, table, export, work)?;
            let req = req.clone();
            let work = work.to_owned();
            let data = modules.clone();
            let ask = tokio::task::spawn_blocking(move || {
                super::imports::prepare(&req, &mut ask, &work, &data)?;
                Ok::<_, anyhow::Error>(ask)
            })
            .await
            .map_err(|e| ReadError::Fault(e.to_string()))?
            .map_err(|_| ReadError::Refused {
                code: "target_unknown".into(),
                message: "The supplied imports do not resolve to an eligible statement.".into(),
                next_step: "Use a statement entry in the supplied challenge.".into(),
            })?;
            (ask, Some(modules))
        };
        let started_at = steps::now();
        // Only Analyzer::delta authenticates the table and applies the child's CPU and memory
        // limits. It refuses to run in process even with QED_ANALYSIS=in-process.
        let (outcome, usage) = self.analyzer.delta(&ask, WALL).await;
        let reading = match outcome.map_err(|e| ReadError::Fault(diagnostic(&e)))? {
            Outcome::Refused(r) => {
                return Err(ReadError::Refused {
                    code: r.code,
                    message: diagnostic(&r.message),
                    next_step: r.next_step,
                });
            }
            Outcome::Fault { message } => return Err(ReadError::Fault(diagnostic(&message))),
            Outcome::Read(r) => *r,
        };
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let resolved = if let Some(modules) = loaded {
                let header = super::closure_input::imports(&reading, &req.imports, &modules)
                    .map_err(|e| ReadError::Fault(e.to_string()))?;
                Some((modules, header))
            } else {
                None
            };
            let mut read = checked(&req, ask, reading, started_at, usage)?;
            if let Some((modules, header)) = resolved {
                read.resolved = Some(Arc::new(
                    super::imports::bind(&req, &read, header, &modules)
                        .map_err(|e| ReadError::Fault(e.to_string()))?,
                ));
            }
            Ok(read)
        })
        .await
        .map_err(|e| ReadError::Fault(e.to_string()))?
    }
}

/// Bind the child reply to the submission, table and exact bytes handed to the kernels. Even a
/// failed statement comparison can be sealed without a kernel, so check the file here as well.
fn checked(
    req: &Request,
    ask: DeltaRequest,
    r: Reading,
    started_at: String,
    usage: Usage,
) -> Result<Read, ReadError> {
    if r.schema != delta::SCHEMA
        || r.module != req.module
        || r.export_sha256 != req.export.sha256
        || !is_sha256(&r.export_sha256)
        || r.export_bytes != req.export.bytes
        || r.export_bytes > delta::MAX_EXPORT_BYTES
        || r.name_table_sha256 != ask.name_table_sha256
        || r.registry_modules.is_empty() != req.imports.is_empty()
        || ask.sealed_registry.is_some() != !req.imports.is_empty()
        || r.library_imports.len() > delta::MAX_IMPORTS
    {
        return Err(ReadError::Fault(
            "the submission, table or imports differ from the reading".into(),
        ));
    }
    if let (Some(t), Some(pin), None) = (&ask.target, &r.pin, &r.target_sha256)
        && t.name == pin.target
        && !pin.holds
        && !pin.reason.is_empty()
        && pin.declaration.is_none()
    {
        return Err(ReadError::Refused {
            code: "target_unknown".into(),
            message: diagnostic(&pin.reason),
            next_step: "Name an unambiguous constant in the environment's library.".into(),
        });
    }
    linked(ask, r, started_at, usage)
        .map_err(|e| ReadError::Fault(format!("inconsistent delta reading: {e:#}")))
}

fn linked(ask: DeltaRequest, r: Reading, started_at: String, usage: Usage) -> anyhow::Result<Read> {
    let entries = super::entries::verified(&ask, &r)?;
    let canonical = ask.canonical_out.context("missing canonical output")?;
    ensure!(
        r.canonical.form == qed_verify::canonical::FORM
            && (1..=delta::MAX_EXPORT_BYTES).contains(&r.canonical.bytes)
            && std::fs::metadata(&canonical)?.len() == r.canonical.bytes
            && file_sha256(&canonical)? == r.canonical.sha256,
        "canonical export differs"
    );
    let (declarations, digest) = listed(&r, &ask.statements)?;
    let mut claim = ReadClaim {
        conditional: !ask.statements.is_empty(),
        axioms: declarations
            .iter()
            .flat_map(|d| d.axioms.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let mut verdict = StepVerdict::Ok;
    let mut reason = String::new();
    match (ask.target, r.pin, r.target_sha256.as_deref()) {
        (None, None, None) => {}
        (Some(t), Some(pin), Some(sha)) => {
            let first = t
                .expected
                .iter()
                .find_map(|name| declarations.iter().find(|d| &d.name == name));
            ensure!(
                pin.target == t.name
                    && is_sha256(sha)
                    && pin.declaration.as_ref() == first.map(|d| &d.name)
                    && pin.holds == pin.reason.is_empty()
                    && (pin.disproof == t.disproof
                        || (pin.holds && !t.disproof && t.allow_disproof)),
                "target or declaration differs"
            );
            claim.target = Some(pin.target);
            if pin.holds {
                ensure!(
                    first.is_some_and(|d| d.kind == "theorem"),
                    "the pin names no theorem"
                );
                claim.theorem = pin.declaration;
                claim.polarity = Some(if pin.disproof { "disproof" } else { "proof" }.into());
            } else {
                verdict = StepVerdict::Rejected;
                reason = diagnostic(&pin.reason);
            }
        }
        _ => anyhow::bail!("unresolved or unexpected target"),
    }
    // Native exports may name Init twice. Preserve the order used by kernel_input.
    let mut seen = BTreeSet::new();
    let library_modules = r
        .library_imports
        .into_iter()
        .filter(|m| seen.insert(m.clone()))
        .collect();
    Ok(Read {
        resolved: None,
        entries,
        canonical,
        canonical_sha256: r.canonical.sha256,
        canonical_bytes: r.canonical.bytes,
        form: r.canonical.form,
        library_modules,
        image: ask.image,
        name_table_sha256: r.name_table_sha256,
        target_sha256: r.target_sha256,
        declarations,
        digest,
        claim,
        step: StepRecord {
            idx: 0,
            name: "analyze".into(),
            kind: StepKind::Analyze,
            command: vec!["/proc/self/exe".into(), "analyze".into()],
            image: String::new(),
            sandbox: "worker".into(),
            started_at,
            finished_at: steps::now(),
            wall_ms: usage.wall_ms,
            cpu_ms: usage.cpu_ms,
            peak_memory_bytes: usage.peak_memory_bytes,
            exit_code: Some(0),
            signal: None,
            verdict,
            counts: true,
            reason,
            log: None,
            outputs: BTreeMap::new(),
        },
    })
}

/// Entry summaries and declarations have the same order. One inductive entry can cover several
/// names. The trailing copies already in the library are absent from the canonical export.
fn listed(
    r: &Reading,
    statements: &[String],
) -> anyhow::Result<(Vec<Declared>, DeclarationsDigest)> {
    let mut declarations = Vec::new();
    let mut requested: BTreeSet<_> = statements.iter().collect();
    let mut hashes = Vec::new();
    let mut seen = BTreeSet::new();
    let mut declared = r.declarations.iter();
    for (index, entry) in r.entries.iter().enumerate() {
        ensure!(
            !entry.names.is_empty()
                && is_sha256(&entry.entry_sha256)
                && is_sha256(&entry.lines_sha256),
            "invalid entry"
        );
        for name in &entry.names {
            let d = declared.next().context("missing declaration")?;
            ensure!(
                d.name == *name
                    && seen.insert(name)
                    && d.entry == Some(index as u32)
                    && !d.left_out
                    && d.statement_entry == requested.remove(name)
                    && (!d.statement_entry || (!d.copy && d.kind == "theorem"))
                    && is_sha256(&d.type_sha256)
                    && is_sha256(&d.statement_sha256)
                    && is_sha256(&d.closure_sha256),
                "invalid declaration or entry link"
            );
            declarations.push(Declared {
                name: name.clone(),
                kind: d.kind.clone(),
                statement_sha256: d.statement_sha256.clone(),
                closure_sha256: d.closure_sha256.clone(),
                entry_sha256: entry.entry_sha256.clone(),
                axioms: d.axioms.clone(),
            });
            hashes.push(DeclarationHashes {
                name: name.clone(),
                kind: d.kind.clone(),
                type_sha256: d.type_sha256.clone(),
                statement_sha256: d.statement_sha256.clone(),
                axioms: d.axioms.clone(),
            });
        }
    }
    ensure!(
        requested.is_empty()
            && r.canonical.declarations == declarations.len() as u64
            && declared.all(|d| d.copy
                && d.left_out
                && d.entry.is_none()
                && !d.statement_entry
                && seen.insert(&d.name)),
        "declarations differ from canonical export"
    );
    let digest = DeclarationsDigest {
        count: hashes.len() as u64,
        sha256: declarations_sha256(&hashes)?,
    };
    Ok((declarations, digest))
}

#[cfg(test)]
mod tests;
