//! Canonical input identities. Dependency and declared-input order is semantic.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

use super::{
    MAX_BUILD_BYTES, MAX_NAME_BYTES, PACKAGE_BUILD_SCHEMA, Result, canonical_bytes,
    decode_canonical, digest, lowercase_hex, path, platform_token, require, token,
};
use crate::{project, sha256_hex};

const MAX_DEPENDENCIES: usize = 256;
const MAX_DECLARED_INPUTS: usize = 256;
const MAX_OPTION_BYTES: usize = 64 << 10;
const MAX_OPTION_DEPTH: usize = 8;
const MAX_OPTION_NODES: usize = 4096;

/// The canonical build input descriptor. All fields must be present, even empty collections.
/// The repository is QED's canonical HTTPS repository key, without a scheme, query or suffix.
/// It is an identity, not a fetch destination or an allowlist decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildInputs {
    pub schema: String,
    pub package: String,
    pub repository: String,
    pub commit: String,
    pub subdirectory: String,
    /// Digest of the canonical `SourceTree` observed on the frozen staged source mount.
    pub source_tree_sha256: String,
    pub toolchain_manifest_sha256: String,
    pub platform: Platform,
    pub build_profile_sha256: String,
    pub dependency_edges: Vec<DependencyEdge>,
    pub declared_inputs: Vec<DeclaredInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Platform {
    pub os: String,
    pub architecture: String,
    pub variant: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyEdge {
    /// The logical name or relative path the requesting build uses for this dependency.
    pub name: String,
    pub build_key: String,
    /// The selected immutable manifest, even if another build has the same build key.
    pub manifest_sha256: String,
    pub role: String,
    pub options: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredInput {
    pub role: String,
    /// Logical relative destination, interpreted only by the reviewed build profile.
    pub destination: String,
    pub manifest_sha256: String,
}

/// Bound options before canonicalization. JSON integers use the exactly representable RFC 8785
/// range. Strings, booleans, arrays and objects have the same canonical form as other QED records.
#[derive(Default)]
struct OptionBudget {
    bytes: usize,
    nodes: usize,
}

impl OptionBudget {
    fn string(&mut self, text: &str) -> Result<()> {
        self.bytes = self.bytes.saturating_add(text.len());
        require(
            self.bytes <= MAX_OPTION_BYTES,
            "options",
            "option bytes exceed the limit",
        )
    }

    fn value(&mut self, value: &Value, depth: usize) -> Result<()> {
        self.nodes += 1;
        require(
            depth <= MAX_OPTION_DEPTH && self.nodes <= MAX_OPTION_NODES,
            "options",
            "option nesting or entry count exceeds the limit",
        )?;
        match value {
            Value::Null | Value::Bool(_) => Ok(()),
            Value::String(text) => self.string(text),
            Value::Number(number) => {
                const MAX_EXACT: i64 = (1 << 53) - 1;
                require(
                    number
                        .as_i64()
                        .is_some_and(|n| (-MAX_EXACT..=MAX_EXACT).contains(&n)),
                    "options",
                    "expected an exactly representable integer",
                )
            }
            Value::Array(items) => items
                .iter()
                .try_for_each(|item| self.value(item, depth + 1)),
            Value::Object(items) => {
                for (key, item) in items {
                    self.string(key)?;
                    self.value(item, depth + 1)?;
                }
                Ok(())
            }
        }
    }
}

impl BuildInputs {
    pub fn validate(&self) -> Result<()> {
        require(
            self.schema == PACKAGE_BUILD_SCHEMA,
            "schema",
            "unsupported build identity",
        )?;
        require(
            token(&self.package),
            "package",
            "expected a portable package name",
        )?;
        require(
            self.repository.len() <= MAX_NAME_BYTES
                && project::RepoId::parse(&format!("https://{}", self.repository))
                    .is_ok_and(|repo| repo.key() == self.repository),
            "repository",
            "expected a canonical HTTPS repository key",
        )?;
        require(
            lowercase_hex(&self.commit, 40) || lowercase_hex(&self.commit, 64),
            "commit",
            "expected an immutable lowercase Git commit",
        )?;
        require(
            self.subdirectory.is_empty() || project::project_directory(&self.subdirectory).is_ok(),
            "subdirectory",
            "expected the root or a canonical project directory",
        )?;
        digest(&self.source_tree_sha256, "source_tree_sha256")?;
        digest(&self.toolchain_manifest_sha256, "toolchain_manifest_sha256")?;
        require(
            platform_token(&self.platform.os)
                && platform_token(&self.platform.architecture)
                && (self.platform.variant.is_empty() || platform_token(&self.platform.variant)),
            "platform",
            "expected canonical OS, architecture and variant names",
        )?;
        digest(&self.build_profile_sha256, "build_profile_sha256")?;
        require(
            self.dependency_edges.len() <= MAX_DEPENDENCIES,
            "dependency_edges",
            "too many direct dependencies",
        )?;
        require(
            self.declared_inputs.len() <= MAX_DECLARED_INPUTS,
            "declared_inputs",
            "too many declared inputs",
        )?;
        let mut names = BTreeSet::new();
        let mut option_budget = OptionBudget::default();
        for edge in &self.dependency_edges {
            require(
                path(&edge.name) && names.insert(&edge.name),
                "dependency_edges.name",
                "expected distinct logical dependency names",
            )?;
            digest(&edge.build_key, "dependency_edges.build_key")?;
            digest(&edge.manifest_sha256, "dependency_edges.manifest_sha256")?;
            require(
                token(&edge.role),
                "dependency_edges.role",
                "expected a role",
            )?;
            for (key, value) in &edge.options {
                option_budget.string(key)?;
                option_budget.value(value, 1)?;
            }
        }
        let mut destinations = BTreeSet::new();
        for input in &self.declared_inputs {
            require(
                token(&input.role),
                "declared_inputs.role",
                "expected a role",
            )?;
            require(
                path(&input.destination) && destinations.insert(&input.destination),
                "declared_inputs.destination",
                "expected distinct relative logical destinations",
            )?;
            digest(&input.manifest_sha256, "declared_inputs.manifest_sha256")?;
        }
        Ok(())
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        canonical_bytes(self, MAX_BUILD_BYTES)
    }

    /// Parse the canonical bytes a resolver recorded. Requiring byte equality also refuses
    /// alternate encodings and duplicate map keys that a JSON decoder might otherwise collapse.
    pub fn from_canonical(bytes: &[u8]) -> Result<Self> {
        decode_canonical(bytes, MAX_BUILD_BYTES, Self::canonical_bytes)
    }

    pub fn key(&self) -> Result<String> {
        Ok(sha256_hex(&self.canonical_bytes()?))
    }

    /// The effective lookup identity is separate from entitlement and the portable build key.
    pub fn scoped(&self, scope: Scope) -> Result<ScopedBuildKey> {
        if let Scope::Owner { owner_id } = scope {
            require(!owner_id.is_nil(), "scope", "an owner identity is required")?;
        }
        Ok(ScopedBuildKey {
            scope,
            build_key: self.key()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "visibility", rename_all = "snake_case", deny_unknown_fields)]
pub enum Scope {
    Public,
    Owner { owner_id: Uuid },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct ScopedBuildKey {
    scope: Scope,
    build_key: String,
}

impl ScopedBuildKey {
    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn key(&self) -> &str {
        &self.build_key
    }
}
