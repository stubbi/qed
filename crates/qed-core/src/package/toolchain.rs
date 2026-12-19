//! Exact identity of a pinned Lean distribution and its installed import parts.
//!
//! The digest identifies a release archive, platform, tool binaries and complete
//! module-part inventory. It does not assert that the distribution was fetched
//! from its claimed source or that any kernel checked its modules.

use super::{
    ImportPart, Platform, Result, ToolchainModuleParts, canonical_bytes, decode_canonical, digest,
    module::ALL_PARTS, module_name, platform_token, require,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const SCHEMA: &str = "qed.lean-toolchain/v1";
const MAX_MODULES: usize = 32_768;
const MAX_METADATA_BYTES: usize = 32 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolchainManifest {
    schema: String,
    release: String,
    platform: Platform,
    distribution_sha256: String,
    lean_sha256: String,
    lake_sha256: String,
    modules: Vec<ToolchainModuleParts>,
}

impl ToolchainManifest {
    pub fn new(
        release: String,
        platform: Platform,
        distribution_sha256: String,
        lean_sha256: String,
        lake_sha256: String,
        modules: Vec<ToolchainModuleParts>,
    ) -> Result<Self> {
        let manifest = Self {
            schema: SCHEMA.into(),
            release,
            platform,
            distribution_sha256,
            lean_sha256,
            lake_sha256,
            modules,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    fn validate(&self) -> Result<()> {
        require(
            self.schema == SCHEMA,
            "toolchain.schema",
            "unsupported toolchain manifest",
        )?;
        require(
            self.release
                .strip_prefix("leanprover/lean4:v")
                .is_some_and(|tag| {
                    !tag.is_empty()
                        && tag.len() <= 64
                        && tag.as_bytes()[0].is_ascii_digit()
                        && tag
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
                }),
            "toolchain.release",
            "expected a pinned Lean release tag",
        )?;
        require(
            platform_token(&self.platform.os)
                && platform_token(&self.platform.architecture)
                && (self.platform.variant.is_empty() || platform_token(&self.platform.variant)),
            "toolchain.platform",
            "expected canonical platform names",
        )?;
        digest(&self.distribution_sha256, "toolchain.distribution_sha256")?;
        digest(&self.lean_sha256, "toolchain.lean_sha256")?;
        digest(&self.lake_sha256, "toolchain.lake_sha256")?;
        require(
            !self.modules.is_empty()
                && self.modules.len() <= MAX_MODULES
                && self.modules.windows(2).all(|p| p[0].module < p[1].module),
            "toolchain.modules",
            "expected bounded, strictly ordered module inventory",
        )?;
        let mut metadata_bytes = 1_024usize;
        for module in &self.modules {
            require(
                module_name(&module.module) && module.module.split('.').next() != Some("QedRoot"),
                "toolchain.modules",
                "invalid module name",
            )?;
            let kinds = || module.parts.iter().map(|p| p.kind);
            require(
                kinds().eq([super::PartKind::Olean]) || kinds().eq(ALL_PARTS),
                "toolchain.parts",
                "expected one ordinary part or all five module-system parts",
            )?;
            for ImportPart { sha256, .. } in &module.parts {
                digest(sha256, "toolchain.parts.sha256")?;
            }
            metadata_bytes = metadata_bytes
                .saturating_add(module.module.len() * 6 + 128 + module.parts.len() * 160);
            require(
                metadata_bytes <= MAX_METADATA_BYTES,
                "toolchain.modules",
                "metadata exceeds the limit",
            )?;
        }
        Ok(())
    }

    pub fn release(&self) -> &str {
        &self.release
    }
    pub fn platform(&self) -> &Platform {
        &self.platform
    }
    pub fn distribution_sha256(&self) -> &str {
        &self.distribution_sha256
    }
    pub fn lean_sha256(&self) -> &str {
        &self.lean_sha256
    }
    pub fn lake_sha256(&self) -> &str {
        &self.lake_sha256
    }
    pub fn modules(&self) -> &[ToolchainModuleParts] {
        &self.modules
    }
    pub fn roots(&self) -> Vec<&str> {
        self.modules
            .iter()
            .map(|m| m.module.split('.').next().unwrap_or_default())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        canonical_bytes(self, MAX_METADATA_BYTES)
    }
    pub fn from_canonical(bytes: &[u8]) -> Result<Self> {
        decode_canonical(bytes, MAX_METADATA_BYTES, Self::canonical_bytes)
    }
    pub fn digest(&self) -> Result<String> {
        Ok(crate::sha256_hex(&self.canonical_bytes()?))
    }
}
