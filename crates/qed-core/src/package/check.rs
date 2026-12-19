//! Held identities for module views and checks (ADR 0028). Equality identifies the same required
//! check, not a result. These types cannot prove that the measured view, qualified mode, actual
//! executable, effective arguments, an attestation or its signed-log inclusion were verified.

use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde::Serialize;

use super::{
    ImportOrigin, ImportPart, MAX_PATH_BYTES, ModuleImport, ModuleRecord, PartKind, Result,
    canonical_bytes, digest, lowercase_hex, module::ALL_PARTS, module_name, path, require, token,
};
use crate::{canonical, log};

const VIEW_SCHEMA: &str = "qed.module-view/v1";
const CHECK_SCHEMA: &str = "qed.module-view-check/v1";
const LOCATOR_SCHEMA: &str = "qed.module-view-check-locator/v1";
const MAX_IMPORTS: usize = 16_384;
const MAX_VIEW_BYTES: usize = 16 << 20;
const MAX_ARGV_ITEMS: usize = 512;
const MAX_ARGV_BYTES: usize = 64 << 10;
const MAX_CHECK_BYTES: usize = 1 << 20;

/// Exact compiled target parts and ordered resolved direct imports, with the separately measured
/// complete import-view digest. Do not derive the latter from source headers or just these
/// direct edges. No source/build key is a substitute for checked bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModuleViewIdentity {
    schema: &'static str,
    module: String,
    toolchain_manifest_sha256: String,
    target_parts: Vec<ImportPart>,
    ordered_imports: Vec<ModuleImport>,
    complete_import_view_sha256: String,
}

impl ModuleViewIdentity {
    /// Select the exact target parts named by a trusted measured view. This checks only their
    /// identity against a module descriptor. It does not determine which parts Lean actually
    /// loads, prove the descriptor's artifact bindings, or qualify a selection as sufficient.
    pub fn from_record(record: &ModuleRecord, selected: &[PartKind]) -> Result<Self> {
        require(
            record.identity.key()? == record.key,
            "module.key",
            "inconsistent module descriptor",
        )?;
        let kinds = || record.parts.iter().map(|p| p.kind);
        require(
            kinds().eq([PartKind::Olean]) || kinds().eq(ALL_PARTS),
            "module.parts",
            "expected one ordinary part or all five parts in order",
        )?;
        let module_path = record.identity.module.replace('.', "/");
        for p in &record.parts {
            digest(&p.sha256, "module.parts.sha256")?;
            let suffix = format!("{module_path}{}", p.kind.suffix());
            require(
                path(&p.path) && (p.path == suffix || p.path.ends_with(&format!("/{suffix}"))),
                "module.parts.path",
                "inconsistent part path",
            )?;
        }
        require(
            !selected.is_empty()
                && selected.len() <= ALL_PARTS.len()
                && selected.windows(2).all(|p| p[0] < p[1]),
            "target_parts",
            "expected distinct ordered selected parts",
        )?;
        let mut target_parts = Vec::new();
        for kind in selected {
            let part = record.parts.iter().find(|p| p.kind == *kind);
            require(part.is_some(), "target_parts", "selected part is absent")?;
            if let Some(part) = part {
                target_parts.push(ImportPart {
                    kind: *kind,
                    sha256: part.sha256.clone(),
                });
            }
        }

        require(
            record.imports.len() <= MAX_IMPORTS,
            "ordered_imports",
            "too many direct import records",
        )?;
        // Every variable field is ASCII and bounded before cloning/serializing. The conservative
        // estimate includes JSON framing, origin, part names and digests. Reject oversized views
        // before allocating their canonical representation.
        let mut budget = 4096usize;
        // Repeated module names can represent distinct Lean import flags (including Init
        // runtime/meta edges). Preserve every edge, including its mode and selected parts.
        for import in &record.imports {
            require(
                module_name(&import.module)
                    && import.module != record.identity.module
                    && token(&import.mode),
                "ordered_imports",
                "expected a resolved module and import mode",
            )?;
            if let ImportOrigin::Package { manifest_sha256 } = &import.origin {
                digest(manifest_sha256, "ordered_imports.manifest_sha256")?;
            }
            require(
                !import.parts.is_empty()
                    && import.parts.len() <= ALL_PARTS.len()
                    && import.parts.windows(2).all(|p| p[0].kind < p[1].kind),
                "ordered_imports.parts",
                "expected distinct ordered selected parts",
            )?;
            for p in &import.parts {
                digest(&p.sha256, "ordered_imports.parts.sha256")?;
            }
            budget = budget
                .saturating_add(import.module.len())
                .saturating_add(import.mode.len())
                .saturating_add(512 + import.parts.len() * 256);
            require(
                budget <= MAX_VIEW_BYTES,
                "ordered_imports",
                "view metadata exceeds the initial limit",
            )?;
        }

        Ok(Self {
            schema: VIEW_SCHEMA,
            module: record.identity.module.clone(),
            toolchain_manifest_sha256: record.identity.toolchain_manifest_sha256.clone(),
            target_parts,
            ordered_imports: record.imports.clone(),
            complete_import_view_sha256: record.identity.closure_sha256.clone(),
        })
    }

    pub fn digest(&self) -> Result<String> {
        Ok(crate::sha256_hex(&canonical_bytes(self, MAX_VIEW_BYTES)?))
    }
}

/// Advisory results cannot stand in for either of these required check roles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckRole {
    ModuleCheck,
    CountedKernel { name: String },
}

/// Per-view arguments in exact order. The future trusted recorder must preserve literal
/// arguments and normalize only transient mount paths to independently validated manifest
/// identities. This type performs no normalization or interpretation of checker flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EffectiveArg {
    Literal {
        value: String,
    },
    ManifestPath {
        manifest_sha256: String,
        path: String,
    },
}

/// Qualified mode and measured coverage identities must come from independent records. These
/// fields describe a requested identity; they do not establish that the records exist or apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckProfile {
    pub role: CheckRole,
    pub checker_binary_sha256: String,
    pub replay_mode: String,
    pub qualification_sha256: String,
    pub coverage_sha256: String,
    pub effective_argv: Vec<EffectiveArg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckIdentity {
    schema: &'static str,
    view_sha256: String,
    profile: CheckProfile,
}

impl CheckIdentity {
    pub fn new(view: ModuleViewIdentity, profile: CheckProfile) -> Result<Self> {
        if let CheckRole::CountedKernel { name } = &profile.role {
            require(token(name), "role.name", "expected a kernel name")?;
        }
        digest(&profile.checker_binary_sha256, "checker_binary_sha256")?;
        digest(&profile.qualification_sha256, "qualification_sha256")?;
        digest(&profile.coverage_sha256, "coverage_sha256")?;
        require(
            token(&profile.replay_mode),
            "replay_mode",
            "expected a named mode",
        )?;
        require(
            !profile.effective_argv.is_empty() && profile.effective_argv.len() <= MAX_ARGV_ITEMS,
            "effective_argv",
            "empty or oversized argument list",
        )?;
        let mut bytes = 0usize;
        for arg in &profile.effective_argv {
            let size = match arg {
                EffectiveArg::Literal { value } => {
                    require(
                        value.len() <= MAX_PATH_BYTES && !value.chars().any(char::is_control),
                        "effective_argv.literal",
                        "unsupported literal argument",
                    )?;
                    value.len()
                }
                EffectiveArg::ManifestPath {
                    manifest_sha256,
                    path: relative,
                } => {
                    digest(manifest_sha256, "effective_argv.manifest_sha256")?;
                    require(
                        path(relative),
                        "effective_argv.path",
                        "expected a manifest path",
                    )?;
                    manifest_sha256.len() + relative.len()
                }
            };
            bytes = bytes.saturating_add(size);
            require(
                bytes <= MAX_ARGV_BYTES,
                "effective_argv",
                "arguments exceed the initial metadata limit",
            )?;
        }
        Ok(Self {
            schema: CHECK_SCHEMA,
            view_sha256: view.digest()?,
            profile,
        })
    }

    pub fn digest(&self) -> Result<String> {
        Ok(crate::sha256_hex(&canonical_bytes(self, MAX_CHECK_BYTES)?))
    }
}

/// A locator for a future package-run check record, not an authenticated receipt or a reusable
/// pass. The checked identity and package binding must be present inside the sealed attestation;
/// existing qed.attestation/v3 records do not establish those bindings. Membership of the entry
/// under the signed head, trust in its key, check result and current entitlement remain separate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckEvidenceLocator {
    schema: &'static str,
    check_sha256: String,
    package_manifest_sha256: String,
    attestation_sha256: String,
    step_index: u32,
    log_entry_seq: u64,
    log_entry_sha256: String,
    signed_head_seq: u64,
    signed_head_sha256: String,
}

impl CheckEvidenceLocator {
    /// Bind exact reference identities, checking the entry checksum and head shape. This does not
    /// verify the signature, log chain, attestation contents or any claimed check result.
    pub fn new(
        check: &CheckIdentity,
        package_manifest_sha256: &str,
        attestation_sha256: &str,
        step_index: u32,
        entry: &log::Entry,
        head: &log::SignedHead,
    ) -> Result<Self> {
        digest(package_manifest_sha256, "package_manifest_sha256")?;
        digest(attestation_sha256, "attestation_sha256")?;
        digest(&entry.prev, "log_entry.prev")?;
        digest(&entry.entry_sha256, "log_entry.sha256")?;
        digest(&head.head, "signed_head.head")?;
        require(
            entry.seq > 0
                && (entry.seq != 1 || entry.prev == log::GENESIS)
                && entry.attestation_sha256 == attestation_sha256
                && entry.entry_sha256
                    == log::entry_sha256(entry.seq, &entry.prev, attestation_sha256),
            "log_entry",
            "inconsistent attestation and entry reference",
        )?;
        require(
            head.seq >= entry.seq && (head.seq != entry.seq || head.head == entry.entry_sha256),
            "signed_head",
            "inconsistent entry and head reference",
        )?;
        require(
            head.key_id
                .strip_prefix("ed25519:")
                .is_some_and(|id| lowercase_hex(id, 16)),
            "signed_head.key_id",
            "invalid signing key identity",
        )?;
        require(
            head.signature.len() == 88
                && B64
                    .decode(&head.signature)
                    .is_ok_and(|bytes| bytes.len() == 64 && B64.encode(bytes) == head.signature),
            "signed_head.signature",
            "expected canonical signature bytes",
        )?;
        Ok(Self {
            schema: LOCATOR_SCHEMA,
            check_sha256: check.digest()?,
            package_manifest_sha256: package_manifest_sha256.into(),
            attestation_sha256: attestation_sha256.into(),
            step_index,
            log_entry_seq: entry.seq,
            log_entry_sha256: entry.entry_sha256.clone(),
            signed_head_seq: head.seq,
            // Includes the actual key identity and signature bytes, not only the unsigned head.
            signed_head_sha256: canonical::sha256_of_serializable(head)?,
        })
    }

    pub fn digest(&self) -> Result<String> {
        Ok(canonical::sha256_of_serializable(self)?)
    }
}
