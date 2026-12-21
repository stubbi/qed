//! The export input of the counted kernels (ADR 0056, decision 5).
//!
//! A counted kernel of this kind is one process, used once. Before the lease it may import the
//! library modules of a pool ([`prepare`]); at the lease it gets one request, a
//! [`KernelRequest`]. The request names the library image and its name table, carries the
//! submission's canonical export (`qed.canonical-export/v1`), the header's imports, and every
//! registry module of the closure with its entries' canonical lines. [`KernelRequest::kernel_input`]
//! checks the request against the slot's [`Pool`] (the slot checks of decision 5: digests, hashes,
//! names, the closure) and writes the kernel input (`qed.kernel-input/v1`), which
//! [`PreparedKernel::check`] gives to the kernel under its CPU limit (decision 4). The kernel reads
//! it with a parser of its own and exits 0 only when it accepted every new declaration and every
//! rule held. The formats are specified in `docs/kernel-input.md`.
//!
//! The same code runs in a slot after its lease (`qed-verify slot`) and as the one-shot step
//! command of the batch path (`qed-verify export-check`, decision 12).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use qed_core::canonical;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::env::{Environment, ExportInputSpec, KernelSpec};

mod one_shot;
pub use one_shot::CheckCommand;

/// The schema of a slot request.
pub const REQUEST_SCHEMA: &str = "qed.kernel-request/v1";
/// The format of what a kernel reads on standard input.
pub const INPUT_FORMAT: &str = "qed.kernel-input/v1";
/// The one canonical form the export inputs read (decision 2).
pub const CANONICAL_FORM: &str = "qed.canonical-export/v1";
/// The schema of the record a registry module's hash is taken over.
pub const REGISTRY_MODULE_SCHEMA: &str = "qed.registry-module/v1";
/// The schema of an outcome.
pub const OUTCOME_SCHEMA: &str = "qed.kernel-outcome/v1";
/// The environment variable that names, comma separated, the environments whose runs may use the
/// export input (decision 1). Unset or empty, the path is off.
pub const SWITCH: &str = "QED_EXPORT_CHECKS";

/// CPU seconds a counted kernel process has for one check (decision 4).
pub const KERNEL_CPU_SECONDS: u64 = 30;
/// The longest line of a canonical export (ADR 0056, Qualification: "a line over 1 MiB").
pub const MAX_LINE_BYTES: usize = 1 << 20;
/// The largest canonical export (Qualification: "a file over 16 MiB").
pub const MAX_EXPORT_BYTES: usize = 16 << 20;
/// The largest closure of registry entries (Qualification: "whose closure is over 16 MiB").
pub const MAX_CLOSURE_BYTES: usize = 16 << 20;
/// The one-shot command and the worker enforce the same upper bound before parsing or sending.
pub const MAX_REQUEST_BYTES: usize = 2 * (MAX_EXPORT_BYTES + MAX_CLOSURE_BYTES);

/// What a slot was made with, and what every request it serves must name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    /// The environment id.
    pub environment: String,
    /// The library image's digest (`sha256:…`).
    pub image_digest: String,
    /// The SHA-256 of the image's library name table (ADR 0055, decision 5; ADR 0057).
    pub name_table_sha256: String,
}

/// The library a request is checked against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    pub image_digest: String,
    pub name_table_sha256: String,
}

/// The submission's canonical export, as the reader wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalExport {
    pub form: String,
    /// SHA-256 of the lines, each followed by a line feed.
    pub sha256: String,
    pub lines: Vec<String>,
}

/// One import of a header or of a registry module: a library module by its Lean name, or a
/// registry module by its hash, under the Lean name the importer gives it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Import {
    pub module: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<String>,
}

/// One registry entry of a request: its canonical lines and their hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    /// The entry's key (decision 6).
    pub entry_sha256: String,
    pub form: String,
    /// SHA-256 of `lines`, each followed by a line feed.
    pub lines_sha256: String,
    /// The entry is a theorem the same as a library theorem of its name (decision 2).
    #[serde(default)]
    pub copy: bool,
    pub lines: Vec<String>,
}

/// One registry module of a request's closure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryModule {
    /// [`registry_module_sha256`] of the other fields.
    pub hash: String,
    /// The Lean module name the module records.
    pub module: String,
    pub environment: String,
    pub imports: Vec<Import>,
    pub entries: Vec<Entry>,
}

/// What a slot reads at its lease (decision 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelRequest {
    pub schema: String,
    pub environment: String,
    pub library: Library,
    pub export: CanonicalExport,
    /// The header's imports, in its order.
    pub imports: Vec<Import>,
    /// Every registry module of the header's closure, each once, in any order.
    #[serde(default)]
    pub registry_modules: Vec<RegistryModule>,
}

#[derive(Serialize)]
struct EntryIdentity<'a> {
    name: &'a str,
    entry_sha256: &'a str,
    form: &'a str,
    lines_sha256: &'a str,
    copy: bool,
}

#[derive(Serialize)]
struct RegistryModuleIdentity<'a> {
    schema: &'a str,
    environment: &'a str,
    module: &'a str,
    imports: &'a [Import],
    entries: Vec<EntryIdentity<'a>>,
}

/// The hash of a registry module: SHA-256 of the canonical JSON of its environment, Lean module
/// name, imports, and each entry's name, key, form, lines hash and copy mark, in order
/// (`qed.registry-module/v1`).
pub fn registry_module_sha256(m: &RegistryModule) -> Result<String, canonical::CanonicalError> {
    canonical::sha256_of_serializable(&RegistryModuleIdentity {
        schema: REGISTRY_MODULE_SCHEMA,
        environment: &m.environment,
        module: &m.module,
        imports: &m.imports,
        entries: m
            .entries
            .iter()
            .map(|e| EntryIdentity {
                name: &e.name,
                entry_sha256: &e.entry_sha256,
                form: &e.form,
                lines_sha256: &e.lines_sha256,
                copy: e.copy,
            })
            .collect(),
    })
}

/// SHA-256 of `lines`, each followed by a line feed: the bytes of a canonical export.
pub fn lines_sha256(lines: &[String]) -> String {
    let mut h = Sha256::new();
    for l in lines {
        h.update(l.as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())
}

/// Why a slot refuses a request before its kernel reads anything. Each is a fault of the trusted
/// side or a forgery, never a verdict on the submission.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    #[error("the request's schema is {0}, not {REQUEST_SCHEMA}")]
    Schema(String),
    #[error("the request is for environment {request}, the slot's is {pool}")]
    Environment { request: String, pool: String },
    #[error("the request names library image {request}, the slot was made with {pool}")]
    Image { request: String, pool: String },
    #[error("the request names name table {request}, the slot was made with {pool}")]
    NameTable { request: String, pool: String },
    #[error("{what} is in form {form}; the export inputs read {CANONICAL_FORM}")]
    Form { what: String, form: String },
    #[error("{what}: its lines do not hash to {named}")]
    LinesHash { what: String, named: String },
    #[error("{what}: a line has {bytes} bytes, more than {MAX_LINE_BYTES}")]
    LineTooLong { what: String, bytes: usize },
    #[error("{what}: a line holds a line break")]
    LineBreak { what: String },
    #[error("the export has {0} bytes, more than {MAX_EXPORT_BYTES}")]
    ExportTooLarge(usize),
    #[error("the registry entries of the closure have {0} bytes, more than {MAX_CLOSURE_BYTES}")]
    ClosureTooLarge(usize),
    #[error("the export has no lines")]
    EmptyExport,
    #[error(
        "{what}: a copied entry must contain only its meta line and copied theorem, not {lines} lines"
    )]
    CopyShape { what: String, lines: usize },
    #[error("registry module {hash}: its fields hash to {computed}")]
    ModuleHash { hash: String, computed: String },
    #[error("registry module {0} is in the request twice")]
    DuplicateModule(String),
    #[error("registry module {hash} is of environment {environment}, the request of {request}")]
    ModuleEnvironment {
        hash: String,
        environment: String,
        request: String,
    },
    #[error("{importer} imports registry module {hash}, which the request does not carry")]
    MissingModule { importer: String, hash: String },
    #[error(
        "{importer} imports registry module {hash} as {named}, which the module records as {recorded}"
    )]
    ModuleName {
        importer: String,
        hash: String,
        named: String,
        recorded: String,
    },
    #[error("registry module {0} is not in the header's closure")]
    ExtraModule(String),
    #[error("registry module {0} imports itself through its imports")]
    Cycle(String),
    #[error("module name {0:?} is not a Lean module name QED accepts")]
    ModuleNameSyntax(String),
    #[error("registry modules {0} and {1} record one Lean module name")]
    SameName(String, String),
    #[error("{0}")]
    Canonical(String),
}

impl RequestError {
    /// The code of the refusal, for the outcome and the logs.
    pub fn code(&self) -> &'static str {
        match self {
            RequestError::Schema(_) => "request_schema",
            RequestError::Environment { .. } => "request_environment",
            RequestError::Image { .. } | RequestError::NameTable { .. } => "request_library",
            RequestError::Form { .. } => "request_form",
            RequestError::LinesHash { .. } | RequestError::ModuleHash { .. } => "request_hash",
            RequestError::LineTooLong { .. }
            | RequestError::LineBreak { .. }
            | RequestError::ExportTooLarge(_)
            | RequestError::ClosureTooLarge(_)
            | RequestError::EmptyExport => "request_size",
            _ => "request_closure",
        }
    }
}

/// The kernel input for one request, and what the request named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelInput {
    /// The bytes the kernel reads on standard input.
    pub bytes: Vec<u8>,
    /// The library modules whose closure the kernel finalizes, in the order it imports them.
    pub library_imports: Vec<String>,
    /// The registry modules of the closure, in import order.
    pub registry_modules: Vec<String>,
    pub sha256: String,
}

fn check_lines(what: &str, lines: &[String]) -> Result<usize, RequestError> {
    let mut bytes = 0;
    for l in lines {
        if l.len() > MAX_LINE_BYTES {
            return Err(RequestError::LineTooLong {
                what: what.into(),
                bytes: l.len(),
            });
        }
        if l.contains(['\n', '\r']) {
            return Err(RequestError::LineBreak { what: what.into() });
        }
        bytes += l.len() + 1;
    }
    Ok(bytes)
}

/// A Lean module name as the kernel input spells it: its components. QED accepts names whose
/// components are non-empty and need no quoting.
fn module_components(name: &str) -> Result<Vec<&str>, RequestError> {
    let parts: Vec<&str> = name.split('.').collect();
    let plain = |p: &str| {
        !p.is_empty()
            && !p.starts_with(|c: char| c.is_ascii_digit())
            && p.chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '\'')
    };
    if parts.iter().all(|p| plain(p)) {
        Ok(parts)
    } else {
        Err(RequestError::ModuleNameSyntax(name.into()))
    }
}

/// Formal Conjectures includes quoted file names such as `ErdosProblems.«1»`. Require
/// exactly the spelling used by QED's library enumeration. Registry names remain plain.
pub(crate) fn library_components(name: &str) -> Result<Vec<String>, RequestError> {
    if name.contains('«') {
        let parts = crate::library_replay::components(name);
        if crate::library_replay::escaped(&parts).as_deref() == Ok(name) {
            return Ok(parts);
        }
        return Err(RequestError::ModuleNameSyntax(name.into()));
    }
    module_components(name).map(|parts| parts.into_iter().map(str::to_owned).collect())
}

/// Validate both the operator's pool list and each resident's command before preloading.
pub fn valid_resident_imports(imports: &[String]) -> bool {
    let mut roots = std::collections::BTreeSet::new();
    !imports.is_empty()
        && imports.len() <= crate::delta::MAX_IMPORTS
        && imports.iter().all(|m| {
            roots.insert(m)
                && !m.starts_with('-')
                && !m.contains(['\n', '\r', '\0'])
                && library_components(m).is_ok()
        })
}

impl KernelRequest {
    /// The mounted agent may submit only bounded, non-copy registry units
    /// in FC. The worker resolves scope and counting. Both kernel transports
    /// independently check the complete wire closure before starting a job.
    pub(crate) fn mounted_input(&self, pool: &Pool) -> anyhow::Result<KernelInput> {
        use anyhow::ensure;
        use qed_core::library_replay::is_sha256;
        let limits = qed_core::registry_entries::Limits::INITIAL;
        ensure!(
            self.imports.len() as u64 <= limits.imports
                && self.registry_modules.len() as u64 <= limits.modules,
            "too many modules"
        );
        if !self.registry_modules.is_empty() {
            let image = pool
                .image_digest
                .strip_prefix("sha256:")
                .unwrap_or_default();
            ensure!(
                pool.environment == "v4.33.1-fc-9097e2f9"
                    && is_sha256(image)
                    && qed_core::library_basis::basis_of_digest(&pool.environment, image)
                        == qed_core::library_basis::Basis::Given
                    && is_sha256(&pool.name_table_sha256),
                "unqualified registry pool"
            );
            let mut count = 0;
            let mut bytes = 0;
            let names: std::collections::BTreeSet<_> = self
                .registry_modules
                .iter()
                .map(|m| m.module.as_str())
                .collect();
            for m in &self.registry_modules {
                ensure!(
                    !m.entries.is_empty() && m.imports.len() as u64 <= limits.imports,
                    "invalid registry module"
                );
                for e in &m.entries {
                    ensure!(
                        !e.copy
                            && is_sha256(&e.entry_sha256)
                            && !e.lines.is_empty()
                            && !e.lines.iter().any(String::is_empty),
                        "unsupported registry entry"
                    );
                    count += 1;
                    bytes += check_lines("registry entry", &e.lines)?;
                }
            }
            ensure!(
                count <= limits.declarations
                    && bytes + check_lines("export", &self.export.lines)? <= limits.bytes as usize,
                "oversized closure"
            );
            ensure!(
                self.imports
                    .iter()
                    .chain(self.registry_modules.iter().flat_map(|m| &m.imports))
                    .all(|i| i.registry.is_some() || !names.contains(i.module.as_str())),
                "ambiguous registry name"
            );
        }
        Ok(self.kernel_input(pool)?)
    }

    /// Check the request as a slot checks it (decision 5) and write the kernel input: the library
    /// imports of the header and of every registry module of its closure, then each entry of each
    /// registry module in import order as a unit of its own, then the submission.
    pub fn kernel_input(&self, pool: &Pool) -> Result<KernelInput, RequestError> {
        if self.schema != REQUEST_SCHEMA {
            return Err(RequestError::Schema(self.schema.clone()));
        }
        if self.environment != pool.environment {
            return Err(RequestError::Environment {
                request: self.environment.clone(),
                pool: pool.environment.clone(),
            });
        }
        if self.library.image_digest != pool.image_digest {
            return Err(RequestError::Image {
                request: self.library.image_digest.clone(),
                pool: pool.image_digest.clone(),
            });
        }
        if self.library.name_table_sha256 != pool.name_table_sha256 {
            return Err(RequestError::NameTable {
                request: self.library.name_table_sha256.clone(),
                pool: pool.name_table_sha256.clone(),
            });
        }
        if self.export.form != CANONICAL_FORM {
            return Err(RequestError::Form {
                what: "the export".into(),
                form: self.export.form.clone(),
            });
        }
        if self.export.lines.is_empty() {
            return Err(RequestError::EmptyExport);
        }
        let export_bytes = check_lines("the export", &self.export.lines)?;
        if export_bytes > MAX_EXPORT_BYTES {
            return Err(RequestError::ExportTooLarge(export_bytes));
        }
        if lines_sha256(&self.export.lines) != self.export.sha256 {
            return Err(RequestError::LinesHash {
                what: "the export".into(),
                named: self.export.sha256.clone(),
            });
        }
        let mut by_hash: BTreeMap<&str, &RegistryModule> = BTreeMap::new();
        let mut by_name: BTreeMap<&str, &str> = BTreeMap::new();
        let mut closure_bytes = 0;
        for m in &self.registry_modules {
            if by_hash.insert(&m.hash, m).is_some() {
                return Err(RequestError::DuplicateModule(m.hash.clone()));
            }
            if let Some(other) = by_name.insert(&m.module, &m.hash) {
                return Err(RequestError::SameName(other.into(), m.hash.clone()));
            }
            if m.environment != self.environment {
                return Err(RequestError::ModuleEnvironment {
                    hash: m.hash.clone(),
                    environment: m.environment.clone(),
                    request: self.environment.clone(),
                });
            }
            let computed =
                registry_module_sha256(m).map_err(|e| RequestError::Canonical(e.to_string()))?;
            if computed != m.hash {
                return Err(RequestError::ModuleHash {
                    hash: m.hash.clone(),
                    computed,
                });
            }
            module_components(&m.module)?;
            for e in &m.entries {
                let what = format!("entry {} of registry module {}", e.name, m.hash);
                if e.form != CANONICAL_FORM {
                    return Err(RequestError::Form {
                        what,
                        form: e.form.clone(),
                    });
                }
                closure_bytes += check_lines(&what, &e.lines)?;
                // Until qed.registry-module/v2 authenticates a declaration ordinal, a copy is
                // deliberately one theorem declaration. The kernel input's copies:[0] can then
                // refer only to that theorem, never to an earlier dependency declaration.
                if e.copy && e.lines.len() != 2 {
                    return Err(RequestError::CopyShape {
                        what,
                        lines: e.lines.len(),
                    });
                }
                if lines_sha256(&e.lines) != e.lines_sha256 {
                    return Err(RequestError::LinesHash {
                        what,
                        named: e.lines_sha256.clone(),
                    });
                }
            }
        }
        if closure_bytes > MAX_CLOSURE_BYTES {
            return Err(RequestError::ClosureTooLarge(closure_bytes));
        }
        // The closure, depth first in the order of each import list, each module after the
        // modules it imports, as Lean orders an import closure.
        let mut library: Vec<String> = Vec::new();
        let mut order: Vec<&RegistryModule> = Vec::new();
        let mut done: BTreeSet<&str> = BTreeSet::new();
        let mut visiting: BTreeSet<&str> = BTreeSet::new();
        visit(
            "the header",
            &self.imports,
            &by_hash,
            &mut library,
            &mut order,
            &mut done,
            &mut visiting,
        )?;
        if let Some(extra) = by_hash.keys().find(|h| !done.contains(**h)) {
            return Err(RequestError::ExtraModule((*extra).into()));
        }
        let mut units: Vec<(&str, Vec<usize>, &[String])> = Vec::new();
        for m in &order {
            for e in &m.entries {
                units.push(("entries", if e.copy { vec![0] } else { vec![] }, &e.lines));
            }
        }
        units.push(("submission", vec![], &self.export.lines));
        let mut out = Vec::with_capacity(export_bytes + closure_bytes + 4096);
        let imports: Vec<Vec<String>> = library
            .iter()
            .map(|n| library_components(n))
            .collect::<Result<_, _>>()?;
        let header = serde_json::json!({
            "format": INPUT_FORMAT,
            "imports": imports,
            "units": units.len(),
        });
        out.extend(canonical::to_vec(&header).map_err(|e| RequestError::Canonical(e.to_string()))?);
        out.push(b'\n');
        for (kind, copies, lines) in &units {
            let h = serde_json::json!({
                "copies": copies,
                "form": CANONICAL_FORM,
                "kind": kind,
                "lines": lines.len(),
            });
            out.extend(canonical::to_vec(&h).map_err(|e| RequestError::Canonical(e.to_string()))?);
            out.push(b'\n');
            for l in lines.iter() {
                out.extend_from_slice(l.as_bytes());
                out.push(b'\n');
            }
        }
        let sha256 = hex::encode(Sha256::digest(&out));
        Ok(KernelInput {
            bytes: out,
            library_imports: library,
            registry_modules: order.iter().map(|m| m.hash.clone()).collect(),
            sha256,
        })
    }
}

fn visit<'a>(
    importer: &str,
    imports: &'a [Import],
    by_hash: &BTreeMap<&str, &'a RegistryModule>,
    library: &mut Vec<String>,
    order: &mut Vec<&'a RegistryModule>,
    done: &mut BTreeSet<&'a str>,
    visiting: &mut BTreeSet<&'a str>,
) -> Result<(), RequestError> {
    for i in imports {
        match &i.registry {
            None => {
                library_components(&i.module)?;
                if !library.contains(&i.module) {
                    library.push(i.module.clone());
                }
            }
            Some(hash) => {
                let Some(m) = by_hash.get(hash.as_str()) else {
                    return Err(RequestError::MissingModule {
                        importer: importer.into(),
                        hash: hash.clone(),
                    });
                };
                if m.module != i.module {
                    return Err(RequestError::ModuleName {
                        importer: importer.into(),
                        hash: hash.clone(),
                        named: i.module.clone(),
                        recorded: m.module.clone(),
                    });
                }
                if done.contains(m.hash.as_str()) {
                    continue;
                }
                if !visiting.insert(&m.hash) {
                    return Err(RequestError::Cycle(m.hash.clone()));
                }
                visit(
                    &format!("registry module {}", m.hash),
                    &m.imports,
                    by_hash,
                    library,
                    order,
                    done,
                    visiting,
                )?;
                visiting.remove(m.hash.as_str());
                done.insert(&m.hash);
                order.push(m);
            }
        }
    }
    Ok(())
}

/// When a slot's kernel imports its library: after the lease (`Cold`, also the one-shot step),
/// before it with the closure finalized (`Pool`), or before it with the module files read and
/// the closure finalized after it (`Generic`). The modules are library module names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotMode {
    Cold,
    Pool(Vec<String>),
    Generic(Vec<String>),
}

impl SlotMode {
    fn args(&self) -> Vec<String> {
        match self {
            SlotMode::Cold => Vec::new(),
            SlotMode::Pool(ms) => std::iter::once("--pool".to_string())
                .chain(ms.iter().cloned())
                .collect(),
            SlotMode::Generic(ms) => std::iter::once("--generic".to_string())
                .chain(ms.iter().cloned())
                .collect(),
        }
    }
}

/// How a check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Exit 0: every declaration accepted, every rule held.
    Accepted,
    /// Exit 10: the kernel or a rule explicitly rejected the input.
    Rejected,
    /// Exit 2: the kernel could not read the input, or it names another closure than the pool's.
    Malformed,
    /// The kernel reached its CPU limit and was killed (`kernel_time_limit`, decision 4).
    KernelTimeLimit,
    /// The kernel ended otherwise: another exit code, a signal, or no answer within the wall limit.
    Crashed,
    /// The slot refused the request before the kernel read it ([`RequestError`]).
    Refused,
}

impl Verdict {
    /// Exit of the one-shot wrapper. The worker trusts the container status, never the text
    /// the child prints. Only an explicit kernel rejection may leave this command with 1.
    pub fn command_exit(self) -> i32 {
        match self {
            Self::Accepted => 0,
            Self::Rejected => 1,
            Self::Refused => 2,
            Self::Malformed => 4,
            Self::Crashed => 5,
            Self::KernelTimeLimit => 124,
        }
    }
}

/// What one check of one kernel came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub schema: String,
    pub kernel: String,
    /// The kernel's parser, as the environment file names it (decision 5, rule 2).
    pub parser: String,
    pub verdict: Verdict,
    /// `kernel_time_limit` or a [`RequestError::code`], when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// The constants the kernel added, as it reports them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<u64>,
    /// CPU time of the kernel process after the lease, and over its life.
    pub cpu_ms: u64,
    pub cpu_ms_total: u64,
    pub peak_memory_bytes: u64,
    pub wall_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_sha256: Option<String>,
    /// The end of what the kernel wrote, or the refusal.
    pub message: String,
}

/// Limits of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// CPU seconds after the lease (decision 4: 30, or the step limit for the opt-in).
    pub cpu_seconds: u64,
    /// Wall seconds after the lease before the kernel is killed as not answering.
    pub wall_seconds: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            cpu_seconds: KERNEL_CPU_SECONDS,
            wall_seconds: 4 * KERNEL_CPU_SECONDS,
        }
    }
}

/// A kernel process that has imported what its mode imports before the lease and printed
/// `ready`. It serves one [`check`](PreparedKernel::check), then it is gone.
pub struct PreparedKernel {
    name: String,
    parser: String,
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: std::thread::JoinHandle<Vec<u8>>,
    stderr: std::thread::JoinHandle<Vec<u8>>,
    ready_after: Duration,
}

/// Keep the last `cap` bytes of what a reader gives, reading it to its end.
fn tail_of(mut r: impl Read, cap: usize) -> Vec<u8> {
    let mut keep = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                keep.extend_from_slice(&buf[..n]);
                if keep.len() > 2 * cap {
                    keep.drain(..keep.len() - cap);
                }
            }
        }
    }
    if keep.len() > cap {
        keep.drain(..keep.len() - cap);
    }
    keep
}

const TAIL_BYTES: usize = 64 << 10;

/// The kernel's export input command: the environment's argv for it, then the mode's arguments.
pub fn command_of(kernel: &KernelSpec) -> anyhow::Result<&ExportInputSpec> {
    kernel.export_input.as_ref().ok_or_else(|| {
        anyhow::anyhow!(
            "kernel {} has no export input in this environment (ADR 0056, decision 5)",
            kernel.name
        )
    })
}

/// Start the export input of `kernel` in `mode` and wait until it prints `ready`. `envs` are set
/// on the process (`LEAN_PATH`, `LEAN_SYSROOT`); pool processes inherit nothing else. Until the lease
/// the process has `prepare_cpu_seconds` of CPU for its import.
pub fn prepare(
    kernel: &KernelSpec,
    mode: &SlotMode,
    envs: &[(String, String)],
    prepare_cpu_seconds: u64,
) -> anyhow::Result<PreparedKernel> {
    let spec = command_of(kernel)?;
    let (program, rest) = spec.argv.split_first().ok_or_else(|| {
        anyhow::anyhow!("kernel {}: the export input has no command", kernel.name)
    })?;
    let mut c = Command::new(program);
    use std::os::unix::process::CommandExt;
    c.process_group(0);
    if matches!(mode, SlotMode::Pool(_)) {
        c.env_clear();
    }
    c.args(rest)
        .args(mode.args())
        .envs(envs.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    set_cpu_limit_at_start(&mut c, prepare_cpu_seconds);
    let started = Instant::now();
    let mut child = c
        .spawn()
        .map_err(|e| anyhow::anyhow!("start {}: {e}", program))?;
    let stdin = child.stdin.take();
    let mut stdout = BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("no stdout"))?,
    );
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow::anyhow!("no stderr"))?;
    let stderr = std::thread::spawn(move || tail_of(stderr, TAIL_BYTES));
    // Reading the handshake must not allocate an unbounded line or hang on a stalled import.
    let (wake, ready) = std::sync::mpsc::sync_channel(1);
    let stdout = std::thread::spawn(move || {
        let mut line = [0; 6];
        let ok = stdout.read_exact(&mut line).is_ok() && &line == b"ready\n";
        let _ = wake.send(ok);
        tail_of(stdout, TAIL_BYTES)
    });
    let wait = Duration::from_secs(prepare_cpu_seconds.saturating_mul(4).max(1));
    if ready.recv_timeout(wait) != Ok(true) {
        kill_kernel_group(child.id());
        let _ = child.wait();
        let _ = stdout.join();
        let err = stderr.join().unwrap_or_default();
        anyhow::bail!(
            "kernel {} did not get ready: {}",
            kernel.name,
            String::from_utf8_lossy(&err)
        );
    }
    let ready_after = started.elapsed();
    Ok(PreparedKernel {
        name: kernel.name.clone(),
        parser: spec.parser.id(),
        child,
        stdin,
        stdout,
        stderr,
        ready_after,
    })
}

impl PreparedKernel {
    /// The time from the start to `ready`: the import before the lease.
    pub fn ready_after(&self) -> Duration {
        self.ready_after
    }

    /// Discard an unused process when a slot expires or rejects its request.
    pub(crate) fn discard(mut self) {
        drop(self.stdin.take());
        kill_kernel_group(self.child.id());
        let _ = self.child.wait();
        let _ = self.stdout.join();
        let _ = self.stderr.join();
    }

    /// After the lease: give the kernel `input`, with `limits.cpu_seconds` of CPU from now, and
    /// wait for its verdict. The process is gone afterwards.
    pub fn check(mut self, input: &KernelInput, limits: Limits) -> Outcome {
        let started = Instant::now();
        let pid = self.child.id();
        let before = process_cpu_ms(pid).unwrap_or(0);
        let limit_set = set_cpu_limit_from_now(pid, before, limits.cpu_seconds);
        let mut message = String::new();
        // Keep the wall timer running while writing. A stalled kernel might never drain stdin.
        let (status, usage, timed_out) = std::thread::scope(|scope| {
            let writer = match (limit_set, self.stdin.take()) {
                (Ok(()), Some(mut stdin)) => {
                    Some(scope.spawn(move || stdin.write_all(&input.bytes)))
                }
                (Err(e), _) => {
                    message = format!("could not set the kernel's CPU limit: {e}");
                    None
                }
                (_, None) => {
                    message = "no kernel input pipe".into();
                    None
                }
            };
            if writer.is_none() {
                kill_kernel_group(self.child.id());
            }
            let result = wait_with_usage(&mut self.child, started, limits);
            if let Some(writer) = writer {
                match writer.join() {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => message = format!("could not write the input: {e}"),
                    Err(_) => message = "kernel input writer failed".into(),
                }
            }
            result
        });
        let wall_ms = started.elapsed().as_millis() as u64;
        let out = self.stdout.join().unwrap_or_default();
        let err = self.stderr.join().unwrap_or_default();
        let out = String::from_utf8_lossy(&out).into_owned();
        let err = String::from_utf8_lossy(&err).into_owned();
        let checked = out.lines().find_map(|l| {
            l.strip_prefix("checked ")
                .and_then(|r| r.strip_suffix(" declarations"))
                .and_then(|n| n.parse().ok())
        });
        let cpu_ms_total = usage.cpu_ms;
        let cpu_ms = cpu_ms_total.saturating_sub(before);
        let (verdict, code) = match (status, timed_out) {
            (_, true) => (Verdict::Crashed, Some("kernel_wall_limit".to_string())),
            _ if !message.is_empty() => (Verdict::Crashed, None),
            (ExitStatus::Code(0), _) => (Verdict::Accepted, None),
            // Both executables reserve 10. Lean itself exits 1 on an uncaught exception.
            (ExitStatus::Code(10), _) => (Verdict::Rejected, None),
            (ExitStatus::Code(2), _) => (Verdict::Malformed, None),
            (ExitStatus::Signal(s), _)
                if (s == libc::SIGXCPU || s == libc::SIGKILL)
                    && cpu_ms + 1000 >= limits.cpu_seconds * 1000 =>
            {
                (
                    Verdict::KernelTimeLimit,
                    Some("kernel_time_limit".to_string()),
                )
            }
            _ => (Verdict::Crashed, None),
        };
        if message.is_empty() {
            message = format!("{out}{err}");
        }
        Outcome {
            schema: OUTCOME_SCHEMA.into(),
            kernel: self.name,
            parser: self.parser,
            verdict,
            code,
            exit_code: match status {
                ExitStatus::Code(c) => Some(c),
                ExitStatus::Signal(_) => None,
            },
            signal: match status {
                ExitStatus::Signal(s) => Some(s),
                ExitStatus::Code(_) => None,
            },
            checked,
            cpu_ms,
            cpu_ms_total,
            peak_memory_bytes: usage.peak_memory_bytes,
            wall_ms,
            input_sha256: Some(input.sha256.clone()),
            message,
        }
    }
}

/// An outcome for a request the slot refused before its kernel read it.
pub fn refused(kernel: &KernelSpec, e: &RequestError) -> Outcome {
    Outcome {
        schema: OUTCOME_SCHEMA.into(),
        kernel: kernel.name.clone(),
        parser: kernel
            .export_input
            .as_ref()
            .map(|s| s.parser.id())
            .unwrap_or_default(),
        verdict: Verdict::Refused,
        code: Some(e.code().into()),
        exit_code: None,
        signal: None,
        checked: None,
        cpu_ms: 0,
        cpu_ms_total: 0,
        peak_memory_bytes: 0,
        wall_ms: 0,
        input_sha256: None,
        message: e.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitStatus {
    Code(i32),
    Signal(i32),
}

#[derive(Debug, Clone, Copy, Default)]
struct Usage {
    cpu_ms: u64,
    peak_memory_bytes: u64,
}

fn kill_kernel_group(pid: u32) {
    // SAFETY: the command leads a fresh process group. Only positive child ids are used.
    if let Ok(id @ 2..) = libc::pid_t::try_from(pid) {
        unsafe {
            libc::kill(-id, libc::SIGKILL);
        }
    }
}

/// Wait for the child, killing it when it outlives the wall limit, and read its resource use.
fn wait_with_usage(
    child: &mut Child,
    started: Instant,
    limits: Limits,
) -> (ExitStatus, Usage, bool) {
    let pid = child.id() as libc::pid_t;
    let mut timed_out = false;
    loop {
        let mut status: libc::c_int = 0;
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: wait4 writes only `status` and `ru`, both on this stack frame, for our own child.
        let r = unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut ru) };
        if r == pid {
            // A descendant must not keep the input writer or either output reader blocked.
            kill_kernel_group(child.id());
            let usage = Usage {
                cpu_ms: (ru.ru_utime.tv_sec as u64 * 1000 + ru.ru_utime.tv_usec as u64 / 1000)
                    + (ru.ru_stime.tv_sec as u64 * 1000 + ru.ru_stime.tv_usec as u64 / 1000),
                peak_memory_bytes: max_rss_bytes(ru.ru_maxrss),
            };
            let s = if libc::WIFEXITED(status) {
                ExitStatus::Code(libc::WEXITSTATUS(status))
            } else {
                ExitStatus::Signal(libc::WTERMSIG(status))
            };
            return (s, usage, timed_out);
        }
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            kill_kernel_group(child.id());
            return (ExitStatus::Code(-1), Usage::default(), timed_out);
        }
        if !timed_out && started.elapsed() > Duration::from_secs(limits.wall_seconds) {
            timed_out = true;
            kill_kernel_group(child.id());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
fn max_rss_bytes(maxrss: libc::c_long) -> u64 {
    maxrss as u64 * 1024
}

#[cfg(not(target_os = "linux"))]
fn max_rss_bytes(maxrss: libc::c_long) -> u64 {
    maxrss as u64
}

/// The CPU limit of the import before the lease, set in the child before it runs: a soft limit
/// only, so that the limit set at the lease may lie past it (`prlimit` can lower a hard limit,
/// never raise it).
fn set_cpu_limit_at_start(c: &mut Command, seconds: u64) {
    use std::os::unix::process::CommandExt;
    // SAFETY: setrlimit is async-signal-safe and touches only the child's own limits.
    unsafe {
        c.pre_exec(move || {
            let l = libc::rlimit {
                rlim_cur: seconds as libc::rlim_t,
                rlim_max: libc::RLIM_INFINITY,
            };
            let core = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::setrlimit(libc::RLIMIT_CORE, &core) != 0
                || libc::setrlimit(libc::RLIMIT_CPU, &l) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// The CPU time the process has used so far, from `/proc/<pid>/stat` (utime and stime).
#[cfg(target_os = "linux")]
fn process_cpu_ms(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name is in parentheses and may hold spaces: count fields after the last ')'.
    let rest = &stat[stat.rfind(')')? + 2..];
    let fields: Vec<&str> = rest.split(' ').collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    // SAFETY: sysconf reads a constant of the system.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks <= 0 {
        return None;
    }
    Some((utime + stime) * 1000 / ticks as u64)
}

#[cfg(not(target_os = "linux"))]
fn process_cpu_ms(_pid: u32) -> Option<u64> {
    None
}

/// Give the running process `seconds` of CPU from now: its soft limit (SIGXCPU) at what it has
/// used plus `seconds`, rounded up, and its hard limit (SIGKILL) a second later.
#[cfg(target_os = "linux")]
fn set_cpu_limit_from_now(pid: u32, used_ms: u64, seconds: u64) -> std::io::Result<()> {
    let soft = used_ms.div_ceil(1000) + seconds;
    let l = libc::rlimit {
        rlim_cur: soft as libc::rlim_t,
        rlim_max: (soft + 1) as libc::rlim_t,
    };
    // SAFETY: prlimit reads `l` from this stack frame and writes no old limit (null).
    let r = unsafe {
        libc::prlimit(
            pid as libc::pid_t,
            libc::RLIMIT_CPU,
            &l,
            std::ptr::null_mut(),
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn set_cpu_limit_from_now(_pid: u32, _used_ms: u64, _seconds: u64) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "a kernel's CPU limit is set with prlimit, which only Linux has",
    ))
}

/// Whether `QED_EXPORT_CHECKS` names `environment` (decision 1).
pub fn switched_on(value: Option<&str>, environment: &str) -> bool {
    value
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .any(|e| !e.is_empty() && e == environment)
}

/// The one-shot step command (`qed-verify export-check`): check `request` with `kernel` of `env`,
/// cold, under `limits`. The environment's toolchain and library paths are the process's
/// `LEAN_SYSROOT` and `LEAN_PATH`.
pub fn check_once(
    env: &Environment,
    kernel: &KernelSpec,
    request: &KernelRequest,
    pool: &Pool,
    limits: Limits,
) -> anyhow::Result<Outcome> {
    let input = match request.kernel_input(pool) {
        Ok(i) => i,
        Err(e) => return Ok(refused(kernel, &e)),
    };
    let toolchain: PathBuf = kernel
        .toolchain_dir
        .clone()
        .unwrap_or_else(|| env.toolchain_dir.clone());
    let envs = vec![
        ("LEAN_SYSROOT".to_string(), toolchain.display().to_string()),
        ("LEAN_PATH".to_string(), env.lean_path(&[], &[])),
    ];
    // The one-shot step and a cold slot import after the lease, so the import counts against the
    // check's limit; the limit before the lease only bounds a process that never gets one.
    let prepared = prepare(kernel, &SlotMode::Cold, &envs, env.step_timeout_secs)?;
    Ok(prepared.check(&input, limits))
}

#[cfg(test)]
pub(crate) mod tests;
