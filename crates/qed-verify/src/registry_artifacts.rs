//! Bytes named by a package capture, for the trusted immutable artifact writer.
//!
//! A capture is not source entitlement or package admission. Each item is read
//! independently from its frozen root or canonical in-memory descriptor; no
//! caller-provided object path is read. The worker chooses a qualified provider.

use crate::pipeline::RegistryPackageCapture;
use anyhow::{Context as _, ensure};
use qed_core::package::artifacts::ArtifactDigest;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Debug)]
enum Content {
    Bytes(Vec<u8>),
    Frozen { root: PathBuf, path: PathBuf },
}

#[derive(Debug)]
pub struct RegistryArtifact {
    digest: ArtifactDigest,
    content: Content,
}

impl RegistryArtifact {
    pub fn digest(&self) -> &ArtifactDigest {
        &self.digest
    }

    /// Read the single exact bounded artifact. The storage port independently
    /// verifies the upload stream and then reads its immutable version back.
    pub fn read(self, max_bytes: u64) -> anyhow::Result<Vec<u8>> {
        ensure!(
            self.digest.bytes() <= max_bytes,
            "registry artifact exceeds the selected storage transport limit"
        );
        let raw = match self.content {
            Content::Bytes(raw) => raw,
            Content::Frozen { root, path } => {
                crate::lake_capture::read_frozen_report(&path, &root, self.digest.bytes())?
            }
        };
        ensure!(
            raw.len() as u64 == self.digest.bytes()
                && qed_core::sha256_hex(&raw) == self.digest.sha256(),
            "registry artifact differs from the captured identity"
        );
        Ok(raw)
    }
}

/// The complete byte roster, deduplicated by independently measured SHA-256
/// within the one authorized scope. Shared bytes with conflicting lengths fail.
/// All logical references remain in the immutable package/coverage descriptors.
#[derive(Default)]
struct Roster(BTreeMap<String, RegistryArtifact>);

impl Roster {
    fn add(&mut self, digest: ArtifactDigest, content: Content) -> anyhow::Result<()> {
        if let Some(existing) = self.0.get(digest.sha256()) {
            ensure!(
                existing.digest == digest,
                "one registry content identity has different lengths"
            );
        } else {
            self.0
                .insert(digest.sha256().into(), RegistryArtifact { digest, content });
        }
        Ok(())
    }
    fn bytes(&mut self, bytes: Vec<u8>, expected: &str) -> anyhow::Result<()> {
        ensure!(
            qed_core::sha256_hex(&bytes) == expected,
            "canonical registry artifact identity differs"
        );
        self.add(
            ArtifactDigest::new(expected.into(), bytes.len() as u64)?,
            Content::Bytes(bytes),
        )
    }
    fn file(&mut self, root: &Path, path: PathBuf, sha256: &str, bytes: u64) -> anyhow::Result<()> {
        ensure!(
            path.starts_with(root),
            "captured artifact path differs from its frozen root"
        );
        self.add(
            ArtifactDigest::new(sha256.into(), bytes)?,
            Content::Frozen {
                root: root.to_path_buf(),
                path,
            },
        )
    }
}

impl RegistryPackageCapture {
    pub fn read_mapping(&self, work: &Path) -> anyhow::Result<Vec<u8>> {
        let mapping = &self.assembled.capture.mapping;
        let root = work.join("lake-cache");
        let raw = crate::lake_capture::read_frozen_report(
            &root.join("mappings.jsonl"),
            &root,
            mapping.bytes(),
        )?;
        ensure!(
            raw.len() as u64 == mapping.bytes() && qed_core::sha256_hex(&raw) == mapping.sha256(),
            "captured Lake map changed"
        );
        Ok(raw)
    }
    pub fn read_coverage(&self, work: &Path) -> anyhow::Result<Vec<u8>> {
        let root = work.join("registry-capture/evidence");
        let raw = crate::lake_capture::read_frozen_report(
            &work.join(&self.coverage.path),
            &root,
            self.coverage.bytes,
        )?;
        ensure!(
            raw.len() as u64 == self.coverage.bytes
                && qed_core::sha256_hex(&raw) == self.coverage.sha256,
            "captured coverage bytes changed"
        );
        Ok(raw)
    }

    /// Enumerate every exact input, output, transport and measured check artifact
    /// named by this capture. The caller must still authorize its scope, check
    /// the signed attestation and select the qualified immutable storage port.
    pub fn artifacts(&self, work: &Path) -> anyhow::Result<Vec<RegistryArtifact>> {
        crate::package_build::directory(work)?;
        let manifest = &self.assembled.manifest;
        let transport = &self.assembled.capture.transport;
        let mapping = &self.assembled.capture.mapping;
        let mut r = Roster::default();
        r.bytes(manifest.canonical_bytes()?, &self.assembled.manifest_sha256)?;
        r.bytes(
            transport.canonical_bytes(&self.assembled.manifest_sha256, mapping)?,
            &self.transport_sha256,
        )?;
        r.bytes(
            self.source_tree.canonical_bytes()?,
            &manifest.build.source_tree_sha256,
        )?;
        r.bytes(
            self.toolchain_manifest.canonical_bytes()?,
            &manifest.build.toolchain_manifest_sha256,
        )?;
        r.bytes(
            self.build_profile.canonical_bytes()?,
            &manifest.build.build_profile_sha256,
        )?;
        let project = work.join("source");
        for file in &manifest.files {
            r.file(&project, project.join(&file.path), &file.sha256, file.size)?;
        }
        for module in &manifest.modules {
            let bytes = self
                .assembled
                .normalized_views
                .get(&module.identity.module)
                .context("captured module view missing")?;
            r.bytes(bytes.clone(), &module.identity.closure_sha256)?;
        }
        let cache = work.join("lake-cache");
        r.file(
            &cache,
            cache.join("mappings.jsonl"),
            mapping.sha256(),
            mapping.bytes(),
        )?;
        for archive in &transport.archives {
            r.file(
                &cache,
                cache.join(format!("artifacts/{}.ltar", archive.lake_hash)),
                &archive.sha256,
                archive.bytes,
            )?;
        }
        let evidence = work.join("registry-capture/evidence");
        for file in std::iter::once(&self.coverage).chain(&self.view_files) {
            r.file(&evidence, work.join(&file.path), &file.sha256, file.bytes)?;
        }
        let root = work.join("root");
        r.file(
            &root,
            work.join(&self.synthetic_root.path),
            &self.synthetic_root.sha256,
            self.synthetic_root.bytes,
        )?;
        Ok(r.0.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roster_deduplicates_exact_bytes_and_checks_frozen_readback() {
        let mut r = Roster::default();
        let bytes = b"immutable artifact".to_vec();
        let sha = qed_core::sha256_hex(&bytes);
        r.bytes(bytes.clone(), &sha).unwrap();
        r.bytes(bytes.clone(), &sha).unwrap();
        assert_eq!(r.0.len(), 1);
        assert!(r.bytes(b"wrong bytes".to_vec(), &sha).is_err());
        assert_eq!(r.0.pop_first().unwrap().1.read(1024).unwrap(), bytes);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("file");
        std::fs::write(&path, &bytes).unwrap();
        r.file(&root, path.clone(), &sha, bytes.len() as u64)
            .unwrap();
        assert_eq!(r.0.pop_first().unwrap().1.read(1024).unwrap(), bytes);
        r.file(&root, path.clone(), &sha, bytes.len() as u64)
            .unwrap();
        std::fs::write(&path, b"changed").unwrap();
        assert!(r.0.pop_first().unwrap().1.read(1024).is_err());
    }
}
