//! Module part and import identities recorded by the package checker.

use super::{MODULE_KEY_SCHEMA, Result, digest, module_name, require};
use crate::canonical;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartKind {
    Olean,
    OleanServer,
    OleanPrivate,
    IrSig,
    Ir,
}

impl PartKind {
    pub(super) fn suffix(self) -> &'static str {
        match self {
            Self::Olean => ".olean",
            Self::OleanServer => ".olean.server",
            Self::OleanPrivate => ".olean.private",
            Self::IrSig => ".ir.sig",
            Self::Ir => ".ir",
        }
    }
}

pub(super) const ALL_PARTS: [PartKind; 5] = [
    PartKind::Olean,
    PartKind::OleanServer,
    PartKind::OleanPrivate,
    PartKind::IrSig,
    PartKind::Ir,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleIdentity {
    pub schema: String,
    pub module: String,
    pub source_sha256: String,
    pub toolchain_manifest_sha256: String,
    /// Digest of the exact measured import view. This layer does not establish its coverage.
    pub closure_sha256: String,
}

impl ModuleIdentity {
    pub fn key(&self) -> Result<String> {
        require(
            self.schema == MODULE_KEY_SCHEMA,
            "module.schema",
            "unsupported module identity",
        )?;
        require(
            module_name(&self.module),
            "module.name",
            "expected a module name",
        )?;
        digest(&self.source_sha256, "module.source_sha256")?;
        digest(
            &self.toolchain_manifest_sha256,
            "module.toolchain_manifest_sha256",
        )?;
        digest(&self.closure_sha256, "module.closure_sha256")?;
        Ok(canonical::sha256_of_serializable(self)?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleRecord {
    pub key: String,
    pub identity: ModuleIdentity,
    pub parts: Vec<ModulePart>,
    /// Ordered direct resolved imports. External identity and closure coverage remain the
    /// responsibility of the checked import-graph resolver, not this descriptor parser.
    pub imports: Vec<ModuleImport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModulePart {
    pub kind: PartKind,
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ImportOrigin {
    Local,
    Toolchain,
    Package { manifest_sha256: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleImport {
    pub module: String,
    pub origin: ImportOrigin,
    pub mode: String,
    /// The selected parts in canonical part order. A view may select a subset.
    pub parts: Vec<ImportPart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportPart {
    pub kind: PartKind,
    pub sha256: String,
}
