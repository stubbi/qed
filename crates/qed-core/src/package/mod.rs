//! Proposed registry package identities (ADR 0028 and ADR 0031). These descriptors name inputs
//! and output bytes. Shape validation is not evidence of source entitlement, a build, an
//! import-view check, an artifact's presence, admission or a verdict.
//!
//! The first bounded profile is public pure Lean. Scope is an independent lookup identity, not
//! part of the build digest and not authorization. Private publication and lookup need their own
//! storage policy. Existing module-key/v1 records keep their meaning.

mod archive_readback;
pub mod artifacts;
mod build;
mod build_profile;
mod check;
mod closure;
mod lake;
mod lake_override;
mod lake_source;
mod lineage;
mod manifest;
mod module;
mod public_policy;
mod source_tree;
mod strict_execution;
mod toolchain;

use serde::Serialize;

use crate::canonical;

pub use archive_readback::{
    ARCHIVE_READBACK_SCHEMA, ArchiveReadback, ArchiveReadbackRecord, RestoredFile,
};
pub use build::{BuildInputs, DeclaredInput, DependencyEdge, Platform, Scope, ScopedBuildKey};
pub use build_profile::RegistryBuildProfile;
pub use check::{
    CheckEvidenceLocator, CheckIdentity, CheckProfile, CheckRole, EffectiveArg, ModuleViewIdentity,
};
pub use closure::{
    ClosureError, ClosurePlan, ClosureRequest, PlannedPackage, SelectedPackage,
    ToolchainModuleParts, ToolchainSelection, resolve_closure,
};
pub use lake::{LAKE_TRANSPORT_SCHEMA, LakeArchive, LakeMapRow, LakeMapping, LakeTransport};
pub use lake_override::{
    LakeOverrideProjection, LakeOverrideVersion, REGISTRY_LAYOUT_V1, project_lake_overrides,
};
pub use lake_source::{LakeGitPin, LakeSourcePins};
pub use lineage::{
    DEPENDENT_COVERAGE_SCHEMA, DEPENDENT_VIEW_SCHEMA, MAX_REGISTRY_CAPTURE_DEPENDENCIES,
    MAX_REGISTRY_DEPENDENCIES, REGISTRY_DEPENDENT_MODCHECK, RegistryCoverageRoot,
    RegistryDependencyEvidence, RegistryDependentCoverage, SelectedDependencyLineage,
    validate_registry_lineage,
};
pub use manifest::{Artifact, ArtifactRole, Layout, PackageVersion};
pub use module::{
    ImportOrigin, ImportPart, ModuleIdentity, ModuleImport, ModulePart, ModuleRecord, PartKind,
};

pub use public_policy::{RegistryPolicy, RegistrySourceRule};
pub use source_tree::{SOURCE_TREE_SCHEMA, SourceTree, SourceTreeBudget, SourceTreeEntry};
pub use strict_execution::{StrictDependencyReadback, sealed_strict_execution};

pub use toolchain::ToolchainManifest;

pub const PACKAGE_BUILD_SCHEMA: &str = "qed.package-build/v2";
pub const PACKAGE_VERSION_SCHEMA: &str = "qed.package-version/v2";
pub const MODULE_KEY_SCHEMA: &str = "qed.module-key/v2";

const MAX_NAME_BYTES: usize = 512;
const MAX_PATH_BYTES: usize = 4096;
const MAX_BUILD_BYTES: usize = 1 << 20;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    #[error("{field}: {reason}")]
    Invalid {
        field: &'static str,
        reason: &'static str,
    },
    #[error("package identity has no canonical JSON: {0}")]
    Canonical(#[from] canonical::CanonicalError),
}

type Result<T> = std::result::Result<T, IdentityError>;

fn require(ok: bool, field: &'static str, reason: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(IdentityError::Invalid { field, reason })
    }
}

fn lowercase_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn digest(value: &str, field: &'static str) -> Result<()> {
    require(
        lowercase_hex(value, 64),
        field,
        "expected a lowercase SHA-256",
    )
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_NAME_BYTES
        && !value.starts_with('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn platform_token(value: &str) -> bool {
    token(value) && !value.bytes().any(|b| b.is_ascii_uppercase())
}

fn module_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_NAME_BYTES
        && value.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_'".contains(&b))
        })
}

/// A logical, portable path in a manifest. It confers no permission to read or write that path.
fn path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PATH_BYTES
        && !value.chars().any(|c| c.is_control() || c == '\\')
        && value.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && !part.starts_with(".wh.")
        })
}

fn canonical_bytes<T: Serialize>(value: &T, cap: usize) -> Result<Vec<u8>> {
    let bytes = canonical::to_vec_of(value)?;
    require(
        bytes.len() <= cap,
        "manifest",
        "canonical metadata is too large",
    )?;
    Ok(bytes)
}

fn decode_canonical<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    cap: usize,
    encode: impl FnOnce(&T) -> Result<Vec<u8>>,
) -> Result<T> {
    require(
        bytes.len() <= cap,
        "manifest",
        "metadata exceeds the initial profile limit",
    )?;
    let value: T = serde_json::from_slice(bytes).map_err(|_| IdentityError::Invalid {
        field: "manifest",
        reason: "invalid descriptor JSON",
    })?;
    require(
        encode(&value)? == bytes,
        "manifest",
        "expected exact canonical JSON",
    )?;
    Ok(value)
}
