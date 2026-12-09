//! Measure stock Lake transport files from a frozen, trusted-side build copy. This is held code.
//! The caller selects the project, isolated cache, mapping and complete own module list and must
//! have stopped every writer, including writers through every hardlink alias, before calling.
//! If the absence of external mutable aliases is not established, copy the inputs into a
//! trusted private tree first. A capture names bytes, not archive membership or
//! checked declarations. The later isolated archive readback and import-view checks are separate.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context as _, ensure};
use qed_core::package::{LakeArchive, LakeMapping, LakeTransport, PartKind};
use serde::Serialize;
use sha2::{Digest, Sha256};

const MAX_MODULES: usize = 8192;
const MAX_MODULE_NAME_BYTES: usize = 512;
const MAX_MAPPING_BYTES: u64 = 16 << 20;
const MAX_ARCHIVE_BYTES: u64 = 16 << 20;
const MAX_PRODUCER_FILE_BYTES: u64 = 64 << 20;
const MAX_TOTAL_BYTES: u64 = 512 << 20;

/// A regular file read from the producer's frozen copy. Paths are relative to the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MeasuredFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

/// A module part's byte identity, without any inference about which checker has read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProducerPart {
    pub kind: PartKind,
    pub file: MeasuredFile,
}

/// The producer module whose per-module archive matches one map row. `parts` contains the
/// ordinary or complete split module files; `transport_files` contains editor metadata, C and
/// the original producer trace. None of these file identities says what the archive contains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CapturedModule {
    pub module: String,
    pub lake_hash: String,
    pub producer_archive: MeasuredFile,
    pub parts: Vec<ProducerPart>,
    pub transport_files: Vec<MeasuredFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedLakeTransport {
    pub mapping: LakeMapping,
    pub transport: LakeTransport,
    /// One producer module per mapping row, in mapping order.
    pub modules: Vec<CapturedModule>,
}

/// Frozen producer measurement, made before the package output manifest exists. Only capture
/// constructs this value, which retains the exact ordered map/archives. `bind_transport` adds
/// the manifest identity after its file and module records have been assembled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasuredLakeBuild {
    mapping: LakeMapping,
    archives: Vec<LakeArchive>,
    modules: Vec<CapturedModule>,
}

impl MeasuredLakeBuild {
    pub fn modules(&self) -> &[CapturedModule] {
        &self.modules
    }

    pub fn mapping(&self) -> &LakeMapping {
        &self.mapping
    }

    pub fn bind_transport(
        self,
        package_version_sha256: &str,
    ) -> anyhow::Result<CapturedLakeTransport> {
        let transport = LakeTransport::new(package_version_sha256, &self.mapping, self.archives)?;
        Ok(CapturedLakeTransport {
            mapping: self.mapping,
            transport,
            modules: self.modules,
        })
    }

    /// Return all manifest-eligible producer files in portable path order. Archives are
    /// transport objects, not mounted manifest files.
    pub(super) fn files(&self) -> anyhow::Result<BTreeMap<&str, &MeasuredFile>> {
        let mut files = BTreeMap::new();
        for module in &self.modules {
            for file in module
                .parts
                .iter()
                .map(|p| &p.file)
                .chain(&module.transport_files)
            {
                ensure!(
                    files.insert(file.path.as_str(), file).is_none(),
                    "repeated measured producer file"
                );
            }
        }
        Ok(files)
    }

    /// Re-read every file of the same frozen producer after the independent native Lake hash
    /// measurement. The caller still establishes the absence of writers throughout both reads.
    pub(super) fn verify_files(&self, project: &Path) -> anyhow::Result<()> {
        canonical_dir(project)?;
        let mut budget = Budget::new(MAX_TOTAL_BYTES);
        for (path, measured) in self.files()? {
            ensure!(
                producer_file(project, path, &mut budget)? == *measured,
                "producer file differs from earlier frozen measurement: {path}"
            );
        }
        Ok(())
    }
}

struct Budget {
    remaining: u64,
}

impl Budget {
    fn new(bytes: u64) -> Self {
        Self { remaining: bytes }
    }

    fn reserve(&mut self, bytes: u64) -> anyhow::Result<()> {
        ensure!(
            bytes <= self.remaining,
            "Lake capture exceeds its total byte limit"
        );
        self.remaining -= bytes;
        Ok(())
    }
}

fn canonical_dir(path: &Path) -> anyhow::Result<()> {
    ensure!(
        path.is_absolute() && path.symlink_metadata()?.is_dir() && path.canonicalize()? == path,
        "Lake capture root is not a canonical directory: {}",
        path.display()
    );
    Ok(())
}

/// A frozen file's identity on the trusted filesystem. The canonical descendant and regular-file
/// checks accompany these comparisons before and after the read.
fn identity(m: &Metadata) -> (u64, u64, u64, u32, i64, i64, i64, i64) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.mode(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}

/// Read a known canonical descendant without symbolic links, and compare the path and descriptor before
/// and after hashing. Only the small raw map needs its bytes retained in memory.
fn read_exact(
    path: &Path,
    root: &Path,
    limit: u64,
    budget: &mut Budget,
    mut retain: Option<&mut Vec<u8>>,
) -> anyhow::Result<MeasuredFile> {
    let relative = path
        .strip_prefix(root)
        .context("Lake capture path is outside its selected root")?;
    let relative = relative
        .to_str()
        .context("Lake capture path is not UTF-8")?;
    ensure!(
        !relative.is_empty(),
        "Lake capture expected a descendant file"
    );
    let expected = path
        .symlink_metadata()
        .with_context(|| format!("read Lake capture metadata at {}", path.display()))?;
    ensure!(
        expected.is_file() && path.canonicalize()? == path,
        "Lake capture path is not a canonical regular file: {}",
        path.display()
    );
    let bytes = expected.len();
    ensure!(
        (1..=limit).contains(&bytes),
        "Lake capture file size outside the supported range: {}",
        path.display()
    );
    budget.reserve(bytes)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open Lake capture file {}", path.display()))?;
    let before = file.metadata()?;
    ensure!(
        before.is_file() && identity(&before) == identity(&expected),
        "Lake capture file changed before read: {}",
        path.display()
    );
    // Never read beyond the reserved length, even if the frozen-copy contract is broken.
    // The metadata comparison below also rejects a file that grew during the read.
    let mut reader = (&file).take(bytes);
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hash.update(&buf[..n]);
        if let Some(raw) = retain.as_deref_mut() {
            raw.extend_from_slice(&buf[..n]);
        }
    }
    let after = file.metadata()?;
    let path_after = path.symlink_metadata()?;
    ensure!(
        total == bytes
            && path_after.is_file()
            && path.canonicalize()? == path
            && identity(&before) == identity(&after)
            && identity(&before) == identity(&path_after),
        "Lake capture file changed during read: {}",
        path.display()
    );
    Ok(MeasuredFile {
        path: relative.into(),
        bytes,
        sha256: hex::encode(hash.finalize()),
    })
}

/// Read the code-owned observer's frozen output from the explicitly selected report directory.
pub(super) fn read_frozen_report(path: &Path, root: &Path, limit: u64) -> anyhow::Result<Vec<u8>> {
    canonical_dir(root)?;
    let mut raw = Vec::new();
    read_exact(path, root, limit, &mut Budget::new(limit), Some(&mut raw))?;
    Ok(raw)
}

fn producer_file(
    project: &Path,
    relative: &str,
    budget: &mut Budget,
) -> anyhow::Result<MeasuredFile> {
    read_exact(
        &project.join(relative),
        project,
        MAX_PRODUCER_FILE_BYTES,
        budget,
        None,
    )
}

fn producer_parts(
    project: &Path,
    prefix: &str,
    budget: &mut Budget,
) -> anyhow::Result<Vec<ProducerPart>> {
    let lib = format!(".lake/build/lib/lean/{prefix}");
    let mut parts = vec![ProducerPart {
        kind: PartKind::Olean,
        file: producer_file(project, &format!("{lib}.olean"), budget)?,
    }];
    for (kind, suffix) in [
        (PartKind::OleanServer, "olean.server"),
        (PartKind::OleanPrivate, "olean.private"),
        (PartKind::IrSig, "ir.sig"),
        (PartKind::Ir, "ir"),
    ] {
        let relative = format!("{lib}.{suffix}");
        match project.join(&relative).symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => parts.push(ProducerPart {
                kind,
                file: producer_file(project, &relative, budget)?,
            }),
        }
    }
    ensure!(
        parts.len() == 1 || parts.len() == 5,
        "Lake producer module has incomplete split parts: {prefix}"
    );
    Ok(parts)
}

/// Measure the explicit mapping file and the archive in both the selected isolated cache and the
/// producer's own module directory. The mapping may be a sibling of those roots; it is chosen by
/// the trusted caller, never from map contents. The module list must come from the caller's
/// qualified inventory of the project's own modules. No other cache or project files are scanned.
/// This profile accepts 8192 modules, 16 MiB per archive and map, 64 MiB per other producer file,
/// and 512 MiB across all reads (including both archive copies). This synchronous filesystem work
/// belongs on a blocking task when integrated. Nothing here extracts archives.
pub fn capture(
    project: &Path,
    cache: &Path,
    mapping_path: &Path,
    own_modules: &[String],
    package_version_sha256: &str,
) -> anyhow::Result<CapturedLakeTransport> {
    ensure!(
        qed_core::module::is_sha256(package_version_sha256),
        "Lake capture needs the exact package version SHA-256"
    );
    measure(project, cache, mapping_path, own_modules)?.bind_transport(package_version_sha256)
}

/// Measure independently of the eventual package manifest digest; same bounds and frozen
/// input contract as `capture`. The manifest assembler binds transport only after validation.
pub fn measure(
    project: &Path,
    cache: &Path,
    mapping_path: &Path,
    own_modules: &[String],
) -> anyhow::Result<MeasuredLakeBuild> {
    measure_with_budget(
        project,
        cache,
        mapping_path,
        own_modules,
        &mut Budget::new(MAX_TOTAL_BYTES),
    )
}

fn measure_with_budget(
    project: &Path,
    cache: &Path,
    mapping_path: &Path,
    own_modules: &[String],
    budget: &mut Budget,
) -> anyhow::Result<MeasuredLakeBuild> {
    canonical_dir(project)?;
    canonical_dir(cache)?;
    ensure!(
        !project.starts_with(cache) && !cache.starts_with(project.join(".lake/build")),
        "Lake capture needs a separate isolated cache root"
    );
    ensure!(
        !own_modules.is_empty() && own_modules.len() <= MAX_MODULES,
        "Lake capture module count outside the supported range"
    );
    let mut names = BTreeSet::new();
    for module in own_modules {
        ensure!(
            module.len() <= MAX_MODULE_NAME_BYTES && names.insert(module),
            "Lake capture module name is too long or repeated"
        );
        crate::spec::module_path(module)?;
    }
    let mapping_root = mapping_path
        .parent()
        .context("Lake capture mapping has no parent directory")?;
    canonical_dir(mapping_root)?;
    let mut raw = Vec::new();
    let map_file = read_exact(
        mapping_path,
        mapping_root,
        MAX_MAPPING_BYTES,
        budget,
        Some(&mut raw),
    )?;
    let mapping = LakeMapping::parse(&raw)?;
    ensure!(
        mapping.sha256() == map_file.sha256 && mapping.bytes() == map_file.bytes,
        "Lake mapping bytes disagree with their measurement"
    );
    ensure!(
        mapping.rows().len() == own_modules.len(),
        "Lake mapping count differs from the own module count"
    );

    // Do not infer that a cache hash is a module name. Measure each per-module archive separately
    // and join on the complete independent digest and length, rejecting any ambiguity.
    let mut by_identity = BTreeMap::new();
    for module in own_modules {
        let prefix = module.replace('.', "/");
        let relative = format!(".lake/build/ir/{prefix}.ltar");
        let archive = read_exact(
            &project.join(&relative),
            project,
            MAX_ARCHIVE_BYTES,
            budget,
            None,
        )?;
        ensure!(
            by_identity
                .insert(
                    (archive.sha256.clone(), archive.bytes),
                    (module, prefix, archive)
                )
                .is_none(),
            "Lake producer archive has an ambiguous module association"
        );
    }
    let mut archives = Vec::with_capacity(own_modules.len());
    let mut modules = Vec::with_capacity(own_modules.len());
    for row in mapping.rows() {
        let path = cache.join(format!("artifacts/{}.ltar", row.lake_hash));
        let cached = read_exact(&path, cache, MAX_ARCHIVE_BYTES, budget, None)?;
        let (module, prefix, producer_archive) = by_identity
            .remove(&(cached.sha256.clone(), cached.bytes))
            .context("Lake mapped archive does not match exactly one own module")?;
        let parts = producer_parts(project, &prefix, budget)?;
        let transport_files = [
            format!(".lake/build/lib/lean/{prefix}.ilean"),
            format!(".lake/build/ir/{prefix}.c"),
            format!(".lake/build/lib/lean/{prefix}.trace"),
        ]
        .iter()
        .map(|path| producer_file(project, path, budget))
        .collect::<anyhow::Result<Vec<_>>>()?;
        archives.push(LakeArchive {
            input_hash: row.input_hash.clone(),
            lake_hash: row.lake_hash.clone(),
            sha256: cached.sha256,
            bytes: cached.bytes,
        });
        modules.push(CapturedModule {
            module: module.clone(),
            lake_hash: row.lake_hash.clone(),
            producer_archive,
            parts,
            transport_files,
        });
    }
    ensure!(
        by_identity.is_empty(),
        "Lake producer includes an unmatched own module archive"
    );
    Ok(MeasuredLakeBuild {
        mapping,
        archives,
        modules,
    })
}

#[cfg(test)]
mod tests;
