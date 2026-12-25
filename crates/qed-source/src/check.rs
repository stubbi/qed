//! Check-only submissions (ADR 0056): a client compiles a Lean module itself, runs
//! `qed-export --delta`, and sends the export for QED's kernels to check. QED compiles nothing.
//!
//! This module holds what the CLI and the site share: the request, the limits of the ADR's
//! decision 1 with their error codes, and [`Scanner`], which reads an export a chunk at a time and
//! refuses it at the first limit it passes, so that neither side holds a whole export to judge it.
//!
//! The scanner only bounds the export. It never decides what the export means: QED's reader does,
//! in the worker's analysis child, before any kernel runs.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// An export: at most 16 MiB (decision 1).
pub const MAX_EXPORT_BYTES: u64 = 16 << 20;
/// A line of an export: at most 1 MiB (decision 1).
pub const MAX_LINE_BYTES: usize = 1 << 20;
/// New declarations of an export, and of an export with its registry closure: at most 20,000.
pub const MAX_DECLARATIONS: u64 = 20_000;
/// Imports an export's header names: at most 256 (decision 1).
pub const MAX_IMPORTS: usize = 256;
/// Registry modules in an export's transitive closure: at most 256 (decision 1).
pub const MAX_CLOSURE_MODULES: u64 = 256;
/// Canonical lines of an export and its registry closure together: at most 16 MiB (decision 1).
pub const MAX_CLOSURE_BYTES: u64 = 16 << 20;
/// The source, shown and never compiled: at most 256 KiB, ADR 0055's cap for a check's source.
pub const MAX_SOURCE_BYTES: usize = 256 << 10;
pub const FC_QUALIFICATION_BYTES: usize = 512 << 10;
pub const FC_ENVIRONMENT: &str = "v4.33.1-fc-9097e2f9";

/// The caller supplies qualification status from the authenticated account, never the payload.
pub fn source_limit(environment: &str, private: bool, fresh: bool, qualification: bool) -> usize {
    if qualification && private && fresh && environment == FC_ENVIRONMENT {
        FC_QUALIFICATION_BYTES
    } else {
        MAX_SOURCE_BYTES
    }
}
/// How deep one line of an export may nest JSON arrays and objects. A line of the export format
/// nests at most four deep; the bound keeps a crafted line from reaching a recursive parser.
pub const MAX_JSON_DEPTH: usize = 32;
/// How many JSON values one line of an export may hold. A line is parsed whole, and each value
/// costs a few dozen bytes once parsed, so 1 MiB of `[0,0,…]` would cost more than 16 MiB; this
/// bound keeps a parsed line under a few MiB. An inductive type's line holds about ten values a
/// constructor, so the bound allows thousands of constructors.
pub const MAX_LINE_VALUES: usize = 65_536;
/// How deep an expression may nest through the expressions it refers to. Chosen here: the
/// kernels and the printer walk terms recursively, and Work 1 measures the cohort's depths.
pub const MAX_EXPRESSION_DEPTH: u32 = 16_384;
/// How long a check over its account's cap waits as `queued` before it ends with
/// `in_flight_cap` (decision 1).
pub const QUEUE_DEADLINE_SECS: u64 = 60;
/// Checks an account may have in flight unless the owner set another number (decision 10).
pub const DEFAULT_IN_FLIGHT: u32 = 4;
/// CPU each counted kernel of a check gets without the opt-in (decision 4).
pub const KERNEL_CPU_SECS: u32 = 30;
/// Names a pair may expect, and statements a challenge may name.
pub const MAX_EXPECTED_NAMES: usize = 8;

/// What the client sends to check one delta export it uploaded before (`PUT /api/v1/exports/…`).
/// The export itself never travels in this body, so the body stays small whatever the export's size.
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRequest {
    /// The environment id, such as `v4.33.1-fc-9097e2f9`. QED takes checks only in the environments
    /// it serves this kind in.
    pub environment: String,
    /// The SHA-256 of the delta export, as uploaded by the same account.
    pub export_sha256: String,
    #[serde(flatten)]
    pub fields: CheckFields,
}

/// One check of a verification batch (`kind: "export"`). The item's `environment` is the check's.
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckSpec {
    /// The SHA-256 of the delta export, as uploaded by the account of the batch's client.
    pub export_sha256: String,
    #[serde(flatten)]
    pub fields: CheckFields,
}

/// Everything about a check besides its environment and its export.
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckFields {
    /// The Lean module name the client compiled the submission as.
    pub module: String,
    /// For each import the export's header names that is no module of the library image: the
    /// registry module it means, by hash.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub imports: BTreeMap<String, String>,
    /// The Lean source, for display only. No step compiles or reads it. At most 256 KiB.
    pub source: String,
    /// For a pair: what the solution must prove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    /// For a pair: the names the solution may declare, in order. The first one it declares is its
    /// result. Required with `target`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_names: Vec<String>,
    /// For a pair: `statement` (the default) or `same_name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<Style>,
    /// For a challenge: the theorems proved by `sorry` that become statement entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statements: Vec<String>,
    /// Where the submission's names bind (decision 6): the account's name, then one or more parts
    /// separated by `/`, such as `lefttosolve/pr-1234`. A client uses one per unit of work.
    pub namespace: String,
    #[serde(default)]
    pub visibility: Visibility,
    /// `check` (the default): each counted kernel gets 30 s of CPU. `batch`: up to the step
    /// limit on the batch path, charged past 30 s to the account's kernel-CPU budget.
    #[serde(default)]
    pub kernel_time: KernelTime,
    /// Check again even when QED answered the same request before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh: bool,
    /// Any other field. Serde does not refuse unknown fields of a flattened struct, so `validate`
    /// does: a typo such as `namespcae` must not silently bind the names elsewhere.
    #[serde(flatten, skip_serializing)]
    #[cfg_attr(feature = "schemars", schemars(skip))]
    pub unknown: BTreeMap<String, Value>,
}

/// What a pair's solution must prove: a constant of the environment's library image, or a
/// statement entry by its hash. Give exactly one.
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    /// A constant of the library image, such as a Formal Conjectures statement.
    Constant(String),
    /// A statement entry's `entry_sha256`.
    Entry(String),
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Style {
    #[default]
    Statement,
    SameName,
}

impl Style {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Statement => "statement",
            Self::SameName => "same_name",
        }
    }
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    #[default]
    Private,
    Public,
}

impl Visibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Public => "public",
        }
    }
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelTime {
    #[default]
    Check,
    Batch,
}

impl KernelTime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Batch => "batch",
        }
    }
}

/// A refusal at intake: a code from decision 1, what went wrong and what to do next. No check
/// or run is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
    pub next: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({}). {}", self.message, self.code, self.next)
    }
}

impl std::error::Error for Refusal {}

fn refuse(code: &'static str, message: impl Into<String>, next: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
        next: next.into(),
    }
}

fn invalid(message: impl Into<String>) -> Refusal {
    refuse(
        "invalid_check",
        message,
        "Fix the field and send the request again; /api/openapi.json describes it.",
    )
}

pub(crate) fn sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A Lean name as the export spells it: dot-separated parts, at most 512 bytes. Parts may hold
/// anything but a dot or a control character, so that `«weird name»` and `_private` names pass.
fn lean_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && s.split('.').all(|p| !p.is_empty())
        && !s.chars().any(char::is_control)
}

/// An environment id: letters, digits, dots, hyphens and underscores, at most 128 bytes.
pub fn environment_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// The registry's rule for a namespace (`registry_entries::namespace_account`): an account's
/// name (2 to 39 lowercase letters, digits or single hyphens), then one or more parts of letters,
/// digits, `_`, `.` or `-`, separated by `/`, at most 255 bytes in all.
fn namespace(s: &str) -> bool {
    let mut parts = s.split('/');
    let account = parts.next().unwrap_or_default();
    let rest: Vec<&str> = parts.collect();
    s.len() <= 255
        && (2..=39).contains(&account.len())
        && !account.starts_with('-')
        && !account.ends_with('-')
        && !account.contains("--")
        && account
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !rest.is_empty()
        && rest.iter().all(|p| {
            !p.is_empty()
                && *p != "."
                && *p != ".."
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        })
}

impl CheckRequest {
    pub fn validate(&self) -> Result<(), Refusal> {
        self.validate_for_owner(false)
    }

    pub fn validate_for_owner(&self, qualification: bool) -> Result<(), Refusal> {
        if !environment_id(&self.environment) {
            return Err(invalid(
                "environment must be an environment id such as v4.33.1-fc-9097e2f9",
            ));
        }
        CheckSpec::validate_parts(
            &self.export_sha256,
            &self.fields,
            &self.environment,
            qualification,
        )
    }

    /// The request as a batch item's check.
    pub fn spec(&self) -> CheckSpec {
        CheckSpec {
            export_sha256: self.export_sha256.clone(),
            fields: self.fields.clone(),
        }
    }

    /// The SHA-256 of the request as canonical JSON: the key under which a repeated request finds
    /// the check it made.
    pub fn digest(&self) -> String {
        let value = serde_json::to_value(self).unwrap_or(Value::Null);
        hex::encode(Sha256::digest(canonical(&value).as_bytes()))
    }
}

impl CheckSpec {
    pub fn validate(&self) -> Result<(), Refusal> {
        Self::validate_parts(&self.export_sha256, &self.fields, "", false)
    }

    /// The request of this check in `environment`.
    pub fn request(&self, environment: &str) -> CheckRequest {
        CheckRequest {
            environment: environment.into(),
            export_sha256: self.export_sha256.clone(),
            fields: self.fields.clone(),
        }
    }

    pub(crate) fn validate_parts(
        export: &str,
        f: &CheckFields,
        environment: &str,
        qualification: bool,
    ) -> Result<(), Refusal> {
        if let Some(field) = f.unknown.keys().next() {
            return Err(invalid(format!(
                "{field} is not a field of a check; olean and other compiled files are never accepted"
            )));
        }
        if !sha256_hex(export) {
            return Err(invalid(
                "export_sha256 must be 64 lowercase hexadecimal digits",
            ));
        }
        if !lean_name(&f.module) {
            return Err(invalid(
                "module must be a Lean module name such as OMA.P123",
            ));
        }
        if f.imports.len() > MAX_IMPORTS {
            return Err(refuse(
                "too_many_imports",
                format!(
                    "imports names {} registry modules; at most {MAX_IMPORTS} are allowed.",
                    f.imports.len()
                ),
                "Split the module, or import fewer registry modules.",
            ));
        }
        for (name, hash) in &f.imports {
            if !lean_name(name) || !sha256_hex(hash) {
                return Err(invalid(format!(
                    "imports must map Lean module names to registry module hashes (64 lowercase hexadecimal digits); {name:?} does not"
                )));
            }
        }
        let limit = source_limit(
            environment,
            f.visibility == Visibility::Private,
            f.fresh,
            qualification,
        );
        if f.source.len() > limit {
            return Err(refuse(
                "source_too_large",
                format!(
                    "The source is {} bytes; at most {limit} are allowed.",
                    f.source.len()
                ),
                "Send the module's own source only. QED shows it and never compiles it.",
            ));
        }
        if f.source.is_empty() || f.source.contains('\0') {
            return Err(invalid(
                "source must be the module's Lean source, without NUL characters",
            ));
        }
        match &f.target {
            Some(target) => {
                let ok = match target {
                    Target::Constant(name) => lean_name(name),
                    Target::Entry(hash) => sha256_hex(hash),
                };
                if !ok {
                    return Err(invalid(
                        "target is {\"constant\": a Lean name} or {\"entry\": a statement entry's 64-digit entry_sha256}",
                    ));
                }
                if f.expected_names.is_empty() || f.expected_names.len() > MAX_EXPECTED_NAMES {
                    return Err(invalid(format!(
                        "a pair names 1 to {MAX_EXPECTED_NAMES} expected_names, such as OMA.solution and OMA.disproof"
                    )));
                }
                if !f.statements.is_empty() {
                    return Err(invalid(
                        "a check is a pair (target) or a challenge (statements), never both",
                    ));
                }
            }
            None => {
                if !f.expected_names.is_empty() || f.style.is_some() {
                    return Err(invalid("expected_names and style need a target"));
                }
            }
        }
        let mut seen = BTreeSet::new();
        for name in &f.expected_names {
            if !lean_name(name) || !seen.insert(name) {
                return Err(invalid(format!(
                    "expected_names must be distinct Lean names; {name:?} is not"
                )));
            }
        }
        if f.statements.len() as u64 > MAX_DECLARATIONS {
            return Err(refuse(
                "too_many_declarations",
                format!(
                    "statements names {} theorems; at most {MAX_DECLARATIONS} are allowed.",
                    f.statements.len()
                ),
                "Split the challenge into several modules.",
            ));
        }
        let mut seen = BTreeSet::new();
        for name in &f.statements {
            if !lean_name(name) || !seen.insert(name) {
                return Err(invalid(format!(
                    "statements must be distinct Lean names; {name:?} is not"
                )));
            }
        }
        if !namespace(&f.namespace) {
            return Err(invalid(
                "namespace is an account's name and one or more parts separated by /, such as lefttosolve/pr-1234",
            ));
        }
        Ok(())
    }
}

/// RFC 8785 for the values a request holds: objects with sorted keys, no whitespace. Numbers in a
/// request are integers, which serde_json writes as RFC 8785 does.
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), canonical(&map[k])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical).collect();
            format!("[{}]", parts.join(","))
        }
        other => other.to_string(),
    }
}

/// What the intake scan found in an export that keeps every limit.
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportSummary {
    /// SHA-256 of the export's bytes.
    pub sha256: String,
    pub bytes: u64,
    pub lines: u64,
    /// New declarations: definitions, theorems, opaques, axioms, `quot` lines, and each type,
    /// constructor and recursor of an inductive block. QED's reader refuses the kinds a check may
    /// not declare; this only counts them.
    pub declarations: u64,
    /// The Lean module the export is of, as its header names it.
    pub module: String,
    /// The modules the export's header imports.
    pub imports: Vec<String>,
    /// The export format and Lean's commit, as the header gives them.
    pub format_version: String,
    pub lean_githash: String,
    /// The deepest expression, counted through the expressions it refers to.
    pub depth: u32,
}

struct Header {
    format: String,
    githash: String,
    module: String,
    imports: Vec<String>,
}

/// Reads an export a chunk at a time and refuses it at the first limit of decision 1 it passes.
/// It holds at most one line (1 MiB) and the depth of each expression (4 bytes each).
pub struct Scanner {
    hasher: Sha256,
    bytes: u64,
    line: Vec<u8>,
    lines: u64,
    declarations: u64,
    header: Option<Header>,
    depths: Vec<u32>,
    depth: u32,
    /// The export's first bytes, to tell a compiled module file.
    head: Vec<u8>,
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

/// The compiled module file's magic. A check carries no compiled file (decision 1).
const OLEAN_MAGIC: &[u8] = b"olean";

impl Scanner {
    pub fn new() -> Scanner {
        Scanner {
            hasher: Sha256::new(),
            bytes: 0,
            line: Vec::new(),
            lines: 0,
            declarations: 0,
            header: None,
            depths: Vec::new(),
            depth: 0,
            head: Vec::new(),
        }
    }

    /// Bytes read so far.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Read the next bytes of the export.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<(), Refusal> {
        if self.bytes + chunk.len() as u64 > MAX_EXPORT_BYTES {
            return Err(too_large());
        }
        if self.head.len() < OLEAN_MAGIC.len() {
            let take = (OLEAN_MAGIC.len() - self.head.len()).min(chunk.len());
            self.head.extend_from_slice(&chunk[..take]);
            if self.head == OLEAN_MAGIC {
                return Err(compiled_file());
            }
        }
        self.bytes += chunk.len() as u64;
        self.hasher.update(chunk);
        let mut rest = chunk;
        while !rest.is_empty() {
            match rest.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    self.push(&rest[..i])?;
                    let line = std::mem::take(&mut self.line);
                    self.line_done(&line)?;
                    self.line = line;
                    self.line.clear();
                    rest = &rest[i + 1..];
                }
                None => {
                    self.push(rest)?;
                    rest = &[];
                }
            }
        }
        Ok(())
    }

    fn push(&mut self, part: &[u8]) -> Result<(), Refusal> {
        if self.line.len() + part.len() > MAX_LINE_BYTES {
            return Err(refuse(
                "export_line_too_long",
                format!(
                    "Line {} of the export is longer than {MAX_LINE_BYTES} bytes.",
                    self.lines + 1
                ),
                "Split the declaration on that line into smaller ones, or check it on the compile path.",
            ));
        }
        self.line.extend_from_slice(part);
        Ok(())
    }

    /// The export read, once every byte has been fed.
    pub fn finish(mut self) -> Result<ExportSummary, Refusal> {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.line_done(&line)?;
        }
        let Some(header) = self.header else {
            return Err(malformed(0, "the export is empty"));
        };
        Ok(ExportSummary {
            sha256: hex::encode(self.hasher.finalize()),
            bytes: self.bytes,
            lines: self.lines,
            declarations: self.declarations,
            module: header.module,
            imports: header.imports,
            format_version: header.format,
            lean_githash: header.githash,
            depth: self.depth,
        })
    }

    fn line_done(&mut self, raw: &[u8]) -> Result<(), Refusal> {
        self.lines += 1;
        let n = self.lines;
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        if raw.is_empty() {
            return Err(malformed(n, "an empty line"));
        }
        let shape = json_shape(raw);
        if shape.depth > MAX_JSON_DEPTH {
            return Err(refuse(
                "export_too_deep",
                format!("Line {n} of the export nests more than {MAX_JSON_DEPTH} levels of JSON."),
                "Write the export with qed-export --delta; its lines nest a few levels at most.",
            ));
        }
        if shape.values > MAX_LINE_VALUES {
            return Err(refuse(
                "export_line_too_long",
                format!("Line {n} of the export holds more than {MAX_LINE_VALUES} JSON values."),
                "Split the declaration on that line into smaller ones, or check it on the compile path.",
            ));
        }
        let value: Value =
            serde_json::from_slice(raw).map_err(|e| malformed(n, format!("not JSON: {e}")))?;
        let Value::Object(obj) = value else {
            return Err(malformed(n, "not a JSON object"));
        };
        if n == 1 {
            return self.read_header(&obj);
        }
        // Names, levels, and `extern` lines for constants the module does not declare: none
        // counts as a declaration.
        if obj.contains_key("in") || obj.contains_key("il") || obj.contains_key("extern") {
            return Ok(());
        }
        if let Some(i) = obj.get("ie") {
            return self.read_expression(n, i, &obj);
        }
        let count = if let Some(d) = obj.get("inductive") {
            ["types", "ctors", "recs"]
                .iter()
                .map(|k| d[*k].as_array().map_or(0, |a| a.len() as u64))
                .sum()
        } else if ["axiom", "def", "thm", "opaque", "quot"]
            .iter()
            .any(|k| obj.contains_key(*k))
        {
            1
        } else {
            0
        };
        self.declarations += count;
        if self.declarations > MAX_DECLARATIONS {
            return Err(refuse(
                "too_many_declarations",
                format!("The export declares more than {MAX_DECLARATIONS} constants."),
                "Split the module into several submissions. Where QED takes registry imports, each may import the ones before it.",
            ));
        }
        Ok(())
    }

    /// Line 1 of `qed.delta-export/v1` (docs/export-format.md): the format, Lean's commit, and
    /// under `qed` the module and its direct imports, each an array of name parts.
    fn read_header(&mut self, obj: &serde_json::Map<String, Value>) -> Result<(), Refusal> {
        let Some(meta) = obj.get("meta").filter(|m| m.is_object()) else {
            return Err(malformed(1, "the first line is not the meta object"));
        };
        let format = meta["format"]["version"].as_str().unwrap_or_default();
        if !format.starts_with("3.") {
            return Err(malformed(1, format!("export format {format:?} is not 3.x")));
        }
        let qed = &meta["qed"];
        if qed["delta"].as_str() != Some(DELTA_FORMAT) {
            return Err(malformed(
                1,
                format!(
                    "the header names no {DELTA_FORMAT} (meta.qed.delta); write the export with qed-export --delta"
                ),
            ));
        }
        let module = spell(&qed["module"])
            .ok_or_else(|| malformed(1, "meta.qed.module is not a module name"))?;
        let githash = meta["lean"]["githash"].as_str().unwrap_or_default();
        let imports = match qed.get("imports") {
            None => Vec::new(),
            Some(Value::Array(items)) => {
                if items.len() > MAX_IMPORTS {
                    return Err(refuse(
                        "too_many_imports",
                        format!(
                            "The export's header imports {} modules; at most {MAX_IMPORTS} are allowed.",
                            items.len()
                        ),
                        "Import fewer modules: name the modules your declarations use.",
                    ));
                }
                let mut names = Vec::with_capacity(items.len());
                for item in items {
                    names.push(
                        spell(item)
                            .ok_or_else(|| malformed(1, "an import is not a module name"))?,
                    );
                }
                names
            }
            Some(_) => {
                return Err(malformed(
                    1,
                    "meta.qed.imports is not an array of module names",
                ));
            }
        };
        self.header = Some(Header {
            format: format.to_string(),
            githash: githash.to_string(),
            module,
            imports,
        });
        Ok(())
    }

    fn read_expression(
        &mut self,
        n: u64,
        index: &Value,
        obj: &serde_json::Map<String, Value>,
    ) -> Result<(), Refusal> {
        let next = self.depths.len() as u64;
        if index.as_u64() != Some(next) {
            return Err(malformed(
                n,
                format!("expression index {index} is not the next one ({next})"),
            ));
        }
        let parts: &[(&str, &[&str])] = &[
            ("app", &["fn", "arg"]),
            ("lam", &["type", "body"]),
            ("forallE", &["type", "body"]),
            ("letE", &["type", "value", "body"]),
            ("proj", &["struct"]),
            ("mdata", &["expr"]),
        ];
        let mut deepest = 0u32;
        for (key, fields) in parts {
            let Some(x) = obj.get(*key) else { continue };
            for field in *fields {
                let Some(i) = x[*field].as_u64().filter(|&i| i < next) else {
                    return Err(malformed(
                        n,
                        format!("{key}.{field} does not refer to an earlier expression"),
                    ));
                };
                deepest = deepest.max(self.depths[i as usize]);
            }
            break;
        }
        let depth = deepest + 1;
        if depth > MAX_EXPRESSION_DEPTH {
            return Err(refuse(
                "export_too_deep",
                format!(
                    "Expression {next} on line {n} nests more than {MAX_EXPRESSION_DEPTH} levels deep."
                ),
                "State the proof with smaller terms, or check it on the compile path.",
            ));
        }
        self.depth = self.depth.max(depth);
        self.depths.push(depth);
        Ok(())
    }
}

/// How deep a line nests JSON arrays and objects, and how many values it holds, outside strings.
struct Shape {
    depth: usize,
    /// One more than its commas and its arrays and objects: at least the number of values.
    values: usize,
}

/// A line's [`Shape`], read before the line is parsed.
fn json_shape(line: &[u8]) -> Shape {
    let (mut depth, mut deepest, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    let mut values = 1usize;
    for &b in line {
        if in_string {
            match (escaped, b) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                deepest = deepest.max(depth);
                values += 1;
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            b',' => values += 1,
            _ => {}
        }
    }
    Shape {
        depth: deepest,
        values,
    }
}

/// The format of an export QED takes (docs/export-format.md).
pub const DELTA_FORMAT: &str = "qed.delta-export/v1";

/// A name from its parts, spelled as QED's reader spells it: parts joined with `.`, a part that
/// is not a plain identifier quoted with `«»`, a number as its digits. A part with `«` or `»`, an
/// empty name or one that is not an array of parts has no spelling.
fn spell(v: &Value) -> Option<String> {
    let parts = v.as_array().filter(|p| !p.is_empty() && p.len() <= 256)?;
    let mut out = String::new();
    for part in parts {
        let piece = match part {
            Value::String(s) if s.contains(['«', '»']) => return None,
            Value::String(s) if plain(s) => s.clone(),
            Value::String(s) => format!("«{s}»"),
            Value::Number(n) if n.is_u64() => n.to_string(),
            _ => return None,
        };
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&piece);
        if out.len() > 4096 {
            return None;
        }
    }
    Some(out)
}

/// `plain_name` of QED's reader (`crates/qed-verify/src/export.rs`).
fn plain(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_')
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '\'' || c == '!' || c == '?')
}

pub fn too_large() -> Refusal {
    refuse(
        "export_too_large",
        format!("The export is larger than {MAX_EXPORT_BYTES} bytes (16 MiB)."),
        "Split the module into several submissions. Where QED takes registry imports, each may import the ones before it.",
    )
}

fn compiled_file() -> Refusal {
    refuse(
        "compiled_file_refused",
        "This is a compiled Lean module (.olean). QED reads compiled modules only from its own sandboxed builds.",
        "Run qed-export --delta on the module and send its text export instead.",
    )
}

fn malformed(line: u64, what: impl std::fmt::Display) -> Refusal {
    let place = if line == 0 {
        String::new()
    } else {
        format!(" on line {line}")
    };
    refuse(
        "export_malformed",
        format!("The export is not a delta export{place}: {what}."),
        "Write it with qed-export --delta for the environment's Lean version and send its output unchanged.",
    )
}

/// The registry closure of a check: the export with every registry module it imports,
/// transitively, as the registry recorded their sizes (decision 6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Closure {
    pub modules: u64,
    pub bytes: u64,
    pub declarations: u64,
}

/// Refuse a check whose export and registry closure together pass decision 1's closure limit.
pub fn check_closure(export: &ExportSummary, closure: Closure) -> Result<(), Refusal> {
    let bytes = export.bytes.saturating_add(closure.bytes);
    let declarations = export.declarations.saturating_add(closure.declarations);
    if closure.modules > MAX_CLOSURE_MODULES
        || bytes > MAX_CLOSURE_BYTES
        || declarations > MAX_DECLARATIONS
    {
        return Err(refuse(
            "closure_too_large",
            format!(
                "The export and its registry closure hold {} registry modules, {bytes} bytes and {declarations} declarations; at most {MAX_CLOSURE_MODULES} modules, {MAX_CLOSURE_BYTES} bytes and {MAX_DECLARATIONS} declarations are allowed together.",
                closure.modules
            ),
            "Import fewer registry modules, or state what you need in fewer, smaller modules.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) const HEADER: &str = r#"{"meta":{"exporter":{"name":"qed-export","version":"qed.delta-export/v1"},"format":{"version":"3.1.0"},"lean":{"githash":"abc","version":"4.33.1"},"qed":{"delta":"qed.delta-export/v1","imports":[["Init"],["Mathlib","Data","Nat","Prime"]],"module":["Submission"]}}}"#;

    fn export(body: &str) -> String {
        format!("{HEADER}\n{body}")
    }

    fn scan(bytes: &[u8], chunk: usize) -> Result<ExportSummary, Refusal> {
        let mut s = Scanner::new();
        for c in bytes.chunks(chunk.max(1)) {
            s.feed(c)?;
        }
        s.finish()
    }

    const SMALL: &str = r#"{"in":1,"str":{"pre":0,"str":"t"}}
{"ie":0,"sort":0}
{"ie":1,"forallE":{"name":1,"type":0,"body":0,"binderInfo":"default"}}
{"ie":2,"app":{"fn":1,"arg":0}}
{"extern":{"levelParams":[],"name":1,"type":0}}
{"thm":{"name":1,"levelParams":[],"type":0,"value":2,"all":[1]}}
{"inductive":{"types":[{"name":1}],"ctors":[{"name":1},{"name":1}],"recs":[{"name":1}]}}
"#;

    #[test]
    fn a_small_export_is_summarised_the_same_in_any_chunks() {
        let bytes = export(SMALL);
        let whole = scan(bytes.as_bytes(), bytes.len()).unwrap();
        assert_eq!(whole.declarations, 5);
        assert_eq!(whole.depth, 3);
        assert_eq!(whole.lines, 8);
        assert_eq!(whole.imports, ["Init", "Mathlib.Data.Nat.Prime"]);
        assert_eq!(whole.module, "Submission");
        assert_eq!(whole.lean_githash, "abc");
        assert_eq!(whole.sha256, hex::encode(Sha256::digest(bytes.as_bytes())));
        for chunk in [1, 2, 7, 64] {
            assert_eq!(
                scan(bytes.as_bytes(), chunk).unwrap(),
                whole,
                "chunk {chunk}"
            );
        }
    }

    #[test]
    fn an_export_one_byte_over_the_limit_is_refused_before_its_end() {
        let mut s = Scanner::new();
        s.feed(format!("{HEADER}\n").as_bytes()).unwrap();
        let line = format!(
            "{{\"in\":1,\"str\":{{\"pre\":0,\"str\":\"{}\"}}}}\n",
            "x".repeat(1000)
        );
        while s.bytes() + line.len() as u64 <= MAX_EXPORT_BYTES {
            s.feed(line.as_bytes()).unwrap();
        }
        let room = (MAX_EXPORT_BYTES - s.bytes()) as usize;
        s.feed(&line.as_bytes()[..room]).unwrap();
        assert_eq!(s.bytes(), MAX_EXPORT_BYTES);
        assert_eq!(s.feed(b"x").unwrap_err().code, "export_too_large");
    }

    #[test]
    fn a_line_one_byte_over_the_limit_is_refused_while_it_streams() {
        let mut s = Scanner::new();
        s.feed(format!("{HEADER}\n").as_bytes()).unwrap();
        s.feed(&vec![b' '; MAX_LINE_BYTES]).unwrap();
        let e = s.feed(b" ").unwrap_err();
        assert_eq!(e.code, "export_line_too_long");
        assert!(e.message.contains("Line 2"), "{}", e.message);
        // A line at the limit passes the line check (and fails only as JSON at its end).
        let mut s = Scanner::new();
        s.feed(format!("{HEADER}\n").as_bytes()).unwrap();
        s.feed(&vec![b' '; MAX_LINE_BYTES]).unwrap();
        assert_eq!(s.feed(b"\n").unwrap_err().code, "export_malformed");
    }

    #[test]
    fn declarations_past_the_limit_are_refused() {
        let line = "{\"thm\":{\"name\":1,\"levelParams\":[],\"type\":0,\"value\":0,\"all\":[1]}}\n";
        let at = export(&line.repeat(MAX_DECLARATIONS as usize));
        assert_eq!(
            scan(at.as_bytes(), 1 << 16).unwrap().declarations,
            MAX_DECLARATIONS
        );
        let over = export(&line.repeat(MAX_DECLARATIONS as usize + 1));
        assert_eq!(
            scan(over.as_bytes(), 1 << 16).unwrap_err().code,
            "too_many_declarations"
        );
        // An inductive block counts each type, constructor and recursor.
        let block = format!(
            "{{\"inductive\":{{\"types\":[{{}}],\"ctors\":[{}],\"recs\":[{{}}]}}}}\n",
            vec!["{}"; MAX_DECLARATIONS as usize - 1].join(",")
        );
        assert_eq!(
            scan(export(&block).as_bytes(), 1 << 16).unwrap_err().code,
            "too_many_declarations"
        );
    }

    #[test]
    fn imports_past_the_limit_are_refused() {
        let header = |n: usize| {
            let names: Vec<String> = (0..n).map(|i| format!("[\"M{i}\"]")).collect();
            format!(
                "{{\"meta\":{{\"format\":{{\"version\":\"3.1.0\"}},\"lean\":{{\"githash\":\"a\"}},\"qed\":{{\"delta\":\"qed.delta-export/v1\",\"module\":[\"M\"],\"imports\":[{}]}}}}}}\n",
                names.join(",")
            )
        };
        assert_eq!(
            scan(header(MAX_IMPORTS).as_bytes(), 64)
                .unwrap()
                .imports
                .len(),
            MAX_IMPORTS
        );
        assert_eq!(
            scan(header(MAX_IMPORTS + 1).as_bytes(), 64)
                .unwrap_err()
                .code,
            "too_many_imports"
        );
    }

    #[test]
    fn a_line_of_too_many_values_is_refused_before_it_is_parsed() {
        let line = |n: usize| format!("{{\"in\":[{}0]}}\n", "0,".repeat(n - 1));
        // The object, its array and the array's values.
        let over = line(MAX_LINE_VALUES - 1);
        assert!(over.len() < MAX_LINE_BYTES);
        let err = scan(export(&over).as_bytes(), 4096).unwrap_err();
        assert_eq!(err.code, "export_line_too_long");
        assert!(err.message.contains("JSON values"), "{}", err.message);
        // At the limit the line is read.
        scan(export(&line(MAX_LINE_VALUES - 2)).as_bytes(), 4096).unwrap();
        // Commas inside strings do not count.
        let quoted = format!("{{\"in\":[\"{}\"]}}\n", ",".repeat(MAX_LINE_VALUES));
        scan(export(&quoted).as_bytes(), 4096).unwrap();
    }

    #[test]
    fn deep_lines_and_deep_expressions_are_refused() {
        let nested = format!(
            "{}{}\n",
            "[".repeat(MAX_JSON_DEPTH + 1),
            "]".repeat(MAX_JSON_DEPTH + 1)
        );
        assert_eq!(
            scan(export(&nested).as_bytes(), 64).unwrap_err().code,
            "export_too_deep"
        );
        let at = format!(
            "{}{}\n",
            "[".repeat(MAX_JSON_DEPTH),
            "]".repeat(MAX_JSON_DEPTH)
        );
        // At the limit the line is read as JSON, and an array is not an object.
        assert_eq!(
            scan(export(&at).as_bytes(), 64).unwrap_err().code,
            "export_malformed"
        );
        // Brackets inside strings do not count.
        assert_eq!(
            json_shape(br#"{"a":"[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[["}"#).depth,
            1
        );
        assert_eq!(
            json_shape(br#"{"a":"\"[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[["}"#).depth,
            1
        );

        let chain = |n: u32| {
            let mut s = String::from("{\"ie\":0,\"sort\":0}\n");
            for i in 1..n {
                s.push_str(&format!(
                    "{{\"ie\":{i},\"app\":{{\"fn\":0,\"arg\":{}}}}}\n",
                    i - 1
                ));
            }
            export(&s)
        };
        assert_eq!(
            scan(chain(MAX_EXPRESSION_DEPTH).as_bytes(), 1 << 16)
                .unwrap()
                .depth,
            MAX_EXPRESSION_DEPTH
        );
        assert_eq!(
            scan(chain(MAX_EXPRESSION_DEPTH + 1).as_bytes(), 1 << 16)
                .unwrap_err()
                .code,
            "export_too_deep"
        );
    }

    #[test]
    fn malformed_exports_and_compiled_files_are_refused() {
        for (bytes, code) in [
            (b"".to_vec(), "export_malformed"),
            (b"olean\x01\x02".to_vec(), "compiled_file_refused"),
            (b"{\"x\":1}\n".to_vec(), "export_malformed"),
            (
                export("{\"ie\":1,\"sort\":0}\n").into_bytes(),
                "export_malformed",
            ),
            (
                export("{\"ie\":0,\"app\":{\"fn\":0,\"arg\":0}}\n").into_bytes(),
                "export_malformed",
            ),
            (export("\n").into_bytes(), "export_malformed"),
            (export("not json\n").into_bytes(), "export_malformed"),
            (
                b"{\"meta\":{\"format\":{\"version\":\"2.0\"}}}\n".to_vec(),
                "export_malformed",
            ),
            // lean4export's own header, without the delta's module and imports.
            (
                b"{\"meta\":{\"format\":{\"version\":\"3.1.0\"},\"lean\":{\"githash\":\"a\"}}}\n"
                    .to_vec(),
                "export_malformed",
            ),
            (
                HEADER
                    .replace(r#"["Init"]"#, r#"["In«it"]"#)
                    .into_bytes()
                    .into_iter()
                    .chain(*b"\n")
                    .collect(),
                "export_malformed",
            ),
        ] {
            for chunk in [1, 3, 1024] {
                assert_eq!(
                    scan(&bytes, chunk).unwrap_err().code,
                    code,
                    "{:?} in chunks of {chunk}",
                    String::from_utf8_lossy(&bytes)
                );
            }
        }
    }

    fn request() -> CheckRequest {
        serde_json::from_value(serde_json::json!({
            "environment": "v4.33.1-fc-9097e2f9",
            "export_sha256": "a".repeat(64),
            "module": "OMA.P1",
            "imports": {"OMA.Challenge": "b".repeat(64)},
            "source": "theorem OMA.solution : True := trivial",
            "target": {"constant": "Erdos.problem_1"},
            "expected_names": ["OMA.solution", "OMA.disproof"],
            "namespace": "lefttosolve/pr-1"
        }))
        .unwrap()
    }

    #[test]
    fn larger_sources_require_fresh_private_fc_qualification() {
        let mut r = request();
        r.fields.source = "α".repeat(FC_QUALIFICATION_BYTES / 2);
        r.fields.fresh = true;
        r.validate_for_owner(true).unwrap();
        assert_eq!(r.validate().unwrap_err().code, "source_too_large");
        r.fields.source.push('x');
        assert_eq!(
            r.validate_for_owner(true).unwrap_err().code,
            "source_too_large"
        );
        r.fields.source.pop();
        r.fields.visibility = Visibility::Public;
        assert!(r.validate_for_owner(true).is_err());
        r.fields.visibility = Visibility::Private;
        r.fields.fresh = false;
        assert!(r.validate_for_owner(true).is_err());
        r.fields.fresh = true;
        r.environment = "v4.36.0-core".into();
        assert!(r.validate_for_owner(true).is_err());
    }

    #[test]
    fn a_request_reads_and_keeps_its_digest() {
        let r = request();
        r.validate().unwrap();
        assert_eq!(r.fields.visibility, Visibility::Private);
        assert_eq!(r.fields.kernel_time, KernelTime::Check);
        let again: CheckRequest =
            serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(again.digest(), r.digest());
        let mut other = r.clone();
        other.fields.namespace = "lefttosolve/pr-2".into();
        assert_ne!(other.digest(), r.digest());
        assert_eq!(r.spec().request(&r.environment), r);
    }

    #[test]
    fn a_request_with_an_unknown_field_or_inline_compiled_file_is_refused() {
        let mut v = serde_json::to_value(request()).unwrap();
        v["olean"] = serde_json::json!("b2xlYW4=");
        let read: CheckRequest = serde_json::from_value(v).unwrap();
        let e = read.validate().unwrap_err();
        assert_eq!(e.code, "invalid_check");
        assert!(
            e.message.starts_with("olean is not a field"),
            "{}",
            e.message
        );
        let mut v = serde_json::to_value(request().spec()).unwrap();
        v["namespcae"] = serde_json::json!("x");
        let read: CheckSpec = serde_json::from_value(v).unwrap();
        assert_eq!(read.validate().unwrap_err().code, "invalid_check");
        assert!(!serde_json::to_string(&read).unwrap().contains("namespcae"));
        let mut v = serde_json::to_value(request()).unwrap();
        v["target"] = serde_json::json!({"constant": "A", "entry": "b"});
        assert!(serde_json::from_value::<CheckRequest>(v).is_err());
    }

    /// #355's review: a pair whose `statements` hold its own target would let the reader's pin take
    /// `OMA.solution := sorry` as the target's proof. A request is a pair or a challenge, never
    /// both, so it is refused before anything is read.
    #[test]
    fn a_request_whose_statements_hold_its_own_target_is_refused() {
        for target in [
            serde_json::json!({"constant": "OMA.solution"}),
            serde_json::json!({"entry": "c".repeat(64)}),
        ] {
            let mut v = serde_json::to_value(request()).unwrap();
            v["target"] = target;
            v["statements"] = serde_json::json!(["OMA.solution"]);
            let r: CheckRequest = serde_json::from_value(v).unwrap();
            let refused = r.validate().unwrap_err();
            assert_eq!(refused.code, "invalid_check");
            assert!(
                refused.message.contains("never both"),
                "{}",
                refused.message
            );
        }
    }

    #[test]
    fn invalid_requests_say_which_field() {
        type Change = Box<dyn Fn(&mut CheckRequest)>;
        let cases: Vec<(Change, &str)> = vec![
            (Box::new(|r| r.environment = "a/b".into()), "invalid_check"),
            (
                Box::new(|r| r.export_sha256 = "A".repeat(64)),
                "invalid_check",
            ),
            (
                Box::new(|r| r.fields.module = "A..B".into()),
                "invalid_check",
            ),
            (
                Box::new(|r| r.fields.source = String::new()),
                "invalid_check",
            ),
            (
                Box::new(|r| r.fields.source = "x".repeat(MAX_SOURCE_BYTES + 1)),
                "source_too_large",
            ),
            (
                Box::new(|r| r.fields.expected_names.clear()),
                "invalid_check",
            ),
            (
                Box::new(|r| r.fields.expected_names = vec!["A".into(), "A".into()]),
                "invalid_check",
            ),
            (
                Box::new(|r| r.fields.statements = vec!["S".into()]),
                "invalid_check",
            ),
            (
                Box::new(|r| {
                    r.fields.imports = (0..=MAX_IMPORTS)
                        .map(|i| (format!("M{i}"), "b".repeat(64)))
                        .collect()
                }),
                "too_many_imports",
            ),
            (
                Box::new(|r| r.fields.namespace = "Left/To".into()),
                "invalid_check",
            ),
            (
                Box::new(|r| {
                    r.fields.target = None;
                }),
                "invalid_check",
            ),
        ];
        for (i, (change, code)) in cases.into_iter().enumerate() {
            let mut r = request();
            change(&mut r);
            assert_eq!(r.validate().unwrap_err().code, code, "case {i}");
        }
        let mut at = request();
        at.fields.source = "x".repeat(MAX_SOURCE_BYTES);
        at.validate().unwrap();
    }

    #[test]
    fn the_closure_limit_counts_the_export_with_its_closure() {
        let e = scan(export(SMALL).as_bytes(), 64).unwrap();
        let fits = Closure {
            modules: MAX_CLOSURE_MODULES,
            bytes: MAX_CLOSURE_BYTES - e.bytes,
            declarations: MAX_DECLARATIONS - e.declarations,
        };
        check_closure(&e, fits).unwrap();
        for over in [
            Closure {
                modules: MAX_CLOSURE_MODULES + 1,
                ..fits
            },
            Closure {
                bytes: fits.bytes + 1,
                ..fits
            },
            Closure {
                declarations: fits.declarations + 1,
                ..fits
            },
        ] {
            assert_eq!(
                check_closure(&e, over).unwrap_err().code,
                "closure_too_large"
            );
        }
    }
}
