//! Strict reader for the initial public pure-Lean Git package profile.
//!
//! Lake's lockfile is a flattened set of resolved pins, not a proof of source
//! entitlement or a complete graph of direct edges. The resolver must inspect
//! each separately fetched, immutable package and establish its actual inputs.
//! A parse failure is never an empty dependency list.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{IdentityError, MAX_NAME_BYTES, Result, lowercase_hex, require, token};
use crate::{project, sha256_hex};

const MAX_BYTES: usize = 1 << 20;
const MAX_PACKAGES: usize = 256;

/// A pin in the package's lockfile, in its original order. The repository key
/// names the source; it does not grant a fetch, build or redistribution right.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LakeGitPin {
    pub name: String,
    pub scope: String,
    pub repository: String,
    pub commit: String,
    /// Empty for the repository root.
    pub subdirectory: String,
    /// The upstream ref the author used to generate the lockfile, not a
    /// substitute for the exact resolved commit.
    pub input_revision: Option<String>,
    pub inherited: bool,
}

/// The exact raw lockfile identity and its validated pins. These are prospective
/// inputs for isolated resolution, not a QED package or dependency admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LakeSourcePins {
    sha256: String,
    bytes: u64,
    package: String,
    format: String,
    fixed_toolchain: bool,
    pins: Vec<LakeGitPin>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Lockfile {
    version: String,
    packages_dir: String,
    packages: Vec<Entry>,
    name: String,
    lake_dir: String,
    // Lake 1.2 introduced this optional field; both pinned readers default it to false.
    #[serde(default)]
    fixed_toolchain: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    url: String,
    #[serde(deserialize_with = "required_optional")]
    sub_dir: Option<String>,
    scope: String,
    rev: String,
    name: String,
    manifest_file: String,
    #[serde(deserialize_with = "required_optional")]
    input_rev: Option<String>,
    inherited: bool,
    config_file: String,
}

fn required_optional<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)
}

impl LakeSourcePins {
    /// Read the observed stock lockfile formats accepted by Lean 4.33.1 and 4.36.0. The initial
    /// profile accepts pins for plain TOML packages at exact HTTPS Git commits
    /// with the usual Lake directories. Other formats, source kinds, missing
    /// pins and build layouts are unsupported, not silently ignored.
    pub fn parse(raw: &[u8]) -> Result<Self> {
        require(
            !raw.is_empty() && raw.len() <= MAX_BYTES,
            "lake.source",
            "empty or oversized lockfile",
        )?;
        let lock: Lockfile = serde_json::from_slice(raw).map_err(|_| IdentityError::Invalid {
            field: "lake.source",
            reason: "invalid or unsupported Lake lockfile",
        })?;
        require(
            matches!(lock.version.as_str(), "1.1.0" | "1.2.0" | "1.3.0"),
            "lake.source.version",
            "unsupported Lake lockfile version",
        )?;
        require(
            lock.lake_dir == ".lake" && lock.packages_dir == ".lake/packages",
            "lake.source.directories",
            "unsupported Lake package layout",
        )?;
        require(
            token(&lock.name),
            "lake.source.name",
            "invalid package name",
        )?;
        require(
            lock.packages.len() <= MAX_PACKAGES,
            "lake.source.packages",
            "too many package pins",
        )?;

        let mut seen = BTreeSet::new();
        let mut pins = Vec::with_capacity(lock.packages.len());
        for entry in lock.packages {
            require(
                entry.kind == "git",
                "lake.source.packages.type",
                "only exact Git source pins are supported",
            )?;
            require(
                token(&entry.name) && entry.name != lock.name && seen.insert(entry.name.clone()),
                "lake.source.packages.name",
                "invalid or repeated package name",
            )?;
            require(
                entry.scope.is_empty() || token(&entry.scope),
                "lake.source.packages.scope",
                "invalid package scope",
            )?;
            require(
                entry.config_file == "lakefile.toml" && entry.manifest_file == "lake-manifest.json",
                "lake.source.packages.config",
                "unsupported package configuration or lockfile path",
            )?;
            require(
                lowercase_hex(&entry.rev, 40),
                "lake.source.packages.rev",
                "expected an exact lowercase Git commit",
            )?;
            require(
                entry.url.len() <= MAX_NAME_BYTES,
                "lake.source.packages.url",
                "repository URL is too long",
            )?;
            let repo = project::RepoId::parse(&entry.url).map_err(|_| IdentityError::Invalid {
                field: "lake.source.packages.url",
                reason: "expected an HTTPS Git repository",
            })?;
            let subdirectory = match entry.sub_dir {
                None => String::new(),
                Some(dir) => {
                    project::project_directory(&dir).map_err(|_| IdentityError::Invalid {
                        field: "lake.source.packages.subDir",
                        reason: "invalid repository subdirectory",
                    })?
                }
            };
            require(
                entry.input_rev.as_ref().is_none_or(|v| {
                    !v.is_empty() && v.len() <= MAX_NAME_BYTES && !v.chars().any(char::is_control)
                }),
                "lake.source.packages.inputRev",
                "invalid recorded upstream ref",
            )?;
            pins.push(LakeGitPin {
                name: entry.name,
                scope: entry.scope,
                repository: repo.key().to_owned(),
                commit: entry.rev,
                subdirectory,
                input_revision: entry.input_rev,
                inherited: entry.inherited,
            });
        }
        Ok(Self {
            sha256: sha256_hex(raw),
            bytes: raw.len() as u64,
            package: lock.name,
            format: lock.version,
            fixed_toolchain: lock.fixed_toolchain,
            pins,
        })
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn package(&self) -> &str {
        &self.package
    }

    pub fn format(&self) -> &str {
        &self.format
    }

    pub fn fixed_toolchain(&self) -> bool {
        self.fixed_toolchain
    }

    pub fn pins(&self) -> &[LakeGitPin] {
        &self.pins
    }

    /// The direct pins asserted by this lockfile. Actual package configuration
    /// and resolved direct edges must be checked in the isolated resolver.
    pub fn direct_pins(&self) -> impl Iterator<Item = &LakeGitPin> {
        self.pins.iter().filter(|pin| !pin.inherited)
    }
}
