//! Immutable package output descriptors. Nothing here establishes that bytes were checked.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use super::module::{ALL_PARTS, ImportOrigin, ModuleRecord, PartKind};
use super::{
    BuildInputs, IdentityError, MAX_BUILD_BYTES, PACKAGE_VERSION_SCHEMA, Result, canonical_bytes,
    decode_canonical, digest, lowercase_hex, module_name, path, require, token,
};
use crate::sha256_hex;

const MAX_FILES: usize = 500_000;
const MAX_MODULE_IMPORTS: usize = 16_384;
const MAX_FILE_BYTES: u64 = 1 << 30;
// Hold the initial in-memory descriptor path until the paged manifest route is qualified.
// Limit metadata before allocating canonical JSON, in addition to row and field bounds.
const MAX_MANIFEST_BYTES: usize = 128 << 20;

/// The immutable result descriptor. The direct dependency manifests are exactly the pins in
/// `build.dependency_edges`. The layout and file records name bytes only. There is deliberately
/// no verdict, owner, timestamp, check status or admission field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageVersion {
    pub schema: String,
    pub build: BuildInputs,
    pub build_key: String,
    pub mount_layout: Layout,
    /// Regular output records, strictly sorted by portable path. Directory and dependency link
    /// entries of a concrete mounted view are a later, separately checked delivery record.
    pub files: Vec<Artifact>,
    /// Strictly sorted by module name.
    pub modules: Vec<ModuleRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    pub version: String,
    pub module_roots: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactRole {
    Module,
    Lake,
    Source,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub path: String,
    pub mode: u32,
    pub sha256: String,
    pub size: u64,
    /// The 64-bit Lake hash represented as sixteen lowercase hex digits, when applicable.
    /// The delivery adapter is responsible for writing the qualified Lake representation.
    #[serde(deserialize_with = "required_optional")]
    pub lake_hash: Option<String>,
    pub role: ArtifactRole,
}

fn required_optional<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)
}

fn file_role(path: &str, role: ArtifactRole) -> bool {
    let module = ALL_PARTS.iter().any(|kind| path.ends_with(kind.suffix()));
    let lake = [".ilean", ".c", ".trace"]
        .iter()
        .any(|suffix| path.ends_with(suffix));
    match role {
        ArtifactRole::Module => module,
        ArtifactRole::Lake => lake,
        ArtifactRole::Source => !module && !lake,
    }
}

fn contains_path(root: &str, value: &str) -> bool {
    value == root
        || value
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn supported_file_path(value: &str) -> bool {
    path(value)
        && !value
            .split('/')
            .any(|part| [".git", "node_modules"].contains(&part))
        && !contains_path(".lake/config", value)
        && !contains_path(".lake/packages", value)
        && ![
            ".hash",
            ".setup.json",
            ".ltar",
            ".so",
            ".dylib",
            ".dll",
            ".a",
            ".o",
            ".exe",
        ]
        .iter()
        .any(|suffix| value.ends_with(suffix))
}

impl Artifact {
    fn validate(&self) -> Result<()> {
        require(
            supported_file_path(&self.path) && file_role(&self.path, self.role),
            "files.path",
            "unsupported path or role for the pure Lean profile",
        )?;
        require(
            self.mode == 0o644,
            "files.mode",
            "expected regular non-executable file mode",
        )?;
        digest(&self.sha256, "files.sha256")?;
        require(
            self.size <= MAX_FILE_BYTES && (self.role != ArtifactRole::Module || self.size > 0),
            "files.size",
            "file size outside the supported range",
        )?;
        require(
            match &self.lake_hash {
                Some(hash) => lowercase_hex(hash, 16),
                None => self.role == ArtifactRole::Source,
            },
            "files.lake_hash",
            "missing or invalid 64-bit Lake hash",
        )
    }
}

fn add_metadata(budget: &mut usize, size: usize) -> Result<()> {
    // Bound the worst case for UTF-8 text escaping and JSON framing before serializing.
    *budget = budget.saturating_add(size.saturating_mul(6).saturating_add(256));
    require(
        *budget <= MAX_MANIFEST_BYTES,
        "manifest",
        "metadata exceeds the initial profile limit",
    )
}

impl PackageVersion {
    pub fn validate(&self) -> Result<()> {
        require(
            self.schema == PACKAGE_VERSION_SCHEMA,
            "schema",
            "unsupported package manifest",
        )?;
        require(
            self.build.key()? == self.build_key,
            "build_key",
            "build key differs from its inputs",
        )?;
        require(
            token(&self.mount_layout.version),
            "mount_layout.version",
            "expected a layout version",
        )?;
        require(
            !self.mount_layout.module_roots.is_empty()
                && self.mount_layout.module_roots.len() <= MAX_FILES
                && self
                    .mount_layout
                    .module_roots
                    .iter()
                    .all(|root| module_name(root) && !root.contains('.'))
                && self
                    .mount_layout
                    .module_roots
                    .windows(2)
                    .all(|p| p[0] < p[1]),
            "mount_layout.module_roots",
            "expected distinct sorted module roots",
        )?;
        require(
            !self.files.is_empty() && self.files.len() <= MAX_FILES,
            "files",
            "empty or oversized file listing",
        )?;
        require(
            self.files.windows(2).all(|p| p[0].path < p[1].path),
            "files",
            "file paths must be strictly sorted and distinct",
        )?;
        require(
            !self.modules.is_empty()
                && self.modules.len() <= self.files.len()
                && self
                    .modules
                    .windows(2)
                    .all(|p| p[0].identity.module < p[1].identity.module),
            "modules",
            "expected distinct sorted module records",
        )?;

        let mut budget = MAX_BUILD_BYTES;
        for root in &self.mount_layout.module_roots {
            add_metadata(&mut budget, root.len())?;
        }
        for file in &self.files {
            file.validate()?;
            add_metadata(&mut budget, file.path.len() + 96)?;
            for (index, _) in file.path.match_indices('/') {
                let prefix = &file.path[..index];
                require(
                    self.files
                        .binary_search_by(|f| f.path.as_str().cmp(prefix))
                        .is_err(),
                    "files.path",
                    "a listed file cannot be another file's directory",
                )?;
            }
        }

        let mut used_parts = BTreeSet::new();
        for module in &self.modules {
            require(
                module.identity.key()? == module.key
                    && module.identity.toolchain_manifest_sha256
                        == self.build.toolchain_manifest_sha256,
                "modules.key",
                "inconsistent module key or toolchain",
            )?;
            let name = &module.identity.module;
            let root = name.split('.').next().unwrap_or_default();
            require(
                self.mount_layout
                    .module_roots
                    .binary_search_by(|r| r.as_str().cmp(root))
                    .is_ok(),
                "modules.name",
                "module is outside the declared roots",
            )?;
            add_metadata(&mut budget, name.len() + 320)?;
            let kinds = || module.parts.iter().map(|p| p.kind);
            require(
                kinds().eq([PartKind::Olean]) || kinds().eq(ALL_PARTS),
                "modules.parts",
                "expected one ordinary part or all five module-system parts in order",
            )?;
            for part in &module.parts {
                digest(&part.sha256, "modules.parts.sha256")?;
                let suffix = format!("{}{}", name.replace('.', "/"), part.kind.suffix());
                require(
                    (part.path == suffix || part.path.ends_with(&format!("/{suffix}")))
                        && used_parts.insert(part.path.as_str()),
                    "modules.parts.path",
                    "inconsistent or repeated part path",
                )?;
                let artifact = self
                    .files
                    .binary_search_by(|f| f.path.cmp(&part.path))
                    .ok()
                    .map(|i| &self.files[i]);
                require(
                    artifact
                        .is_some_and(|f| f.role == ArtifactRole::Module && f.sha256 == part.sha256),
                    "modules.parts.sha256",
                    "part does not match its file record",
                )?;
                add_metadata(&mut budget, part.path.len() + 80)?;
            }
            require(
                module.imports.len() <= MAX_MODULE_IMPORTS,
                "modules.imports",
                "too many imports",
            )?;
            for import in &module.imports {
                require(
                    module_name(&import.module) && token(&import.mode),
                    "modules.imports",
                    "expected a resolved module and import mode",
                )?;
                let external = match &import.origin {
                    ImportOrigin::Package { manifest_sha256 } => {
                        digest(manifest_sha256, "modules.imports.manifest_sha256")?;
                        true
                    }
                    ImportOrigin::Toolchain => true,
                    ImportOrigin::Local => false,
                };
                require(
                    !import.parts.is_empty()
                        && import.parts.len() <= ALL_PARTS.len()
                        && import.parts.windows(2).all(|p| p[0].kind < p[1].kind),
                    "modules.imports.parts",
                    "expected distinct ordered selected parts",
                )?;
                let local = if external {
                    None
                } else {
                    require(
                        import.module != *name,
                        "modules.imports",
                        "a module cannot import itself",
                    )?;
                    let index = self
                        .modules
                        .binary_search_by(|m| m.identity.module.cmp(&import.module))
                        .map_err(|_| IdentityError::Invalid {
                            field: "modules.imports",
                            reason: "local module is absent",
                        })?;
                    Some(&self.modules[index])
                };
                for part in &import.parts {
                    digest(&part.sha256, "modules.imports.parts.sha256")?;
                    if let Some(local) = local {
                        require(
                            local
                                .parts
                                .iter()
                                .any(|p| p.kind == part.kind && p.sha256 == part.sha256),
                            "modules.imports.parts",
                            "local imported part differs from its file identity",
                        )?;
                    }
                }
                add_metadata(
                    &mut budget,
                    import.module.len() + import.mode.len() + 128 + import.parts.len() * 80,
                )?;
            }
        }
        require(
            self.files
                .iter()
                .all(|f| f.role != ArtifactRole::Module || used_parts.contains(f.path.as_str())),
            "modules.parts",
            "unassigned compiled module file",
        )?;
        self.check_local_import_order()
    }

    // Check local graph topology without recursive stack growth. External package/toolchain
    // identities and cycles across packages require the resolved closure and are outside this type.
    fn check_local_import_order(&self) -> Result<()> {
        let mut state = vec![0u8; self.modules.len()];
        let mut pending = Vec::new();
        for start in 0..self.modules.len() {
            if state[start] != 0 {
                continue;
            }
            state[start] = 1;
            pending.push((start, 0));
            while let Some((index, next)) = pending.last_mut() {
                let imports = &self.modules[*index].imports;
                if *next == imports.len() {
                    state[*index] = 2;
                    pending.pop();
                    continue;
                }
                let import = &imports[*next];
                *next += 1;
                if import.origin != ImportOrigin::Local {
                    continue;
                }
                let target = self
                    .modules
                    .binary_search_by(|m| m.identity.module.cmp(&import.module))
                    .map_err(|_| IdentityError::Invalid {
                        field: "modules.imports",
                        reason: "local module is absent",
                    })?;
                require(
                    state[target] != 1,
                    "modules.imports",
                    "local module graph has a cycle",
                )?;
                if state[target] == 0 {
                    state[target] = 1;
                    pending.push((target, 0));
                }
            }
        }
        Ok(())
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        canonical_bytes(self, MAX_MANIFEST_BYTES)
    }

    /// Parse the exact canonical manifest, before any caller treats its digest as an identity.
    pub fn from_canonical(bytes: &[u8]) -> Result<Self> {
        decode_canonical(bytes, MAX_MANIFEST_BYTES, Self::canonical_bytes)
    }

    pub fn digest(&self) -> Result<String> {
        Ok(sha256_hex(&self.canonical_bytes()?))
    }
}
