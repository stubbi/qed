//! Frozen-run import hash reuse. No ordinary or legacy binder calls this adapter.
use std::{
    collections::BTreeMap,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use qed_core::package::{PartKind, ToolchainManifest};

use super::{
    BoundObservation, FileIdentity, Mode, Observation, Observer, Region, Root, RootRole,
    bind_using, hash_exact,
};

// The per-view bounds still apply on hits. These additional limits bound the
// aggregate retained cache across all views of one frozen producer run.
const MAX_FROZEN_FILES: usize = 32_768;
const MAX_FROZEN_PATH_BYTES: usize = 16 << 20;
const MAX_FROZEN_RUN_BYTES: u64 = 2 << 30;

/// Read-work counters for a frozen run. Toolchain inventory lookups read no
/// compiled file bytes; run-local first observations hash the actual bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrozenImportHashStats {
    pub toolchain_files: usize,
    pub run_files_hashed: usize,
    pub run_bytes_hashed: u64,
    pub cache_hits: u64,
}

struct CachedHash {
    identity: FileIdentity,
    role: RootRole,
    sha256: String,
}

struct FrozenResolver<'a> {
    toolchain_root: PathBuf,
    manifest: &'a ToolchainManifest,
    files: BTreeMap<PathBuf, CachedHash>,
    path_bytes: usize,
    stats: FrozenImportHashStats,
}

fn frozen_root_identity(root: &Path) -> anyhow::Result<FileIdentity> {
    let m = root.symlink_metadata()?;
    ensure!(
        root.is_absolute() && root != Path::new("/") && m.is_dir() && root.canonicalize()? == root,
        "frozen import root is not an exact canonical directory"
    );
    Ok(FileIdentity::from(&m))
}

fn frozen_file_unchanged(path: &Path, expected: FileIdentity) -> anyhow::Result<()> {
    let current = path.symlink_metadata()?;
    ensure!(
        current.is_file()
            && FileIdentity::from(&current) == expected
            && path.canonicalize()? == path,
        "observed frozen file changed identity"
    );
    Ok(())
}

impl FrozenResolver<'_> {
    fn toolchain_digest(&self, region: &Region) -> anyhow::Result<String> {
        let (kind, suffix) = match region.part.as_str() {
            "olean" => (PartKind::Olean, ".olean"),
            "olean.server" => (PartKind::OleanServer, ".olean.server"),
            "olean.private" => (PartKind::OleanPrivate, ".olean.private"),
            "ir.sig" => (PartKind::IrSig, ".ir.sig"),
            "ir" => (PartKind::Ir, ".ir"),
            _ => anyhow::bail!("unknown frozen toolchain import part"),
        };
        let stem = region
            .path
            .strip_suffix(suffix)
            .context("frozen toolchain part path differs")?;
        let module = stem.replace('/', ".");
        ensure!(
            region.path == format!("{}{suffix}", module.replace('.', "/")),
            "frozen toolchain part has a noncanonical module path"
        );
        let roster = self.manifest.modules();
        let index = roster
            .binary_search_by(|m| m.module.cmp(&module))
            .map_err(|_| {
                anyhow::anyhow!("observed module absent from the selected toolchain inventory")
            })?;
        let part = roster[index]
            .parts
            .iter()
            .find(|p| p.kind == kind)
            .context("observed part absent from the selected toolchain inventory")?;
        Ok(part.sha256.clone())
    }

    fn resolve(
        &mut self,
        root: &Root,
        region: &Region,
        path: &Path,
        metadata: &std::fs::Metadata,
    ) -> anyhow::Result<String> {
        let identity = FileIdentity::from(metadata);
        if let Some(previous) = self.files.get(path) {
            ensure!(
                previous.identity == identity && previous.role == root.role,
                "observed frozen file changed since its first view"
            );
            frozen_file_unchanged(path, identity)?;
            self.stats.cache_hits = self.stats.cache_hits.saturating_add(1);
            return Ok(previous.sha256.clone());
        }
        let next_paths = self.path_bytes.saturating_add(path.as_os_str().len());
        ensure!(
            self.files.len() < MAX_FROZEN_FILES && next_paths <= MAX_FROZEN_PATH_BYTES,
            "frozen import cache exceeds its retained file or path bound"
        );
        let sha256 = if root.role == RootRole::Toolchain {
            ensure!(
                root.path == self.toolchain_root && metadata.nlink() == 1,
                "observed toolchain part is not in the qualified frozen root"
            );
            let sha256 = self.toolchain_digest(region)?;
            self.stats.toolchain_files += 1;
            sha256
        } else {
            let bytes = self
                .stats
                .run_bytes_hashed
                .checked_add(region.bytes)
                .context("frozen run byte count overflow")?;
            ensure!(
                bytes <= MAX_FROZEN_RUN_BYTES,
                "frozen import cache exceeds its unique run byte bound"
            );
            let sha256 = hash_exact(path, metadata, region.bytes)?;
            self.stats.run_files_hashed += 1;
            self.stats.run_bytes_hashed = bytes;
            sha256
        };
        frozen_file_unchanged(path, identity)?;
        self.files.insert(
            path.to_path_buf(),
            CachedHash {
                identity,
                role: root.role,
                sha256: sha256.clone(),
            },
        );
        self.path_bytes = next_paths;
        Ok(sha256)
    }
}

/// One globally frozen run's exact import hash resolver. The trusted caller
/// must first bind the selected toolchain manifest to the actual immutable
/// image and frozen installed release, and stop all producer writers including
/// any hardlink aliases. A file's stat is not proof of its bytes. The
/// toolchain manifest supplies hashes only under this independent qualification;
/// this constructor does not establish it. Never share this cache across runs.
/// No ordinary or legacy binder uses it.
pub struct FrozenImportHashes<'a> {
    roots: Vec<Root>,
    root_identities: Vec<FileIdentity>,
    resolver: FrozenResolver<'a>,
    failed: bool,
    package_dependencies: Option<usize>,
}

impl<'a> FrozenImportHashes<'a> {
    pub fn new(
        toolchain: &Path,
        manifest: &'a ToolchainManifest,
        expected_manifest_sha256: &str,
        roots: &[Root],
    ) -> anyhow::Result<Self> {
        Self::with_profile(toolchain, manifest, expected_manifest_sha256, roots, None)
    }

    /// The package-only profile fixes root order and admits multiple distinct dependency
    /// slots. It does not alter the private challenge/trial or leaf qualification.
    pub fn new_package(
        toolchain: &Path,
        manifest: &'a ToolchainManifest,
        expected_manifest_sha256: &str,
        roots: &[Root],
        dependencies: usize,
    ) -> anyhow::Result<Self> {
        let mode = if roots.last().is_some_and(|r| r.role == RootRole::Synthetic) {
            Mode::Fresh
        } else {
            Mode::Module
        };
        ensure!(
            roots.len() == super::package_root_count(dependencies, mode)
                && roots
                    .iter()
                    .enumerate()
                    .all(|(i, r)| super::package_root_role(i, dependencies, mode) == Some(r.role)),
            "frozen ordinary dependency package root slots differ"
        );
        Self::with_profile(
            toolchain,
            manifest,
            expected_manifest_sha256,
            roots,
            Some(dependencies),
        )
    }

    fn with_profile(
        toolchain: &Path,
        manifest: &'a ToolchainManifest,
        expected_manifest_sha256: &str,
        roots: &[Root],
        package_dependencies: Option<usize>,
    ) -> anyhow::Result<Self> {
        ensure!(
            manifest.release() == "leanprover/lean4:v4.33.1"
                && manifest.digest()? == expected_manifest_sha256,
            "frozen import cache has a different selected toolchain manifest"
        );
        frozen_root_identity(toolchain)?;
        let toolchain_root = toolchain.join("lib/lean");
        ensure!(
            !roots.is_empty() && roots.len() <= 8,
            "invalid frozen import root roster"
        );
        let mut root_identities = Vec::with_capacity(roots.len());
        let mut toolchains = 0;
        for (i, root) in roots.iter().enumerate() {
            ensure!(
                roots[..i].iter().all(|r| (r.role != root.role
                    || (package_dependencies.is_some() && root.role == RootRole::Dependency))
                    && !r.path.starts_with(&root.path)
                    && !root.path.starts_with(&r.path)),
                "frozen import roots overlap or have repeated roles"
            );
            if root.role == RootRole::Toolchain {
                ensure!(
                    root.path == toolchain_root,
                    "frozen toolchain import root differs from selected release"
                );
                toolchains += 1;
            }
            root_identities.push(frozen_root_identity(&root.path)?);
        }
        ensure!(
            toolchains == 1,
            "frozen import roots must contain the selected toolchain"
        );
        Ok(Self {
            roots: roots.to_vec(),
            root_identities,
            resolver: FrozenResolver {
                toolchain_root,
                manifest,
                files: BTreeMap::new(),
                path_bytes: 0,
                stats: FrozenImportHashStats::default(),
            },
            failed: false,
            package_dependencies,
        })
    }

    fn check_roots(&self) -> anyhow::Result<()> {
        for (root, expected) in self.roots.iter().zip(&self.root_identities) {
            ensure!(
                frozen_root_identity(&root.path)? == *expected,
                "frozen import root changed identity"
            );
        }
        Ok(())
    }

    /// Bind the same complete observation as the ordinary binder. All report,
    /// root, region, count and per-view byte validations still run on a hit.
    /// First-seen non-toolchain files are hashed; later views reuse only their
    /// exact unchanged path and filesystem identity. Any error consumes the
    /// cache, rather than allowing a stale or partially populated run to retry.
    pub fn bind(
        &mut self,
        report: Observation,
        mode: Mode,
        target: &str,
        observer: Observer,
    ) -> anyhow::Result<BoundObservation> {
        ensure!(!self.failed, "frozen import cache has already failed");
        let result = (|| {
            self.check_roots()?;
            let resolver = &mut self.resolver;
            let bound = bind_using(
                report,
                &self.roots,
                mode,
                target,
                observer,
                self.package_dependencies,
                |root, region, path, metadata| resolver.resolve(root, region, path, metadata),
            )?;
            self.check_roots()?;
            Ok(bound)
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    pub fn stats(&self) -> FrozenImportHashStats {
        self.resolver.stats
    }
}
