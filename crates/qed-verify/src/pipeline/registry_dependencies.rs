//! Resolve the flattened Git lock against independently admitted public packages.
//! The lock names source revisions; it grants neither permission nor a verdict.

use anyhow::{Context as _, ensure};
use async_trait::async_trait;
use qed_core::package::{
    LakeGitPin, LakeSourcePins, LakeTransport, MAX_REGISTRY_DEPENDENCIES, PackageVersion,
    SelectedDependencyLineage, SourceTree, artifacts::ArtifactDigest, validate_registry_lineage,
};
use std::{collections::BTreeMap, io::Write, path::Path, time::Duration};

use super::registry_project::RegistryProducerProfile;
use crate::registry_delivery::{ArtifactSource, FrozenArtifactDirectory};

const MAX_PACKAGE_OBJECTS: usize = 1024;
const MAX_PACKAGE_BYTES: u64 = 128 << 20;
const MAX_CLOSURE_OBJECTS: usize = 2048;
const MAX_CLOSURE_BYTES: u64 = 256 << 20;
pub(super) const RESOLUTION_TIMEOUT: Duration = Duration::from_secs(120);

// Reexport the shared typed contract for downstream resolver adapters.
pub use qed_core::package::RegistryDependencyEvidence;

pub struct RegistryDependencySelection {
    pub evidence: RegistryDependencyEvidence,
    pub manifest: PackageVersion,
    pub source_pins: LakeSourcePins,
    pub dependencies: Vec<RegistryDependencyEvidence>,
    pub source_tree: SourceTree,
    pub transport: LakeTransport,
    pub raw_mapping: Vec<u8>,
    /// Frozen, run-private SHA-addressed files; the stager independently checks every byte.
    pub artifacts: tempfile::TempDir,
}

/// Bound the aggregate spool before any package payload is fetched. Count logical objects,
/// even if some have identical bytes. This also bounds the work of independently staging
/// repeated objects. The delivery adapter separately bounds the expanded run tree.
#[derive(Clone, Copy)]
pub struct RegistryDependencyBudget {
    remaining_objects: usize,
    remaining_bytes: u64,
}
impl Default for RegistryDependencyBudget {
    fn default() -> Self {
        Self {
            remaining_objects: MAX_CLOSURE_OBJECTS,
            remaining_bytes: MAX_CLOSURE_BYTES,
        }
    }
}
impl RegistryDependencyBudget {
    pub fn reserve(
        self,
        manifest: &PackageVersion,
        transport: &LakeTransport,
    ) -> anyhow::Result<Self> {
        let objects = manifest
            .files
            .len()
            .checked_add(transport.archives.len())
            .context("dependency object count overflow")?;
        let bytes = manifest
            .files
            .iter()
            .map(|f| f.size)
            .chain(transport.archives.iter().map(|a| a.bytes))
            .try_fold(0u64, u64::checked_add)
            .context("dependency byte count overflow")?;
        ensure!(
            objects <= MAX_PACKAGE_OBJECTS
                && objects <= self.remaining_objects
                && bytes <= MAX_PACKAGE_BYTES
                && bytes <= self.remaining_bytes,
            "registry dependency closure exceeds the qualified spool budget"
        );
        Ok(Self {
            remaining_objects: self.remaining_objects - objects,
            remaining_bytes: self.remaining_bytes - bytes,
        })
    }
}

#[async_trait]
pub trait RegistryDependencyResolver: Send + Sync {
    /// Independently authorize an exact pin, check its signed evidence and freeze its bytes.
    /// Check the remaining budget against its descriptors before downloading payload objects.
    async fn resolve_one(
        &self,
        pin: &LakeGitPin,
        profile: RegistryProducerProfile<'_>,
        work: &Path,
        budget: RegistryDependencyBudget,
    ) -> anyhow::Result<RegistryDependencySelection>;

    /// Once the entire closure is staged, recheck the ambiguity and current public
    /// eligibility of every independently authorized selection.
    async fn confirm_one(
        &self,
        pin: &LakeGitPin,
        profile: RegistryProducerProfile<'_>,
        evidence: &RegistryDependencyEvidence,
    ) -> anyhow::Result<()>;
}

pub(super) async fn resolve_lock(
    pins: &LakeSourcePins,
    profile: RegistryProducerProfile<'_>,
    work: &Path,
    resolver: &dyn RegistryDependencyResolver,
    deadline: tokio::time::Instant,
) -> anyhow::Result<Vec<RegistryDependencySelection>> {
    ensure!(
        pins.pins().len() <= MAX_REGISTRY_DEPENDENCIES,
        "registry dependency closure exceeds the qualified package count"
    );
    tokio::time::timeout_at(deadline, async {
        let mut budget = RegistryDependencyBudget::default();
        let mut selected = Vec::with_capacity(pins.pins().len());
        let toolchain_digest = profile.toolchain.digest()?;
        let build_digest = profile.build.digest()?;
        // One in-flight package per run. No fan-out in response to a submitted lockfile.
        for pin in pins.pins() {
            let d = resolver.resolve_one(pin, profile, work, budget).await?;
            budget = budget.reserve(&d.manifest, &d.transport)?;
            let build = &d.manifest.build;
            ensure!(
                d.manifest.digest()? == d.evidence.manifest_sha256
                    && build.package == pin.name
                    && build.repository == pin.repository
                    && build.commit == pin.commit
                    && build.subdirectory == pin.subdirectory
                    && build.toolchain_manifest_sha256 == toolchain_digest
                    && build.build_profile_sha256 == build_digest,
                "resolved dependency differs from exact source lock and build profile"
            );
            selected.push(d);
        }
        let lineage = selected
            .iter()
            .map(|d| SelectedDependencyLineage {
                manifest: &d.manifest,
                evidence: &d.evidence,
                source_pins: &d.source_pins,
                dependencies: &d.dependencies,
            })
            .collect::<Vec<_>>();
        validate_registry_lineage(pins, &lineage)?;
        Ok(selected)
    })
    .await?
}

pub(super) async fn confirm_lock(
    pins: &LakeSourcePins,
    profile: RegistryProducerProfile<'_>,
    resolver: &dyn RegistryDependencyResolver,
    evidence: &[RegistryDependencyEvidence],
    deadline: tokio::time::Instant,
) -> anyhow::Result<()> {
    ensure!(
        pins.pins().len() == evidence.len(),
        "registry closure evidence count differs"
    );
    if evidence.is_empty() {
        return Ok(());
    }
    // Keep the deadline from the initial selection. Staging must finish before the
    // independent final eligibility checks can complete and enable the registry run.
    ensure!(
        tokio::time::Instant::now() < deadline,
        "registry closure resolution deadline elapsed"
    );
    tokio::time::timeout_at(deadline, async {
        for (pin, evidence) in pins.pins().iter().zip(evidence) {
            resolver.confirm_one(pin, profile, evidence).await?;
        }
        Ok(())
    })
    .await?
}

/// Exact digest-indexed view across separately frozen spools. Each digest was
/// authorized and checked by the resolver for each selecting package. A shared
/// digest names the same bytes, never a shared writable file. The stager verifies
/// lengths and SHA-256 again for every copy.
pub(super) struct FrozenClosureArtifacts {
    sources: Vec<FrozenArtifactDirectory>,
    objects: BTreeMap<String, (u64, usize)>,
}
impl FrozenClosureArtifacts {
    pub fn new(selected: &[RegistryDependencySelection]) -> anyhow::Result<Self> {
        let mut sources = Vec::with_capacity(selected.len());
        let mut objects = BTreeMap::new();
        for (i, d) in selected.iter().enumerate() {
            sources.push(FrozenArtifactDirectory::new(d.artifacts.path())?);
            for (sha256, bytes) in d
                .manifest
                .files
                .iter()
                .map(|f| (&f.sha256, f.size))
                .chain(d.transport.archives.iter().map(|a| (&a.sha256, a.bytes)))
            {
                let (size, _) = objects.entry(sha256.clone()).or_insert((bytes, i));
                ensure!(
                    *size == bytes,
                    "same dependency digest has inconsistent length"
                );
            }
        }
        Ok(Self { sources, objects })
    }
}
impl ArtifactSource for FrozenClosureArtifacts {
    fn prepare_run(&self, work: &Path) -> anyhow::Result<()> {
        for source in &self.sources {
            source.prepare_run(work)?;
        }
        Ok(())
    }
    fn copy_to(&self, digest: &ArtifactDigest, output: &mut dyn Write) -> anyhow::Result<()> {
        let (bytes, index) = self
            .objects
            .get(digest.sha256())
            .context("artifact not selected in this dependency closure")?;
        ensure!(
            *bytes == digest.bytes(),
            "dependency artifact length differs"
        );
        self.sources[*index].copy_to(digest, output)
    }
}
