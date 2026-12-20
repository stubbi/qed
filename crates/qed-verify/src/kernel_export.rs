//! The export input of the counted kernels (ADR 0056, decision 5).
//!
//! A counted kernel of this kind is one process, used once. Before the lease it may import the
//! library modules of a pool ([`prepare`]); at the lease it gets one request, a
//! [`KernelRequest`]. The request names the library image and its name table, carries the
//! submission as the registry module its run would give (each entry's canonical lines,
//! `qed.canonical-export/v1`, exactly as the registry would store them), the header's imports, and
//! every registry module of the closure with its entries' lines. [`KernelRequest::kernel_input`]
//! checks the request against the slot's [`Pool`] (the slot checks of decision 5: digests, hashes,
//! names, the closure) and writes the kernel input (`qed.kernel-input/v1`), which
//! [`PreparedKernel::check`] gives to the kernel under its CPU limit (decision 4). The kernel reads
//! it with a parser of its own and accepts only when it accepted every new declaration and every
//! rule held. Each entry of the submission is a unit of its own that the kernel checks, so the
//! lines a later import adds without a check are lines both counted kernels read; the outcome
//! names the registry module those lines make ([`Outcome::registry_module_sha256`]), which is the
//! module the run may give the registry (`qed_core::registry_entries::RunFacts`). The formats and
//! the exit codes are specified in `deploy/lean/export-input/README.md`.
//!
//! The same code runs in a slot after its lease (`qed-verify slot`) and as the one-shot step
//! command of the batch path (`qed-verify export-check`, decision 12).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use qed_core::canonical;
pub use qed_core::registry_entries::Import;
use qed_core::registry_entries::ModuleKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::env::{Environment, ExportInputSpec, KernelSpec};

/// The schema of a slot request.
pub const REQUEST_SCHEMA: &str = "qed.kernel-request/v1";
/// The format of what a kernel reads on standard input.
pub const INPUT_FORMAT: &str = "qed.kernel-input/v1";
/// The one canonical form the export inputs read (decision 2).
pub const CANONICAL_FORM: &str = "qed.canonical-export/v1";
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

/// One registry entry of a request: its canonical lines and their hash. `lines` are the entry's
/// stored `lines` split at their line feeds, so [`lines_sha256`] of them is the SHA-256 of the
/// stored string (`qed_core::registry_entries::Entry::lines_sha256`).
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
    /// The library image the run that gave it checked it with (ADR 0058).
    pub image_digest: String,
    pub imports: Vec<Import>,
    pub entries: Vec<Entry>,
}

/// The submission, as the registry module its run would give if every counted kernel accepted it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    /// The Lean module name the client compiled it as.
    pub module: String,
    /// Its entries in the reader's order, each before the entries that use it, with the lines the
    /// registry would store. The kernel checks each as a `submission` unit of its own.
    pub entries: Vec<Entry>,
}

/// What a slot reads at its lease (decision 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelRequest {
    pub schema: String,
    pub environment: String,
    pub library: Library,
    pub submission: Submission,
    /// The header's imports, in its order.
    pub imports: Vec<Import>,
    /// Every registry module of the header's closure, each once, in any order.
    #[serde(default)]
    pub registry_modules: Vec<RegistryModule>,
}

/// The hash of a registry module as the registry takes it (`qed.registry-module/v1`,
/// `qed_core::registry_entries::ModuleKey`): its environment, library image, Lean module name,
/// imports, and each entry's key and lines hash, in order.
pub fn registry_module_sha256(m: &RegistryModule) -> String {
    ModuleKey {
        environment: &m.environment,
        image_digest: &m.image_digest,
        lean_module: &m.module,
        imports: &m.imports,
        entries: m
            .entries
            .iter()
            .map(|e| (e.entry_sha256.clone(), e.lines_sha256.clone()))
            .collect(),
    }
    .sha256()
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
    #[error("the submission's entries have {0} bytes, more than {MAX_EXPORT_BYTES}")]
    ExportTooLarge(usize),
    #[error("the registry entries of the closure have {0} bytes, more than {MAX_CLOSURE_BYTES}")]
    ClosureTooLarge(usize),
    #[error("the submission has no entries")]
    EmptySubmission,
    #[error("{0} has no lines")]
    EmptyEntry(String),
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
            | RequestError::EmptySubmission
            | RequestError::EmptyEntry(_) => "request_size",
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
    /// SHA-256 of the submission's lines the kernel reads: each entry's lines in order.
    pub export_sha256: String,
    /// SHA-256 of each submission unit's lines, in order: the lines hash each entry the registry
    /// stores must have.
    pub entry_lines_sha256: Vec<String>,
    /// The registry module those units make, by hash (`qed.registry-module/v1`).
    pub registry_module_sha256: String,
}

/// Check an entry's form, its lines and their hash; the bytes of its lines.
fn check_entry(what: &str, e: &Entry) -> Result<usize, RequestError> {
    if e.form != CANONICAL_FORM {
        return Err(RequestError::Form {
            what: what.into(),
            form: e.form.clone(),
        });
    }
    if e.lines.is_empty() {
        return Err(RequestError::EmptyEntry(what.into()));
    }
    let bytes = check_lines(what, &e.lines)?;
    if lines_sha256(&e.lines) != e.lines_sha256 {
        return Err(RequestError::LinesHash {
            what: what.into(),
            named: e.lines_sha256.clone(),
        });
    }
    Ok(bytes)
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

impl KernelRequest {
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
        module_components(&self.submission.module)?;
        if self.submission.entries.is_empty() {
            return Err(RequestError::EmptySubmission);
        }
        let mut export_bytes = 0;
        for e in &self.submission.entries {
            export_bytes += check_entry(&format!("entry {} of the submission", e.name), e)?;
        }
        if export_bytes > MAX_EXPORT_BYTES {
            return Err(RequestError::ExportTooLarge(export_bytes));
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
            let computed = registry_module_sha256(m);
            if computed != m.hash {
                return Err(RequestError::ModuleHash {
                    hash: m.hash.clone(),
                    computed,
                });
            }
            module_components(&m.module)?;
            for e in &m.entries {
                closure_bytes += check_entry(
                    &format!("entry {} of registry module {}", e.name, m.hash),
                    e,
                )?;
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
        visit(&self.imports, &by_hash, &mut library, &mut order, &mut done)?;
        if let Some(extra) = by_hash.keys().find(|h| !done.contains(**h)) {
            return Err(RequestError::ExtraModule((*extra).into()));
        }
        let mut units: Vec<(&str, Vec<usize>, &[String])> = Vec::new();
        for m in &order {
            for e in &m.entries {
                units.push(("entries", if e.copy { vec![0] } else { vec![] }, &e.lines));
            }
        }
        // Each entry of the submission a unit of its own, in the bytes the registry would store.
        // A copy the closure holds is not among them (the reader leaves it out); a copy it does
        // not hold is a new declaration, so no submission unit marks a copy.
        for e in &self.submission.entries {
            units.push(("submission", vec![], &e.lines));
        }
        let mut out = Vec::with_capacity(export_bytes + closure_bytes + 4096);
        let imports: Vec<Vec<&str>> = library
            .iter()
            .map(|n| module_components(n))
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
        let mut export = Sha256::new();
        for e in &self.submission.entries {
            for l in &e.lines {
                export.update(l.as_bytes());
                export.update(b"\n");
            }
        }
        let entry_lines_sha256: Vec<String> = self
            .submission
            .entries
            .iter()
            .map(|e| lines_sha256(&e.lines))
            .collect();
        let registry_module_sha256 = ModuleKey {
            environment: &self.environment,
            image_digest: &self.library.image_digest,
            lean_module: &self.submission.module,
            imports: &self.imports,
            entries: self
                .submission
                .entries
                .iter()
                .zip(&entry_lines_sha256)
                .map(|(e, l)| (e.entry_sha256.clone(), l.clone()))
                .collect(),
        }
        .sha256();
        Ok(KernelInput {
            bytes: out,
            library_imports: library,
            registry_modules: order.iter().map(|m| m.hash.clone()).collect(),
            sha256,
            export_sha256: hex::encode(export.finalize()),
            entry_lines_sha256,
            registry_module_sha256,
        })
    }
}

/// The import closure of `imports`, depth first in the order of each import list, each registry
/// module after the modules it imports, as Lean orders an import closure. It walks with a stack of
/// its own, so that a long chain of registry modules cannot exhaust the thread's stack.
fn visit<'a>(
    imports: &'a [Import],
    by_hash: &BTreeMap<&str, &'a RegistryModule>,
    library: &mut Vec<String>,
    order: &mut Vec<&'a RegistryModule>,
    done: &mut BTreeSet<&'a str>,
) -> Result<(), RequestError> {
    // Each frame: the module whose imports are walked (none for the header), its imports, and
    // the next import to look at.
    let mut stack: Vec<(Option<&'a RegistryModule>, &'a [Import], usize)> =
        vec![(None, imports, 0)];
    let mut visiting: BTreeSet<&'a str> = BTreeSet::new();
    while let Some(frame) = stack.last_mut() {
        let (owner, list, next) = *frame;
        let Some(i) = list.get(next) else {
            stack.pop();
            if let Some(m) = owner {
                visiting.remove(m.hash.as_str());
                done.insert(m.hash.as_str());
                order.push(m);
            }
            continue;
        };
        frame.2 += 1;
        match i {
            Import::Library(name) => {
                module_components(name)?;
                if !library.contains(name) {
                    library.push(name.clone());
                }
            }
            Import::Registry(hash) => {
                let Some(&m) = by_hash.get(hash.as_str()) else {
                    return Err(RequestError::MissingModule {
                        importer: match owner {
                            None => "the header".to_string(),
                            Some(m) => format!("registry module {}", m.hash),
                        },
                        hash: hash.clone(),
                    });
                };
                if done.contains(m.hash.as_str()) {
                    continue;
                }
                if !visiting.insert(m.hash.as_str()) {
                    return Err(RequestError::Cycle(m.hash.clone()));
                }
                stack.push((Some(m), m.imports.as_slice(), 0));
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

/// What an export input exits with when it rejected the input (the kernel or a rule did), after it
/// printed `qed-…-export found a problem in` and where. Lean never exits with it on its own: an
/// exception nothing catches exits with 1, a panic (with `LEAN_ABORT_ON_PANIC=1`), a stack
/// overflow or the CPU limit with a signal.
pub const KERNEL_EXIT_REJECTED: i32 = 40;
/// What an export input exits with when it could not read the input, or the input names another
/// closure than a pool's or one without `Init.Prelude`.
pub const KERNEL_EXIT_MALFORMED: i32 = 41;
/// What an export input exits with on a fault after `ready`: the input unread, an import not on
/// `LEAN_PATH`, a broken module file. No verdict.
pub const KERNEL_EXIT_FAULT: i32 = 43;
/// The start of the line an export input prints on standard error when it rejects the input,
/// after its program name (`qed-leanchecker-export`, `qed-lean4lean-export`).
pub const REJECTION_MARK: &str = "-export found a problem in ";

/// The exit codes of `qed-verify export-check`, the one-shot step command (decision 12): one for
/// each [`Verdict`], and two for no outcome. A worker that runs it reads a kernel as rejecting
/// only on [`EXIT_REJECTED`]; every other code but 0 is another verdict or a fault. None of them
/// is a code the process could end with otherwise: clap's usage error is 2, a Rust panic 101, a
/// signal 128 and over.
pub mod exit {
    /// [`super::Verdict::Accepted`].
    pub const ACCEPTED: i32 = 0;
    /// [`super::Verdict::Rejected`]: the kernel or a rule rejected the submission.
    pub const REJECTED: i32 = 40;
    /// [`super::Verdict::Malformed`].
    pub const MALFORMED: i32 = 41;
    /// [`super::Verdict::KernelTimeLimit`].
    pub const KERNEL_TIME_LIMIT: i32 = 42;
    /// [`super::Verdict::Crashed`]: a fault of the kernel's run, no verdict.
    pub const CRASHED: i32 = 43;
    /// [`super::Verdict::Refused`]: the request was refused before the kernel read it.
    pub const REFUSED: i32 = 44;
    /// `QED_EXPORT_CHECKS` does not name the environment: nothing was checked.
    pub const OFF: i32 = 45;
    /// An error before any outcome: the environment file, the request or the kernel's start.
    pub const ERROR: i32 = 46;
}
pub use exit::REJECTED as EXIT_REJECTED;

/// How a check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Exit 0 and nothing went wrong giving the kernel its input: every declaration accepted,
    /// every rule held.
    Accepted,
    /// Exit [`KERNEL_EXIT_REJECTED`] with the kernel's report ([`REJECTION_MARK`]): the kernel or a
    /// rule rejected the input.
    Rejected,
    /// Exit [`KERNEL_EXIT_MALFORMED`]: the kernel could not read the input, or it names another
    /// closure than the pool's or one without `Init.Prelude`.
    Malformed,
    /// The kernel reached its CPU limit and was killed (`kernel_time_limit`, decision 4).
    KernelTimeLimit,
    /// The kernel ended otherwise: [`KERNEL_EXIT_FAULT`], an exception nothing caught (exit 1),
    /// another code, a signal, no answer within the wall limit, or input it could not be given.
    Crashed,
    /// The slot refused the request before the kernel read it ([`RequestError`]).
    Refused,
}

impl Verdict {
    /// The exit code of `qed-verify export-check` for this verdict ([`exit`]).
    pub fn exit_code(self) -> i32 {
        match self {
            Verdict::Accepted => exit::ACCEPTED,
            Verdict::Rejected => exit::REJECTED,
            Verdict::Malformed => exit::MALFORMED,
            Verdict::KernelTimeLimit => exit::KERNEL_TIME_LIMIT,
            Verdict::Crashed => exit::CRASHED,
            Verdict::Refused => exit::REFUSED,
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
    /// SHA-256 of the submission's lines the kernel read, each entry's in order: what the reading
    /// must have recorded (`KernelInput::export_sha256`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_sha256: Option<String>,
    /// SHA-256 of each submission unit's lines, in order. The run gives the registry an entry only
    /// with these lines hashes, in this order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entry_lines_sha256: Vec<String>,
    /// The registry module the checked units make (`qed.registry-module/v1`): what a counted
    /// kernel step names as `registry_module_sha256` (`qed_core::registry_entries::RunFacts`), and
    /// the only module the run may give the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_module_sha256: Option<String>,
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

/// Kill the kernel and everything it started: it runs in a process group of its own.
fn kill_group(child: &mut Child) {
    // SAFETY: killpg sends a signal to the group the child leads; it touches no memory.
    unsafe {
        libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
    }
    let _ = child.kill();
}

/// Start the export input of `kernel` in `mode` and wait until it prints `ready`. The process's
/// environment is `envs` (`LEAN_PATH`, `LEAN_SYSROOT`) and `LEAN_ABORT_ON_PANIC=1`, nothing
/// inherited: a panic aborts the kernel (a signal, so [`Verdict::Crashed`]) where Lean would
/// otherwise go on with a default value. Until the lease the process has `prepare_cpu_seconds`
/// of CPU for its import, and four times as many wall seconds to print `ready`; past them, or on
/// any error, the process and its group are killed.
pub fn prepare(
    kernel: &KernelSpec,
    mode: &SlotMode,
    envs: &[(String, String)],
    prepare_cpu_seconds: u64,
) -> anyhow::Result<PreparedKernel> {
    use std::os::unix::process::CommandExt;
    let spec = command_of(kernel)?;
    let (program, rest) = spec.argv.split_first().ok_or_else(|| {
        anyhow::anyhow!("kernel {}: the export input has no command", kernel.name)
    })?;
    let mut c = Command::new(program);
    c.args(rest)
        .args(mode.args())
        .env_clear()
        .envs(envs.iter().map(|(k, v)| (k, v)))
        .env("LEAN_ABORT_ON_PANIC", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    set_cpu_limit_at_start(&mut c, prepare_cpu_seconds);
    let started = Instant::now();
    let mut child = c
        .spawn()
        .map_err(|e| anyhow::anyhow!("start {}: {e}", program))?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        kill_group(&mut child);
        let _ = child.wait();
        anyhow::bail!("kernel {}: no pipes to the process", kernel.name);
    };
    let stderr = std::thread::spawn(move || tail_of(stderr, TAIL_BYTES));
    // The first line, read on a thread of its own so that the wait for it has a limit.
    let (tx, rx) = std::sync::mpsc::channel();
    let first = std::thread::spawn(move || {
        let mut stdout = BufReader::new(stdout);
        let mut line = String::new();
        let read = stdout.read_line(&mut line);
        let _ = tx.send(());
        (read.map(|_| line), stdout)
    });
    let wall = Duration::from_secs(4 * prepare_cpu_seconds.max(1));
    let answered = rx.recv_timeout(wall).is_ok();
    if !answered {
        kill_group(&mut child);
    }
    let (line, stdout) = first
        .join()
        .map_err(|_| anyhow::anyhow!("kernel {}: the reader of its output failed", kernel.name))?;
    match (answered, line) {
        (true, Ok(line)) if line == "ready\n" => {}
        (answered, line) => {
            kill_group(&mut child);
            let _ = child.wait();
            let err = stderr.join().unwrap_or_default();
            let what = match (answered, line) {
                (false, _) => format!("no ready within {} s", wall.as_secs()),
                (true, Ok(line)) => format!("{line:?}"),
                (true, Err(e)) => format!("reading its output: {e}"),
            };
            anyhow::bail!(
                "kernel {} did not get ready ({what}): {}",
                kernel.name,
                String::from_utf8_lossy(&err)
            );
        }
    }
    let ready_after = started.elapsed();
    let stdout = std::thread::spawn(move || tail_of(stdout, TAIL_BYTES));
    Ok(PreparedKernel {
        name: kernel.name.clone(),
        parser: spec.parser.id(),
        child,
        stdin: Some(stdin),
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

    /// After the lease: give the kernel `input`, with `limits.cpu_seconds` of CPU from now, and
    /// wait for its verdict. The process is gone afterwards.
    pub fn check(mut self, input: &KernelInput, limits: Limits) -> Outcome {
        let started = Instant::now();
        let pid = self.child.id();
        let before = process_cpu_ms(pid).unwrap_or(0);
        let limit_set = set_cpu_limit_from_now(pid, before, limits.cpu_seconds);
        let mut message = String::new();
        if let Err(e) = limit_set {
            kill_group(&mut self.child);
            message = format!("could not set the kernel's CPU limit: {e}");
        } else if let Some(mut stdin) = self.stdin.take() {
            // The kernel reads its whole input before it prints anything, so writing all of it
            // before reading cannot block on a full pipe.
            if let Err(e) = stdin.write_all(&input.bytes) {
                message = format!("could not write the input: {e}");
            }
            drop(stdin);
        }
        let (status, usage, timed_out) = wait_with_usage(&mut self.child, started, limits);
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
        // A rejection is the kernel's own: its exit code and its report. Any other end, Lean's
        // exit 1 for an exception nothing caught included, is a fault of the run.
        let reported = err
            .lines()
            .any(|l| l.starts_with("qed-") && l.contains(REJECTION_MARK));
        let (verdict, code) = match (status, timed_out) {
            (_, true) => (Verdict::Crashed, Some("kernel_wall_limit".to_string())),
            (ExitStatus::Code(0), _) if message.is_empty() => (Verdict::Accepted, None),
            (ExitStatus::Code(KERNEL_EXIT_REJECTED), _) if message.is_empty() && reported => {
                (Verdict::Rejected, None)
            }
            (ExitStatus::Code(KERNEL_EXIT_MALFORMED), _) if message.is_empty() => {
                (Verdict::Malformed, None)
            }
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
            export_sha256: Some(input.export_sha256.clone()),
            entry_lines_sha256: input.entry_lines_sha256.clone(),
            registry_module_sha256: Some(input.registry_module_sha256.clone()),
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
        export_sha256: None,
        entry_lines_sha256: Vec::new(),
        registry_module_sha256: None,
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
            return (ExitStatus::Code(-1), Usage::default(), timed_out);
        }
        if !timed_out && started.elapsed() > Duration::from_secs(limits.wall_seconds) {
            timed_out = true;
            kill_group(child);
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
            if libc::setrlimit(libc::RLIMIT_CPU, &l) != 0 {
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
mod tests;
